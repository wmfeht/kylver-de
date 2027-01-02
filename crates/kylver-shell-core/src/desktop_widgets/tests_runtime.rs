// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_core::Rect;
use kylver_luau::ManifestSource;
use kylver_luau::desktop::{
    DesktopClock, DesktopContext, DesktopModuleBundle, DesktopThemeSnapshot, HitRect,
    InteractiveKind,
};
use kylver_protocol::desktop_widgets::{DesktopCapabilities, FEATURE_RETAINED_PAINTS};
use tempfile::TempDir;

use super::*;

fn sample_output(identity: &str, primary: bool, mirror_source: Option<&str>) -> LogicalOutput {
    LogicalOutput {
        identity: identity.to_owned(),
        connector: identity.to_owned(),
        is_primary: primary,
        mirror_source: mirror_source.map(str::to_owned),
        usable_rect: Rect::new(0.0, 0.0, 1920.0, 1080.0),
        active_workspace: "1".to_owned(),
    }
}

fn sample_context() -> DesktopContext {
    DesktopContext {
        clock: DesktopClock {
            unix_s: 1_798_828_976,
            time: "18:42".to_owned(),
            weekday: "Friday".to_owned(),
            date: "1 Jan".to_owned(),
            timezone: Some("UTC".to_owned()),
        },
        theme: DesktopThemeSnapshot::from_snapshot(
            &kylver_tokens::ThemeStore::default().snapshot(),
        ),
        settings: BTreeMap::new(),
        bounds: [0.0, 0.0, 320.0, 320.0],
        scale: 1.0,
        locale: "en-US".to_owned(),
        permissions: BTreeMap::new(),
        snapshots: BTreeMap::new(),
    }
}

#[test]
fn input_region_returns_empty_vector_when_non_interactive_or_hidden() {
    let hits = vec![HitRect {
        key: "btn".to_owned(),
        kind: InteractiveKind::Button,
        box_rect: [10.0, 10.0, 100.0, 40.0],
        disabled: false,
        on_activate: None,
        on_change: None,
    }];
    let base = WidgetInputContext {
        bounds: Rect::new(100.0, 100.0, 200.0, 200.0),
        scene_size: (200.0, 200.0),
        opacity: 1.0,
        interactive: true,
        visible: true,
        locked: false,
        editing: false,
        fading_out: false,
    };
    let active = compute_widget_hit_rects(base, &hits);
    assert_eq!(active.len(), 1);
    assert_eq!(to_protocol_input_region(&active), vec![(110, 110, 100, 40)]);

    for blocked in [
        WidgetInputContext {
            interactive: false,
            ..base
        },
        WidgetInputContext {
            visible: false,
            ..base
        },
        WidgetInputContext {
            locked: true,
            ..base
        },
        WidgetInputContext {
            editing: true,
            ..base
        },
        WidgetInputContext {
            fading_out: true,
            ..base
        },
        WidgetInputContext {
            opacity: 0.0,
            ..base
        },
    ] {
        assert!(compute_widget_hit_rects(blocked, &hits).is_empty());
        assert!(to_protocol_input_region(&[]).is_empty());
    }
}

#[test]
fn discovery_separates_desktop_packages_and_user_overrides_bundled() {
    let root = TempDir::new().expect("tempdir");
    let bundled = root.path().join("bundled");
    let user = root.path().join("user");
    std::fs::create_dir_all(bundled.join("tide")).expect("mkdir");
    std::fs::create_dir_all(bundled.join("legacy-bar")).expect("mkdir");
    std::fs::create_dir_all(user.join("tide")).expect("mkdir");

    let desktop_manifest = |ver: &str| {
        format!(
            r#"
id = "local.tide"
name = "Tide"
version = "{ver}"
entry = "init.luau"
kinds = ["desktop"]
capabilities = ["ui"]

[desktop]
api = 1
preferred_size = [200, 200]
min_size = [100, 100]
"#
        )
    };
    std::fs::write(
        bundled.join("tide/manifest.toml"),
        desktop_manifest("1.0.0"),
    )
    .expect("write bundled tide manifest");
    std::fs::write(bundled.join("tide/init.luau"), "return {}").expect("write bundled tide init");
    std::fs::write(
        bundled.join("legacy-bar/manifest.toml"),
        "id = \"legacy.bar\"\nname = \"Bar\"\nversion = \"1.0.0\"\nentry = \"init.luau\"\nkinds = [\"bar\"]\n",
    )
    .expect("write legacy bar manifest");
    std::fs::write(user.join("tide/manifest.toml"), desktop_manifest("2.0.0"))
        .expect("write user tide manifest");
    std::fs::write(user.join("tide/init.luau"), "return { version = 2 }")
        .expect("write user tide init");

    let catalog = discover_desktop_packages(Some(&bundled), Some(&user));
    assert_eq!(catalog.packages.len(), 1);
    let tide = catalog.packages.get("local.tide").expect("tide discovered");
    assert_eq!(tide.source, ManifestSource::User);
    assert!(tide.overrides_bundled);
    assert_eq!(tide.manifest.version, "2.0.0");
    assert!(is_desktop_manifest_dir(&bundled.join("tide")));
    assert!(!is_desktop_manifest_dir(&bundled.join("legacy-bar")));
}

fn empty_coordinator() -> DesktopWidgetCoordinator {
    DesktopWidgetCoordinator::new(
        false,
        DesktopWidgetsConfig::default(),
        String::new(),
        CoordinatorPaths {
            config_path: None,
            grants_path: None,
            bundled_dir: None,
            user_dir: None,
        },
    )
}

#[test]
fn coordinator_zero_cost_and_capability_negotiation() {
    let disabled = DesktopWidgetCoordinator::disabled();
    assert!(disabled.is_zero_cost());
    assert_eq!(disabled.plane_mode(), DesktopPlaneMode::Disabled);

    let mut coord = empty_coordinator();
    assert!(coord.is_zero_cost());
    coord.negotiate_capabilities(Some(DesktopCapabilities {
        feature_bits: FEATURE_RETAINED_PAINTS,
        max_widgets: 16,
        max_meshes: 8,
        max_tracks: 64,
        max_payload_bytes: 65_536,
    }));
    assert!(matches!(
        coord.plane_mode(),
        DesktopPlaneMode::Accelerated(_)
    ));
}

#[test]
fn coordinator_quarantine_focus_swap_and_commands() {
    let mut coord = empty_coordinator();
    assert!(!coord.record_instance_fault("w1", "e1", 1_000));
    assert!(!coord.record_instance_fault("w1", "e2", 5_000));
    assert!(coord.record_instance_fault("w1", "e3", 10_000));
    assert_eq!(
        coord
            .health_record("w1")
            .expect("quarantined health record")
            .status
            .as_str(),
        "quarantined"
    );
    assert!(coord.retry_placement("w1"));
    assert_eq!(
        coord
            .health_record("w1")
            .expect("retried health record")
            .status
            .as_str(),
        "healthy"
    );
    coord.update_outputs(vec![sample_output("DP-1", true, None)]);
    let _ = coord.enter_focus("DP-1", Some("launcher".to_owned()));
    assert_eq!(
        coord.exit_focus_restore_prior().as_deref(),
        Some("launcher")
    );
    let list = coord
        .handle_control_command(ControlCommand {
            target: "desktop-widgets",
            action: "list",
            args: &[],
            now_ms: 1_000,
            peer_authenticated: true,
        })
        .expect("list");
    assert_eq!(list["enabled"], false);
    let src = "return { init = function() return {}, {} end, subscriptions = function() return {} end, update = function(m) return m, {} end, view = function() return { kind = \"scene\", key = \"root\", box = { 0, 0, 100, 100 }, children = {} } end }";
    let bundle = DesktopModuleBundle::compile_from_source("local.test", src).expect("compile");
    assert_eq!(
        coord.swap_candidate_generation(
            SwapCandidate {
                placement_id: "missing",
                bundle,
                new_source: ManifestSource::Bundled,
                new_package_digest: "abc",
                new_permissions_fingerprint: "none",
            },
            sample_context(),
            2_000,
        ),
        SwapOutcome::MissingInstance
    );
}
