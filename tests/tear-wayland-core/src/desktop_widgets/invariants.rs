// SPDX-License-Identifier: MIT

use kylver_compositor::shell_protocol::{
    DEFAULT_DESKTOP_FRAME_SAMPLE_CAP_HZ, default_desktop_capabilities,
};
use kylver_protocol::wayland::server::kylver_shell_manager_v1::{
    Edge, KeyboardInteractivity, PanelLayer, PanelRole,
};
use tear_host::Failure;

use super::client::{ConnectedDesktopClient, TrackedDesktopPanel};
use super::{DesktopWidgetsApp, InputRegionMode};

pub fn check_invariants(app: &DesktopWidgetsApp) -> Result<(), Failure> {
    if let Some(ref f) = app.recorded_failure {
        return Err(f.clone());
    }
    if let Some(ref err) = app.protocol_error {
        return Err(Failure::assert(
            "desktop-protocol-error",
            format!("unexpected Wayland protocol error: {err}"),
        ));
    }
    check_disconnect_teardown(app)?;
    check_version_negotiation(app)?;
    check_locked_commit_side_effects(app)?;
    check_desktop_panels(app)?;
    if app.state.shell.any_wants_next_frame() {
        return Err(Failure::assert(
            "desktop-no-wants-next-frame",
            "desktop widget suite never sets wants_next_frame",
        ));
    }
    Ok(())
}

fn check_disconnect_teardown(app: &DesktopWidgetsApp) -> Result<(), Failure> {
    if app.shell.is_some() {
        return Ok(());
    }
    let remaining = app.state.shell.panels().count();
    if remaining != 0 {
        return Err(Failure::assert(
            "desktop-disconnect-teardown",
            format!("shell disconnected with {remaining} panels still mounted"),
        ));
    }
    Ok(())
}

fn check_version_negotiation(app: &DesktopWidgetsApp) -> Result<(), Failure> {
    let Some(shell) = app.shell.as_ref() else {
        return Ok(());
    };
    if shell.data.bind_version < 22 {
        if !shell.data.capabilities.is_empty() {
            return Err(Failure::assert(
                "v21-no-desktop-caps",
                "v21 client must not receive desktop_capabilities",
            ));
        }
        return Ok(());
    }
    let expected = default_desktop_capabilities();
    if shell.data.capabilities.as_slice() != [expected] {
        return Err(Failure::assert(
            "v22-emits-exact-desktop-caps",
            format!(
                "v22 client expected [{expected:?}], got {:?}",
                shell.data.capabilities
            ),
        ));
    }
    Ok(())
}

fn check_locked_commit_side_effects(app: &DesktopWidgetsApp) -> Result<(), Failure> {
    if app.expect_no_redraw_after_locked_commit && app.state.needs_redraw {
        return Err(Failure::assert(
            "locked-commit-no-redraw",
            "commit while locked must not set needs_redraw",
        ));
    }
    if let Some((tag, expected_len)) = app.expected_presented_unchanged
        && let Some(shell) = app.shell.as_ref()
    {
        let actual_len = shell
            .data
            .panels
            .get(&tag)
            .map_or(0, |ev| ev.presented.len());
        if actual_len != expected_len {
            return Err(Failure::assert(
                "locked-commit-no-presented",
                format!("locked commit emitted desktop_presented: {expected_len} -> {actual_len}"),
            ));
        }
    }
    Ok(())
}

fn check_desktop_panels(app: &DesktopWidgetsApp) -> Result<(), Failure> {
    let Some(shell) = app.shell.as_ref() else {
        return Ok(());
    };
    for tracked in &shell.panels {
        if !tracked.is_desktop_role {
            check_rejected_count(shell, tracked)?;
            continue;
        }
        check_single_desktop_panel(app, shell, tracked)?;
    }
    Ok(())
}

fn check_rejected_count(
    shell: &ConnectedDesktopClient,
    tracked: &TrackedDesktopPanel,
) -> Result<(), Failure> {
    let got = shell
        .data
        .panels
        .get(&tracked.tag)
        .map_or(0, |ev| ev.rejected.len());
    if got != tracked.expected_rejected {
        return Err(Failure::assert(
            "desktop-rejected-count",
            format!(
                "panel {} expected {} desktop_rejected events, got {got}",
                tracked.panel_key, tracked.expected_rejected
            ),
        ));
    }
    Ok(())
}

fn check_single_desktop_panel(
    app: &DesktopWidgetsApp,
    shell: &ConnectedDesktopClient,
    tracked: &TrackedDesktopPanel,
) -> Result<(), Failure> {
    check_rejected_count(shell, tracked)?;
    let Some(rec) = app
        .state
        .shell
        .panels()
        .find(|p| p.panel_key == tracked.panel_key)
    else {
        return Err(Failure::assert(
            "desktop-panel-present",
            format!("missing server record for {}", tracked.panel_key),
        ));
    };
    check_desktop_role_and_policy(rec)?;
    check_desktop_state(app, tracked, rec)?;
    check_click_through(app, tracked)
}

fn check_desktop_role_and_policy(
    rec: &kylver_compositor::shell_protocol::ShellPanelRecord,
) -> Result<(), Failure> {
    if rec.role != PanelRole::Desktop || rec.layer != PanelLayer::Bottom {
        return Err(Failure::assert(
            "desktop-forced-bottom-layer",
            format!(
                "expected Desktop/Bottom, got {:?}/{:?}",
                rec.role, rec.layer
            ),
        ));
    }
    if rec.exclusive_size != 0 || rec.exclusive_edge != Edge::None {
        return Err(Failure::assert(
            "desktop-zero-exclusive-zone",
            format!(
                "desktop panel reserved exclusive zone {:?} {}",
                rec.exclusive_edge, rec.exclusive_size
            ),
        ));
    }
    if rec.keyboard_interactivity != KeyboardInteractivity::None {
        return Err(Failure::assert(
            "desktop-no-keyboard",
            format!(
                "expected KeyboardInteractivity::None, got {:?}",
                rec.keyboard_interactivity
            ),
        ));
    }
    if rec.last_glass != kylver_protocol::shm_ring::PanelGlassSpec::default() {
        return Err(Failure::assert(
            "desktop-no-implicit-glass",
            format!("desktop panel must not carry glass: {:?}", rec.last_glass),
        ));
    }
    Ok(())
}

fn check_desktop_state(
    app: &DesktopWidgetsApp,
    tracked: &TrackedDesktopPanel,
    rec: &kylver_compositor::shell_protocol::ShellPanelRecord,
) -> Result<(), Failure> {
    let Some(desktop) = rec.desktop.as_ref() else {
        return Err(Failure::assert(
            "desktop-state-missing",
            "missing DesktopPanelState",
        ));
    };
    check_pending_flags(desktop, tracked)?;
    check_frame_sub_cap(desktop)?;
    if app.state.core.is_locked() {
        check_locked_state(app, desktop, tracked)
    } else {
        check_retained_matches_model(desktop, tracked)
    }
}

fn check_pending_flags(
    desktop: &kylver_compositor::shell_protocol::DesktopPanelState,
    tracked: &TrackedDesktopPanel,
) -> Result<(), Failure> {
    if tracked.expect_atlas_resync && !desktop.atlas_resync_pending {
        return Err(Failure::assert(
            "atlas-resync-preserved",
            "atlas_resync_pending must be set on ring attach and preserved through commit_scene",
        ));
    }
    if tracked.expect_clear_backing && !desktop.clear_backing_pending {
        return Err(Failure::assert(
            "clear-backing-pending",
            "clear_backing_pending must be set by clear_for_lock",
        ));
    }
    Ok(())
}

fn check_frame_sub_cap(
    desktop: &kylver_compositor::shell_protocol::DesktopPanelState,
) -> Result<(), Failure> {
    if let Some(sub) = desktop.frame_subscription
        && sub.max_hz > DEFAULT_DESKTOP_FRAME_SAMPLE_CAP_HZ
    {
        return Err(Failure::assert(
            "frame-sub-capped-30hz",
            format!("frame subscription exceeded cap: {} Hz", sub.max_hz),
        ));
    }
    Ok(())
}

fn has_active_locked_leak(
    desktop: &kylver_compositor::shell_protocol::DesktopPanelState,
    allow_needs_render: bool,
) -> bool {
    let needs_render_leak = !allow_needs_render && desktop.needs_render;
    desktop.frame_subscription.is_some() || desktop.has_private_widgets() || needs_render_leak
}

fn has_stale_dedup_keys(desktop: &kylver_compositor::shell_protocol::DesktopPanelState) -> bool {
    desktop.last_presented_scene_seq.is_some()
        || desktop.last_emitted_completed_mask != 0
        || desktop.last_visibility_key.is_some()
}

fn check_locked_state(
    app: &DesktopWidgetsApp,
    desktop: &kylver_compositor::shell_protocol::DesktopPanelState,
    tracked: &TrackedDesktopPanel,
) -> Result<(), Failure> {
    if !tracked.in_flight.is_empty() {
        return Err(Failure::assert(
            "lock-acks-pending-commits",
            format!(
                "clear_sensitive_desktop_buffers_for_lock dropped pending commit(s) without frame_done: {:?}",
                tracked.in_flight
            ),
        ));
    }
    if has_active_locked_leak(desktop, app.skip_needs_render_check_locked) {
        return Err(Failure::assert(
            "lock-scrubbing-invariant",
            "desktop panel retained sensitive/active state while locked",
        ));
    }
    if app.expect_cleared_dedup_keys && has_stale_dedup_keys(desktop) {
        return Err(Failure::assert(
            "lock-scrubbing-dedup-reset",
            "clear_for_lock did not reset dedup keys",
        ));
    }
    Ok(())
}

fn check_retained_matches_model(
    desktop: &kylver_compositor::shell_protocol::DesktopPanelState,
    tracked: &TrackedDesktopPanel,
) -> Result<(), Failure> {
    // clear_sensitive_for_lock empties widgets/meshes while leaving the RetainedDesktopPlane wrapper.
    let actual = desktop.retained.as_ref().and_then(|p| {
        (!p.widgets().is_empty()).then(|| {
            (
                p.header().scene_seq,
                p.header().generation,
                p.has_private_widgets(),
            )
        })
    });
    if actual != tracked.last_valid_scene {
        return Err(Failure::assert(
            "atomic-retained-scene",
            format!(
                "retained {actual:?} != expected {:?}",
                tracked.last_valid_scene
            ),
        ));
    }
    Ok(())
}

fn check_click_through(
    app: &DesktopWidgetsApp,
    tracked: &TrackedDesktopPanel,
) -> Result<(), Failure> {
    let Some(rec) = app
        .state
        .shell
        .panels()
        .find(|p| p.panel_key == tracked.panel_key)
    else {
        return Ok(());
    };
    let attrs_click_through = smithay::wayland::compositor::with_states(&rec.surface, |states| {
        let mut attrs = states
            .cached_state
            .get::<smithay::wayland::compositor::SurfaceAttributes>();
        let region = attrs.current().input_region.as_ref();
        match tracked.input_region {
            InputRegionMode::Null => region.is_none(),
            InputRegionMode::Empty => region.is_some_and(|r| !r.contains((100, 100))),
            InputRegionMode::SubRect => {
                region.is_some_and(|r| r.contains((100, 100)) && !r.contains((10, 10)))
            }
        }
    });
    if !attrs_click_through {
        return Err(Failure::assert(
            "desktop-input-region-attr",
            format!(
                "surface input_region did not match mode {:?}",
                tracked.input_region
            ),
        ));
    }
    Ok(())
}
