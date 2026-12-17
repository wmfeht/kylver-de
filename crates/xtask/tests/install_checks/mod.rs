// SPDX-License-Identifier: MIT

use fixture::{RecordingSystemctl, Sandbox};
use std::collections::BTreeMap;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use xtask::fs_ops::{MANAGED_MARKER, MODE_DATA_FILE, MODE_EXECUTABLE};
use xtask::{BINARIES, BUNDLED_ASSET_DIRS};

pub(super) mod fixture;
pub(super) mod local;
pub(super) mod package;

pub(super) fn assert_contains(text: &str, expected: &[&str]) {
    for fragment in expected {
        assert!(text.contains(fragment), "missing `{fragment}` in {text}");
    }
}

pub(super) fn assert_files(root: &Path, files: &[&str]) {
    for file in files {
        let path = root.join(file);
        assert!(path.is_file(), "missing file {}", path.display());
    }
}

fn assert_licenses(dest: &Path) {
    let repo = repo_root();
    let texts = fs::read_dir(repo.join("data/licenses")).expect("list license texts");
    let docs = ["LICENSE", "THIRD_PARTY_LICENSES.md"].map(PathBuf::from);
    for path in docs.into_iter().chain(
        texts
            .map(|entry| Path::new("data/licenses").join(entry.expect("license file").file_name())),
    ) {
        let installed = dest.join(&path);
        assert_eq!(file_mode(&installed), MODE_DATA_FILE);
        assert_eq!(
            fs::read(&installed).expect("read installed license"),
            fs::read(repo.join(&path)).expect("read original license"),
            "license differs: {}",
            path.display()
        );
    }
}

pub(super) fn assert_absent(root: &Path, files: &[&str]) {
    for file in files {
        let path = root.join(file);
        assert!(!path.exists(), "unexpected path {}", path.display());
    }
}

pub(super) fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .expect("resolve repository root")
}

fn file_mode(path: &Path) -> u32 {
    fs::symlink_metadata(path)
        .expect("read file metadata")
        .permissions()
        .mode()
        & 0o777
}

fn file_snapshot(path: &Path, meta: &fs::Metadata) -> String {
    let bytes = fs::read(path).expect("read file bytes");
    let mode = meta.permissions().mode() & 0o777;
    format!("file:{mode:o}:{}", String::from_utf8_lossy(&bytes))
}

fn sorted_entries(dir: &Path) -> Vec<fs::DirEntry> {
    let mut entries: Vec<_> = fs::read_dir(dir)
        .expect("read dir for snapshot")
        .map(|entry| entry.expect("dir entry"))
        .collect();
    entries.sort_by_key(|entry| entry.file_name());
    entries
}

/// Captures a deterministic snapshot of every entry under `root` so `--dry-run` and pre-flight
/// failure tests can prove zero filesystem mutations occurred.
pub(super) fn snapshot_tree(root: &Path) -> BTreeMap<PathBuf, String> {
    fn walk(base: &Path, dir: &Path, out: &mut BTreeMap<PathBuf, String>) {
        for entry in sorted_entries(dir) {
            let path = entry.path();
            let rel = path
                .strip_prefix(base)
                .expect("strip snapshot prefix")
                .to_path_buf();
            let meta = fs::symlink_metadata(&path).expect("symlink_metadata");
            if meta.file_type().is_symlink() {
                let target = fs::read_link(&path).expect("read_link");
                out.insert(rel, format!("symlink:{}", target.display()));
            } else if meta.is_dir() {
                out.insert(rel, "dir".to_owned());
                walk(base, &path, out);
            } else {
                out.insert(rel, file_snapshot(&path, &meta));
            }
        }
    }

    let mut out = BTreeMap::new();
    walk(root, root, &mut out);
    out
}
