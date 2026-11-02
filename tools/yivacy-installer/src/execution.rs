//! Installation orchestration. Product files and data stay in the user process;
//! the platform session owns the explicitly privileged TSF operations.

use crate::{
    paths::InstallerPaths,
    payload::{self, Package},
    plan::{DataPolicy, Operation, PlanStep, Selection},
    platform::{self, PlatformSession},
    upgrade::{Phase, Upgrade},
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

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct RecoveryLaunch {
    pub paths: InstallerPaths,
    pub parent_pid: u32,
}

pub fn recovery_required(program: &Path) -> bool {
    crate::upgrade::pending(program)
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
    let data = DataRoot::from_path(&paths.data_dir)
        .map_err(|error| io::Error::other(format!("无效的数据目录：{error:?}")))?;
    let affected = |program: &Path, switching_files: bool| {
        let mut files = if switching_files {
            payload::REQUIRED_FILES
                .iter()
                .map(|name| program.join(name))
                .collect::<Vec<_>>()
        } else {
            vec![program.join("yivacy_tsf.dll")]
        };
        if let Some(registered) = &paths.registered_program_dir {
            let dll = registered.join("yivacy_tsf.dll");
            if !files.iter().any(|file| crate::paths::same_path(file, &dll)) {
                files.push(dll);
            }
        }
        files
    };

    // Recovery is available even if an interrupted switch left the target package incomplete.
    if let Some(upgrade) = Upgrade::load(&plan.program_dir, &data)? {
        let mut session = perform(
            progress,
            PlanStep::RequestPermission,
            "授权恢复上次中断的升级",
            authorize,
        )?;
        let completed = upgrade.complete();
        if !completed {
            if !upgrade.untouched() {
                perform(
                    progress,
                    PlanStep::CheckResources,
                    "检查恢复涉及的文件占用",
                    || session.check_resources(&affected(&plan.program_dir, true), &runtime_roots),
                )?;
                session.stop_runtime(&runtime_roots)?;
            }
            rollback(&mut session, &upgrade, &data)?;
        }
        let cleared = upgrade.data_cleared();
        upgrade.cleanup()?;
        session.finish()?;
        return Ok(ExecutionOutcome::Completed(ExecutionReport {
            operation: selection.operation,
            program_dir: plan.program_dir,
            data_dir: paths.data_dir,
            messages: vec![
                if completed {
                    "上次安装已完成，已清理恢复材料。"
                } else {
                    "已恢复上次安装事务。可以重新运行安装。"
                }
                .into(),
                if cleared {
                    "上次操作已选择清空用户数据；文件恢复不会恢复这些数据。".into()
                } else {
                    "用户数据已保留。".into()
                },
            ],
        }));
    }

    let (package, program_dir, resources) = perform(
        progress,
        PlanStep::PrepareTarget,
        "检查安装包、默认资源和安装路径",
        || {
            let (package, directory, resources) = match selection.operation {
                Operation::Install => {
                    let package = Package::open(&paths.package_dir)?;
                    let directory = package.validate_destination(&plan.program_dir)?;
                    let resources = yivacy_host::InstalledResources::prepare(package.root())?;
                    (Some(package), directory, Some(resources))
                }
                Operation::Uninstall => (None, plan.program_dir.clone(), None),
            };
            if selection.data_policy == DataPolicy::Clear {
                payload::validate_data_clear(&data, &runtime_roots)?;
            }
            Ok((package, directory, resources))
        },
    )?;
    let mut session = perform(
        progress,
        PlanStep::RequestPermission,
        "请在 UAC 对话框中授权输入法注册操作",
        authorize,
    )?;
    if selection.operation == Operation::Install {
        perform(
            progress,
            PlanStep::CheckResources,
            "请保存并关闭占用程序；完成后可重新检查",
            || {
                session.check_resources(
                    &affected(
                        &program_dir,
                        !crate::paths::same_path(&paths.package_dir, &program_dir),
                    ),
                    &runtime_roots,
                )
            },
        )?;
    }
    let runtime_dir = session.running_runtime(&runtime_roots)?;
    if selection.operation == Operation::Uninstall {
        perform(
            progress,
            PlanStep::StopRuntime,
            "停止当前会话中的引擎和界面",
            || session.stop_runtime(&runtime_roots),
        )?;
        perform(
            progress,
            PlanStep::UnregisterTsf,
            "注销原输入法配置",
            || session.unregister(),
        )?;
        if selection.data_policy == DataPolicy::Clear {
            let _owner = data_owner(&data)?;
            perform(progress, PlanStep::ClearData, "清空应用数据", || {
                payload::clear_data(&data, &runtime_roots)
            })?;
        }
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

    let mut upgrade = Upgrade::begin(
        &program_dir,
        &data,
        selection.data_policy == DataPolicy::Preserve,
        paths
            .registered_program_dir
            .as_ref()
            .map(|root| root.join("yivacy_tsf.dll")),
        runtime_dir.clone(),
    )?;
    let package = package.expect("installation package");
    let moving = package.root() != program_dir;
    let install = (|| {
        perform(
            progress,
            PlanStep::StopRuntime,
            "停止当前会话中的引擎和界面",
            || session.stop_runtime(&runtime_roots),
        )?;
        perform(
            progress,
            PlanStep::CheckResources,
            "重新检查待切换文件",
            || session.check_resources(&affected(&program_dir, moving), &runtime_roots),
        )?;
        perform(
            progress,
            PlanStep::BackupRuntime,
            "备份实际安装文件",
            || upgrade.backup(&data),
        )?;
        upgrade.phase(Phase::Switching)?;
        perform(
            progress,
            PlanStep::UnregisterTsf,
            "注销原输入法配置",
            || session.unregister(),
        )?;
        perform(
            progress,
            PlanStep::CopyProgramFiles,
            &format!("部署到 {}", program_dir.display()),
            || package.deploy_to(&program_dir),
        )?;
        let owner = if selection.data_policy == DataPolicy::Clear {
            Some(data_owner(&data)?)
        } else {
            None
        };
        if selection.data_policy == DataPolicy::Clear {
            upgrade.mark_data_clear()?;
            perform(progress, PlanStep::ClearData, "清空应用数据", || {
                payload::clear_data(&data, &runtime_roots)
            })?;
        }
        perform(
            progress,
            PlanStep::EnsureDataLayout,
            "创建数据目录结构",
            || {
                data.ensure_layout()
                    .map_err(|error| io::Error::other(format!("{error:?}")))
            },
        )?;
        perform(
            progress,
            PlanStep::InstallDefaultResources,
            "安装默认词典，补齐配置和表情资源",
            || {
                resources
                    .as_ref()
                    .expect("prepared defaults")
                    .install(&data)
            },
        )?;
        drop(owner);
        let dll = program_dir.join("yivacy_tsf.dll");
        perform(progress, PlanStep::RegisterTsf, "注册输入法", || {
            session.register(&dll)
        })?;
        perform(
            progress,
            PlanStep::EnableCurrentUser,
            "启用当前用户的输入法",
            || session.enable(),
        )?;
        perform(
            progress,
            PlanStep::VerifyInstallation,
            "检查注册及引擎、界面的连接",
            || session.verify(&dll),
        )?;
        upgrade.phase(Phase::Complete)
    })();
    if let Err(error) = install {
        progress(ExecutionProgress {
            step: PlanStep::RecoverRuntime,
            message: "恢复原程序文件和注册状态".into(),
        });
        let rollback_result = session
            .stop_runtime(&runtime_roots)
            .and_then(|_| rollback(&mut session, &upgrade, &data));
        let cleared = upgrade.data_cleared();
        let detail = match rollback_result {
            Ok(()) => {
                upgrade.cleanup()?;
                "已恢复原程序文件及注册状态。".to_owned()
            }
            Err(rollback_error) => format!(
                "恢复尚未完成：{rollback_error}。恢复材料已保留，请重新运行安装器选择恢复。"
            ),
        };
        return Err(io::Error::new(
            error.kind(),
            format!(
                "{error}\n{detail}{}",
                if cleared {
                    "本次操作包含数据清理，文件恢复不包含已删除的用户数据。"
                } else {
                    ""
                }
            ),
        ));
    }
    upgrade.cleanup()?;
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
        progress(ExecutionProgress {
            step: PlanStep::FinishMove,
            message: "目标安装器将接管并清理源程序文件".into(),
        });
        Ok(ExecutionOutcome::MoveToTarget(MoveCompletion {
            source_dir: package.root().to_path_buf(),
            parent_pid: std::process::id(),
            report,
        }))
    } else {
        Ok(ExecutionOutcome::Completed(report))
    }
}

fn data_owner(data: &DataRoot) -> io::Result<yivacy_host::DatabaseOwner> {
    yivacy_host::DatabaseOwner::acquire(&data.user_db())?
        .ok_or_else(|| io::Error::other("用户数据库仍被另一个进程占用"))
}

fn rollback<S: Session>(session: &mut S, upgrade: &Upgrade, data: &DataRoot) -> io::Result<()> {
    upgrade.restore_files(data)?;
    if !upgrade.untouched() {
        session.unregister()?;
        if let Some(dll) = upgrade.registered_dll() {
            session.register(dll)?;
            session.enable()?;
        } else {
            session.refresh()?;
        }
    }
    if let Some(root) = upgrade.runtime_dir() {
        session.restart_runtime(root)?;
    }
    Ok(())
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
    fn check_resources(&mut self, files: &[PathBuf], roots: &[PathBuf]) -> io::Result<()>;
    fn running_runtime(&mut self, roots: &[PathBuf]) -> io::Result<Option<PathBuf>>;
    fn restart_runtime(&mut self, root: &Path) -> io::Result<()>;
    fn stop_runtime(&mut self, roots: &[PathBuf]) -> io::Result<()>;
    fn unregister(&mut self) -> io::Result<()>;
    fn register(&mut self, dll: &Path) -> io::Result<()>;
    fn enable(&mut self) -> io::Result<()>;
    fn verify(&mut self, dll: &Path) -> io::Result<()>;
    fn refresh(&mut self) -> io::Result<()>;
    fn finish(&mut self) -> io::Result<()>;
}

impl Session for PlatformSession {
    fn check_resources(&mut self, files: &[PathBuf], roots: &[PathBuf]) -> io::Result<()> {
        self.check_resources(files, roots)
    }
    fn running_runtime(&mut self, roots: &[PathBuf]) -> io::Result<Option<PathBuf>> {
        self.running_runtime(roots)
    }
    fn restart_runtime(&mut self, root: &Path) -> io::Result<()> {
        self.restart_runtime(root)
    }
    fn stop_runtime(&mut self, roots: &[PathBuf]) -> io::Result<()> {
        self.stop_runtime(roots)
    }
    fn unregister(&mut self) -> io::Result<()> {
        self.unregister()
    }
    fn register(&mut self, dll: &Path) -> io::Result<()> {
        self.register(dll)
    }
    fn enable(&mut self) -> io::Result<()> {
        self.enable()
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
