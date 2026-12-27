// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::{CompositorSnapshot, GpuDeviceClass, GpuRole, GpuSummary};
use kylver_services::KylverCompositorSnapshot;
use kylver_services::launcher::{AppBadge, DesktopApp};

use super::launch::resolve_app_offload_env;
use super::*;

fn gpu_snapshot_with(gpus: Vec<GpuSummary>) -> ShellSnapshot {
    let mut snap = ServiceHub::offline().snapshot();
    snap.compositor = KylverCompositorSnapshot::from_protocol(CompositorSnapshot {
        gpus,
        ..CompositorSnapshot::default()
    });
    snap
}

fn sample_igpu_and_dgpu() -> Vec<GpuSummary> {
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
            adapter_name: Some("NVIDIA GeForce RTX 4060".to_owned()),
            role: GpuRole::Dormant,
            device_class: GpuDeviceClass::Discrete,
            presentation_tier: None,
            explicit_sync: false,
            connected_outputs: Vec::new(),
        },
    ]
}

struct TestAppSpec {
    id: &'static str,
    desktop_id: &'static str,
    prefers_non_default_gpu: bool,
}

fn make_desktop_app(spec: TestAppSpec) -> DesktopApp {
    DesktopApp {
        id: spec.id.to_owned(),
        desktop_id: spec.desktop_id.to_owned(),
        name: "Test GPU App".to_owned(),
        generic_name: String::new(),
        comment: String::new(),
        exec: "/usr/bin/true".to_owned(),
        raw_exec: "/usr/bin/true".to_owned(),
        icon_name: String::new(),
        icon_path: None,
        keywords: Vec::new(),
        categories: Vec::new(),
        terminal: false,
        prefers_non_default_gpu: spec.prefers_non_default_gpu,
        startup_wm_class: None,
        badge: AppBadge::None,
        desktop_file: PathBuf::from(format!(
            "/usr/share/applications/{}.desktop",
            spec.desktop_id
        )),
    }
}

#[test]
fn resolve_app_offload_env_covers_apps_menu_tree_and_single_gpu() {
    let gpus = sample_igpu_and_dgpu();
    let mut multi = gpu_snapshot_with(gpus.clone());
    Arc::make_mut(&mut multi.launcher)
        .apps
        .push(make_desktop_app(TestAppSpec {
            id: "apps.blender",
            desktop_id: "org.blender.Blender",
            prefers_non_default_gpu: true,
        }));
    let menu_only = make_desktop_app(TestAppSpec {
        id: "menu.game",
        desktop_id: "org.example.Game",
        prefers_non_default_gpu: true,
    });
    let menu_tree = &mut Arc::make_mut(&mut multi.launcher).menu_tree;
    menu_tree.order.push(menu_only.id.clone());
    menu_tree
        .items
        .insert(menu_only.id.clone(), menu_only.to_menu_item(0));

    let app_env = resolve_app_offload_env(&multi, Some("org.blender.Blender"), false);
    assert!(
        app_env
            .iter()
            .any(|(k, v)| k == "__NV_PRIME_RENDER_OFFLOAD" && v == "1")
    );

    let menu_env = resolve_app_offload_env(&multi, Some("org.example.Game"), false);
    assert!(
        menu_env
            .iter()
            .any(|(k, v)| k == "__NV_PRIME_RENDER_OFFLOAD" && v == "1")
    );

    let menu_by_id_env = resolve_app_offload_env(&multi, Some("menu.game"), false);
    assert!(
        menu_by_id_env
            .iter()
            .any(|(k, v)| k == "__NV_PRIME_RENDER_OFFLOAD" && v == "1")
    );

    let explicit_env = resolve_app_offload_env(&multi, None, true);
    assert!(
        explicit_env
            .iter()
            .any(|(k, v)| k == "__NV_PRIME_RENDER_OFFLOAD" && v == "1")
    );

    assert!(resolve_app_offload_env(&multi, Some("org.example.Unknown"), false).is_empty());

    let mut single = gpu_snapshot_with(vec![gpus[0].clone()]);
    Arc::make_mut(&mut single.launcher)
        .apps
        .push(make_desktop_app(TestAppSpec {
            id: "apps.blender",
            desktop_id: "org.blender.Blender",
            prefers_non_default_gpu: true,
        }));
    assert!(resolve_app_offload_env(&single, Some("org.blender.Blender"), false).is_empty());
    assert!(resolve_app_offload_env(&single, None, true).is_empty());
}
