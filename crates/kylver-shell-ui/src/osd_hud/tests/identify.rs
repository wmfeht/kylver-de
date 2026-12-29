// SPDX-License-Identifier: MIT

use std::sync::Arc;

use kylver_kit::look::KylverLook;
use kylver_shell_core::{
    KeyboardMode, OSD_HUD_SURFACE_ID, PanelRole, ShellComponent, ShellDispatcher, SurfaceContext,
};
use kylver_tokens::preset_by_name;
use serde_json::json;

use super::{
    EXIT_ANIMATION_MS, IDENTIFY_DEFAULT_TIMEOUT_MS, OsdAction, OsdHudSurface, OsdIcon, OsdIdentify,
    OsdPayload, OsdState, part, render_elements, sample_snapshot,
};

fn find_text<'a>(elements: &'a [rune::ElementInfo], key: &str) -> Option<&'a str> {
    elements
        .iter()
        .find(|e| e.key.as_deref() == Some(key))
        .and_then(|e| e.text.as_deref())
}

#[test]
fn identify_command_validates_payload_and_clamps_timeout() {
    let mut surface = OsdHudSurface::new_virtual();
    let disp = ShellDispatcher::noop();

    for bad in [
        json!("not-an-object"),
        json!({ "label": "Display 1" }),
        json!({ "output": "", "number": 1 }),
        json!({ "output": "DP-1", "number": 0 }),
        json!({ "output": "DP-1", "number": -2 }),
    ] {
        assert!(
            surface
                .on_command("identify", &[bad.to_string()], &disp)
                .is_err(),
            "expected error for invalid payload {bad}"
        );
    }

    assert!(
        surface
            .on_command(
                "identify",
                &[json!({ "output": "DP-2", "number": 2, "label": "Dell U2723QE", "timeout_ms": 0 }).to_string()],
                &disp,
            )
            .is_ok()
    );
    assert_eq!(surface.state().timeout_ms, IDENTIFY_DEFAULT_TIMEOUT_MS);

    assert!(
        surface
            .on_command(
                "identify",
                &[json!({ "output": "DP-2", "number": 2, "label": "Dell U2723QE", "timeout_ms": 100 }).to_string()],
                &disp,
            )
            .is_ok()
    );
    assert_eq!(surface.state().timeout_ms, 500);

    assert!(
        surface
            .on_command(
                "identify",
                &[json!({ "output": "DP-2", "number": 2, "label": "Dell U2723QE", "timeout_ms": 25_000 }).to_string()],
                &disp,
            )
            .is_ok()
    );
    assert_eq!(surface.state().timeout_ms, 10_000);
}

#[test]
fn identify_surface_targets_output_stays_non_blocking_and_expires() {
    let mut surface = OsdHudSurface::new_virtual();
    let disp = ShellDispatcher::noop();
    assert_eq!(surface.spec().role, PanelRole::Hud);
    assert_eq!(surface.spec().keyboard_mode, KeyboardMode::None);
    assert_eq!(surface.preferred_output_name(), None);

    let res = surface
        .on_command(
            "identify",
            &[json!({
                "output": "DP-2",
                "number": 2,
                "label": "LG Electronics 27GN950",
                "detail": "S/N LG-0042",
                "timeout_ms": 3_000
            })
            .to_string()],
            &disp,
        )
        .expect("identify ok");
    assert_eq!(res["visible"], true);
    assert_eq!(surface.preferred_visibility(), Some(true));
    assert_eq!(surface.preferred_output_name(), Some("DP-2"));
    assert_eq!(surface.state().icon, OsdIcon::Display);

    let state_json = surface.on_command("state", &[], &disp).expect("state ok");
    assert_eq!(state_json["output"], "DP-2");
    assert_eq!(state_json["identify"]["number"], 2);
    assert_eq!(state_json["identify"]["label"], "LG Electronics 27GN950");
    assert_eq!(state_json["identify"]["detail"], "S/N LG-0042");

    let ctx = SurfaceContext::new(
        OSD_HUD_SURFACE_ID,
        Arc::new(sample_snapshot()),
        None,
        (1920.0, 1080.0),
        1.0,
        true,
    );
    assert_eq!(surface.input_region(&ctx, &[]), Some(Vec::new()));

    // Switching directly from DP-2 to eDP-1 replaces payload and refreshes timeout.
    assert!(!surface.advance_virtual_ms(2_000));
    surface
        .on_command(
            "identify",
            &[json!({
                "output": "eDP-1",
                "number": 1,
                "label": "Built-in display",
                "timeout_ms": 3_000
            })
            .to_string()],
            &disp,
        )
        .expect("switch identify ok");
    assert_eq!(surface.preferred_output_name(), Some("eDP-1"));
    assert_eq!(surface.state().next_deadline_ms(), Some(5_000));

    // Expires server-side even without an explicit clear command.
    assert!(surface.advance_virtual_ms(5_000));
    assert!(surface.state().is_exiting());
    assert_eq!(surface.preferred_output_name(), Some("eDP-1"));
    assert!(surface.advance_virtual_ms(5_000 + EXIT_ANIMATION_MS));
    assert!(!surface.is_visible());
    assert_eq!(surface.state().identify, None);
    assert_eq!(surface.preferred_output_name(), None);
}

#[test]
fn identify_clear_is_immediate_and_does_not_dismiss_volume_osd() {
    let mut surface = OsdHudSurface::new_virtual();
    let disp = ShellDispatcher::noop();

    surface
        .on_command(
            "identify",
            &[json!({
                "output": "DP-1",
                "number": 1,
                "label": "Studio Display"
            })
            .to_string()],
            &disp,
        )
        .expect("identify ok");
    assert!(surface.is_visible());

    surface
        .on_command("identify-clear", &[], &disp)
        .expect("identify-clear ok");
    assert!(!surface.is_visible());
    assert_eq!(surface.state().identify, None);
    assert_eq!(surface.preferred_output_name(), None);

    // Unrelated active volume OSD must survive identify-clear.
    surface
        .on_command(
            "volume",
            &[json!({ "percent": 60, "label": "Volume" }).to_string()],
            &disp,
        )
        .expect("volume ok");
    assert!(surface.is_visible());
    surface
        .on_command("identify-clear", &[], &disp)
        .expect("identify-clear noop ok");
    assert!(surface.is_visible());
    assert_eq!(surface.state().percent, 60);
    assert_eq!(surface.state().identify, None);
}

#[test]
fn normal_osd_replaces_active_identify_and_unpins_output() {
    let mut state = OsdState::new();
    let _ = state.reduce(OsdAction::Identify {
        identify: OsdIdentify {
            number: 2,
            label: "External".to_owned(),
            output: "DP-2".to_owned(),
            detail: None,
        },
        timeout_ms: Some(4_000),
        now_ms: 0,
    });
    assert_eq!(state.output.as_deref(), Some("DP-2"));
    assert!(state.identify.is_some());

    let _ = state.reduce(OsdAction::Show {
        payload: OsdPayload::from_json(&json!({ "label": "Volume", "percent": 50 })),
        default_icon: Some("volume"),
        now_ms: 100,
    });
    assert_eq!(state.identify, None);
    assert_eq!(state.output, None);
    assert_eq!(state.icon, OsdIcon::Volume);
    assert_eq!(state.percent, 50);
}

#[test]
fn identify_card_renders_number_label_and_output_across_themes_and_roundness() {
    let mut state = OsdState::new();
    let _ = state.reduce(OsdAction::SetReduceMotion(true));
    let _ = state.reduce(OsdAction::Identify {
        identify: OsdIdentify {
            number: 2,
            label: "LG Electronics 27GN950".to_owned(),
            output: "DP-1".to_owned(),
            detail: Some("S/N LG-0042".to_owned()),
        },
        timeout_ms: Some(4_000),
        now_ms: 0,
    });

    for preset in ["kylver", "kylver-light"] {
        for roundness in [0.0_f32, 0.6, 1.0] {
            let mut tokens = preset_by_name(preset).expect("preset");
            tokens.roundness = roundness;
            let look = KylverLook::from_tokens(&tokens);
            let elements = render_elements(&state, (1920.0, 1080.0), &look);
            let pill = part(&elements, "pill");
            assert!(pill[2] > 180.0 && pill[3] > 60.0, "{preset}@{roundness}");
            assert_eq!(
                find_text(&elements, "osd-label"),
                Some("LG Electronics 27GN950")
            );
            assert_eq!(
                find_text(&elements, "osd-identify-output"),
                Some("DP-1 \u{00B7} S/N LG-0042")
            );
            assert!(
                elements.iter().any(|e| e.text.as_deref() == Some("2")),
                "number badge must render exact display number"
            );
            let cx = pill[0] + pill[2] * 0.5;
            let cy = pill[1] + pill[3] * 0.5;
            assert!(
                (cx - 960.0).abs() < 2.0 && (cy - 540.0).abs() < 2.0,
                "identify card should center on viewport: ({cx}, {cy})"
            );
        }
    }
}
