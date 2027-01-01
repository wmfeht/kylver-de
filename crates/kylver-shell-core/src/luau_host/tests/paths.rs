// SPDX-License-Identifier: MIT

use super::*;

fn check_development_paths(tmp: &TempDir, dev_exe_dir: PathBuf, cwd_repo: PathBuf) {
    let empty_xdg_data_dir = tmp.path().join("empty-xdg-share").display().to_string();
    let cwd_ext = cwd_repo.join("extensions");
    // 5. ./extensions (cwd) when no data dirs match.
    let cwd_only_env = kylver_tokens::XdgEnv {
        home: None,
        xdg_data_dirs: Some(empty_xdg_data_dir.clone()),
        exe_dir: Some(dev_exe_dir.clone()),
        cwd: Some(cwd_repo),
        ..kylver_tokens::XdgEnv::default()
    };
    assert_eq!(
        discover_bundled_extensions_dir_with(&cwd_only_env, None),
        Some(cwd_ext)
    );

    // 6. <exe_dir>/../../extensions fallback when cwd lacks extensions.
    let dev_fallback_env = kylver_tokens::XdgEnv {
        home: None,
        xdg_data_dirs: Some(empty_xdg_data_dir),
        exe_dir: Some(dev_exe_dir.clone()),
        cwd: Some(tmp.path().join("no-extensions-cwd")),
        ..kylver_tokens::XdgEnv::default()
    };
    assert_eq!(
        discover_bundled_extensions_dir_with(&dev_fallback_env, None),
        Some(dev_exe_dir.join("../../extensions"))
    );
}

fn check_user_paths() {
    assert_eq!(
        discover_user_extensions_dir_with(
            Some(Path::new("/tmp/xdg-cfg")),
            Some(Path::new("/tmp/home")),
        ),
        Some(PathBuf::from("/tmp/xdg-cfg/kylver/extensions"))
    );
    assert_eq!(
        discover_user_extensions_dir_with(None, Some(Path::new("/tmp/home"))),
        Some(PathBuf::from("/tmp/home/.config/kylver/extensions"))
    );
}

fn check_system_paths(tmp: &TempDir, cwd_repo: &Path, xdg_data_dirs: String) {
    let xdg_hi_share = tmp.path().join("opt/hi/share");
    let xdg_lo_share = tmp.path().join("opt/lo/share");
    let xdg_hi_ext = xdg_hi_share.join("kylver/extensions");
    let xdg_lo_ext = xdg_lo_share.join("kylver/extensions");
    // 4. $XDG_DATA_DIRS in descending XDG order (hi before lo) wins over ./extensions.
    let xdg_only_env = kylver_tokens::XdgEnv {
        home: Some(tmp.path().join("home/empty")),
        xdg_data_dirs: Some(xdg_data_dirs),
        exe_dir: None,
        cwd: Some(cwd_repo.to_path_buf()),
        ..kylver_tokens::XdgEnv::default()
    };
    assert_eq!(
        discover_bundled_extensions_dir_with(&xdg_only_env, None),
        Some(xdg_hi_ext)
    );

    let xdg_lo_only_env = kylver_tokens::XdgEnv {
        xdg_data_dirs: Some(xdg_lo_share.display().to_string()),
        ..xdg_only_env.clone()
    };
    assert_eq!(
        discover_bundled_extensions_dir_with(&xdg_lo_only_env, None),
        Some(xdg_lo_ext)
    );
}

#[test]
fn discovery_helpers_follow_precedence_rules() {
    let tmp = TempDir::new().expect("tempdir");
    let env_dir = tmp.path().join("from-env");
    let exe_prefix_dir = tmp.path().join("prefix/share/kylver/extensions");
    let exe_dir = tmp.path().join("prefix/bin");
    let home_dir = tmp.path().join("home/alice");
    let data_home_ext = home_dir.join(".local/share/kylver/extensions");
    let xdg_hi_share = tmp.path().join("opt/hi/share");
    let xdg_lo_share = tmp.path().join("opt/lo/share");
    let xdg_hi_ext = xdg_hi_share.join("kylver/extensions");
    let xdg_lo_ext = xdg_lo_share.join("kylver/extensions");
    let cwd_repo = tmp.path().join("repo");
    let cwd_ext = cwd_repo.join("extensions");
    let dev_exe_dir = tmp.path().join("devtree/target/debug");
    let dev_exe_ext = tmp.path().join("devtree/extensions");

    std::fs::create_dir_all(&env_dir).expect("mkdir env");
    std::fs::create_dir_all(&exe_prefix_dir).expect("mkdir prefix");
    std::fs::create_dir_all(&exe_dir).expect("mkdir exe");
    std::fs::create_dir_all(&data_home_ext).expect("mkdir data_home");
    std::fs::create_dir_all(&xdg_hi_ext).expect("mkdir xdg_hi");
    std::fs::create_dir_all(&xdg_lo_ext).expect("mkdir xdg_lo");
    std::fs::create_dir_all(&cwd_ext).expect("mkdir cwd");
    std::fs::create_dir_all(&dev_exe_dir).expect("mkdir dev_exe_dir");
    std::fs::create_dir_all(&dev_exe_ext).expect("mkdir dev_exe_ext");

    let xdg_data_dirs = format!("{}:{}", xdg_hi_share.display(), xdg_lo_share.display());

    // 1. KYLVER_EXTENSIONS_DIR wins over everything.
    let full_env = kylver_tokens::XdgEnv {
        home: Some(home_dir.clone()),
        xdg_data_dirs: Some(xdg_data_dirs.clone()),
        exe_dir: Some(exe_dir.clone()),
        cwd: Some(cwd_repo.clone()),
        ..kylver_tokens::XdgEnv::default()
    };
    assert_eq!(
        discover_bundled_extensions_dir_with(&full_env, Some(&env_dir)),
        Some(env_dir)
    );

    // 2. <exe_dir>/../share/kylver/extensions wins over XDG_DATA_HOME / XDG_DATA_DIRS.
    assert_eq!(
        discover_bundled_extensions_dir_with(&full_env, None),
        Some(exe_dir.join("../share/kylver/extensions"))
    );

    // 3. $XDG_DATA_HOME/kylver/extensions wins over $XDG_DATA_DIRS when prefix lacks extensions.
    let no_prefix_env = kylver_tokens::XdgEnv {
        exe_dir: None,
        ..full_env.clone()
    };
    assert_eq!(
        discover_bundled_extensions_dir_with(&no_prefix_env, None),
        Some(data_home_ext)
    );

    check_system_paths(&tmp, &cwd_repo, xdg_data_dirs);

    check_development_paths(&tmp, dev_exe_dir, cwd_repo);

    check_user_paths();
}

#[test]
fn fs_helpers_enforce_path_safety_and_roundtrip() {
    let (bridge, _hub, _rx) = make_bridge();
    let bridge = bridge.with_offline_io_sandbox(false);
    let tmp = TempDir::new().expect("tempdir");
    let file_path = tmp.path().join("data.txt");
    let path_str = file_path.to_string_lossy().into_owned();

    bridge
        .fs_write_atomic("test", &path_str, b"kylver-luau")
        .expect("write atomic");
    assert!(bridge.fs_exists("test", &path_str).expect("exists"));
    assert_eq!(
        bridge.fs_read("test", &path_str).expect("read"),
        "kylver-luau"
    );

    let traversal = bridge.fs_read("test", "/tmp/../etc/passwd");
    assert!(matches!(traversal, Err(HostError::InvalidArgument(_))));
}

#[test]
fn fs_read_bytes_rejects_non_regular_files_and_oversized_files() {
    let (bridge, _hub, _rx) = make_bridge();
    let bridge = bridge.with_offline_io_sandbox(false);
    let tmp = TempDir::new().expect("tempdir");

    // Directory is not a regular file -> must be rejected.
    let dir_path = tmp.path().to_string_lossy().into_owned();
    let dir_err = bridge.fs_read_bytes("test", &dir_path);
    assert!(matches!(dir_err, Err(HostError::InvalidArgument(_))));

    // Regular file larger than MAX_FS_READ_BYTES -> must be rejected.
    let big_path = tmp.path().join("too-large.bin");
    let file = File::create(&big_path).expect("create big file");
    file.set_len(MAX_FS_READ_BYTES + 16)
        .expect("extend big file");
    drop(file);
    let big_err = bridge.fs_read_bytes("test", &big_path.to_string_lossy());
    assert!(matches!(big_err, Err(HostError::InvalidArgument(_))));
}

#[test]
fn offline_io_sandbox_rejects_fs_and_network_stats() {
    let (bridge, _hub, _rx) = make_bridge();
    let tmp = TempDir::new().expect("tempdir");
    let path = tmp.path().join("secret.txt");
    std::fs::write(&path, "top-secret").expect("write secret");
    let path_str = path.to_string_lossy().into_owned();

    assert!(matches!(
        bridge.fs_read("ext", &path_str),
        Err(HostError::Unsupported(_))
    ));
    assert!(matches!(
        bridge.fs_read_bytes("ext", &path_str),
        Err(HostError::Unsupported(_))
    ));
    assert!(matches!(
        bridge.fs_write_atomic("ext", &path_str, b"tamper"),
        Err(HostError::Unsupported(_))
    ));
    assert!(matches!(
        bridge.fs_exists("ext", &path_str),
        Err(HostError::Unsupported(_))
    ));
    for (method, params) in [
        ("stats", serde_json::json!({ "iface": "lo" })),
        ("scan", serde_json::json!({})),
        ("set_radio", serde_json::json!({ "enabled": false })),
        ("connect", serde_json::json!({ "ssid": "TestNet" })),
        ("disconnect", serde_json::json!({ "iface": "wlan0" })),
        ("forget", serde_json::json!({ "ssid": "TestNet" })),
    ] {
        assert!(
            matches!(
                bridge.service_call("ext", kylver_luau::ServiceDomain::Network, method, params),
                Err(HostError::Unsupported(_))
            ),
            "expected Unsupported for network.{method} in offline sandbox"
        );
    }
}
