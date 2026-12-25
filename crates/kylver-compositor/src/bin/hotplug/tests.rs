// SPDX-License-Identifier: MIT

use super::*;
use crate::{CompositorConfig, Request, spawn_headless, spawn_headless_virtual};
use kylver_core::Size;
use kylver_protocol::ipc::{ControlRequest, ControlResponse, send_request};
use tempfile::TempDir;

#[test]
fn hotplug_accepts_only_a_boolean_connection_change() {
    let decode = serde_json::from_value::<Request>;
    for connected in [false, true] {
        assert!(matches!(
            decode(json!({"hotplug_output":connected})),
            Ok(Request::Hotplug { hotplug_output }) if hotplug_output == connected
        ));
    }
    for value in [
        json!({"hotplug_output":1}),
        json!({"hotplug_output":"false"}),
        json!({"hotplug_output":null}),
        json!({"hotplug_output":true,"name":"kylver-0"}),
        json!({"hotplug_output":false,"advance_ms":1}),
        json!([true]),
    ] {
        assert!(decode(value).is_err());
    }
}

fn config(tmp: &TempDir) -> CompositorConfig {
    CompositorConfig {
        backend: crate::BackendKind::Headless,
        socket_name: Some(tmp.path().join("display").to_string_lossy().into_owned()),
        initial_size: Size::new(1216, 900),
        control_socket: Some(tmp.path().join("control.sock")),
        ..CompositorConfig::default()
    }
}

#[test]
fn hotplug_requires_a_virtual_clock() -> Result<()> {
    let tmp = TempDir::new()?;
    let host = spawn_headless(config(&tmp))?;
    let mut output = Auxiliary::default();
    assert_eq!(output.update(&host, true)?, json!({"status":"blocked"}));
    assert_eq!(host.compositor_snapshot()?.outputs.len(), 1);
    host.stop()
}

fn verify_geometry(host: &HeadlessHandle) -> Result<()> {
    let outputs = host.compositor_snapshot()?.outputs;
    assert_eq!(outputs.len(), 2);
    let secondary = &outputs[1];
    assert_eq!(secondary.name, NAME);
    assert_eq!((secondary.x, secondary.y), (1216, 0));
    assert_eq!((secondary.width, secondary.height), (1920, 1080));
    assert_eq!((secondary.scale_120, secondary.transform), (180, 1));
    assert_eq!(
        logical_output_size(
            secondary.width,
            secondary.height,
            secondary.scale_120,
            secondary.transform
        ),
        Size::new(720, 1280)
    );
    Ok(())
}

#[test]
fn hotplug_keeps_the_primary_workspace_and_reconnects_a_fresh_output() -> Result<()> {
    let tmp = TempDir::new()?;
    let host = spawn_headless_virtual(config(&tmp))?;
    let mut auxiliary = Auxiliary::default();
    let added = json!({"status":"output","connected":true});
    let blocked = json!({"status":"blocked"});
    assert_eq!(auxiliary.update(&host, false)?, blocked);
    assert_eq!(auxiliary.update(&host, true)?, added);
    assert_eq!(auxiliary.update(&host, true)?, blocked);
    let first = auxiliary.id;
    verify_geometry(&host)?;
    let switch = ControlRequest::SwitchWorkspace {
        id: 2,
        output: Some(NAME.to_owned()),
    };
    let reply = send_request(host.control_socket_path().expect("private socket"), &switch)?;
    assert!(matches!(reply, ControlResponse::Ok { .. }), "{reply:?}");
    let outputs = host.compositor_snapshot()?.outputs;
    assert_eq!(outputs[0].active_workspace, 1);
    assert_eq!(outputs[1].active_workspace, 2);
    assert_eq!(
        auxiliary.update(&host, false)?,
        json!({"status":"output","connected":false})
    );
    assert_eq!(auxiliary.update(&host, false)?, blocked);
    let summary = host.compositor_snapshot()?;
    assert_eq!(summary.outputs.len(), 1);
    assert_eq!(summary.outputs[0].active_workspace, 1);
    assert_eq!(auxiliary.update(&host, true)?, added);
    assert_ne!(auxiliary.id, first);
    verify_geometry(&host)?;
    assert_eq!(host.advance_animations(0)?, Some(0));
    host.stop()
}
