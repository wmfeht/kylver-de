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
}
