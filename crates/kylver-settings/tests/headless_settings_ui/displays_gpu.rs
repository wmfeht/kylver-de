// SPDX-License-Identifier: MIT

use std::os::unix::net::UnixListener;
use std::thread;

use kylver_protocol::ipc::{
    CompositorSnapshot, ControlRequest, ControlResponse, GpuDeviceClass, GpuRole, GpuSummary,
    MonitorCommand, OutputSummary, read_request, write_response,
};
use kylver_services::ServicePaths;
use kylver_settings::{
    KylverSettingsHost, LiveSettingsHost, SettingsPage, pages::displays, search::SearchQuery,
};
use kylver_tokens::{GpuConfig, SecondaryCopyMode};

use super::{open_page, step_expect_frame};

fn igpu() -> GpuSummary {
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
    }
}

fn dgpu(role: GpuRole) -> GpuSummary {
    GpuSummary {
        card_path: "/dev/dri/card1".to_owned(),
        render_path: Some("/dev/dri/renderD129".to_owned()),
        pci_bus_id: Some("0000:01:00.0".to_owned()),
        driver: "nvidia-drm".to_owned(),
        adapter_name: Some("NVIDIA GeForce RTX 4060".to_owned()),
        role,
        device_class: GpuDeviceClass::Discrete,
        presentation_tier: (role == GpuRole::SecondaryDisplay).then(|| "gpu-blit".to_owned()),
        explicit_sync: role == GpuRole::SecondaryDisplay,
        connected_outputs: if role == GpuRole::SecondaryDisplay {
            vec!["HDMI-A-1".to_owned()]
        } else {
            Vec::new()
        },
    }
}

fn collected_labels(rt: &super::Panel) -> String {
    rt.runtime()
        .accessibility_tree()
        .nodes
        .iter()
        .filter_map(|(_, node)| node.label())
        .collect::<Vec<_>>()
        .join(" | ")
}

#[test]
fn gpu_section_and_search_hits_hidden_on_single_gpu() {
    let (_, mut rt) = open_page(SettingsPage::Displays);
    let _ = rt.update_state(|state, _| {
        state.displays.gpus = vec![igpu()];
        for term in [
            "gpu",
            "multi-gpu",
            "optimus",
            "d3cold",
            "primary compositing gpu",
        ] {
            let hits = displays::search_hits(state, &SearchQuery::parse(term));
            assert!(
                !hits.iter().any(|hit| hit.id.starts_with("displays-gpu-")),
                "single-GPU search must hide multi-GPU hit for `{term}`: {hits:?}"
            );
        }
        true
    });
    step_expect_frame(&mut rt, "single gpu displays");
    assert!(
        rt.runtime()
            .find("settings-choice-displays-gpu-primary-toggle")
            .is_none()
    );
    assert!(rt.runtime().find("displays-gpu-secondary-mode-0").is_none());
    assert!(
        rt.runtime()
            .find("settings-switch-displays-gpu-allow-dormant")
            .is_none()
    );
    assert!(!collected_labels(&rt).contains("GRAPHICS & MULTI-GPU"));
}

#[test]
fn gpu_section_shows_disambiguation_restart_notice_and_saves_immediately() {
    let (host, mut rt) = open_page(SettingsPage::Displays);
    let _ = rt.update_state(|state, _| {
        state.displays.gpus = vec![igpu(), dgpu(GpuRole::Dormant)];
        state.displays.gpu_config = GpuConfig {
            primary: "0000:01:00.0".to_owned(),
            secondary_copy_mode: SecondaryCopyMode::GpuBlit,
            allow_dormant_secondary: true,
            ..GpuConfig::default()
        };
        assert!(!displays::search_hits(state, &SearchQuery::parse("optimus")).is_empty());
        true
    });
    step_expect_frame(&mut rt, "multi gpu displays");
    assert!(
        rt.runtime()
            .find("settings-choice-displays-gpu-primary-toggle")
            .is_some()
    );
    assert!(rt.runtime().find("displays-gpu-secondary-mode-0").is_some());
    assert!(
        rt.runtime()
            .find("settings-switch-displays-gpu-allow-dormant")
            .is_some()
    );
    assert!(rt.runtime().find("displays-gpu-restart-notice").is_some());
    assert!(rt.runtime().find("displays-gpu-row-0000:00:02.0").is_some());
    assert!(rt.runtime().find("displays-gpu-row-0000:01:00.0").is_some());

    let labels = collected_labels(&rt);
    assert!(
        labels.contains("Intel Iris Xe (0000:00:02.0)"),
        "got: {labels}"
    );
    assert!(
        labels.contains("NVIDIA GeForce RTX 4060 (0000:01:00.0)"),
        "got: {labels}"
    );
    assert!(labels.contains("next compositor restart"), "got: {labels}");

    let next_cfg = GpuConfig {
        primary: "auto".to_owned(),
        secondary_copy_mode: SecondaryCopyMode::Cpu,
        allow_dormant_secondary: false,
        ..GpuConfig::default()
    };
    let _ = rt.update_state(|state, _| {
        state.set_gpu_config(next_cfg.clone());
        assert!(!state.display_draft_has_changes());
        assert!(state.display_revert_pending.is_none());
        true
    });
    assert_eq!(host.load_displays().gpu_config, next_cfg);
    step_expect_frame(&mut rt, "multi gpu after immediate save");
    assert!(rt.runtime().find("displays-gpu-restart-notice").is_none());
    assert!(rt.runtime().find("displays-revert-safety-banner").is_none());
}

fn mock_status_snapshot(cfg: &GpuConfig) -> CompositorSnapshot {
    CompositorSnapshot {
        wayland_display: "wayland-test".to_owned(),
        outputs: vec![OutputSummary {
            name: "eDP-1".to_owned(),
            width: 1920,
            height: 1080,
            ..OutputSummary::default()
        }],
        gpus: vec![igpu(), dgpu(GpuRole::SecondaryDisplay)],
        gpu_config: cfg.clone(),
        ..CompositorSnapshot::default()
    }
}

fn spawn_mock_gpu_ipc(
    listener: UnixListener,
    server_cfg: GpuConfig,
) -> thread::JoinHandle<(bool, bool, bool)> {
    thread::spawn(move || {
        let (mut saw_status, mut saw_list, mut saw_set) = (false, false, false);
        for _ in 0..8 {
            let (mut stream, _) = listener.accept().expect("accept");
            let req = read_request(&stream).expect("read request");
            let resp = match req {
                ControlRequest::Status => {
                    saw_status = true;
                    let val =
                        serde_json::to_value(mock_status_snapshot(&server_cfg)).expect("json");
                    ControlResponse::ok_data("status", val)
                }
                ControlRequest::Monitor {
                    command: MonitorCommand::List,
                } => {
                    saw_list = true;
                    let list = mock_status_snapshot(&server_cfg).outputs;
                    ControlResponse::ok_data("monitors", serde_json::to_value(list).expect("json"))
                }
                ControlRequest::NightLight { .. } => ControlResponse::ok("nl"),
                ControlRequest::SetGpuConfig(cfg) => {
                    saw_set = true;
                    let val = serde_json::to_value(cfg.normalized()).expect("json");
                    ControlResponse::ok_data("GPU configuration saved", val)
                }
                other => ControlResponse::err(format!("unexpected: {other:?}")),
            };
            write_response(&mut stream, &resp).expect("write response");
            if saw_set {
                break;
            }
        }
        (saw_status, saw_list, saw_set)
    })
}

#[test]
fn live_settings_host_queries_status_on_happy_path_and_saves_gpu_config() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let sock = tmp.path().join("kylver.sock");
    let listener = UnixListener::bind(&sock).expect("bind mock ipc");
    let expected_cfg = GpuConfig {
        primary: "0000:00:02.0".to_owned(),
        secondary_copy_mode: SecondaryCopyMode::GpuBlit,
        allow_dormant_secondary: true,
        dormant_teardown_delay_ms: 5000,
        devices: Vec::new(),
    };
    let saved_cfg = GpuConfig {
        primary: "0000:01:00.0".to_owned(),
        secondary_copy_mode: SecondaryCopyMode::ZeroCopy,
        allow_dormant_secondary: false,
        dormant_teardown_delay_ms: 5000,
        devices: Vec::new(),
    };
    let server = spawn_mock_gpu_ipc(listener, expected_cfg.clone());
    let host =
        LiveSettingsHost::with_service_paths(ServicePaths::in_dir(tmp.path()), None, sock, None);
    let snap = host.load_displays();
    assert_eq!(snap.outputs.len(), 1);
    assert_eq!(snap.gpus.len(), 2);
    assert_eq!(snap.gpu_config, expected_cfg);

    let returned = host
        .set_gpu_config(saved_cfg.clone())
        .expect("set_gpu_config");
    assert_eq!(returned, saved_cfg);

    let (saw_status, saw_list, saw_set) = server.join().expect("server thread");
    assert!(saw_status, "load_displays must call Status on happy path");
    assert!(saw_list, "load_displays should also query Monitor::List");
    assert!(
        saw_set,
        "set_gpu_config must dispatch ControlRequest::SetGpuConfig"
    );
}

#[test]
fn gpu_search_matches_model_and_driver_with_rendered_focus_keys() {
    let (_, mut rt) = open_page(SettingsPage::Displays);
    let _ = rt.update_state(|state, _| {
        state.displays.gpus = vec![igpu(), dgpu(GpuRole::SecondaryDisplay)];
        for term in ["RTX 4060", "nvidia-drm"] {
            assert!(
                displays::matches_search(state, term),
                "expected displays search to match `{term}`"
            );
            let hits = displays::search_hits(state, &SearchQuery::parse(term));
            assert!(
                hits.iter()
                    .any(|hit| hit.focus_key == "settings-choice-displays-gpu-primary-toggle"),
                "expected primary picker hit for `{term}`, got: {hits:?}"
            );
            assert!(
                hits.iter().any(|hit| {
                    hit.id == "displays-gpu-status"
                        && hit.focus_key == "displays-gpu-row-0000:01:00.0"
                }),
                "expected status row hit for `{term}`, got: {hits:?}"
            );
        }
        state.search_query.replace_text("RTX 4060");
        true
    });
    step_expect_frame(&mut rt, "global search for RTX 4060");
    assert!(
        rt.runtime().find("settings-search-results-view").is_some()
            || collected_labels(&rt).contains("Primary compositing GPU"),
        "expected search results view or GPU hit for RTX 4060"
    );
    let _ = rt.update_state(|state, _| {
        state.search_query.clear();
        true
    });
    step_expect_frame(&mut rt, "displays page with both target keys rendered");
    assert!(
        rt.runtime()
            .find("settings-choice-displays-gpu-primary-toggle")
            .is_some()
    );
    assert!(rt.runtime().find("displays-gpu-row-0000:01:00.0").is_some());
}

#[test]
fn gpu_role_alias_respects_device_class_for_amd_and_intel_dgpus() {
    let (_, mut rt) = open_page(SettingsPage::Displays);
    let amd_dgpu_primary = GpuSummary {
        card_path: "/dev/dri/card0".to_owned(),
        render_path: Some("/dev/dri/renderD128".to_owned()),
        pci_bus_id: Some("0000:03:00.0".to_owned()),
        driver: "amdgpu".to_owned(),
        adapter_name: Some("AMD Radeon RX 7700S".to_owned()),
        role: GpuRole::PrimaryRender,
        device_class: GpuDeviceClass::Discrete,
        presentation_tier: Some("local".to_owned()),
        explicit_sync: true,
        connected_outputs: vec!["DP-1".to_owned()],
    };
    let intel_igpu = GpuSummary {
        card_path: "/dev/dri/card1".to_owned(),
        render_path: Some("/dev/dri/renderD129".to_owned()),
        pci_bus_id: Some("0000:00:02.0".to_owned()),
        driver: "i915".to_owned(),
        adapter_name: Some("Intel Iris Xe".to_owned()),
        role: GpuRole::Dormant,
        device_class: GpuDeviceClass::Integrated,
        presentation_tier: None,
        explicit_sync: false,
        connected_outputs: Vec::new(),
    };
    let _ = rt.update_state(|state, _| {
        state.displays.gpus = vec![amd_dgpu_primary.clone(), intel_igpu.clone()];
        state.displays.gpu_config.primary = "dgpu".to_owned();
        true
    });
    step_expect_frame(&mut rt, "amd dgpu primary matches dgpu alias");
    assert!(rt.runtime().find("displays-gpu-restart-notice").is_none());

    let _ = rt.update_state(|state, _| {
        state.displays.gpu_config.primary = "igpu".to_owned();
        true
    });
    step_expect_frame(&mut rt, "amd dgpu primary rejects igpu alias");
    assert!(rt.runtime().find("displays-gpu-restart-notice").is_some());

    let intel_arc_dgpu = GpuSummary {
        driver: "xe".to_owned(),
        adapter_name: Some("Intel Arc A770".to_owned()),
        ..amd_dgpu_primary
    };
    let _ = rt.update_state(|state, _| {
        state.displays.gpus = vec![intel_arc_dgpu, intel_igpu];
        state.displays.gpu_config.primary = "dgpu".to_owned();
        true
    });
    step_expect_frame(&mut rt, "intel arc dgpu matches dgpu alias");
    assert!(rt.runtime().find("displays-gpu-restart-notice").is_none());
}

#[test]
fn gpu_status_row_omits_empty_driver_separator() {
    let (_, mut rt) = open_page(SettingsPage::Displays);
    let empty_driver = GpuSummary {
        driver: "   ".to_owned(),
        presentation_tier: None,
        explicit_sync: false,
        connected_outputs: Vec::new(),
        ..dgpu(GpuRole::Dormant)
    };
    let _ = rt.update_state(|state, _| {
        state.displays.gpus = vec![igpu(), empty_driver];
        true
    });
    step_expect_frame(&mut rt, "empty driver status row");
    let labels = collected_labels(&rt);
    assert!(
        !labels.contains("\u{00B7}  \u{00B7}"),
        "empty driver should not leave blank separator: {labels}"
    );
}
