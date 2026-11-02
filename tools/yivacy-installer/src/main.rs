use std::{ffi::OsString, io, process::ExitCode};
use yivacy_installer::{
    execution::{MoveCompletion, RecoveryLaunch},
    paths::InstallerPaths,
    platform, ui,
};

fn main() -> ExitCode {
    let arguments = std::env::args_os().skip(1).collect::<Vec<_>>();
    let result = match arguments.as_slice() {
        [argument] if matches!(argument.to_str(), Some("--help" | "-h")) => {
            print_help();
            return ExitCode::SUCCESS;
        }
        [argument] if matches!(argument.to_str(), Some("--version" | "-V")) => {
            println!("installer {}", env!("CARGO_PKG_VERSION"));
            return ExitCode::SUCCESS;
        }
        [mode, pipe, parent] if mode == "--worker" => run_worker(pipe, parent),
        [] => run_normal(&arguments, None),
        [mode, context] if mode == "--finish-move" => {
            parse_completion(context).and_then(|context| run_normal(&arguments, Some(context)))
        }
        [mode, context] if mode == "--recover" => run_recovery(&arguments, context),
        _ => {
            eprintln!("错误：不支持参数 {}", format_arguments(&arguments));
            eprintln!("用法：installer [--help | --version]");
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn run_worker(pipe: &OsString, parent: &OsString) -> io::Result<()> {
    let pipe = pipe
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "无效的工作管道名称"))?;
    let parent = parent
        .to_str()
        .and_then(|value| value.parse::<u32>().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "无效的父进程标识"))?;
    platform::worker_main(pipe, parent)
}

fn parse_completion(context: &OsString) -> io::Result<MoveCompletion> {
    let json = context
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "无效的迁移上下文"))?;
    serde_json::from_str(json).map_err(|error| io::Error::new(io::ErrorKind::InvalidInput, error))
}

fn run_normal(arguments: &[OsString], completion: Option<MoveCompletion>) -> io::Result<()> {
    if platform::ensure_normal_launch(arguments)? {
        return Ok(());
    }
    if let Some(context) = completion {
        return ui::finish_move(context);
    }
    let paths = InstallerPaths::discover()?;
    if yivacy_installer::execution::recovery_required(&paths.package_dir) {
        let json = serde_json::to_string(&RecoveryLaunch {
            paths,
            parent_pid: std::process::id(),
        })
        .map_err(io::Error::other)?;
        return platform::launch_recovery(&json);
    }
    run_ui(paths)
}

fn run_recovery(arguments: &[OsString], context: &OsString) -> io::Result<()> {
    if platform::ensure_normal_launch(arguments)? {
        return Ok(());
    }
    let context: RecoveryLaunch = serde_json::from_str(
        context
            .to_str()
            .ok_or_else(|| io::Error::other("无效的恢复上下文"))?,
    )
    .map_err(io::Error::other)?;
    platform::wait_for_parent_exit(context.parent_pid)?;
    run_ui(context.paths)
}

fn run_ui(paths: InstallerPaths) -> io::Result<()> {
    match ui::run(paths)? {
        ui::UiExit::Quit => Ok(()),
        ui::UiExit::MoveToTarget(context) => {
            let json = serde_json::to_string(&context).map_err(io::Error::other)?;
            platform::launch_move_completion(
                &json,
                &context.report.program_dir.join("installer.exe"),
            )
            .map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("目标安装已完成，无法启动目标安装器清理源程序文件：{error}"),
                )
            })
        }
    }
}

fn print_help() {
    println!("YivacyIME 安装器");
    println!("用法：installer [--help | --version]");
    println!("无参数启动安装界面，可选择安装位置、保留或清空数据，以及卸载输入法。");
}

fn format_arguments(arguments: &[std::ffi::OsString]) -> String {
    arguments
        .iter()
        .map(|argument| argument.to_string_lossy())
        .collect::<Vec<_>>()
        .join(" ")
}
