// SPDX-License-Identifier: MIT

use kylver_core::Size;
use kylver_protocol::ipc::{CompositorSnapshot, GpuDeviceClass, GpuRole, GpuSummary};
use kylver_tokens::{GpuConfig, SecondaryCopyMode};
use smithay::reexports::wayland_server::Display;

use super::*;
use crate::monitors::{MonitorConfigStore, SavedMonitorConfig};

fn sample_gpus() -> Vec<GpuSummary> {
    vec![
        GpuSummary {
            card_path: "/dev/dri/card0".to_owned(),
            render_path: Some("/dev/dri/renderD128".to_owned()),
            pci_bus_id: Some("0000:00:02.0".to_owned()),
            driver: "i915".to_owned(),
            adapter_name: Some("Intel Iris Xe".to_owned()),
            role: GpuRole::PrimaryRender,
            device_class: GpuDeviceClass::Integrated,
            presentation_tier: Some("local".to_owned()),
            explicit_sync: true,
            connected_outputs: vec!["eDP-1".to_owned()],
        },
        GpuSummary {
            card_path: "/dev/dri/card1".to_owned(),
            render_path: Some("/dev/dri/renderD129".to_owned()),
            pci_bus_id: Some("0000:01:00.0".to_owned()),
            driver: "nvidia-drm".to_owned(),
            adapter_name: None,
            role: GpuRole::Dormant,
            device_class: GpuDeviceClass::Discrete,
            presentation_tier: None,
            explicit_sync: false,
            connected_outputs: Vec::new(),
        },
    ]
}

fn init_monitor_store(state: &mut KylverState, monitors_path: &Path) {
    state.monitor_store = MonitorConfigStore::load_from_path(monitors_path);
    state
        .monitor_store
        .upsert_and_save(SavedMonitorConfig {
            name: "eDP-1".to_owned(),
            width: Some(1920),
            height: Some(1080),
            refresh_mhz: Some(60_000),
            scale_120: Some(120),
            transform: Some(0),
            ..SavedMonitorConfig::default()
        })
        .expect("save initial monitor");
}

#[test]
fn set_gpu_config_persists_atomically_preserves_monitors_and_omits_default() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let monitors_path = tmp.path().join("monitors.toml");
    let display = Display::<KylverState>::new().expect("display");
    let mut state = KylverState::new(
        display.handle(),
        "wayland-gpu-test".to_owned(),
        Size::new(1920, 1080),
        true,
        None,
        None,
        None,
    )
    .expect("state");
    init_monitor_store(&mut state, &monitors_path);

    let requested = GpuConfig {
        primary: "  0000:00:02.0  ".to_owned(),
        devices: vec![" 0000:00:02.0 ".to_owned(), " ".to_owned()],
        secondary_copy_mode: SecondaryCopyMode::GpuBlit,
        allow_dormant_secondary: false,
        dormant_teardown_delay_ms: 2500,
    };
    let DispatchOutcome::Immediate(ControlResponse::Ok {
        data: Some(data), ..
    }) = handle_request(&mut state, ControlRequest::SetGpuConfig(requested))
    else {
        panic!("expected Ok with saved GpuConfig");
    };
    let saved: GpuConfig = serde_json::from_value(data).expect("decode saved GpuConfig");
    assert_eq!(saved.primary, "0000:00:02.0");
    assert_eq!(saved.devices, vec!["0000:00:02.0".to_owned()]);
    assert_eq!(saved.secondary_copy_mode, SecondaryCopyMode::GpuBlit);
    assert!(!saved.allow_dormant_secondary);
    assert_eq!(saved.dormant_teardown_delay_ms, 2500);

    let reloaded = MonitorConfigStore::load_from_path(&monitors_path);
    assert_eq!(reloaded.gpu_config(), &saved);
    assert_eq!(reloaded.entries().len(), 1);
    assert_eq!(reloaded.entries()[0].name, "eDP-1");

    state.sync_gpu_summaries(sample_gpus());
    let DispatchOutcome::Immediate(ControlResponse::Ok {
        data: Some(status_data),
        ..
    }) = handle_request(&mut state, ControlRequest::Status)
    else {
        panic!("expected Ok status");
    };
    let snap: CompositorSnapshot =
        serde_json::from_value(status_data).expect("decode status snapshot");
    assert_eq!(snap.gpus.len(), 2);
    assert_eq!(snap.gpus[1].role, GpuRole::Dormant);
    assert_eq!(snap.gpu_config, saved);

    let DispatchOutcome::Immediate(reset_resp) = handle_request(
        &mut state,
        ControlRequest::SetGpuConfig(GpuConfig::default()),
    ) else {
        panic!("expected immediate response");
    };
    assert!(reset_resp.is_ok());
    let raw_toml = fs::read_to_string(&monitors_path).expect("read monitors.toml");
    assert!(
        !raw_toml.contains("[gpu]"),
        "default must omit [gpu]:\n{raw_toml}"
    );
    assert!(raw_toml.contains("eDP-1"));
}
