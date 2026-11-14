//! Installation orchestration. User data stays in the user process;
//! the platform session owns the explicitly privileged deployment and TSF operations.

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
use yivacy_host::{
    package::{DEFAULT_DICTIONARY_SOURCE_PATH, DEFAULT_EMOJI_PATH},
    DataRoot, DictionaryBundle, InstalledResources,
};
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

    let (package, program_dir, resources) = perform(
        progress,
        PlanStep::PrepareTarget,
        "检查安装包、默认资源和安装路径",
        || {
            let (package, directory, resources) = match selection.operation {
                Operation::Install => {
                    let package = Package::open(&paths.package_dir)?;
                    let directory = package.validate_destination(&plan.program_dir)?;
                    let resources = prepare_resources(package.root())?;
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
            let mut transaction = data.transaction();
            perform(progress, PlanStep::ClearData, "清空应用数据", || {
                payload::clear_data(&mut transaction, &runtime_roots)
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

    let package = package.expect("installation package");
    let moving = !crate::paths::same_path(package.root(), &program_dir);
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
        PlanStep::UnregisterTsf,
        "注销原输入法配置",
        || session.unregister(),
    )?;
    perform(
        progress,
        PlanStep::CopyProgramFiles,
        &format!("部署到 {}", program_dir.display()),
        || session.deploy_program_files(package.root(), &program_dir),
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
    perform(
        progress,
        PlanStep::VerifyInstallation,
        "检查注册及引擎、界面的连接",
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

/// Reads the bundled Rime source and the emoji defaults.
///
/// The installer links the compiler here instead of inside the TSF host, where
/// the parser would otherwise be loaded into every process that touches text.
pub(crate) fn prepare_resources(program: &Path) -> io::Result<InstalledResources> {
    let source_path = program.join(DEFAULT_DICTIONARY_SOURCE_PATH);
    let source = std::fs::read(&source_path).map_err(|error| {
        io::Error::other(format!(
            "无法读取随包词典 {}：{error}",
            DEFAULT_DICTIONARY_SOURCE_PATH
        ))
    })?;
    let source_name = source_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| io::Error::other("随包词典文件名无效"))?
        .to_owned();
    let emoji = std::fs::read(program.join(DEFAULT_EMOJI_PATH)).map_err(|error| {
        io::Error::other(format!(
            "无法读取随包表情资源 {DEFAULT_EMOJI_PATH}：{error}"
        ))
    })?;
    Ok(InstalledResources::new(
        DictionaryBundle {
            source_name,
            source,
        },
        emoji,
    ))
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
    fn stop_runtime(&mut self, roots: &[PathBuf]) -> io::Result<()>;
    fn unregister(&mut self) -> io::Result<()>;
    fn deploy_program_files(&mut self, source: &Path, destination: &Path) -> io::Result<()>;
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
    fn stop_runtime(&mut self, roots: &[PathBuf]) -> io::Result<()> {
        self.stop_runtime(roots)
    }
    fn unregister(&mut self) -> io::Result<()> {
        self.unregister()
    }
    fn deploy_program_files(&mut self, source: &Path, destination: &Path) -> io::Result<()> {
        self.deploy_program_files(source, destination)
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
