// SPDX-License-Identifier: MIT

use super::*;
use kylver_tokens::{GpuConfig, SecondaryCopyMode};

#[derive(Clone, Copy)]
enum SampleGpu {
    Igpu,
    NvidiaDormant,
    NvidiaSecondary,
    AmdDgpu,
}

fn sample_gpu(kind: SampleGpu) -> GpuSummary {
    match kind {
        SampleGpu::Igpu => GpuSummary {
            card_path: "/dev/dri/card0".to_owned(),
            render_path: Some("/dev/dri/renderD128".to_owned()),
            pci_bus_id: Some("0000:00:02.0".to_owned()),
            driver: "i915".to_owned(),
            adapter_name: Some("Intel(R) Iris(R) Xe Graphics".to_owned()),
            role: GpuRole::PrimaryRender,
            device_class: GpuDeviceClass::Integrated,
            presentation_tier: Some("local".to_owned()),
            explicit_sync: true,
            connected_outputs: vec!["eDP-1".to_owned()],
        },
        SampleGpu::NvidiaDormant | SampleGpu::NvidiaSecondary => {
            let active = matches!(kind, SampleGpu::NvidiaSecondary);
            GpuSummary {
                card_path: "/dev/dri/card1".to_owned(),
                render_path: Some("/dev/dri/renderD129".to_owned()),
                pci_bus_id: Some("0000:01:00.0".to_owned()),
                driver: "nvidia-drm".to_owned(),
                adapter_name: Some("NVIDIA GeForce RTX 4060".to_owned()),
                role: if active {
                    GpuRole::SecondaryDisplay
                } else {
                    GpuRole::Dormant
                },
                device_class: GpuDeviceClass::Discrete,
                presentation_tier: active.then(|| "gpu-blit".to_owned()),
                explicit_sync: true,
                connected_outputs: if active {
                    vec!["HDMI-A-1".to_owned()]
                } else {
                    Vec::new()
                },
            }
        }
        SampleGpu::AmdDgpu => GpuSummary {
            card_path: "/dev/dri/card1".to_owned(),
            render_path: Some("/dev/dri/renderD129".to_owned()),
            pci_bus_id: Some("0000:03:00.0".to_owned()),
            driver: "amdgpu".to_owned(),
            adapter_name: Some("AMD Radeon RX 7700S".to_owned()),
            role: GpuRole::SecondaryDisplay,
            device_class: GpuDeviceClass::Discrete,
            presentation_tier: Some("zero-copy".to_owned()),
            explicit_sync: true,
            connected_outputs: vec!["DP-1".to_owned()],
        },
    }
}

fn igpu() -> GpuSummary {
    sample_gpu(SampleGpu::Igpu)
}

fn nvidia_dgpu(role: GpuRole) -> GpuSummary {
    if role == GpuRole::SecondaryDisplay {
        sample_gpu(SampleGpu::NvidiaSecondary)
    } else {
        sample_gpu(SampleGpu::NvidiaDormant)
    }
}

fn amd_dgpu() -> GpuSummary {
    sample_gpu(SampleGpu::AmdDgpu)
}

#[test]
fn gpu_role_and_summary_round_trip() {
    assert_wire_string(GpuRole::PrimaryRender, "primary-render");
    assert_wire_string(GpuRole::SecondaryDisplay, "secondary-display");
    assert_wire_string(GpuRole::Dormant, "dormant");

    let legacy_gpu: GpuSummary = serde_json::from_str(
        r#"{"card_path":"/dev/dri/card0","driver":"i915","role":"primary-render"}"#,
    )
    .expect("legacy gpu summary deserializes");
    assert_eq!(legacy_gpu.device_class, GpuDeviceClass::Unknown);

    assert_round_trip(&igpu());
    assert_round_trip(&nvidia_dgpu(GpuRole::Dormant));
    assert_round_trip(&amd_dgpu());
}

#[test]
fn snapshot_and_output_gpu_fields_round_trip_and_default() {
    let legacy_output: OutputSummary =
        serde_json::from_str(r#"{"name":"eDP-1","width":1920,"height":1080}"#)
            .expect("legacy output deserializes");
    assert_eq!(legacy_output.gpu_pci_slot, None);
    assert_eq!(legacy_output.direct_scanout_hits, 0);

    let legacy_snapshot: CompositorSnapshot =
        serde_json::from_str(r#"{"wayland_display":"wayland-0"}"#)
            .expect("legacy snapshot deserializes");
    assert!(legacy_snapshot.gpus.is_empty());
    assert!(legacy_snapshot.gpu_config.is_default());

    let cfg = GpuConfig {
        primary: "0000:00:02.0".to_owned(),
        devices: vec!["0000:00:02.0".to_owned(), "0000:01:00.0".to_owned()],
        secondary_copy_mode: SecondaryCopyMode::GpuBlit,
        allow_dormant_secondary: false,
        dormant_teardown_delay_ms: 2500,
    };
    let snap = CompositorSnapshot {
        wayland_display: "wayland-1".to_owned(),
        outputs: vec![OutputSummary {
            name: "HDMI-A-1".to_owned(),
            width: 2560,
            height: 1440,
            gpu_pci_slot: Some("0000:01:00.0".to_owned()),
            direct_scanout_hits: 42,
            ..OutputSummary::default()
        }],
        gpus: vec![igpu(), nvidia_dgpu(GpuRole::SecondaryDisplay)],
        gpu_config: cfg.clone(),
        ..CompositorSnapshot::default()
    };
    assert_round_trip(&snap);
    assert_round_trip(&ControlRequest::SetGpuConfig(cfg));
}

#[test]
fn offload_env_handles_nvidia_mesa_and_single_gpu() {
    assert!(select_secondary_gpu(&[]).is_none());
    assert!(select_secondary_gpu(&[igpu()]).is_none());
    assert!(resolve_discrete_gpu_offload_env(&[igpu()]).is_err());

    let nv_env = resolve_discrete_gpu_offload_env(&[igpu(), nvidia_dgpu(GpuRole::Dormant)])
        .expect("nvidia offload env");
    assert_eq!(
        nv_env,
        vec![
            ("__NV_PRIME_RENDER_OFFLOAD", "1".to_owned()),
            ("__GLX_VENDOR_LIBRARY_NAME", "nvidia".to_owned()),
            ("__VK_LAYER_NV_optimus", "NVIDIA_only".to_owned()),
            ("__NV_PRIME_RENDER_OFFLOAD_PROVIDER", "NVIDIA-G0".to_owned()),
        ]
    );

    let amd_env = resolve_discrete_gpu_offload_env(&[igpu(), amd_dgpu()]).expect("amd offload env");
    assert_eq!(amd_env, vec![("DRI_PRIME", "pci-0000_03_00_0".to_owned())]);

    let missing_pci = GpuSummary {
        pci_bus_id: None,
        ..amd_dgpu()
    };
    assert!(build_gpu_offload_env(&missing_pci).is_err());

    let dumb_only = GpuSummary {
        card_path: "/dev/dri/card2".to_owned(),
        render_path: None,
        pci_bus_id: Some("0000:04:00.0".to_owned()),
        driver: "evdi".to_owned(),
        adapter_name: None,
        role: GpuRole::SecondaryDisplay,
        device_class: GpuDeviceClass::DumbOnly,
        presentation_tier: Some("cpu-fallback".to_owned()),
        explicit_sync: false,
        connected_outputs: Vec::new(),
    };
    assert!(select_secondary_gpu(&[igpu(), dumb_only]).is_none());
}

#[test]
fn select_secondary_gpu_skips_integrated_and_virtual_when_dgpu_is_primary() {
    let primary_dgpu = GpuSummary {
        role: GpuRole::PrimaryRender,
        presentation_tier: Some("local".to_owned()),
        ..amd_dgpu()
    };
    let dormant_igpu = GpuSummary {
        role: GpuRole::Dormant,
        presentation_tier: None,
        connected_outputs: Vec::new(),
        ..igpu()
    };
    let secondary_virtual = GpuSummary {
        card_path: "/dev/dri/card2".to_owned(),
        render_path: Some("/dev/dri/renderD130".to_owned()),
        pci_bus_id: Some("0000:05:00.0".to_owned()),
        driver: "virtio_gpu".to_owned(),
        adapter_name: None,
        role: GpuRole::SecondaryDisplay,
        device_class: GpuDeviceClass::Virtual,
        presentation_tier: Some("zero-copy".to_owned()),
        explicit_sync: true,
        connected_outputs: vec!["Virtual-1".to_owned()],
    };
    assert!(select_secondary_gpu(&[primary_dgpu.clone(), dormant_igpu.clone()]).is_none());
    assert!(select_secondary_gpu(&[primary_dgpu, dormant_igpu, secondary_virtual]).is_none());

    let unknown_legacy = GpuSummary {
        card_path: "/dev/dri/card3".to_owned(),
        render_path: Some("/dev/dri/renderD131".to_owned()),
        pci_bus_id: Some("0000:06:00.0".to_owned()),
        driver: "amdgpu".to_owned(),
        adapter_name: None,
        role: GpuRole::SecondaryDisplay,
        device_class: GpuDeviceClass::Unknown,
        presentation_tier: Some("zero-copy".to_owned()),
        explicit_sync: true,
        connected_outputs: vec!["DP-2".to_owned()],
    };
    let gpus = [igpu(), unknown_legacy, nvidia_dgpu(GpuRole::Dormant)];
    let chosen = select_secondary_gpu(&gpus).expect("discrete should be selected");
    assert_eq!(chosen.device_class, GpuDeviceClass::Discrete);
}
