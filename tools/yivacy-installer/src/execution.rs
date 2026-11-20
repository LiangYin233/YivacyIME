//! Installation orchestration. User data stays in the user process;
//! the platform session owns the explicitly privileged deployment and TSF operations.

use crate::{
    paths::InstallerPaths,
    payload::{self, Package},
    plan::{DataPolicy, Operation, PlanStep, Selection},
    platform::{self, DeployOutcome, PlatformSession},
};
use serde::{Deserialize, Serialize};
use std::{
    io,
    path::{Path, PathBuf},
};
use yivacy_host::{DataRoot, InstalledResources};
use yivacy_rime_import::{build_directory, DiagnosticSeverity};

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
/// `on_blocked` is invoked when files remain locked and returns `true` to
/// re-check within the same elevated session or `false` to cancel.
pub fn execute(
    paths: InstallerPaths,
    selection: Selection,
    mut progress: impl FnMut(ExecutionProgress) + Send + 'static,
    mut on_blocked: impl FnMut(PlanStep, Vec<String>) -> bool + Send + 'static,
) -> io::Result<ExecutionOutcome> {
    execute_inner(
        paths,
        selection,
        PlatformSession::authorize,
        &mut progress,
        &mut on_blocked,
    )
}

fn non_tsf_target_files(program: &Path) -> Vec<PathBuf> {
    payload::REQUIRED_FILES
        .iter()
        .filter(|name| **name != "yivacy_tsf.dll")
        .map(|name| program.join(name))
        .collect()
}

fn execute_inner<S: Session>(
    paths: InstallerPaths,
    selection: Selection,
    authorize: impl FnOnce() -> io::Result<S>,
    progress: &mut impl FnMut(ExecutionProgress),
    on_blocked: &mut impl FnMut(PlanStep, Vec<String>) -> bool,
) -> io::Result<ExecutionOutcome> {
    let plan = selection.plan(&paths);
    let mut runtime_roots = vec![paths.package_dir.clone(), plan.program_dir.clone()];
    runtime_roots.extend(paths.registered_program_dir.clone());
    let data = DataRoot::from_path(&paths.data_dir)
        .map_err(|error| io::Error::other(format!("无效的数据目录：{error:?}")))?;
    let was_registered = paths.registered_program_dir.is_some();

    let (package, program_dir, resources) = perform(
        progress,
        PlanStep::PrepareTarget,
        "检查安装包、默认资源和安装路径",
        || {
            let (package, directory, resources) = match selection.operation {
                Operation::Install => {
                    let package = Package::open(&paths.package_dir)?;
                    let directory = package.validate_destination(&plan.program_dir)?;
                    let resources = InstalledResources::load_from_package(package.root())?;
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
        "正在启动管理员工作进程",
        authorize,
    )?;

    perform(
        progress,
        PlanStep::StopRuntime,
        "停用当前输入法并停止运行中的组件",
        || {
            session.begin_runtime_suppression();
            session.disable_user_profile()?;
            session.stop_runtime(&runtime_roots)?;
            session.lock_stopped_runtime();
            session.stop_runtime(&runtime_roots)
        },
    )?;

    if selection.operation == Operation::Uninstall {
        perform(
            progress,
            PlanStep::UnregisterTsf,
            "注销原输入法配置",
            || session.unregister_machine(),
        )?;
        if selection.data_policy == DataPolicy::Clear {
            let mut transaction = data.transaction();
            perform(progress, PlanStep::ClearData, "清空应用数据", || {
                payload::clear_data(&mut transaction, &runtime_roots)
            })?;
        }
        session.release_runtime_suppression();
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

    let package = package.expect("installation package");
    let moving = !crate::paths::same_path(package.root(), &program_dir);
    if moving {
        let checked_files = non_tsf_target_files(&program_dir);
        run_with_blocker_retry(
            &mut session,
            &runtime_roots,
            progress,
            on_blocked,
            (
                PlanStep::CheckResources,
                "检查待替换文件占用情况",
                was_registered,
            ),
            |session| {
                let blockers = session.check_resources(&checked_files, &runtime_roots)?;
                Ok(if blockers.is_empty() {
                    Ok(())
                } else {
                    Err(blockers)
                })
            },
        )?;
    }

    perform(
        progress,
        PlanStep::UnregisterTsf,
        "注销原输入法配置",
        || session.unregister_machine(),
    )?;

    let deploy_summary = run_with_blocker_retry(
        &mut session,
        &runtime_roots,
        progress,
        on_blocked,
        (
            PlanStep::CopyProgramFiles,
            &format!("部署到 {}", program_dir.display()),
            false,
        ),
        |session| match session.deploy_program_files(
            package.root(),
            &program_dir,
            &runtime_roots,
        )? {
            DeployOutcome::Deployed(summary) => Ok(Ok(summary)),
            DeployOutcome::Blocked(blockers) => Ok(Err(blockers)),
        },
    )?;

    let mut transaction = data.transaction();
    if selection.data_policy == DataPolicy::Clear {
        perform(progress, PlanStep::ClearData, "清空应用数据", || {
            payload::clear_data(&mut transaction, &runtime_roots)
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
            let resources = resources.as_ref().expect("prepared defaults");
            resources.install(&mut transaction)?;
            let report = build_directory(&data.dictionary_dir()).map_err(|error| {
                io::Error::other(format!(
                    "无法构建词典 {}（错误码 {}）",
                    data.dictionary_dir().display(),
                    error.code().as_u32()
                ))
            })?;
            if report
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.severity == DiagnosticSeverity::Error)
            {
                return Err(io::Error::other("随包词典包含无法导入的词条"));
            }
            let manifest = serde_json::to_vec_pretty(&report.manifest).map_err(io::Error::other)?;
            transaction
                .write_dictionary_build(report.dictionary.to_image_bytes(), &manifest)
                .map_err(io::Error::other)
        },
    )?;
    drop(transaction);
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
    session.release_runtime_suppression();
    perform(
        progress,
        PlanStep::VerifyInstallation,
        "检查注册及引擎、界面的连接",
        || session.verify(&dll),
    )?;
    session.finish()?;
    let mut messages = vec![
        "输入法已注册并通过运行检查。".into(),
        data_message(selection.data_policy),
    ];
    if deploy_summary.deferred_cleanup > 0 {
        messages.push("部分被系统占用的旧文件已移至待清理区，将在重启系统后自动删除。".into());
    }
    let report = ExecutionReport {
        operation: selection.operation,
        program_dir,
        data_dir: paths.data_dir,
        messages,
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

fn run_with_blocker_retry<S: Session, T>(
    session: &mut S,
    runtime_roots: &[PathBuf],
    progress: &mut impl FnMut(ExecutionProgress),
    on_blocked: &mut impl FnMut(PlanStep, Vec<String>) -> bool,
    (step, message, restore_user_profile): (PlanStep, &str, bool),
    mut action: impl FnMut(&mut S) -> io::Result<Result<T, Vec<String>>>,
) -> io::Result<T> {
    loop {
        match perform(progress, step, message, || action(session))? {
            Ok(value) => return Ok(value),
            Err(blockers) => {
                if on_blocked(step, blockers.clone()) {
                    let _ = session.stop_runtime(runtime_roots);
                    continue;
                }
                if restore_user_profile {
                    let _ = session.enable_user_profile();
                    let _ = session.refresh();
                }
                session.release_runtime_suppression();
                let _ = session.finish();
                return Err(io::Error::new(
                    io::ErrorKind::WouldBlock,
                    format!("已取消安装，仍有程序占用文件：{}", blockers.join("、")),
                ));
            }
        }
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
    fn begin_runtime_suppression(&mut self);
    fn lock_stopped_runtime(&mut self);
    fn release_runtime_suppression(&mut self);
    fn check_resources(&mut self, files: &[PathBuf], roots: &[PathBuf]) -> io::Result<Vec<String>>;
    fn stop_runtime(&mut self, roots: &[PathBuf]) -> io::Result<()>;
    fn disable_user_profile(&mut self) -> io::Result<()>;
    fn enable_user_profile(&mut self) -> io::Result<()>;
    fn unregister_machine(&mut self) -> io::Result<()>;
    fn deploy_program_files(
        &mut self,
        source: &Path,
        destination: &Path,
        roots: &[PathBuf],
    ) -> io::Result<DeployOutcome>;
    fn register(&mut self, dll: &Path) -> io::Result<()>;
    fn enable(&mut self) -> io::Result<()>;
    fn verify(&mut self, dll: &Path) -> io::Result<()>;
    fn refresh(&mut self) -> io::Result<()>;
    fn finish(&mut self) -> io::Result<()>;
}

impl Session for PlatformSession {
    fn begin_runtime_suppression(&mut self) {
        self.begin_runtime_suppression();
    }
    fn lock_stopped_runtime(&mut self) {
        self.lock_stopped_runtime();
    }
    fn release_runtime_suppression(&mut self) {
        self.release_runtime_suppression();
    }
    fn check_resources(&mut self, files: &[PathBuf], roots: &[PathBuf]) -> io::Result<Vec<String>> {
        self.check_resources(files, roots)
    }
    fn stop_runtime(&mut self, roots: &[PathBuf]) -> io::Result<()> {
        self.stop_runtime(roots)
    }
    fn disable_user_profile(&mut self) -> io::Result<()> {
        self.disable_user_profile()
    }
    fn enable_user_profile(&mut self) -> io::Result<()> {
        self.enable_user_profile()
    }
    fn unregister_machine(&mut self) -> io::Result<()> {
        self.unregister_machine()
    }
    fn deploy_program_files(
        &mut self,
        source: &Path,
        destination: &Path,
        roots: &[PathBuf],
    ) -> io::Result<DeployOutcome> {
        self.deploy_program_files(source, destination, roots)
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
    crate::tests::yivacy_tests!(execution);
}
