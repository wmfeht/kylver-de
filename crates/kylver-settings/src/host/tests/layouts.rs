// SPDX-License-Identifier: MIT

use std::fs;
use std::os::unix::net::UnixListener;
use std::path::Path;
use std::thread::{self, JoinHandle};

use kylver_luau::FocusPolicy;
use kylver_protocol::ipc::{ControlRequest, ControlResponse, read_request, write_response};
use kylver_services::{EditorTarget, ServicePaths};
use kylver_tokens::XdgEnv;
use serde_json::json;

use crate::host::{KylverSettingsHost, LiveSettingsHost};

fn isolated_host_with_xdg(
    tmp: &tempfile::TempDir,
    sock_path: std::path::PathBuf,
) -> LiveSettingsHost {
    let mut paths = ServicePaths::in_dir(tmp.path());
    paths.xdg_env = Some(XdgEnv {
        home: Some(tmp.path().to_path_buf()),
        xdg_config_home: Some(tmp.path().join("config")),
        xdg_data_home: Some(tmp.path().join("data")),
        xdg_data_dirs: Some(tmp.path().join("sys/share").display().to_string()),
        xdg_state_home: Some(tmp.path().join("state")),
        xdg_cache_home: Some(tmp.path().join("cache")),
        ..XdgEnv::default()
    });
    let mut host = LiveSettingsHost::with_service_paths(paths, None, sock_path, None);
    host.set_layouts_config_path(tmp.path().join("config/layouts.toml"));
    host
}

fn write_fixture_layouts(root: &Path) {
    let bundled = root.join("sys/share/kylver/layouts/master");
    fs::create_dir_all(&bundled).expect("mkdir bundled");
    fs::write(
        bundled.join("manifest.toml"),
        "id = \"kylver.master\"\nname = \"Master Stack\"\nversion = \"0.1.0\"\nkind = \"layout\"\nentry = \"layout.luau\"\nicon = \"layout-master\"\nfocus_policy = \"hover\"\ndescription = \"Bundled master layout.\"\n\n[defaults]\nmin_master_ratio = 0.2\n",
    )
    .expect("write bundled manifest");
    fs::write(
        bundled.join("layout.luau"),
        "return { compute = function() return {} end }\n",
    )
    .expect("write bundled script");

    let user_custom = root.join("config/layouts/custom");
    fs::create_dir_all(&user_custom).expect("mkdir user custom");
    fs::write(
        user_custom.join("manifest.toml"),
        "id = \"user.custom\"\nname = \"Custom Grid\"\nversion = \"0.3.0\"\nkind = \"layout\"\nentry = \"layout.luau\"\nicon = \"layout-grid\"\nfocus_policy = \"click\"\ndescription = \"User custom layout.\"\n",
    )
    .expect("write custom manifest");
    fs::write(
        user_custom.join("layout.luau"),
        "return { compute = function() return {} end }\n",
    )
    .expect("write custom script");
}

fn spawn_mock_layout_server(sock_path: &Path) -> JoinHandle<usize> {
    let listener = UnixListener::bind(sock_path).expect("bind mock socket");
    thread::spawn(move || {
        let mut seen_reloads = 0usize;
        while seen_reloads < 2 {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let req = read_request(&stream).expect("read request");
            let resp = match req {
                ControlRequest::LayoutList => ControlResponse::ok_data(
                    "layouts",
                    json!({ "layouts": ["kylver.master", "user.custom"], "active": "kylver.master" }),
                ),
                ControlRequest::LayoutReload => {
                    seen_reloads += 1;
                    ControlResponse::ok("Layouts reloaded")
                }
                other => ControlResponse::err(format!("unexpected: {other:?}")),
            };
            write_response(&mut stream, &resp).expect("write response");
        }
        seen_reloads
    })
}

#[test]
fn live_host_discovers_bundled_and_user_layouts_updates_defaults_and_persists_workspaces() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    write_fixture_layouts(tmp.path());

    let sock_path = tmp.path().join("mock-compositor.sock");
    let server = spawn_mock_layout_server(&sock_path);
    let host = isolated_host_with_xdg(&tmp, sock_path);

    let layouts = host.list_layouts();
    assert_eq!(layouts.len(), 2);
    assert_eq!(layouts[0].id, "kylver.master");
    assert!(layouts[0].is_bundled && !layouts[0].is_override);
    assert_eq!(layouts[0].focus_policy, FocusPolicy::Hover);
    assert!(matches!(
        layouts[0].manifest_target,
        EditorTarget::BundledPlugin { .. }
    ));

    assert_eq!(layouts[1].id, "user.custom");
    assert!(!layouts[1].is_bundled && !layouts[1].is_override);
    assert_eq!(layouts[1].focus_policy, FocusPolicy::Click);
    assert!(matches!(layouts[1].manifest_target, EditorTarget::File(_)));

    host.update_layout_default("kylver.master", "min_master_ratio", json!(0.35))
        .expect("update default");
    let user_master_manifest = tmp.path().join("config/layouts/master/manifest.toml");
    let updated_raw = fs::read_to_string(&user_master_manifest).expect("read user manifest");
    assert!(updated_raw.contains("0.35"), "got:\n{updated_raw}");

    host.reload_layouts().expect("reload layouts");
    assert_eq!(server.join().expect("server join"), 2);

    host.set_workspace_layout_assignment(2, Some("user.custom"))
        .expect("assign ws 2");
    host.set_workspace_layout_assignment(3, Some("kylver.master"))
        .expect("assign ws 3");
    host.set_workspace_layout_assignment(3, None)
        .expect("clear ws 3");
    let loaded = host.workspace_layouts();
    assert_eq!(
        loaded.workspaces.get(&2).map(String::as_str),
        Some("user.custom")
    );
    assert!(!loaded.workspaces.contains_key(&3));

    host.set_layout_enabled("user.custom", false)
        .expect("disable custom layout");
    let reloaded = host.workspace_layouts();
    assert!(reloaded.is_disabled("user.custom"));
    assert_eq!(
        reloaded.workspaces.get(&2).map(String::as_str),
        Some("user.custom")
    );
    let sock_unused = tmp.path().join("unused-after-disable.sock");
    let reopened = isolated_host_with_xdg(&tmp, sock_unused);
    let reopened_layouts = reopened.list_layouts();
    let custom = reopened_layouts
        .iter()
        .find(|l| l.id == "user.custom")
        .expect("disabled layout remains listed after reopen");
    assert!(!custom.enabled);
    assert!(
        reopened_layouts
            .iter()
            .find(|l| l.id == "kylver.master")
            .expect("master listed")
            .enabled
    );
}

#[test]
fn bundled_layout_roots_match_layered_precedence_and_exclude_user_root() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let sys_share = tmp.path().join("sys/share");
    let data_home = tmp.path().join("data");
    let exe_dir = tmp.path().join("repo/target/debug");
    let cwd = tmp.path().join("cwd");
    let env_dir = tmp.path().join("env-layouts");
    let config_home = tmp.path().join("config");
    let user_root = config_home.join("kylver/layouts");

    let env = XdgEnv {
        home: Some(tmp.path().to_path_buf()),
        xdg_config_home: Some(config_home),
        xdg_data_home: Some(data_home.clone()),
        xdg_data_dirs: Some(sys_share.display().to_string()),
        exe_dir: Some(exe_dir),
        cwd: Some(cwd.clone()),
        ..XdgEnv::default()
    };

    let roots = crate::host::live::layouts::bundled_layout_roots_with(
        &env,
        Some(&env_dir),
        true,
        &user_root,
    );
    assert_eq!(
        roots,
        vec![
            sys_share.join("kylver/layouts"),
            tmp.path().join("repo/target/share/kylver/layouts"),
            data_home.join("kylver/layouts"),
            tmp.path().join("repo/layouts"),
            cwd.join("layouts"),
            env_dir,
        ]
    );
    assert!(!roots.contains(&user_root));
}

#[test]
fn update_layout_default_rejects_arrays_before_copying_bundled_layout() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    write_fixture_layouts(tmp.path());

    let sock_path = tmp.path().join("unused.sock");
    let host = isolated_host_with_xdg(&tmp, sock_path);
    let user_master_dir = tmp.path().join("config/layouts/master");
    assert!(!user_master_dir.exists());

    let err = host
        .update_layout_default("kylver.master", "tags", json!(["a", "b"]))
        .expect_err("array default must be rejected");
    assert!(err.contains("only support bool, number, or string"));
    assert!(
        !user_master_dir.exists(),
        "rejected default update must not materialize a copy-on-edit directory"
    );
}

fn spawn_mock_ipc_only_server(sock_path: &Path, bundled_dir: std::path::PathBuf) -> JoinHandle<()> {
    let listener = UnixListener::bind(sock_path).expect("bind mock socket");
    thread::spawn(move || {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let req = read_request(&stream).expect("read request");
        let resp = match req {
            ControlRequest::LayoutList => ControlResponse::ok_data(
                "layouts",
                json!({
                    "layouts": ["kylver.ipc-with-dir", "kylver.ipc-no-dir"],
                    "active": "kylver.ipc-with-dir",
                    "entries": [
                        {
                            "id": "kylver.ipc-with-dir",
                            "name": "IPC With Dir",
                            "version": "1.0.0",
                            "entry": "layout.luau",
                            "dir": bundled_dir,
                            "is_user_dir": false,
                        },
                        {
                            "id": "kylver.ipc-no-dir",
                            "name": "IPC No Dir",
                            "version": "1.0.0",
                            "entry": "layout.luau",
                            "is_user_dir": false,
                        },
                    ],
                }),
            ),
            other => ControlResponse::err(format!("unexpected: {other:?}")),
        };
        write_response(&mut stream, &resp).expect("write response");
    })
}

#[test]
fn ipc_only_layouts_use_bundled_plugin_target_only_when_dir_exists() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let extra_bundled = tmp.path().join("extra/ipc-layout");
    fs::create_dir_all(&extra_bundled).expect("mkdir extra bundled");

    let sock_path = tmp.path().join("mock-ipc-only.sock");
    let server = spawn_mock_ipc_only_server(&sock_path, extra_bundled.clone());
    let host = isolated_host_with_xdg(&tmp, sock_path);

    let layouts = host.list_layouts();
    server.join().expect("server join");

    let with_dir = layouts
        .iter()
        .find(|l| l.id == "kylver.ipc-with-dir")
        .expect("with_dir entry");
    assert!(with_dir.is_bundled);
    assert!(matches!(
        &with_dir.manifest_target,
        EditorTarget::BundledPlugin { bundled_dir, .. } if bundled_dir == &extra_bundled
    ));

    let no_dir = layouts
        .iter()
        .find(|l| l.id == "kylver.ipc-no-dir")
        .expect("no_dir entry");
    assert!(!no_dir.is_bundled);
    assert!(matches!(no_dir.manifest_target, EditorTarget::File(_)));
}

fn spawn_stale_disabled_ipc_server(
    sock_path: &Path,
) -> (
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
    std::sync::Arc<std::sync::atomic::AtomicBool>,
    JoinHandle<()>,
) {
    let listener = UnixListener::bind(sock_path).expect("bind mock socket");
    let reloads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let reloads_srv = std::sync::Arc::clone(&reloads);
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_srv = std::sync::Arc::clone(&stop);
    let server = thread::spawn(move || {
        while !stop_srv.load(std::sync::atomic::Ordering::SeqCst) {
            let Ok((mut stream, _)) = listener.accept() else {
                break;
            };
            let Ok(req) = read_request(&stream) else {
                continue;
            };
            let resp = match req {
                ControlRequest::LayoutList => ControlResponse::ok_data(
                    "layouts",
                    json!({
                        "layouts": ["kylver.master"],
                        "active": "kylver.master",
                        "entries": [
                            { "id": "kylver.master", "enabled": true },
                            { "id": "user.custom", "enabled": false },
                        ],
                    }),
                ),
                ControlRequest::LayoutReload => {
                    reloads_srv.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    ControlResponse::ok("Layouts reloaded")
                }
                other => ControlResponse::err(format!("unexpected: {other:?}")),
            };
            let _ = write_response(&mut stream, &resp);
        }
    });
    (reloads, stop, server)
}

#[test]
fn set_layout_enabled_notifies_compositor_and_ignores_stale_ipc_disabled_flag() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    write_fixture_layouts(tmp.path());

    let sock_path = tmp.path().join("mock-stale-ipc.sock");
    let (reloads, stop, server) = spawn_stale_disabled_ipc_server(&sock_path);

    let host = isolated_host_with_xdg(&tmp, sock_path.clone());
    host.set_layout_enabled("user.custom", false)
        .expect("disable custom");
    assert_eq!(reloads.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(
        !host
            .list_layouts()
            .iter()
            .find(|l| l.id == "user.custom")
            .expect("custom listed")
            .enabled
    );

    host.set_layout_enabled("user.custom", true)
        .expect("re-enable custom");
    assert_eq!(reloads.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert!(
        host.list_layouts()
            .iter()
            .find(|l| l.id == "user.custom")
            .expect("custom listed")
            .enabled,
        "re-enabled layout must not snap back to disabled on stale IPC"
    );

    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = std::os::unix::net::UnixStream::connect(&sock_path);
    server.join().expect("server join");
}
