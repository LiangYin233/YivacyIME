use crate::{
    execution::{self, ExecutionOutcome, ExecutionProgress, ExecutionReport, MoveCompletion},
    paths::InstallerPaths,
    plan::{DataPolicy, InstallLocation, Operation, PlanStep, Selection},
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Screen {
    Selection,
    Plan,
    Executing,
    Blocked,
    MoveFinishing,
    Result,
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
    paths: Option<InstallerPaths>,
    selection: Selection,
    focused_option: usize,
    screen: Screen,
    plan_scroll: u16,
    receiver: Option<Receiver<WorkerMessage>>,
    progress: VecDeque<ExecutionProgress>,
    blocked: Option<BlockedPrompt>,
    blocked_scroll: u16,
    result: Option<ResultPage>,
    result_scroll: u16,
    move_context: Option<MoveCompletion>,
    exit: Option<UiExit>,
}

impl App {
    fn new(paths: InstallerPaths) -> Self {
        Self {
            paths: Some(paths),
            ..Self::base()
        }
    }

    fn for_move_finish(context: MoveCompletion) -> Self {
        Self {
            screen: Screen::MoveFinishing,
            move_context: Some(context),
            ..Self::base()
        }
    }

    fn base() -> Self {
        Self {
            paths: None,
            selection: Selection::default(),
            focused_option: 0,
            screen: Screen::Selection,
            plan_scroll: 0,
            receiver: None,
            progress: VecDeque::new(),
            blocked: None,
            blocked_scroll: 0,
            result: None,
            result_scroll: 0,
            move_context: None,
            exit: None,
        }
    }

    fn run_loop(&mut self, terminal: &mut DefaultTerminal) -> io::Result<()> {
        loop {
            if self.screen == Screen::MoveFinishing && self.receiver.is_none() {
                self.start_move_finish();
            }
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
            if self.screen == Screen::Selection
                && key.code == KeyCode::Enter
                && key.kind == KeyEventKind::Press
            {
                self.paths
                    .as_mut()
                    .expect("selection has installer paths")
                    .refresh_registration()?;
            }
            self.handle_key(key);
        }
        Ok(())
    }

    fn handle_key(&mut self, key: KeyEvent) {
        if !matches!(key.kind, KeyEventKind::Press)
            || matches!(self.screen, Screen::Executing | Screen::MoveFinishing)
        {
            return;
        }

        if is_quit_key(&key) {
            if let Some(prompt) = self.blocked.take() {
                let _ = prompt.response.send(false);
            }
            self.exit = Some(UiExit::Quit);
            return;
        }

        match self.screen {
            Screen::Selection => self.handle_selection_key(key),
            Screen::Plan => self.handle_plan_key(key),
            Screen::Executing | Screen::MoveFinishing => {}
            Screen::Blocked => self.handle_blocked_key(key),
            Screen::Result => self.handle_result_key(key),
        }
    }

    fn handle_selection_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up => self.focus_previous(),
            KeyCode::Down | KeyCode::Tab if !key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.focus_next();
            }
            KeyCode::Tab => self.focus_previous(),
            KeyCode::Left | KeyCode::Right | KeyCode::Char(' ') => self.toggle_focused(),
            KeyCode::Enter => self.screen = Screen::Plan,
            KeyCode::Esc => {}
            _ => {}
        }
    }

    fn handle_plan_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => {
                self.plan_scroll = 0;
                self.screen = Screen::Selection;
            }
            KeyCode::Enter => self.start_execution(),
            KeyCode::Up => self.plan_scroll = self.plan_scroll.saturating_sub(1),
            KeyCode::Down => self.plan_scroll = self.plan_scroll.saturating_add(1),
            KeyCode::PageUp => self.plan_scroll = self.plan_scroll.saturating_sub(8),
            KeyCode::PageDown => self.plan_scroll = self.plan_scroll.saturating_add(8),
            KeyCode::Home => self.plan_scroll = 0,
            _ => {}
        }
    }

    fn handle_blocked_key(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Enter => self.respond_blocked(true),
            KeyCode::Esc => self.respond_blocked(false),
            KeyCode::Up => self.blocked_scroll = self.blocked_scroll.saturating_sub(1),
            KeyCode::Down => self.blocked_scroll = self.blocked_scroll.saturating_add(1),
            KeyCode::PageUp => self.blocked_scroll = self.blocked_scroll.saturating_sub(8),
            KeyCode::PageDown => self.blocked_scroll = self.blocked_scroll.saturating_add(8),
            KeyCode::Home => self.blocked_scroll = 0,
            _ => {}
        }
    }

    fn respond_blocked(&mut self, retry: bool) {
        if let Some(prompt) = self.blocked.take() {
            if prompt.response.send(retry).is_err() {
                self.show_failure("安装执行线程已提前结束。".to_owned());
                return;
            }
        }
        self.screen = Screen::Executing;
    }

    fn handle_result_key(&mut self, key: KeyEvent) {
        if key.code == KeyCode::Enter
            && self.paths.is_none()
            && matches!(self.result.as_ref(), Some(ResultPage::Failed(_)))
        {
            self.start_move_finish();
            return;
        }
        match key.code {
            KeyCode::Enter
                if matches!(self.result.as_ref(), Some(ResultPage::Failed(_)))
                    && self.paths.is_some() =>
            {
                self.start_execution()
            }
            KeyCode::Esc if self.paths.is_some() => {
                self.result = None;
                self.progress.clear();
                self.result_scroll = 0;
                self.screen = Screen::Selection;
            }
            KeyCode::Esc => self.exit = Some(UiExit::Quit),
            KeyCode::Up => self.result_scroll = self.result_scroll.saturating_sub(1),
            KeyCode::Down => self.result_scroll = self.result_scroll.saturating_add(1),
            KeyCode::PageUp => self.result_scroll = self.result_scroll.saturating_sub(8),
            KeyCode::PageDown => self.result_scroll = self.result_scroll.saturating_add(8),
            KeyCode::Home => self.result_scroll = 0,
            _ => {}
        }
    }

    fn focus_previous(&mut self) {
        self.focused_option = (self.focused_option + OPTION_COUNT - 1) % OPTION_COUNT;
    }

    fn focus_next(&mut self) {
        self.focused_option = (self.focused_option + 1) % OPTION_COUNT;
    }

    fn toggle_focused(&mut self) {
        match self.focused_option {
            0 => {
                self.selection.operation = match self.selection.operation {
                    Operation::Install => Operation::Uninstall,
                    Operation::Uninstall => Operation::Install,
                };
            }
            1 => {
                if self.selection.operation == Operation::Uninstall
                    && self
                        .paths
                        .as_ref()
                        .is_some_and(|paths| paths.registered_program_dir.is_some())
                {
                    return;
                }
                self.selection.location = match self.selection.location {
                    InstallLocation::ProgramFiles => InstallLocation::CurrentDirectory,
                    InstallLocation::CurrentDirectory => InstallLocation::ProgramFiles,
                };
            }
            2 => {
                self.selection.data_policy = match self.selection.data_policy {
                    DataPolicy::Preserve => DataPolicy::Clear,
                    DataPolicy::Clear => DataPolicy::Preserve,
                };
            }
            _ => unreachable!("focused option is always a selection field"),
        }
    }

    fn start_execution(&mut self) {
        let paths = self
            .paths
            .as_ref()
            .expect("execution starts from the interactive installer")
            .clone();
        self.start_job(Job::Execute(paths, self.selection));
    }

    fn start_move_finish(&mut self) {
        let context = self
            .move_context
            .as_ref()
            .expect("move cleanup retains its completion context")
            .clone();
        self.start_job(Job::FinishMove(context));
    }

    fn start_job(&mut self, job: Job) {
        let screen = match &job {
            Job::Execute(..) => Screen::Executing,
            Job::FinishMove(_) => Screen::MoveFinishing,
        };
        let (sender, receiver) = mpsc::channel();
        let thread_result = thread::Builder::new()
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
            });

        match thread_result {
            Ok(_) => {
                self.receiver = Some(receiver);
                self.progress.clear();
                self.blocked = None;
                self.blocked_scroll = 0;
                self.result = None;
                self.result_scroll = 0;
                self.screen = screen;
            }
            Err(error) => self.show_failure(format!("无法启动执行线程：{error}")),
        }
    }

    fn receive_execution_messages(&mut self) {
        loop {
            let received = self.receiver.as_ref().map(|receiver| receiver.try_recv());
            match received {
                Some(Ok(message)) => self.handle_worker_message(message),
                Some(Err(TryRecvError::Empty)) | None => break,
                Some(Err(TryRecvError::Disconnected)) => {
                    self.receiver = None;
                    self.show_failure("执行线程结束时未返回结果。".to_owned());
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
                self.blocked = Some(prompt);
                self.blocked_scroll = 0;
                self.screen = Screen::Blocked;
            }
            WorkerMessage::Finished(Ok(ExecutionOutcome::Completed(report))) => {
                self.receiver = None;
                self.blocked = None;
                if let Some(paths) = &mut self.paths {
                    paths.registered_program_dir = match report.operation {
                        Operation::Install => Some(report.program_dir.clone()),
                        Operation::Uninstall => None,
                    };
                }
                self.move_context = None;
                self.result = Some(ResultPage::Completed(report));
                self.result_scroll = 0;
                self.screen = Screen::Result;
            }
            WorkerMessage::Finished(Ok(ExecutionOutcome::MoveToTarget(completion))) => {
                self.receiver = None;
                self.blocked = None;
                self.exit = Some(UiExit::MoveToTarget(completion));
            }
            WorkerMessage::Finished(Err(error)) => {
                self.receiver = None;
                self.blocked = None;
                self.show_failure(error.to_string());
            }
        }
    }

    fn show_failure(&mut self, message: String) {
        self.result = Some(ResultPage::Failed(message));
        self.result_scroll = 0;
        self.screen = Screen::Result;
    }

    fn draw(&self, frame: &mut Frame) {
        match self.screen {
            Screen::Selection => self.draw_selection(frame),
            Screen::Plan => self.draw_plan(frame),
            Screen::Executing | Screen::MoveFinishing => self.draw_execution(frame),
            Screen::Blocked => self.draw_blocked(frame),
            Screen::Result => self.draw_result(frame),
        }
    }

    fn draw_selection(&self, frame: &mut Frame) {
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

        let operation = operation_label(self.selection.operation);
        let location = match (
            self.selection.operation,
            self.paths
                .as_ref()
                .and_then(|paths| paths.registered_program_dir.as_ref()),
        ) {
            (Operation::Uninstall, Some(_)) => "已注册目录",
            _ => match self.selection.location {
                InstallLocation::ProgramFiles => "系统程序目录",
                InstallLocation::CurrentDirectory => "当前目录",
            },
        };
        let data_policy = data_policy_label(self.selection.data_policy);
        render_choice(frame, areas[2], "操作", operation, self.focused_option == 0);
        render_choice(frame, areas[3], "位置", location, self.focused_option == 1);
        render_choice(
            frame,
            areas[4],
            "数据",
            data_policy,
            self.focused_option == 2,
        );

        let paths = self
            .paths
            .as_ref()
            .expect("selection screen has installer paths");
        let plan = self.selection.plan(paths);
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

    fn draw_plan(&self, frame: &mut Frame) {
        let areas = Layout::vertical([
            Constraint::Length(3),
            Constraint::Min(10),
            Constraint::Length(1),
        ])
        .margin(1)
        .split(frame.area());
        let paths = self
            .paths
            .as_ref()
            .expect("plan screen has installer paths");
        let plan = self.selection.plan(paths);
        let (operation, title) = match plan.operation {
            Operation::Install => ("安装", "确认安装计划"),
            Operation::Uninstall => ("卸载", "确认卸载计划"),
        };
        frame.render_widget(Paragraph::new(title).block(Block::bordered()), areas[0]);

        let mut lines = vec![
            Line::from(format!(
                "{operation}  数据处理：{}",
                data_policy_label(self.selection.data_policy)
            )),
            Line::from(format!("目标程序目录：{}", plan.program_dir.display())),
            Line::from(format!("用户数据目录：{}", plan.data_dir.display())),
        ];
        if plan.operation == Operation::Uninstall {
            lines.push(Line::from("卸载将注销输入法，程序文件保留在上述目录。"));
        }
        if self.selection.data_policy == DataPolicy::Clear {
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
        frame.render_widget(
            Paragraph::new(lines)
                .block(Block::bordered())
                .wrap(Wrap { trim: false })
                .scroll((self.plan_scroll, 0)),
            areas[1],
        );
        frame.render_widget(
            Paragraph::new("↑/↓/PgUp/PgDn 查看步骤   Enter 开始执行   Esc 返回   q 退出"),
            areas[2],
        );
    }

    fn draw_execution(&self, frame: &mut Frame) {
        let areas = Layout::vertical([
            Constraint::Length(3),
            Constraint::Length(1),
            Constraint::Min(8),
            Constraint::Length(1),
        ])
        .margin(1)
        .split(frame.area());
        let title = if self.move_context.is_some() {
            "正在完成安装迁移".to_owned()
        } else {
            format!("正在执行：{}", operation_label(self.selection.operation))
        };
        frame.render_widget(Paragraph::new(title).block(Block::bordered()), areas[0]);
        let status = self
            .progress
            .back()
            .map(|progress| format!("当前步骤：{}", progress.step.label()))
            .unwrap_or_else(|| "正在准备执行…".to_owned());
        frame.render_widget(Paragraph::new(status), areas[1]);

        let mut lines = Vec::new();
        if let Some(context) = &self.move_context {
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
        lines.extend(self.progress.iter().map(|progress| {
            Line::from(format!("{}：{}", progress.step.label(), progress.message))
        }));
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

    fn draw_blocked(&self, frame: &mut Frame) {
        let areas = Layout::vertical([
            Constraint::Length(3),
            Constraint::Min(10),
            Constraint::Length(1),
        ])
        .margin(1)
        .split(frame.area());
        frame.render_widget(
            Paragraph::new("发现占用程序").block(Block::bordered()),
            areas[0],
        );
        let mut lines = Vec::new();
        if let Some(prompt) = &self.blocked {
            lines.push(Line::from(format!(
                "当前步骤：{}。以下程序正在占用待更新文件：",
                prompt.step.label()
            )));
            lines.push(Line::from(
                "请先保存工作并关闭这些程序，然后按 Enter 在当前会话中重新检查（无需重新授权）。",
            ));
            lines.push(Line::from(""));
            for blocker in &prompt.blockers {
                lines.push(Line::from(format!("• {blocker}")));
            }
        }
        frame.render_widget(
            Paragraph::new(lines)
                .block(Block::bordered())
                .wrap(Wrap { trim: false })
                .scroll((self.blocked_scroll, 0)),
            areas[1],
        );
        frame.render_widget(
            Paragraph::new("↑/↓/PgUp/PgDn 滚动   Enter 重新检查   Esc 取消安装   q 退出"),
            areas[2],
        );
    }

    fn draw_result(&self, frame: &mut Frame) {
        let areas = Layout::vertical([
            Constraint::Length(3),
            Constraint::Min(10),
            Constraint::Length(1),
        ])
        .margin(1)
        .split(frame.area());
        let result = self.result.as_ref().expect("result screen has a result");
        let title = match result {
            ResultPage::Completed(report) => {
                format!("{}完成", operation_label(report.operation))
            }
            ResultPage::Failed(_) if self.paths.is_none() => "源包清理失败".to_owned(),
            ResultPage::Failed(_) => "执行失败".to_owned(),
        };
        frame.render_widget(Paragraph::new(title).block(Block::bordered()), areas[0]);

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
                if let Some(context) = &self.move_context {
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
                lines.extend(self.progress.iter().map(|progress| {
                    Line::from(format!("{}：{}", progress.step.label(), progress.message))
                }));
                lines
            }
        };
        frame.render_widget(
            Paragraph::new(lines)
                .block(Block::bordered())
                .wrap(Wrap { trim: false })
                .scroll((self.result_scroll, 0)),
            areas[1],
        );

        let footer = match result {
            ResultPage::Failed(_) if self.paths.is_none() => {
                "↑/↓/PgUp/PgDn 滚动   Enter 重试清理   Esc/q 退出"
            }
            ResultPage::Failed(_) if self.paths.is_some() => {
                "↑/↓/PgUp/PgDn 滚动   Enter 重试当前操作   Esc 返回选择   q 退出"
            }
            _ if self.paths.is_some() => "↑/↓/PgUp/PgDn 滚动   Esc 返回选择   q 退出",
            _ => "↑/↓/PgUp/PgDn 滚动   Esc/q 退出",
        };
        frame.render_widget(Paragraph::new(footer), areas[2]);
    }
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
    let mut app = App::for_move_finish(context);
    ratatui::run(|terminal: &mut DefaultTerminal| app.run_loop(terminal))
}
