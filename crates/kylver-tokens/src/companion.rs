// SPDX-License-Identifier: MIT

use std::path::{Path, PathBuf};

#[must_use]
pub fn resolve_companion_binary_with(
    name: &str,
    env_bin: Option<&Path>,
    current_exe: Option<&Path>,
    home: Option<&Path>,
    search_ancestors: bool,
) -> PathBuf {
    if let Some(env_bin) = env_bin.filter(|v| !v.as_os_str().is_empty()) {
        return env_bin.to_path_buf();
    }
    if let Some(exe) = current_exe {
        if is_system_install_exe(exe)
            && let Some(local_override) = home.and_then(|h| local_bin_override(h, name))
        {
            return local_override;
        }
        if let Some(sibling) = sibling_binary(name, exe, search_ancestors) {
            return sibling;
        }
    }

    home.and_then(|h| local_bin_override(h, name))
        .unwrap_or_else(|| PathBuf::from(name))
}

fn is_system_install_exe(exe: &Path) -> bool {
    exe.starts_with("/usr/bin") || exe.starts_with("/usr/local/bin")
}

fn local_bin_override(home: &Path, name: &str) -> Option<PathBuf> {
    if !home.is_absolute() {
        return None;
    }
    let candidate = home.join(".local/bin").join(name);
    is_executable_file(&candidate).then_some(candidate)
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    meta.is_file() && rustix::fs::access(path, rustix::fs::Access::EXEC_OK).is_ok()
}

fn sibling_binary(name: &str, exe: &Path, search_ancestors: bool) -> Option<PathBuf> {
    let parent = exe.parent()?;
    let direct = parent.join(name);
    if is_executable_file(&direct) {
        return Some(direct);
    }
    if !search_ancestors {
        return None;
    }
    let profile_dir = cargo_profile_dir(parent)?;
    let candidate = profile_dir.join(name);
    is_executable_file(&candidate).then_some(candidate)
}

fn cargo_profile_dir(parent: &Path) -> Option<&Path> {
    let dir_name = parent.file_name()?.to_str()?;
    if dir_name == "deps" || dir_name == "examples" {
        return parent.parent();
    }
    if dir_name == "out" {
        let pkg_hash_dir = parent.parent()?;
        let build_dir = pkg_hash_dir.parent()?;
        if build_dir.file_name()?.to_str()? == "build" {
            return build_dir.parent();
        }
    }
    if let Some(build_dir) = parent.parent()
        && build_dir.file_name().and_then(|n| n.to_str()) == Some("build")
    {
        return build_dir.parent();
    }
    None
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn write_file_with_mode(path: &Path, mode: u32) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create parent");
        }
        fs::write(path, "#!/bin/sh\n").expect("write stub");
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("chmod");
    }

    #[test]
    fn rejects_relative_and_empty_home_overrides() {
        assert_eq!(
            resolve_companion_binary_with(
                "kylver-shell",
                None,
                Some(Path::new("/usr/bin/kylver")),
                Some(Path::new("relative-home")),
                false,
            ),
            PathBuf::from("kylver-shell")
        );
        assert_eq!(
            resolve_companion_binary_with(
                "kylver-shell",
                None,
                Some(Path::new("/usr/bin/kylver")),
                Some(Path::new("")),
                false,
            ),
            PathBuf::from("kylver-shell")
        );
    }

    #[test]
    fn requires_executable_file_for_local_and_sibling_candidates() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let home = tmp.path().join("home");
        let local_bin = home.join(".local/bin/kylver-settings");
        write_file_with_mode(&local_bin, 0o644);
        assert_eq!(
            resolve_companion_binary_with(
                "kylver-settings",
                None,
                Some(Path::new("/usr/bin/kylver-shell")),
                Some(&home),
                false,
            ),
            PathBuf::from("kylver-settings")
        );

        let dev_dir = tmp.path().join("target/debug");
        let dev_exe = dev_dir.join("kylver");
        let dev_sibling = dev_dir.join("kylver-settings");
        write_file_with_mode(&dev_exe, 0o755);
        write_file_with_mode(&dev_sibling, 0o644);
        assert_eq!(
            resolve_companion_binary_with("kylver-settings", None, Some(&dev_exe), None, true),
            PathBuf::from("kylver-settings")
        );

        fs::set_permissions(&dev_sibling, fs::Permissions::from_mode(0o755)).expect("chmod +x");
        assert_eq!(
            resolve_companion_binary_with("kylver-settings", None, Some(&dev_exe), None, true),
            dev_sibling
        );
    }

    #[test]
    fn ancestor_search_is_restricted_to_cargo_build_layouts() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let target_dir = tmp.path().join("target/debug");
        let bin = target_dir.join("kylver-plugin-preview");
        write_file_with_mode(&bin, 0o755);

        let deps_exe = target_dir.join("deps/kylverctl-abc123");
        assert_eq!(
            resolve_companion_binary_with(
                "kylver-plugin-preview",
                None,
                Some(&deps_exe),
                None,
                true
            ),
            bin
        );

        let examples_exe = target_dir.join("examples/demo");
        assert_eq!(
            resolve_companion_binary_with(
                "kylver-plugin-preview",
                None,
                Some(&examples_exe),
                None,
                true,
            ),
            bin
        );

        let build_out_exe = target_dir.join("build/pkg-123/out/tool");
        assert_eq!(
            resolve_companion_binary_with(
                "kylver-plugin-preview",
                None,
                Some(&build_out_exe),
                None,
                true,
            ),
            bin
        );

        let build_script_exe = target_dir.join("build/pkg-123/build-script-build");
        assert_eq!(
            resolve_companion_binary_with(
                "kylver-plugin-preview",
                None,
                Some(&build_script_exe),
                None,
                true,
            ),
            bin
        );

        let arbitrary_nested_exe = target_dir.join("a/b/c/kylverctl");
        assert_eq!(
            resolve_companion_binary_with(
                "kylver-plugin-preview",
                None,
                Some(&arbitrary_nested_exe),
                None,
                true,
            ),
            PathBuf::from("kylver-plugin-preview")
        );
    }
}
