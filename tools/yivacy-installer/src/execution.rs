//! Installation orchestration. Product files and data stay in the user process;
//! the platform session owns the explicitly privileged TSF operations.

use crate::{
    paths::InstallerPaths,
    payload::{self, Package},
    plan::{DataPolicy, Operation, PlanStep, Selection},
    platform::{self, PlatformSession},
};
use serde::{Deserialize, Serialize};
use std::{
    io,
    path::{Path, PathBuf},
};
use yivacy_host::DataRoot;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ExecutionReport {
    pub operation: Operation,
    pub program_dir: PathBuf,
    pub data_dir: PathBuf,
    pub messages: Vec<String>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct MoveCompletion {
    pub source_dir: PathBuf,
    pub parent_pid: u32,
    pub report: ExecutionReport,
}

#[derive(Clone, Debug)]
pub enum ExecutionOutcome {
    Completed(ExecutionReport),
    MoveToTarget(MoveCompletion),
}

pub struct ExecutionProgress {
    pub step: PlanStep,
    pub message: String,
}

/// Executes only after the interactive confirmation page has been accepted.
pub fn execute(
    paths: InstallerPaths,
    selection: Selection,
    mut progress: impl FnMut(ExecutionProgress) + Send + 'static,
) -> io::Result<ExecutionOutcome> {
    execute_inner(paths, selection, PlatformSession::authorize, &mut progress)
}

fn execute_inner<S: Session>(
    paths: InstallerPaths,
    selection: Selection,
    authorize: impl FnOnce() -> io::Result<S>,
    progress: &mut impl FnMut(ExecutionProgress),
) -> io::Result<ExecutionOutcome> {
    let plan = selection.plan(&paths);
    let mut runtime_roots = vec![paths.package_dir.clone(), plan.program_dir.clone()];
    runtime_roots.extend(paths.registered_program_dir.clone());
    let data = DataRoot::from_path(&paths.data_dir).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("数据目录 {} 无效：{error:?}", paths.data_dir.display()),
        )
    })?;

    // Check destructive-operation inputs before UAC or stopping the runtime.
    let (package, program_dir) = perform(
        progress,
        PlanStep::PrepareTarget,
        "检查安装包、程序目录和数据目录",
        || {
            let (package, program_dir) = match selection.operation {
                Operation::Install => {
                    let package = Package::open(&paths.package_dir)?;
                    let destination = package.validate_destination(&plan.program_dir)?;
                    (Some(package), destination)
                }
                Operation::Uninstall => (None, plan.program_dir),
            };
            if selection.data_policy == DataPolicy::Clear {
                payload::validate_data_clear(&data, &runtime_roots)?;
            }
            Ok((package, program_dir))
        },
    )?;

    let mut session = perform(
        progress,
        PlanStep::RequestPermission,
        "请在 UAC 对话框中授权输入法注册操作",
        authorize,
    )?;
    perform(
        progress,
        PlanStep::StopRuntime,
        "停止当前会话中的引擎和界面",
        || session.stop_runtime(&runtime_roots),
    )?;
    let moving = package
        .as_ref()
        .is_some_and(|package| package.root() != program_dir);
    let installed = if let Some(package) = &package {
        Some(perform(
            progress,
            if moving {
                PlanStep::CopyProgramFiles
            } else {
                PlanStep::PrepareTarget
            },
            &format!("部署到 {}", program_dir.display()),
            || package.deploy_to(&program_dir),
        )?)
    } else {
        None
    };
    perform(
        progress,
        PlanStep::UnregisterTsf,
        "注销原输入法配置",
        || session.unregister(),
    )?;
    if selection.data_policy == DataPolicy::Clear {
        perform(
            progress,
            PlanStep::ClearData,
            &format!("清空 {}", data.path().display()),
            || payload::clear_data(&data, &runtime_roots),
        )?;
    }

    if selection.operation == Operation::Uninstall {
        perform(
            progress,
            PlanStep::RefreshInputServices,
            "刷新当前用户的输入服务",
            || session.refresh(),
        )?;
        session.finish()?;
        return Ok(ExecutionOutcome::Completed(ExecutionReport {
            operation: selection.operation,
            program_dir,
            data_dir: paths.data_dir,
            messages: vec![
                "输入法已注销，程序文件已保留。".into(),
                data_message(selection.data_policy),
            ],
        }));
    }

    perform(
        progress,
        PlanStep::EnsureDataLayout,
        &format!("创建 {}", data.path().display()),
        || {
            data.ensure_layout()
                .map_err(|error| io::Error::other(format!("{}：{error:?}", data.path().display())))
        },
    )?;
    perform(
        progress,
        PlanStep::InstallDefaultResources,
        "安装默认词典，补齐默认配置和表情资源",
        || {
            installed
                .as_ref()
                .expect("an installation has a deployed package")
                .install_default_resources(&data)
        },
    )?;
    let dll = program_dir.join("yivacy_tsf.dll");
    perform(
        progress,
        PlanStep::RegisterTsf,
        &format!("注册 {}", dll.display()),
        || session.register(&dll),
    )?;
    perform(
        progress,
        PlanStep::ActivateCurrentUser,
        "启用当前用户的输入法并刷新输入服务",
        || session.activate(),
    )?;
    perform(
        progress,
        PlanStep::VerifyInstallation,
        "检查注册路径及引擎、界面的连接",
        || session.verify(&dll),
    )?;
    session.finish()?;

    let report = ExecutionReport {
        operation: selection.operation,
        program_dir,
        data_dir: paths.data_dir,
        messages: vec![
            "输入法已注册并通过运行检查。".into(),
            data_message(selection.data_policy),
        ],
    };
    if moving {
        let source_dir = package
            .expect("an installation has a verified source package")
            .root()
            .to_path_buf();
        progress(ExecutionProgress {
            step: PlanStep::FinishMove,
            message: "目标安装器将接管并清理源程序文件".into(),
        });
        Ok(ExecutionOutcome::MoveToTarget(MoveCompletion {
            source_dir,
            parent_pid: std::process::id(),
            report,
        }))
    } else {
        Ok(ExecutionOutcome::Completed(report))
    }
}

/// Runs in the target installer after the source installer exits. Retrying only
/// retries source cleanup; it does not reinstall or clear data.
pub fn finish_move(
    mut context: MoveCompletion,
    mut progress: impl FnMut(ExecutionProgress) + Send + 'static,
) -> io::Result<ExecutionReport> {
    perform(
        &mut progress,
        PlanStep::FinishMove,
        "等待原安装器退出并清理源程序文件",
        || {
            let executable = std::env::current_exe()?;
            let running_dir = executable
                .parent()
                .ok_or_else(|| io::Error::other("安装器没有程序目录"))?;
            let package = Package::open(&context.report.program_dir)?;
            if std::fs::canonicalize(running_dir)? != package.root() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "清理源包必须由目标目录中的安装器执行",
                ));
            }
            platform::wait_for_parent_exit(context.parent_pid)?;
            package.cleanup_source(&context.source_dir)
        },
    )
    .map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("目标安装已完成，源文件清理尚未完成。\n{error}"),
        )
    })?;
    context.report.messages.push(format!(
        "已清理源程序文件：{}",
        context.source_dir.display()
    ));
    Ok(context.report)
}

fn data_message(policy: DataPolicy) -> String {
    match policy {
        DataPolicy::Preserve => "用户数据已保留。".into(),
        DataPolicy::Clear => "原用户数据已清空。".into(),
    }
}

fn perform<T>(
    progress: &mut impl FnMut(ExecutionProgress),
    step: PlanStep,
    message: &str,
    action: impl FnOnce() -> io::Result<T>,
) -> io::Result<T> {
    progress(ExecutionProgress {
        step,
        message: message.into(),
    });
    action().map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("{}失败：{message}\n{error}", step.label()),
        )
    })
}

trait Session {
    fn stop_runtime(&mut self, roots: &[PathBuf]) -> io::Result<()>;
    fn unregister(&mut self) -> io::Result<()>;
    fn register(&mut self, dll: &Path) -> io::Result<()>;
    fn activate(&mut self) -> io::Result<()>;
    fn verify(&mut self, dll: &Path) -> io::Result<()>;
    fn refresh(&mut self) -> io::Result<()>;
    fn finish(&mut self) -> io::Result<()>;
}

impl Session for PlatformSession {
    fn stop_runtime(&mut self, roots: &[PathBuf]) -> io::Result<()> {
        self.stop_runtime(roots)
    }
    fn unregister(&mut self) -> io::Result<()> {
        self.unregister()
    }
    fn register(&mut self, dll: &Path) -> io::Result<()> {
        self.register(dll)
    }
    fn activate(&mut self) -> io::Result<()> {
        self.activate()
    }
    fn verify(&mut self, dll: &Path) -> io::Result<()> {
        self.verify(dll)
    }
    fn refresh(&mut self) -> io::Result<()> {
        self.refresh()
    }
    fn finish(&mut self) -> io::Result<()> {
        self.finish()
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    tests!(execution);
}
