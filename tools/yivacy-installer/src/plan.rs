use crate::paths::{same_path, InstallerPaths};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum Operation {
    Install,
    Uninstall,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InstallLocation {
    ProgramFiles,
    CurrentDirectory,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum DataPolicy {
    Preserve,
    Clear,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Selection {
    pub operation: Operation,
    pub location: InstallLocation,
    pub data_policy: DataPolicy,
}

impl Default for Selection {
    fn default() -> Self {
        Self {
            operation: Operation::Install,
            location: InstallLocation::ProgramFiles,
            data_policy: DataPolicy::Preserve,
        }
    }
}

impl Selection {
    pub fn plan(&self, paths: &InstallerPaths) -> InstallationPlan {
        let selected_dir = match self.location {
            InstallLocation::ProgramFiles => paths.program_files_dir.clone(),
            InstallLocation::CurrentDirectory => paths.package_dir.clone(),
        };
        let program_dir = if self.operation == Operation::Uninstall {
            paths.registered_program_dir.clone().unwrap_or(selected_dir)
        } else {
            selected_dir
        };

        let moving =
            self.operation == Operation::Install && !same_path(&paths.package_dir, &program_dir);
        let mut steps = vec![
            PlanStep::PrepareTarget,
            PlanStep::RequestPermission,
            PlanStep::StopRuntime,
        ];
        // Check non-TSF target files only when replacing an existing target directory.
        if moving {
            steps.push(PlanStep::CheckResources);
        }
        steps.push(PlanStep::UnregisterTsf);
        // Execution always deploys the program files, even when the target is
        // the running package directory; the plan must show that step too.
        if self.operation == Operation::Install {
            steps.push(PlanStep::CopyProgramFiles);
        }
        if self.data_policy == DataPolicy::Clear {
            steps.push(PlanStep::ClearData);
        }
        match self.operation {
            Operation::Install => {
                steps.extend([
                    PlanStep::InstallDefaultResources,
                    PlanStep::RegisterTsf,
                    PlanStep::EnableCurrentUser,
                    PlanStep::VerifyInstallation,
                ]);
                if moving {
                    steps.push(PlanStep::FinishMove);
                }
            }
            Operation::Uninstall => steps.push(PlanStep::RefreshInputServices),
        }
        InstallationPlan {
            operation: self.operation,
            data_policy: self.data_policy,
            location_locked: self.operation == Operation::Uninstall
                && paths.registered_program_dir.is_some(),
            moving,
            program_dir,
            data_dir: paths.data_dir.clone(),
            steps,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PlanStep {
    PrepareTarget,
    CheckResources,
    RequestPermission,
    CopyProgramFiles,
    StopRuntime,
    UnregisterTsf,
    ClearData,
    InstallDefaultResources,
    RegisterTsf,
    EnableCurrentUser,
    VerifyInstallation,
    RefreshInputServices,
    FinishMove,
}

impl PlanStep {
    pub fn label(&self) -> &'static str {
        match self {
            Self::PrepareTarget => "校验程序与数据路径",
            Self::CheckResources => "检查占用程序",
            Self::RequestPermission => "获取管理员授权（UAC）",
            Self::CopyProgramFiles => "复制程序文件",
            Self::StopRuntime => "停止正在运行的组件",
            Self::UnregisterTsf => "注销输入法配置",
            Self::ClearData => "清理应用数据",
            Self::InstallDefaultResources => "安装默认资源",
            Self::RegisterTsf => "注册输入法",
            Self::EnableCurrentUser => "启用当前用户的输入法",
            Self::VerifyInstallation => "检查安装结果",
            Self::RefreshInputServices => "刷新系统输入服务",
            Self::FinishMove => "切换到目标安装器并清理源程序文件",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct InstallationPlan {
    pub operation: Operation,
    pub data_policy: DataPolicy,
    pub location_locked: bool,
    pub moving: bool,
    pub program_dir: PathBuf,
    pub data_dir: PathBuf,
    pub steps: Vec<PlanStep>,
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(plan);
}
