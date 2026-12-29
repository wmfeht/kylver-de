// SPDX-License-Identifier: MIT

use std::sync::Arc;
use std::time::Duration;

use kylver_services::ShellSnapshot;
use kylver_shell_core::{OSD_HUD_SURFACE_ID, ShellComponent, ShellDispatcher, SurfaceContext};
use serde_json::json;

use super::{
    EXIT_ANIMATION_MS, OsdAction, OsdHudSurface, OsdIcon, OsdPayload, OsdState, render_elements,
    sample_snapshot, sync,
};

#[test]
fn payload_timeout_and_percent_edge_cases_are_sanitized() {
    for raw in [
        json!({ "timeout_ms": -5, "label": "Vol" }),
        json!({ "timeout_ms": "-100", "label": "Vol" }),
        json!({ "timeout_ms": "NaN", "label": "Vol" }),
        json!({ "timeout_ms": "inf", "label": "Vol" }),
        json!({ "duration": -1, "label": "Vol" }),
    ] {
        let payload = OsdPayload::from_json(&raw);
        assert_eq!(payload.timeout_ms, None, "raw={raw}");
        let mut state = OsdState::new();
        let _ = state.reduce(OsdAction::Show {
            payload,
            default_icon: Some("volume"),
            now_ms: 100,
        });
        assert_eq!(
            state.next_deadline_ms(),
            Some(100 + u64::from(state.config.timeout_ms)),
            "raw={raw}"
        );
    }

    let timeout_cases = [
        (json!({ "duration": 0.4, "label": "Vol" }), Some(1)),
        (json!({ "timeout_ms": 0, "label": "Sticky" }), Some(0)),
        (
            json!({ "timeout_ms": 999_999_999, "label": "Huge" }),
            Some(30_000),
        ),
    ];
    for (raw, expected) in timeout_cases {
        assert_eq!(OsdPayload::from_json(&raw).timeout_ms, expected, "{raw}");
    }

    let percent_cases = [
        (json!({ "percent": "NaN" }), None),
        (json!({ "percent": "inf" }), None),
        (json!({ "percent": -20 }), Some(0)),
        (json!({ "percent": 250 }), Some(150)),
        (json!({ "volume": 0.72 }), Some(72)),
        (json!({ "value": 3, "max": 0 }), Some(3)),
        (json!({ "value": 15, "max": 30 }), Some(50)),
    ];
    for (raw, expected) in percent_cases {
        assert_eq!(OsdPayload::from_json(&raw).percent, expected, "{raw}");
    }
}

#[test]
fn unavailable_to_available_rehydration_does_not_emit_osd() {
    let mut state = OsdState::new();
    let mut snap = sample_snapshot();
    sync(&mut state, &snap, 0, true);
    assert!(!state.is_visible());

    snap.monitor.display_backlight.available = false;
    sync(&mut state, &snap, 100, true);
    assert!(!state.is_visible());

    snap.monitor.display_backlight.available = true;
    snap.monitor.display_backlight.percent = 88;
    sync(&mut state, &snap, 200, true);
    assert!(!state.is_visible());

    snap.monitor.display_backlight.percent = 80;
    sync(&mut state, &snap, 300, true);
    assert_eq!(
        (state.is_visible(), state.icon, state.percent),
        (true, OsdIcon::Brightness, 80)
    );
}

#[test]
fn surface_applies_live_osd_config_updates_via_on_context() {
    let mut surface = OsdHudSurface::new_virtual();
    let mut snap = sample_snapshot();
    let mk_ctx = |s: &ShellSnapshot| {
        SurfaceContext::new(
            OSD_HUD_SURFACE_ID,
            Arc::new(s.clone()),
            None,
            (1440.0, 900.0),
            1.0,
            true,
        )
    };
    surface.on_context(&mk_ctx(&snap));
    assert!(!surface.is_visible());

    snap.config.osd.timeout_ms = 2_400;
    snap.config.osd.bottom_margin = 120;
    snap.config.osd.show_volume = false;
    snap.pipewire.sinks[0].volume_pct = 90;
    surface.on_context(&mk_ctx(&snap));
    assert_eq!(
        (
            surface.is_visible(),
            surface.state().config.timeout_ms,
            surface.state().config.bottom_margin,
        ),
        (false, 2_400, 120)
    );

    snap.monitor.display_backlight.percent = 45;
    surface.on_context(&mk_ctx(&snap));
    assert_eq!(
        (
            surface.is_visible(),
            surface.state().timeout_ms,
            surface.state().next_deadline_ms(),
        ),
        (true, 2_400, Some(2_400))
    );
}

#[test]
fn non_virtual_timer_lifecycle_and_blur_rect_clears_during_exit() {
    let mut surface = OsdHudSurface::new();
    let disp = ShellDispatcher::noop();
    let mut snap = sample_snapshot();
    snap.theme.tokens.motion.animations_enabled = true;
    let ctx = SurfaceContext::new(
        OSD_HUD_SURFACE_ID,
        Arc::new(snap),
        None,
        (1440.0, 900.0),
        1.0,
        true,
    );
    surface.on_context(&ctx);
    assert_eq!(surface.next_deadline(), None);

    let _ = surface
        .on_command(
            "show",
            &[json!({ "icon": "volume", "percent": 60, "timeout_ms": 200 }).to_string()],
            &disp,
        )
        .expect("show ok");
    let dismiss_at = surface.next_deadline().expect("dismiss deadline");
    let look = crate::look_from_snapshot(&ctx.snapshot);
    let elements = render_elements(surface.state(), (1440.0, 900.0), &look);
    assert!(surface.blur_rect(&ctx, &elements).is_some());

    assert!(surface.on_timer(dismiss_at, &disp));
    assert_eq!(
        (
            surface.state().is_exiting(),
            surface.blur_rect(&ctx, &elements)
        ),
        (true, None)
    );

    let exit_done = surface.next_deadline().expect("exit deadline");
    assert!(exit_done >= dismiss_at + Duration::from_millis(EXIT_ANIMATION_MS));
    assert_eq!(
        (
            surface.on_timer(exit_done, &disp),
            surface.is_visible(),
            surface.next_deadline()
        ),
        (true, false, None)
    );
}
