//! Durable rollback material for the exact files an installation changes.

use crate::{paths::same_path, payload::REQUIRED_FILES};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
};
use yivacy_host::{files::write_atomic, DataRoot};

const DIRECTORY: &str = ".yivacy-upgrade";

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Phase {
    Preparing,
    Switching,
    Complete,
}

#[derive(Deserialize, Serialize)]
struct State {
    phase: Phase,
    registered_dll: Option<PathBuf>,
    runtime_dir: Option<PathBuf>,
    data_dir: PathBuf,
    preserve_data: bool,
    data_cleared: bool,
    existed: Vec<bool>,
}

pub(crate) struct Upgrade {
    program: PathBuf,
    root: PathBuf,
    state: State,
    lease: File,
}

fn destinations(program: &Path, data: &DataRoot, preserve_data: bool) -> Vec<PathBuf> {
    let mut files = REQUIRED_FILES
        .iter()
        .map(|name| program.join(name))
        .collect::<Vec<_>>();
    files.push(program.join("manifest.json"));
    if preserve_data {
        let pack = data
            .dictionary_pack(yivacy_host::PRESET_DICTIONARY_ID)
            .expect("canonical preset id");
        files.extend([
            pack.with_file_name("metadata.json"),
            pack,
            data.desired_config_path(),
            data.emoji_overrides_path(),
        ]);
    }
    files
}

pub fn pending(program: &Path) -> bool {
    program.join(DIRECTORY).is_dir()
}

impl Upgrade {
    fn lock(root: &Path) -> io::Result<File> {
        let file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join("owner"))?;
        file.try_lock()
            .map_err(|error| io::Error::other(format!("另一个安装操作仍在运行：{error}")))?;
        Ok(file)
    }

    pub fn load(program: &Path, data: &DataRoot) -> io::Result<Option<Self>> {
        if !pending(program) {
            return Ok(None);
        }
        let program = program.canonicalize()?;
        let root = program.join(DIRECTORY).canonicalize()?;
        if root.parent() != Some(program.as_path()) {
            return Err(io::Error::other("升级恢复目录不在程序目录内"));
        }
        let lease = Self::lock(&root)?;
        let state: State = match std::fs::read(root.join("state.json")) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => State {
                phase: Phase::Preparing,
                registered_dll: None,
                runtime_dir: None,
                data_dir: data.path().to_owned(),
                preserve_data: false,
                data_cleared: false,
                existed: Vec::new(),
            },
            Err(error) => return Err(error),
        };
        if !same_path(&state.data_dir, data.path())
            || (state.phase != Phase::Preparing
                && state.existed.len() != destinations(&program, data, state.preserve_data).len())
        {
            return Err(io::Error::other("升级恢复记录与当前安装路径不一致"));
        }
        Ok(Some(Self {
            program,
            root,
            state,
            lease,
        }))
    }

    pub fn begin(
        program: &Path,
        data: &DataRoot,
        preserve_data: bool,
        registered_dll: Option<PathBuf>,
        runtime_dir: Option<PathBuf>,
    ) -> io::Result<Self> {
        std::fs::create_dir_all(program)?;
        let program = program.canonicalize()?;
        let root = program.join(DIRECTORY);
        std::fs::create_dir(&root)?;
        let lease = Self::lock(&root)?;
        let upgrade = Self {
            program,
            root,
            state: State {
                phase: Phase::Preparing,
                registered_dll,
                runtime_dir,
                data_dir: data.path().to_owned(),
                preserve_data,
                data_cleared: false,
                existed: Vec::new(),
            },
            lease,
        };
        upgrade.save()?;
        Ok(upgrade)
    }

    pub fn backup(&mut self, data: &DataRoot) -> io::Result<()> {
        let files = destinations(&self.program, data, self.state.preserve_data);
        let existed: Vec<_> = files.iter().map(|file| file.exists()).collect();
        for (index, file) in files.iter().enumerate() {
            if existed[index] {
                let canonical = file.canonicalize()?;
                let boundary = if index < REQUIRED_FILES.len() + 1 {
                    &self.program
                } else {
                    data.path()
                };
                let boundary = boundary.canonicalize()?;
                if !canonical.starts_with(boundary) {
                    return Err(io::Error::other("待备份文件超出安装路径"));
                }
                write_atomic(&self.root.join(index.to_string()), &std::fs::read(file)?)?;
            }
        }
        self.state.existed = existed;
        Ok(())
    }

    fn save(&self) -> io::Result<()> {
        write_atomic(
            &self.root.join("state.json"),
            &serde_json::to_vec_pretty(&self.state)?,
        )
    }
    pub fn phase(&mut self, phase: Phase) -> io::Result<()> {
        self.state.phase = phase;
        self.save()
    }
    pub fn mark_data_clear(&mut self) -> io::Result<()> {
        self.state.data_cleared = true;
        self.save()
    }
    pub fn registered_dll(&self) -> Option<&Path> {
        self.state.registered_dll.as_deref()
    }
    pub fn runtime_dir(&self) -> Option<&Path> {
        self.state.runtime_dir.as_deref()
    }
    pub fn data_cleared(&self) -> bool {
        self.state.data_cleared
    }
    pub fn complete(&self) -> bool {
        self.state.phase == Phase::Complete
    }
    pub fn untouched(&self) -> bool {
        self.state.phase == Phase::Preparing
    }

    pub fn restore_files(&self, data: &DataRoot) -> io::Result<()> {
        if self.untouched() {
            return Ok(());
        }
        for (index, file) in destinations(&self.program, data, self.state.preserve_data)
            .iter()
            .enumerate()
        {
            if self.state.existed[index] {
                let bytes = std::fs::read(self.root.join(index.to_string()))?;
                if std::fs::read(file).ok().as_deref() != Some(bytes.as_slice()) {
                    write_atomic(file, &bytes)?;
                }
            } else {
                match std::fs::remove_file(file) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error),
                }
            }
        }
        Ok(())
    }

    pub fn cleanup(self) -> io::Result<()> {
        // This is the fixed transaction directory just below the verified program path.
        if self.root.canonicalize()?.parent() != Some(self.program.as_path()) {
            return Err(io::Error::other("升级恢复目录发生变化"));
        }
        drop(self.lease);
        std::fs::remove_dir_all(&self.root)
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    tests!(upgrade);
}
