use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

pub(crate) struct TempDir(pub(crate) PathBuf);

impl TempDir {
    pub(crate) fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let path = std::env::temp_dir().join(format!(
            "yivacy-maintenance-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).expect("maintenance temp directory should exist");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

macro_rules! yivacy_tests {
    (data) => {
        use super::*;
        use crate::maintenance::tests::TempDir;
        use yivacy_host::package::{DEFAULT_EMOJI_PATH, DEFAULT_SYMBOL_PATH};

        fn create_bundled_package(root: &std::path::Path) {
            for (relative, bytes) in [
                (DEFAULT_EMOJI_PATH, b"{}".as_slice()),
                (DEFAULT_SYMBOL_PATH, b"{}".as_slice()),
            ] {
                let target = root.join(relative);
                std::fs::create_dir_all(target.parent().unwrap()).unwrap();
                std::fs::write(&target, bytes).unwrap();
            }
        }

        #[test]
        fn data_init_and_clear_build_defaults_and_protect_non_data_roots() {
            let dir = TempDir::new("data");
            let pkg_dir = dir.0.join("pkg");
            let data_dir = dir.0.join("data");
            create_bundled_package(&pkg_dir);

            init_data(Some(&pkg_dir), Some(&data_dir), false).unwrap();
            let root = DataRoot::from_path(&data_dir).unwrap();
            assert!(root.desired_config_path().is_file());
            assert!(root.dictionary_cache().is_file());
            assert!(root.dictionary_manifest().is_file());
            assert!(root.emoji_overrides_path().is_file());
            assert!(root.symbol_overrides_path().is_file());

            // Pre-existing user marker survives normal init, and is removed by init --clear.
            let marker = data_dir.join("user-marker.txt");
            std::fs::write(&marker, "keep").unwrap();
            init_data(Some(&pkg_dir), Some(&data_dir), false).unwrap();
            assert!(marker.is_file());

            init_data(Some(&pkg_dir), Some(&data_dir), true).unwrap();
            assert!(!marker.exists());
            assert!(root.dictionary_cache().is_file());

            // Parent directory containing protected program dir must be refused.
            assert_eq!(
                clear_data(Some(&dir.0), std::slice::from_ref(&pkg_dir))
                    .unwrap_err()
                    .0,
                2
            );
            assert!(pkg_dir.is_dir());

            // Isolated data dir clears cleanly.
            clear_data(Some(&data_dir), &[]).unwrap();
            assert!(!root.dictionary_dir().exists());
            assert!(pkg_dir.is_dir());
        }
    };

    (runtime) => {
        use super::*;
        use std::path::Path;

        #[test]
        fn same_path_normalizes_windows_separators_and_case() {
            if cfg!(windows) {
                assert!(same_path(
                    Path::new(r"C:\Program Files\YivacyIME\"),
                    Path::new(r"c:/program files/yivacyime"),
                ));
            }
        }
    };
}
pub(crate) use yivacy_tests;
