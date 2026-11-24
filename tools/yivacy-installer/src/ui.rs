use crate::{
    execution::{self, ExecutionOutcome, ExecutionProgress, ExecutionReport, MoveCompletion},
    paths::InstallerPaths,
    plan::{DataPolicy, InstallLocation, InstallationPlan, Operation, PlanStep, Selection},
};
use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Color, Modifier, Style},
    text::{Line, Span},
    widgets::{Block, Paragraph, Wrap},
    DefaultTerminal, Frame,
};
use std::{
    collections::VecDeque,
    io,
    sync::mpsc::{self, Receiver, TryRecvError},
    thread,
    time::Duration,
};

const OPTION_COUNT: usize = 3;
const PROGRESS_LOG_LIMIT: usize = 6;
const EVENT_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// The result of leaving the interactive installer.
pub enum UiExit {
    Quit,
    MoveToTarget(MoveCompletion),
}

enum Mode {
    Interactive {
        paths: InstallerPaths,
        selection: Selection,
        focused_option: usize,
    },
    MoveCleanup(MoveCompletion),
}

enum Screen {
    Selection,
    Plan {
        scroll: u16,
    },
    Executing {
        receiver: Receiver<WorkerMessage>,
    },
    Blocked {
        prompt: BlockedPrompt,
        scroll: u16,
        receiver: Receiver<WorkerMessage>,
    },
    Result {
        page: ResultPage,
        scroll: u16,
    },
}

enum ResultPage {
    Completed(ExecutionReport),
    Failed(String),
}

struct BlockedPrompt {
    step: PlanStep,
    blockers: Vec<String>,
    response: mpsc::Sender<bool>,
}

enum WorkerMessage {
    Progress(ExecutionProgress),
    Blocked(BlockedPrompt),
    Finished(io::Result<ExecutionOutcome>),
}

enum Job {
    Execute(InstallerPaths, Selection),
    FinishMove(MoveCompletion),
}

struct App {
    mode: Mode,
    screen: Screen,
    progress: VecDeque<ExecutionProgress>,
    quit_after_cleanup: bool,
    exit: Option<UiExit>,
}

impl App {
    fn new(paths: InstallerPaths) -> Self {
        Self {
            mode: Mode::Interactive {
                paths,
                selection: Selection::default(),
                focused_option: 0,
            },
            screen: Screen::Selection,
            progress: VecDeque::new(),
            quit_after_cleanup: false,
            exit: None,
        }
    }

    fn for_move_finish(context: MoveCompletion) -> Self {
        let screen = match spawn_job(Job::FinishMove(context.clone())) {
            Ok(receiver) => Screen::Executing { receiver },
            Err(message) => Screen::Result {
                page: ResultPage::Failed(message),
                scroll: 0,
            },
        };
        Self {
            mode: Mode::MoveCleanup(context),
            screen,
            progress: VecDeque::new(),
            quit_after_cleanup: false,
            exit: None,
        }
    }

    fn run_loop(&mut self, terminal: &mut DefaultTerminal) -> io::Result<()> {
        loop {
            self.receive_execution_messages();
            if self.exit.is_some() {
                break;
            }

            terminal.draw(|frame| self.draw(frame))?;
            if event::poll(EVENT_POLL_INTERVAL)? {
                self.handle_event(event::read()?)?;
            }
        }
        Ok(())
    }

    fn handle_event(&mut self, event: Event) -> io::Result<()> {
        if let Event::Key(key) = event {
            if matches!(self.screen, Screen::Selection)
                && key.code == KeyCode::Enter
                && key.kind == KeyEventKind::Press
            {
                if let Mode::Interactive { paths, .. } = &mut self.mode {
                    paths.refresh_registration()?;
                }
            }
            self.handle_key(key);
        }
        Ok(())
    }

    fn handle_key(&mut self, key: KeyEvent) {
        if !matches!(key.kind, KeyEventKind::Press)
            || matches!(self.screen, Screen::Executing { .. })
        {
            return;
        }

        if is_quit_key(&key) {
            if matches!(self.screen, Screen::Blocked { .. }) {
                self.quit_after_cleanup = true;
                self.respond_blocked(false);
            } else {
                self.exit = Some(UiExit::Quit);
            }
            return;
        }

        match &mut self.screen {
            Screen::Selection => self.handle_selection_key(key),
            Screen::Plan { scroll } => match key.code {
                KeyCode::Esc => self.screen = Screen::Selection,
                KeyCode::Enter => self.start_execution(),
                code => {
                    apply_scroll(scroll, code);
                }
            },
            Screen::Executing { .. } => {}
            Screen::Blocked { scroll, .. } => match key.code {
                KeyCode::Enter => self.respond_blocked(true),
                KeyCode::Esc => self.respond_blocked(false),
                code => {
                    apply_scroll(scroll, code);
                }
            },
            Screen::Result { page, scroll } => {
                let failed = matches!(page, ResultPage::Failed(_));
                if !apply_scroll(scroll, key.code) {
                    self.handle_result_action(key.code, failed);
                }
            }
        }
    }

    fn handle_selection_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up => self.move_focus(-1),
            KeyCode::Down | KeyCode::Tab if !key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.move_focus(1);
            }
            KeyCode::Tab => self.move_focus(-1),
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') => self.toggle_focused(),
            KeyCode::Enter => self.screen = Screen::Plan { scroll: 0 },
            _ => {}
        }
    }

    fn respond_blocked(&mut self, retry: bool) {
        if !matches!(self.screen, Screen::Blocked { .. }) {
            return;
        }
        let Screen::Blocked {
            prompt, receiver, ..
        } = std::mem::replace(&mut self.screen, Screen::Selection)
        else {
            unreachable!();
        };
        if prompt.response.send(retry).is_err() {
            if self.quit_after_cleanup {
                self.exit = Some(UiExit::Quit);
            } else {
                self.show_failure("安装执行线程已提前结束。".to_owned());
            }
            return;
        }
        self.screen = Screen::Executing { receiver };
    }

    fn handle_result_action(&mut self, code: KeyCode, failed: bool) {
        match (&self.mode, code) {
            (Mode::MoveCleanup(context), KeyCode::Enter) if failed => {
                self.start_job(Job::FinishMove(context.clone()));
            }
            (Mode::Interactive { .. }, KeyCode::Enter) if failed => self.start_execution(),
            (Mode::Interactive { .. }, KeyCode::Esc) => {
                self.progress.clear();
                self.screen = Screen::Selection;
            }
            (_, KeyCode::Esc) => self.exit = Some(UiExit::Quit),
            _ => {}
        }
    }

    fn move_focus(&mut self, delta: isize) {
        if let Mode::Interactive { focused_option, .. } = &mut self.mode {
            let next = (*focused_option as isize + delta).rem_euclid(OPTION_COUNT as isize);
            *focused_option = next as usize;
        }
    }

    fn toggle_focused(&mut self) {
        let Mode::Interactive {
            paths,
            selection,
            focused_option,
        } = &mut self.mode
        else {
            return;
        };
        match *focused_option {
            0 => {
                selection.operation = match selection.operation {
                    Operation::Install => Operation::Uninstall,
                    Operation::Uninstall => Operation::Install,
                };
            }
            1 => {
                if selection.plan(paths).location_locked {
                    return;
                }
                selection.location = match selection.location {
                    InstallLocation::ProgramFiles => InstallLocation::CurrentDirectory,
                    InstallLocation::CurrentDirectory => InstallLocation::ProgramFiles,
                };
            }
            2 => {
                selection.data_policy = match selection.data_policy {
                    DataPolicy::Preserve => DataPolicy::Clear,
                    DataPolicy::Clear => DataPolicy::Preserve,
                };
            }
            _ => unreachable!("focused option is always a selection field"),
        }
    }

    fn start_execution(&mut self) {
        if let Mode::Interactive {
            paths, selection, ..
        } = &self.mode
        {
            self.start_job(Job::Execute(paths.clone(), *selection));
        }
    }

    fn start_job(&mut self, job: Job) {
        self.quit_after_cleanup = false;
        self.progress.clear();
        match spawn_job(job) {
            Ok(receiver) => self.screen = Screen::Executing { receiver },
            Err(message) => self.show_failure(message),
        }
    }

    fn receive_execution_messages(&mut self) {
        while let Screen::Executing { receiver, .. } | Screen::Blocked { receiver, .. } =
            &self.screen
        {
            match receiver.try_recv() {
                Ok(message) => self.handle_worker_message(message),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if self.quit_after_cleanup {
                        self.exit = Some(UiExit::Quit);
                    } else {
                        self.show_failure("执行线程结束时未返回结果。".to_owned());
                    }
                    break;
                }
            }
        }
    }

    fn handle_worker_message(&mut self, message: WorkerMessage) {
        match message {
            WorkerMessage::Progress(progress) => {
                self.progress.push_back(progress);
                while self.progress.len() > PROGRESS_LOG_LIMIT {
                    self.progress.pop_front();
                }
            }
            WorkerMessage::Blocked(prompt) => {
                if !matches!(self.screen, Screen::Executing { .. }) {
                    return;
                }
                let Screen::Executing { receiver } =
                    std::mem::replace(&mut self.screen, Screen::Selection)
                else {
                    unreachable!();
                };
                self.screen = Screen::Blocked {
                    prompt,
                    scroll: 0,
                    receiver,
                };
            }
            WorkerMessage::Finished(result) if self.quit_after_cleanup => {
                let _ = result;
                self.exit = Some(UiExit::Quit);
            }
            WorkerMessage::Finished(Ok(ExecutionOutcome::Completed(report))) => {
                if let Mode::Interactive { paths, .. } = &mut self.mode {
                    paths.registered_program_dir = match report.operation {
                        Operation::Install => Some(report.program_dir.clone()),
                        Operation::Uninstall => None,
                    };
                }
                self.screen = Screen::Result {
                    page: ResultPage::Completed(report),
                    scroll: 0,
                };
            }
            WorkerMessage::Finished(Ok(ExecutionOutcome::MoveToTarget(completion))) => {
                self.exit = Some(UiExit::MoveToTarget(completion));
            }
            WorkerMessage::Finished(Err(error)) => self.show_failure(error.to_string()),
        }
    }

    fn show_failure(&mut self, message: String) {
        self.screen = Screen::Result {
            page: ResultPage::Failed(message),
            scroll: 0,
        };
    }

    fn draw(&self, frame: &mut Frame) {
        match &self.screen {
            Screen::Selection => {
                if let Mode::Interactive {
                    paths,
                    selection,
                    focused_option,
                } = &self.mode
                {
                    let plan = selection.plan(paths);
                    draw_selection(frame, paths, *selection, &plan, *focused_option);
                }
            }
            Screen::Plan { scroll } => {
                if let Mode::Interactive {
                    paths, selection, ..
                } = &self.mode
                {
                    let plan = selection.plan(paths);
                    draw_plan(frame, &plan, *scroll);
                }
            }
            Screen::Executing { .. } => {
                draw_execution(frame, &self.mode, &self.progress);
            }
            Screen::Blocked { prompt, scroll, .. } => {
                draw_blocked(frame, prompt, *scroll);
            }
            Screen::Result { page, scroll } => {
                draw_result(frame, &self.mode, &self.progress, page, *scroll);
            }
        }
    }
}

fn spawn_job(job: Job) -> Result<Receiver<WorkerMessage>, String> {
    let (sender, receiver) = mpsc::channel();
    thread::Builder::new()
        .name("yivacy-installer-execution".to_owned())
        .spawn(move || {
            let progress_sender = sender.clone();
            let progress = move |progress| {
                let _ = progress_sender.send(WorkerMessage::Progress(progress));
            };
            let blocked_sender = sender.clone();
            let on_blocked = move |step, blockers| {
                let (response_tx, response_rx) = mpsc::channel();
                if blocked_sender
                    .send(WorkerMessage::Blocked(BlockedPrompt {
                        step,
                        blockers,
                        response: response_tx,
                    }))
                    .is_err()
                {
                    return false;
                }
                response_rx.recv().unwrap_or(false)
            };
            let result = match job {
                Job::Execute(paths, selection) => {
                    execution::execute(paths, selection, progress, on_blocked)
                }
                Job::FinishMove(context) => {
                    execution::finish_move(context, progress).map(ExecutionOutcome::Completed)
                }
            };
            let _ = sender.send(WorkerMessage::Finished(result));
        })
        .map_err(|error| format!("无法启动执行线程：{error}"))?;
    Ok(receiver)
}

fn apply_scroll(scroll: &mut u16, code: KeyCode) -> bool {
    match code {
        KeyCode::Up => *scroll = scroll.saturating_sub(1),
        KeyCode::Down => *scroll = scroll.saturating_add(1),
        KeyCode::PageUp => *scroll = scroll.saturating_sub(8),
        KeyCode::PageDown => *scroll = scroll.saturating_add(8),
        KeyCode::Home => *scroll = 0,
        _ => return false,
    }
    true
}

fn draw_selection(
    frame: &mut Frame,
    paths: &InstallerPaths,
    selection: Selection,
    plan: &InstallationPlan,
    focused_option: usize,
) {
    let areas = Layout::vertical([
        Constraint::Length(3),
        Constraint::Length(1),
        Constraint::Length(3),
        Constraint::Length(3),
        Constraint::Length(3),
        Constraint::Min(5),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .margin(1)
    .split(frame.area());

    frame.render_widget(
        Paragraph::new("YivacyIME 安装器").block(Block::bordered()),
        areas[0],
    );
    frame.render_widget(
        Paragraph::new("选择操作、安装位置和数据处理方式，然后查看计划。"),
        areas[1],
    );

    let operation = operation_label(selection.operation);
    let location = if plan.location_locked {
        "已注册目录"
    } else {
        match selection.location {
            InstallLocation::ProgramFiles => "系统程序目录",
            InstallLocation::CurrentDirectory => "当前目录",
        }
    };
    let data_policy = data_policy_label(selection.data_policy);
    render_choice(frame, areas[2], "操作", operation, focused_option == 0);
    render_choice(frame, areas[3], "位置", location, focused_option == 1);
    render_choice(frame, areas[4], "数据", data_policy, focused_option == 2);

    let path_lines = vec![
        Line::from(format!("程序包目录：{}", paths.package_dir.display())),
        Line::from(format!("目标程序目录：{}", plan.program_dir.display())),
        Line::from(format!("用户数据目录：{}", plan.data_dir.display())),
    ];
    frame.render_widget(
        Paragraph::new(path_lines)
            .block(Block::bordered().title("路径"))
            .wrap(Wrap { trim: false }),
        areas[5],
    );
    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("查看计划", Style::default().add_modifier(Modifier::BOLD)),
            Span::raw("  Enter"),
        ]))
        .style(Style::default().fg(Color::Cyan)),
        areas[6],
    );
    frame.render_widget(
        Paragraph::new("↑/↓ 或 Tab 选择   Space/←/→ 切换   Enter 查看计划   q/Ctrl+C 退出"),
        areas[7],
    );
}

fn draw_scrollable_page(
    frame: &mut Frame,
    title: &str,
    lines: Vec<Line<'_>>,
    scroll: u16,
    footer: &str,
) {
    let areas = Layout::vertical([
        Constraint::Length(3),
        Constraint::Min(10),
        Constraint::Length(1),
    ])
    .margin(1)
    .split(frame.area());
    frame.render_widget(Paragraph::new(title).block(Block::bordered()), areas[0]);
    frame.render_widget(
        Paragraph::new(lines)
            .block(Block::bordered())
            .wrap(Wrap { trim: false })
            .scroll((scroll, 0)),
        areas[1],
    );
    frame.render_widget(Paragraph::new(footer), areas[2]);
}

fn draw_plan(frame: &mut Frame, plan: &InstallationPlan, scroll: u16) {
    let (operation, title) = match plan.operation {
        Operation::Install => ("安装", "确认安装计划"),
        Operation::Uninstall => ("卸载", "确认卸载计划"),
    };
    let mut lines = vec![
        Line::from(format!(
            "{operation}  数据处理：{}",
            data_policy_label(plan.data_policy)
        )),
        Line::from(format!("目标程序目录：{}", plan.program_dir.display())),
        Line::from(format!("用户数据目录：{}", plan.data_dir.display())),
    ];
    if plan.operation == Operation::Uninstall {
        lines.push(Line::from("卸载将注销输入法，程序文件保留在上述目录。"));
    }
    if plan.data_policy == DataPolicy::Clear {
        lines.push(Line::from(Span::styled(
            format!("警告：将永久删除 {} 中的数据。", plan.data_dir.display()),
            Style::default().fg(Color::Red).add_modifier(Modifier::BOLD),
        )));
    }
    lines.extend(
        plan.steps
            .iter()
            .map(|step| Line::from(format!("• {}", step.label()))),
    );
    draw_scrollable_page(
        frame,
        title,
        lines,
        scroll,
        "↑/↓/PgUp/PgDn 查看步骤   Enter 开始执行   Esc 返回   q 退出",
    );
}

fn draw_execution(frame: &mut Frame, mode: &Mode, progress: &VecDeque<ExecutionProgress>) {
    let areas = Layout::vertical([
        Constraint::Length(3),
        Constraint::Length(1),
        Constraint::Min(8),
        Constraint::Length(1),
    ])
    .margin(1)
    .split(frame.area());
    let title = match mode {
        Mode::Interactive { selection, .. } => {
            format!("正在执行：{}", operation_label(selection.operation))
        }
        Mode::MoveCleanup(_) => "正在完成安装迁移".to_owned(),
    };
    frame.render_widget(Paragraph::new(title).block(Block::bordered()), areas[0]);
    let status = progress
        .back()
        .map(|entry| format!("当前步骤：{}", entry.step.label()))
        .unwrap_or_else(|| "正在准备执行…".to_owned());
    frame.render_widget(Paragraph::new(status), areas[1]);

    let mut lines = Vec::new();
    if let Mode::MoveCleanup(context) = mode {
        lines.extend([
            Line::from(format!("源包目录：{}", context.source_dir.display())),
            Line::from(format!(
                "安装目录：{}",
                context.report.program_dir.display()
            )),
            Line::from(format!(
                "用户数据目录：{}",
                context.report.data_dir.display()
            )),
        ]);
    }
    lines.extend(
        progress
            .iter()
            .map(|entry| Line::from(format!("{}：{}", entry.step.label(), entry.message))),
    );
    frame.render_widget(
        Paragraph::new(lines)
            .block(Block::bordered().title("执行进度"))
            .wrap(Wrap { trim: false }),
        areas[2],
    );
    frame.render_widget(
        Paragraph::new("执行期间请等待，按键不会中断关键步骤。"),
        areas[3],
    );
}

fn draw_blocked(frame: &mut Frame, prompt: &BlockedPrompt, scroll: u16) {
    let mut lines = vec![
        Line::from(format!(
            "当前步骤：{}。以下程序正在占用待更新文件：",
            prompt.step.label()
        )),
        Line::from(
            "请先保存工作并关闭这些程序，然后按 Enter 在当前会话中重新检查（无需重新授权）。",
        ),
        Line::from(""),
    ];
    for blocker in &prompt.blockers {
        lines.push(Line::from(format!("• {blocker}")));
    }
    draw_scrollable_page(
        frame,
        "发现占用程序",
        lines,
        scroll,
        "↑/↓/PgUp/PgDn 滚动   Enter 重新检查   Esc 取消安装   q 退出",
    );
}

fn draw_result(
    frame: &mut Frame,
    mode: &Mode,
    progress: &VecDeque<ExecutionProgress>,
    result: &ResultPage,
    scroll: u16,
) {
    let title = match (result, mode) {
        (ResultPage::Completed(report), _) => format!("{}完成", operation_label(report.operation)),
        (ResultPage::Failed(_), Mode::MoveCleanup(_)) => "源包清理失败".to_owned(),
        (ResultPage::Failed(_), Mode::Interactive { .. }) => "执行失败".to_owned(),
    };

    let lines = match result {
        ResultPage::Completed(report) => {
            let mut lines = vec![
                Line::from(format!("操作：{}", operation_label(report.operation))),
                Line::from(format!("程序目录：{}", report.program_dir.display())),
                Line::from(format!("数据目录：{}", report.data_dir.display())),
            ];
            lines.extend(report.messages.iter().cloned().map(Line::from));
            lines
        }
        ResultPage::Failed(message) => {
            let mut lines = Vec::new();
            if let Mode::MoveCleanup(context) = mode {
                lines.push(Line::from("目标安装已完成，源文件清理尚未完成。"));
                lines.push(Line::from(format!(
                    "目标安装目录：{}",
                    context.report.program_dir.display()
                )));
                lines.push(Line::from(format!(
                    "源包目录：{}",
                    context.source_dir.display()
                )));
            }
            lines.extend(message.lines().map(|line| Line::from(line.to_owned())));
            lines.extend(
                progress
                    .iter()
                    .map(|entry| Line::from(format!("{}：{}", entry.step.label(), entry.message))),
            );
            lines
        }
    };

    let footer = match (result, mode) {
        (ResultPage::Failed(_), Mode::MoveCleanup(_)) => {
            "↑/↓/PgUp/PgDn 滚动   Enter 重试清理   Esc/q 退出"
        }
        (ResultPage::Failed(_), Mode::Interactive { .. }) => {
            "↑/↓/PgUp/PgDn 滚动   Enter 重试当前操作   Esc 返回选择   q 退出"
        }
        (_, Mode::Interactive { .. }) => "↑/↓/PgUp/PgDn 滚动   Esc 返回选择   q 退出",
        (_, Mode::MoveCleanup(_)) => "↑/↓/PgUp/PgDn 滚动   Esc/q 退出",
    };
    draw_scrollable_page(frame, &title, lines, scroll, footer);
}

fn is_quit_key(key: &KeyEvent) -> bool {
    (matches!(key.code, KeyCode::Char('c' | 'C')) && key.modifiers.contains(KeyModifiers::CONTROL))
        || matches!(key.code, KeyCode::Char('q' | 'Q'))
}

fn operation_label(operation: Operation) -> &'static str {
    match operation {
        Operation::Install => "安装",
        Operation::Uninstall => "卸载",
    }
}

fn data_policy_label(data_policy: DataPolicy) -> &'static str {
    match data_policy {
        DataPolicy::Preserve => "保留",
        DataPolicy::Clear => "清空（永久删除）",
    }
}

fn render_choice(frame: &mut Frame, area: Rect, title: &str, value: &str, focused: bool) {
    let border_style = if focused {
        Style::default().fg(Color::Cyan)
    } else {
        Style::default()
    };
    let value_style = if focused {
        Style::default().add_modifier(Modifier::BOLD)
    } else {
        Style::default()
    };
    frame.render_widget(
        Paragraph::new(value)
            .style(value_style)
            .block(Block::bordered().title(title).border_style(border_style)),
        area,
    );
}

/// Runs the interactive selection, confirmation, execution, and result flow.
pub fn run(paths: InstallerPaths) -> io::Result<UiExit> {
    let mut app = App::new(paths);
    ratatui::run(|terminal: &mut DefaultTerminal| app.run_loop(terminal))?;
    Ok(app.exit.take().unwrap_or(UiExit::Quit))
}

/// Retries source-package cleanup in the background and shows its final result.
pub fn finish_move(context: MoveCompletion) -> io::Result<()> {
    ratatui::run(|terminal: &mut DefaultTerminal| {
        let mut app = App::for_move_finish(context);
        app.run_loop(terminal)
    })
}
