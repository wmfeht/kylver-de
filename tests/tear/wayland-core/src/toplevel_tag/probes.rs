// SPDX-License-Identifier: MIT

use std::collections::HashSet;
use std::fs;
use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};

use kylver_compositor::state::KylverState;
use kylver_compositor::toplevel_tag::{
    MAX_TOPLEVEL_DESCRIPTION_BYTES, MAX_TOPLEVEL_TAG_BYTES, sanitize_toplevel_description,
    sanitize_toplevel_tag,
};
use kylver_core::rules::{
    DialogSignals, InitialPlacement, PlacementSource, WindowRuleInput,
    resolve_initial_placement_with_source, resolve_placement,
};
use kylver_core::{Action, CloseOverviewMode, ResizeEdges, Size, WindowId};
use smithay::reexports::wayland_server::Display;
use tear_host::Failure;
use tempfile::TempDir;
use wayland_protocols::xdg::shell::client::xdg_toplevel;

use super::client::{
    APP_GLOB, APP_PLAIN, APP_SETTINGS, APP_TAG, ConnectedTagClient, DescPreset, TagPreset,
};
use super::{TagProbeKind, ToplevelTagApp, repo_rules_dir};
use kylver_tear_support::wayland::{create_headless_display, pump_client_once, pump_server_only};

fn pump_pair(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    cli: &mut ConnectedTagClient,
) -> Option<String> {
    let mut err = None;
    for _ in 0..8 {
        let _ = cli.conn.flush();
        pump_server_only(display, state);
        if let Some(e) = pump_client_once(&cli.conn, &mut cli.queue, &mut cli.data)
            && err.is_none()
        {
            err = Some(e);
        }
    }
    err
}

fn pump_two(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    c1: &mut ConnectedTagClient,
    c2: &mut ConnectedTagClient,
) -> Option<String> {
    let mut err = None;
    for _ in 0..8 {
        let _ = c1.conn.flush();
        let _ = c2.conn.flush();
        pump_server_only(display, state);
        for cli in [&mut *c1, &mut *c2] {
            if let Some(e) = pump_client_once(&cli.conn, &mut cli.queue, &mut cli.data)
                && err.is_none()
            {
                err = Some(e);
            }
        }
    }
    err
}

fn newest_window_id(before: &HashSet<WindowId>, state: &KylverState) -> Result<WindowId, Failure> {
    state
        .core
        .window_order()
        .iter()
        .copied()
        .find(|id| !before.contains(id))
        .ok_or_else(|| Failure::assert("probe-new-window", "expected new managed window"))
}

fn connect_probe_client(app: &mut ToplevelTagApp) -> Result<ConnectedTagClient, Failure> {
    let mut cli = ConnectedTagClient::connect_pair(&mut app.display)?;
    if let Some(err) = pump_pair(&mut app.display, &mut app.state, &mut cli) {
        return Err(Failure::assert("probe-connect-err", err));
    }
    if cli.data.tag_global.map(|(_, v)| v) != Some(1) {
        return Err(Failure::assert(
            "probe-global",
            format!("expected v1 global, got {:?}", cli.data.tag_global),
        ));
    }
    Ok(cli)
}

fn assert_no_err(label: &str, err: Option<String>) -> Result<(), Failure> {
    if let Some(e) = err {
        return Err(Failure::assert(
            label,
            format!("unexpected protocol error: {e}"),
        ));
    }
    Ok(())
}

pub fn run_probe(app: &mut ToplevelTagApp, kind: TagProbeKind) -> Result<(), Failure> {
    match kind {
        TagProbeKind::PreCommitAndPostMapTagDescIndependence => probe_tag_desc_independence(app),
        TagProbeKind::ManagerDestroyPreservesMetadataAndRebindWorks => {
            probe_manager_destroy_rebind(app)
        }
        TagProbeKind::PreCommitInitialConfigureRules => probe_pre_commit_rules(app),
        TagProbeKind::PostMapFloatingTransitionsAndInitialSize => probe_post_map_transitions(app),
        TagProbeKind::DescriptionOnlyIsPlacementNoop => probe_description_noop(app),
        TagProbeKind::NoOpTrimmedTagDoesNotChurn => probe_noop_trimmed_tag(app),
        TagProbeKind::ModalDialogGuarded => probe_modal_guarded(app),
        TagProbeKind::UserOverrideAndSessionRestoreGuards => probe_user_and_session_guards(app),
        TagProbeKind::StashedFullscreenMaximizedGuards => probe_mode_guards(app),
        TagProbeKind::SetTagOnDestroyedSurfaceIgnored => probe_destroyed_surface_ignored(app),
        TagProbeKind::RapidRequestBurstBeforeAndAfterCommit => probe_rapid_burst(app),
        TagProbeKind::SetTagThenImmediateDestroyInSameFlush => probe_tag_then_destroy_flush(app),
        TagProbeKind::SandboxedSecurityContextEndToEnd => probe_sandboxed_e2e(app),
        TagProbeKind::SharedTagMultiClientIsolationAndDisconnect => {
            probe_shared_tag_multi_client(app)
        }
        TagProbeKind::InitialMaximizeReconcileOnPendingTag => probe_initial_maximize_reconcile(app),
        TagProbeKind::LockOverviewGrabGuards => probe_lock_overview_grab_guards(),
        TagProbeKind::EndGrabDetachAndFloatingLayoutOverride => {
            probe_end_grab_detach_and_floating_layout_override()
        }
        TagProbeKind::RuleKeyingAndFloatCenteredUpdate => probe_rule_keying_and_centered_update(),
        TagProbeKind::RawSanitizationRejectsBeforeTrimAndBidi => probe_raw_sanitization_and_bidi(),
        TagProbeKind::EmptyPlacementDoesNotShadowRule => probe_empty_placement_does_not_shadow(),
        TagProbeKind::PendingFloatToTiledInitialMaximizeReconcile => {
            probe_pending_float_to_tiled_max_reconcile()
        }
        TagProbeKind::RuleIdNoneForSessionRestoreAndModal => {
            probe_rule_id_none_for_restore_and_modal(app)
        }
    }
}

fn probe_tag_desc_independence(app: &mut ToplevelTagApp) -> Result<(), Failure> {
    let mut cli = connect_probe_client(app)?;
    let before: HashSet<_> = app.state.core.window_order().iter().copied().collect();
    let mut h = cli.create_toplevel(APP_PLAIN, "Indep")?;
    let mgr = cli.data.tag_mgr.clone().expect("tag_mgr");
    mgr.set_toplevel_tag(&h.toplevel, TagPreset::Unicode.raw());
    mgr.set_toplevel_description(&h.toplevel, DescPreset::Unicode.raw());
    h.wl_surface.commit();
    assert_no_err(
        "indep-1",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    let wid = newest_window_id(&before, &app.state)?;
    cli.attach_buffer(&mut h, 640, 480)?;
    assert_no_err(
        "indep-2",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;

    let exp_tag = TagPreset::Unicode.expected();
    let exp_desc = DescPreset::Unicode.expected();
    if app.state.toplevel_tag.window_metadata(wid) != (exp_tag.clone(), exp_desc.clone()) {
        return Err(Failure::assert(
            "indep-precommit",
            "initial tag/desc mismatch",
        ));
    }

    mgr.set_toplevel_description(&h.toplevel, DescPreset::ExactMax1024Utf8.raw());
    assert_no_err(
        "indep-3",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    if app.state.toplevel_tag.window_metadata(wid)
        != (exp_tag.clone(), DescPreset::ExactMax1024Utf8.expected())
    {
        return Err(Failure::assert(
            "indep-desc-clobbered-tag",
            "set_toplevel_description mutated tag",
        ));
    }

    mgr.set_toplevel_tag(&h.toplevel, TagPreset::ExactMax256Utf8.raw());
    assert_no_err(
        "indep-4",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    if app.state.toplevel_tag.window_metadata(wid)
        != (
            TagPreset::ExactMax256Utf8.expected(),
            DescPreset::ExactMax1024Utf8.expected(),
        )
    {
        return Err(Failure::assert(
            "indep-tag-clobbered-desc",
            "set_toplevel_tag mutated description",
        ));
    }

    mgr.set_toplevel_description(&h.toplevel, DescPreset::OverMax1025.raw());
    assert_no_err(
        "indep-5",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    if app.state.toplevel_tag.window_metadata(wid) != (TagPreset::ExactMax256Utf8.expected(), None)
    {
        return Err(Failure::assert(
            "indep-desc-clear",
            "oversized description did not clear only description",
        ));
    }

    mgr.set_toplevel_tag(&h.toplevel, TagPreset::OverMax258Utf8.raw());
    assert_no_err(
        "indep-6",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    if app.state.toplevel_tag.window_metadata(wid) != (None, None) {
        return Err(Failure::assert(
            "indep-tag-clear",
            "oversized utf8 tag did not clear",
        ));
    }
    if kylver_compositor::toplevel_tag::sanitize_toplevel_tag("bad\0tag").is_some() {
        return Err(Failure::assert(
            "indep-nul-tag",
            "sanitize_toplevel_tag accepted NUL byte",
        ));
    }

    h.destroy_all(&mut cli.data);
    assert_no_err(
        "indep-drop",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    Ok(())
}

fn probe_manager_destroy_rebind(app: &mut ToplevelTagApp) -> Result<(), Failure> {
    let mut cli = connect_probe_client(app)?;
    let before: HashSet<_> = app.state.core.window_order().iter().copied().collect();
    let mut h = cli.create_toplevel(APP_PLAIN, "MgrRebind")?;
    let mgr1 = cli.data.tag_mgr.take().expect("tag_mgr");
    mgr1.set_toplevel_tag(&h.toplevel, "pip".to_owned());
    mgr1.set_toplevel_description(&h.toplevel, "Picture in picture".to_owned());
    h.wl_surface.commit();
    assert_no_err(
        "rebind-1",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    let wid = newest_window_id(&before, &app.state)?;
    cli.attach_buffer(&mut h, 420, 260)?;
    mgr1.destroy();
    assert_no_err(
        "rebind-2",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;

    if app.state.toplevel_tag.window_metadata(wid)
        != (
            Some("pip".to_owned()),
            Some("Picture in picture".to_owned()),
        )
    {
        return Err(Failure::assert(
            "rebind-preserved",
            "manager destroy cleared tag or description on live toplevel",
        ));
    }

    let mgr2 = cli.rebind_tag_manager()?;
    mgr2.set_toplevel_description(&h.toplevel, "Updated desc".to_owned());
    assert_no_err(
        "rebind-3",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    if app.state.toplevel_tag.window_metadata(wid)
        != (Some("pip".to_owned()), Some("Updated desc".to_owned()))
    {
        return Err(Failure::assert(
            "rebind-update-desc",
            "rebound manager failed to update description independently",
        ));
    }
    mgr2.set_toplevel_tag(&h.toplevel, "panel".to_owned());
    mgr2.destroy();
    assert_no_err(
        "rebind-4",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    if app.state.toplevel_tag.window_metadata(wid)
        != (Some("panel".to_owned()), Some("Updated desc".to_owned()))
    {
        return Err(Failure::assert(
            "rebind-update-tag",
            "rebound manager failed to update tag independently",
        ));
    }

    h.destroy_all(&mut cli.data);
    assert_no_err(
        "rebind-drop",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    Ok(())
}

fn probe_pre_commit_rules(app: &mut ToplevelTagApp) -> Result<(), Failure> {
    let mut cli = connect_probe_client(app)?;
    let mgr = cli.data.tag_mgr.clone().expect("tag_mgr");

    let cases: [(&str, Option<&str>, bool); 5] = [
        (APP_GLOB, None, true),
        (APP_GLOB, Some("any-tag"), false),
        (APP_TAG, Some("pip"), false),
        (APP_SETTINGS, None, false),
        (APP_SETTINGS, Some("inline"), true),
    ];

    let mut handles = Vec::new();
    for (app_id, tag, expect_tiled) in cases {
        let before: HashSet<_> = app.state.core.window_order().iter().copied().collect();
        let h = cli.create_toplevel(app_id, "PreRule")?;
        if let Some(t) = tag {
            mgr.set_toplevel_tag(&h.toplevel, t.to_owned());
        }
        h.wl_surface.commit();
        assert_no_err(
            "prerule-pump",
            pump_pair(&mut app.display, &mut app.state, &mut cli),
        )?;
        let wid = newest_window_id(&before, &app.state)?;
        let cfg = cli
            .last_configure(&h)
            .ok_or_else(|| Failure::assert("prerule-cfg", "missing initial configure"))?;
        if cfg.is_tiled() != expect_tiled {
            return Err(Failure::assert(
                "prerule-tiled-state",
                format!(
                    "app_id={app_id} tag={tag:?}: initial configure tiled={}, expected {expect_tiled} (states={:?})",
                    cfg.is_tiled(),
                    cfg.states
                ),
            ));
        }
        let floating = app.state.core.window(wid).is_some_and(|w| w.floating);
        if floating == expect_tiled {
            return Err(Failure::assert(
                "prerule-core-float",
                format!(
                    "app_id={app_id} tag={tag:?}: floating={floating}, expected {}",
                    !expect_tiled
                ),
            ));
        }
        if app_id == APP_TAG && tag == Some("pip") {
            let op = app
                .state
                .transparency_rule_match_for_window(wid)
                .and_then(|(_, s)| s.opacity);
            if op != Some(0.65) {
                return Err(Failure::assert(
                    "prerule-specificity",
                    format!("app_id+tag opacity={op:?}, expected Some(0.65)"),
                ));
            }
        }
        handles.push(h);
    }

    for h in handles {
        h.destroy_all(&mut cli.data);
    }
    assert_no_err(
        "prerule-drop",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    Ok(())
}

fn probe_post_map_transitions(app: &mut ToplevelTagApp) -> Result<(), Failure> {
    let mut cli = connect_probe_client(app)?;
    let mgr = cli.data.tag_mgr.clone().expect("tag_mgr");
    let before: HashSet<_> = app.state.core.window_order().iter().copied().collect();
    let mut h = cli.create_toplevel(APP_TAG, "Trans")?;
    h.wl_surface.commit();
    assert_no_err(
        "trans-1",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    let wid = newest_window_id(&before, &app.state)?;
    cli.attach_buffer(&mut h, 640, 420)?;
    assert_no_err(
        "trans-2",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;

    mgr.set_toplevel_tag(&h.toplevel, "panel".to_owned());
    assert_no_err(
        "trans-3",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    let r_panel = app
        .state
        .core
        .window(wid)
        .and_then(|w| w.floating_rect)
        .ok_or_else(|| Failure::assert("trans-panel-rect", "expected floating_rect"))?;
    let insets = kylver_compositor::ssd_input::floating_window_ssd_insets(
        &app.state,
        wid,
        Default::default(),
    );
    let exp_w = 360.0 + insets.left + insets.right;
    let exp_h = 240.0 + insets.top + insets.bottom;
    if (r_panel.width - exp_w).abs() > 2.0 || (r_panel.height - exp_h).abs() > 2.0 {
        return Err(Failure::assert(
            "trans-panel-size",
            format!(
                "panel rect ({}, {}) != ({exp_w}, {exp_h})",
                r_panel.width, r_panel.height
            ),
        ));
    }

    mgr.set_toplevel_tag(&h.toplevel, "pip".to_owned());
    assert_no_err(
        "trans-4",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    let r_pip = app
        .state
        .core
        .window(wid)
        .and_then(|w| w.floating_rect)
        .ok_or_else(|| Failure::assert("trans-pip-rect", "expected floating_rect"))?;
    let exp_pip_w = 520.0 + insets.left + insets.right;
    let exp_pip_h = 300.0 + insets.top + insets.bottom;
    if (r_pip.width - exp_pip_w).abs() > 2.0 || (r_pip.height - exp_pip_h).abs() > 2.0 {
        return Err(Failure::assert(
            "trans-pip-size",
            format!(
                "pip rect ({}, {}) != ({exp_pip_w}, {exp_pip_h})",
                r_pip.width, r_pip.height
            ),
        ));
    }

    mgr.set_toplevel_tag(&h.toplevel, "float-nosize".to_owned());
    assert_no_err(
        "trans-5",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    let r_nosize = app
        .state
        .core
        .window(wid)
        .and_then(|w| w.floating_rect)
        .ok_or_else(|| Failure::assert("trans-nosize-rect", "expected floating_rect"))?;
    let usable = app
        .state
        .core
        .usable_rect_for_output(app.state.core.window(wid).unwrap().output);
    let exp_cx = usable.x + (usable.width - r_pip.width) * 0.5;
    let exp_cy = usable.y + (usable.height - r_pip.height) * 0.5;
    if (r_nosize.width - r_pip.width).abs() > 0.5
        || (r_nosize.height - r_pip.height).abs() > 0.5
        || (r_nosize.x - exp_cx).abs() > 2.0
        || (r_nosize.y - exp_cy).abs() > 2.0
    {
        return Err(Failure::assert(
            "trans-nosize-recenter",
            format!(
                "float-nosize should preserve size and center from pip: {r_pip:?} -> {r_nosize:?} (expected origin ({exp_cx}, {exp_cy}))"
            ),
        ));
    }

    mgr.set_toplevel_tag(&h.toplevel, "tiled".to_owned());
    assert_no_err(
        "trans-6",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    if app.state.core.window(wid).is_some_and(|w| w.floating) {
        return Err(Failure::assert(
            "trans-tiled",
            "expected tiled after tag=tiled",
        ));
    }
    if !cli.last_configure(&h).is_some_and(|c| c.is_tiled()) {
        return Err(Failure::assert(
            "trans-tiled-cfg",
            "expected tiled configure on wire",
        ));
    }

    mgr.set_toplevel_tag(&h.toplevel, String::new());
    assert_no_err(
        "trans-7",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    if !app.state.core.window(wid).is_some_and(|w| w.floating) {
        return Err(Failure::assert(
            "trans-revert",
            "clearing tag did not revert to TagApp default floating rule",
        ));
    }
    if app.state.window_placement_source(wid) != PlacementSource::Rule {
        return Err(Failure::assert(
            "trans-revert-source",
            "expected PlacementSource::Rule after clearing tag",
        ));
    }

    h.destroy_all(&mut cli.data);
    assert_no_err(
        "trans-drop",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    Ok(())
}

fn probe_description_noop(app: &mut ToplevelTagApp) -> Result<(), Failure> {
    let mut cli = connect_probe_client(app)?;
    let mgr = cli.data.tag_mgr.clone().expect("tag_mgr");
    let before: HashSet<_> = app.state.core.window_order().iter().copied().collect();
    let mut h = cli.create_toplevel(APP_PLAIN, "DescNoop")?;
    h.wl_surface.commit();
    assert_no_err(
        "dnoop-1",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    let wid = newest_window_id(&before, &app.state)?;
    cli.attach_buffer(&mut h, 640, 480)?;
    assert_no_err(
        "dnoop-2",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;

    app.state.needs_redraw = false;
    let rev_before = app.state.state_revision;
    let cfg_before = cli.last_configure(&h).map(|c| c.count).unwrap_or(0);
    mgr.set_toplevel_description(&h.toplevel, "Only description".to_owned());
    assert_no_err(
        "dnoop-3",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;

    if app.state.state_revision == rev_before {
        return Err(Failure::assert(
            "dnoop-rev",
            "description update did not bump state_revision",
        ));
    }
    if app.state.needs_redraw {
        return Err(Failure::assert(
            "dnoop-redraw",
            "description-only update set needs_redraw",
        ));
    }
    if cli.last_configure(&h).map(|c| c.count).unwrap_or(0) != cfg_before {
        return Err(Failure::assert(
            "dnoop-cfg",
            "description-only update sent configure",
        ));
    }
    if app.state.core.window(wid).is_some_and(|w| w.floating) {
        return Err(Failure::assert(
            "dnoop-float",
            "description-only update mutated floating",
        ));
    }

    h.destroy_all(&mut cli.data);
    assert_no_err(
        "dnoop-drop",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    Ok(())
}

fn probe_noop_trimmed_tag(app: &mut ToplevelTagApp) -> Result<(), Failure> {
    let mut cli = connect_probe_client(app)?;
    let mgr = cli.data.tag_mgr.clone().expect("tag_mgr");
    let before: HashSet<_> = app.state.core.window_order().iter().copied().collect();
    let mut h = cli.create_toplevel(APP_PLAIN, "NoopTrim")?;
    mgr.set_toplevel_tag(&h.toplevel, "pip".to_owned());
    h.wl_surface.commit();
    assert_no_err(
        "ntrim-1",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    let wid = newest_window_id(&before, &app.state)?;
    cli.attach_buffer(&mut h, 420, 260)?;
    assert_no_err(
        "ntrim-2",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;

    app.state.needs_redraw = false;
    let rev_before = app.state.state_revision;
    let rect_before = app.state.core.window(wid).and_then(|w| w.floating_rect);
    mgr.set_toplevel_tag(&h.toplevel, "  pip  ".to_owned());
    assert_no_err(
        "ntrim-3",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;

    if app.state.state_revision != rev_before || app.state.needs_redraw {
        return Err(Failure::assert(
            "ntrim-churn",
            "equivalent trimmed tag caused churn",
        ));
    }
    if app.state.core.window(wid).and_then(|w| w.floating_rect) != rect_before {
        return Err(Failure::assert(
            "ntrim-rect",
            "equivalent trimmed tag changed rect",
        ));
    }

    h.destroy_all(&mut cli.data);
    assert_no_err(
        "ntrim-drop",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    Ok(())
}

fn probe_modal_guarded(app: &mut ToplevelTagApp) -> Result<(), Failure> {
    let mut cli = connect_probe_client(app)?;
    let mgr = cli.data.tag_mgr.clone().expect("tag_mgr");
    let wm_dialog = cli
        .data
        .wm_dialog
        .clone()
        .ok_or_else(|| Failure::assert("modal-global", "missing xdg_wm_dialog_v1"))?;
    let before: HashSet<_> = app.state.core.window_order().iter().copied().collect();
    let mut h = cli.create_toplevel(APP_PLAIN, "Modal")?;
    let dlg = wm_dialog.get_xdg_dialog(&h.toplevel, &cli.qh, ());
    dlg.set_modal();
    h.dialog = Some(dlg);
    h.wl_surface.commit();
    assert_no_err(
        "modal-1",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    let wid = newest_window_id(&before, &app.state)?;
    cli.attach_buffer(&mut h, 400, 300)?;
    assert_no_err(
        "modal-2",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;

    let rect_before = app.state.core.window(wid).and_then(|w| w.floating_rect);
    mgr.set_toplevel_tag(&h.toplevel, "tiled".to_owned());
    assert_no_err(
        "modal-3",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    if !app.state.core.window(wid).is_some_and(|w| w.floating) {
        return Err(Failure::assert(
            "modal-unfloated",
            "tag=tiled unfloated modal window",
        ));
    }
    if app.state.core.window(wid).and_then(|w| w.floating_rect) != rect_before {
        return Err(Failure::assert(
            "modal-resized",
            "tag change resized modal window",
        ));
    }
    if app.state.toplevel_tag.window_tag(wid) != "tiled" {
        return Err(Failure::assert("modal-tag", "modal window tag not updated"));
    }
    let op = app
        .state
        .transparency_rule_match_for_window(wid)
        .and_then(|(_, s)| s.opacity);
    if op != Some(0.90) {
        return Err(Failure::assert(
            "modal-transparency",
            format!("modal transparency={op:?}"),
        ));
    }

    h.destroy_all(&mut cli.data);
    assert_no_err(
        "modal-drop",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    Ok(())
}

fn probe_user_and_session_guards(app: &mut ToplevelTagApp) -> Result<(), Failure> {
    let mut cli = connect_probe_client(app)?;
    let mgr = cli.data.tag_mgr.clone().expect("tag_mgr");
    let before: HashSet<_> = app.state.core.window_order().iter().copied().collect();
    let mut h = cli.create_toplevel(APP_PLAIN, "Guards")?;
    h.wl_surface.commit();
    assert_no_err(
        "guard-1",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    let wid = newest_window_id(&before, &app.state)?;
    cli.attach_buffer(&mut h, 640, 480)?;
    assert_no_err(
        "guard-2",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;

    let ptr = app
        .state
        .core
        .window(wid)
        .map(|w| (w.desired_pose.rect.x + 20.0, w.desired_pose.rect.y + 10.0))
        .unwrap_or((100.0, 100.0));
    app.state.dispatch(Action::BeginMove {
        window: wid,
        pointer: ptr,
    });
    app.state.dispatch(Action::EndGrab);
    if app.state.window_placement_source(wid) != PlacementSource::Default {
        return Err(Failure::assert(
            "guard-tiled-move",
            "BeginMove on tiled window stamped UserOverride",
        ));
    }

    mgr.set_toplevel_tag(&h.toplevel, "pip".to_owned());
    assert_no_err(
        "guard-3",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    if !app.state.core.window(wid).is_some_and(|w| w.floating) {
        return Err(Failure::assert("guard-pip-float", "expected pip to float"));
    }

    app.state.dispatch(Action::BeginResize {
        window: wid,
        pointer: ptr,
        edges: Some(ResizeEdges::BOTTOM_RIGHT),
    });
    app.state.dispatch(Action::EndGrab);
    if app.state.window_placement_source(wid) != PlacementSource::UserOverride {
        return Err(Failure::assert(
            "guard-resize-override",
            "BeginResize on floating window did not record UserOverride",
        ));
    }
    let rect_after_override = app.state.core.window(wid).and_then(|w| w.floating_rect);
    mgr.set_toplevel_tag(&h.toplevel, "tiled".to_owned());
    assert_no_err(
        "guard-4",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    if !app.state.core.window(wid).is_some_and(|w| w.floating) {
        return Err(Failure::assert(
            "guard-override-clobbered",
            "tag=tiled clobbered UserOverride",
        ));
    }
    if app.state.core.window(wid).and_then(|w| w.floating_rect) != rect_after_override {
        return Err(Failure::assert(
            "guard-override-rect",
            "tag change mutated UserOverride rect",
        ));
    }
    if app.state.toplevel_tag.window_tag(wid) != "tiled" {
        return Err(Failure::assert(
            "guard-override-tag",
            "tag not updated on UserOverride",
        ));
    }

    app.state
        .record_window_placement(wid, PlacementSource::SessionRestore, None);
    app.state.dispatch(Action::ToggleFloating { id: wid });
    if app.state.window_placement_source(wid) != PlacementSource::SessionRestore {
        return Err(Failure::assert(
            "guard-sr-downgraded",
            "ToggleFloating downgraded SessionRestore to UserOverride",
        ));
    }
    let input = WindowRuleInput {
        app_id: APP_PLAIN,
        title: "Guards",
        tag: "pip",
        ..WindowRuleInput::default()
    };
    let rule = resolve_placement(app.state.rules_store.rules(), input);
    let restored = InitialPlacement::Float {
        centered: false,
        center_on_parent: false,
        initial_size: None,
    };
    let (res, src) =
        resolve_initial_placement_with_source(Default::default(), rule, Some(restored));
    if res != restored || src != PlacementSource::SessionRestore {
        return Err(Failure::assert(
            "guard-sr-precedence",
            "SessionRestore lost to tag rule",
        ));
    }

    h.destroy_all(&mut cli.data);
    assert_no_err(
        "guard-drop",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    Ok(())
}

fn probe_mode_guards(app: &mut ToplevelTagApp) -> Result<(), Failure> {
    let mut cli = connect_probe_client(app)?;
    let mgr = cli.data.tag_mgr.clone().expect("tag_mgr");
    let before: HashSet<_> = app.state.core.window_order().iter().copied().collect();
    let mut h = cli.create_toplevel(APP_PLAIN, "Modes")?;
    mgr.set_toplevel_tag(&h.toplevel, "pip".to_owned());
    h.wl_surface.commit();
    assert_no_err(
        "mode-1",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    let wid = newest_window_id(&before, &app.state)?;
    cli.attach_buffer(&mut h, 420, 260)?;
    assert_no_err(
        "mode-2",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;

    app.state.dispatch(Action::SetFullscreen {
        id: wid,
        fullscreen: true,
    });
    let ptr = (400.0, 400.0);
    app.state.dispatch(Action::BeginMove {
        window: wid,
        pointer: ptr,
    });
    app.state.dispatch(Action::EndGrab);
    if app.state.window_placement_source(wid) != PlacementSource::TagRule {
        return Err(Failure::assert(
            "mode-fs-move-override",
            format!(
                "no-op BeginMove while fullscreen overwrote placement_source to {:?}",
                app.state.window_placement_source(wid)
            ),
        ));
    }
    mgr.set_toplevel_tag(&h.toplevel, "tiled".to_owned());
    assert_no_err(
        "mode-3",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    if !app
        .state
        .core
        .window(wid)
        .is_some_and(|w| w.fullscreen && w.floating)
    {
        return Err(Failure::assert(
            "mode-fs-churn",
            "tag change churned fullscreen window",
        ));
    }
    app.state.dispatch(Action::SetFullscreen {
        id: wid,
        fullscreen: false,
    });

    app.state.dispatch(Action::SetMaximized {
        id: wid,
        maximized: true,
    });
    mgr.set_toplevel_tag(&h.toplevel, "panel".to_owned());
    assert_no_err(
        "mode-4",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    if !app.state.core.window(wid).is_some_and(|w| w.maximized) {
        return Err(Failure::assert(
            "mode-max-churn",
            "tag change churned maximized window",
        ));
    }
    app.state.dispatch(Action::SetMaximized {
        id: wid,
        maximized: false,
    });

    app.state.dispatch(Action::StashWindow(wid));
    app.state.dispatch(Action::ToggleFloating { id: wid });
    if app.state.window_placement_source(wid) != PlacementSource::TagRule {
        return Err(Failure::assert(
            "mode-stash-toggle-override",
            format!(
                "no-op ToggleFloating while stashed overwrote placement_source to {:?}",
                app.state.window_placement_source(wid)
            ),
        ));
    }
    mgr.set_toplevel_tag(&h.toplevel, String::new());
    assert_no_err(
        "mode-5",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    if !app
        .state
        .core
        .window(wid)
        .is_some_and(|w| w.stashed && w.floating)
    {
        return Err(Failure::assert(
            "mode-stash-churn",
            "tag change churned stashed window",
        ));
    }
    let target_workspace = app.state.core.window(wid).map(|w| w.workspace).unwrap_or(0);
    app.state.dispatch(Action::UnstashWindow {
        id: wid,
        target_workspace,
    });

    h.destroy_all(&mut cli.data);
    assert_no_err(
        "mode-drop",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    Ok(())
}

fn probe_destroyed_surface_ignored(app: &mut ToplevelTagApp) -> Result<(), Failure> {
    let mut cli = connect_probe_client(app)?;
    let mgr = cli.data.tag_mgr.clone().expect("tag_mgr");
    let count_before = app.state.core.window_order().len();
    let h = cli.create_toplevel(APP_PLAIN, "DeadSurf")?;
    h.wl_surface.destroy();
    assert_no_err(
        "dsurf-1",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    mgr.set_toplevel_tag(&h.toplevel, "pip".to_owned());
    mgr.set_toplevel_description(&h.toplevel, "Should ignore".to_owned());
    assert_no_err(
        "dsurf-2",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    if app.state.core.window_order().len() != count_before {
        return Err(Failure::assert(
            "dsurf-leak",
            "destroyed surface created a window",
        ));
    }
    cli.data.unregister_toplevel_ids(h.xdg_surface_id());
    h.toplevel.destroy();
    h.xdg_surface.destroy();
    assert_no_err(
        "dsurf-3",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    Ok(())
}

fn probe_rapid_burst(app: &mut ToplevelTagApp) -> Result<(), Failure> {
    let mut cli = connect_probe_client(app)?;
    let mgr1 = cli.data.tag_mgr.take().expect("tag_mgr");
    let before: HashSet<_> = app.state.core.window_order().iter().copied().collect();
    let mut h = cli.create_toplevel(APP_PLAIN, "Burst")?;
    for i in 0..8 {
        mgr1.set_toplevel_tag(&h.toplevel, format!("tmp-{i}"));
        mgr1.set_toplevel_description(&h.toplevel, format!("desc-{i}"));
    }
    mgr1.set_toplevel_tag(&h.toplevel, "bad\ttag".to_owned());
    mgr1.set_toplevel_tag(&h.toplevel, "  pip  ".to_owned());
    mgr1.set_toplevel_description(&h.toplevel, "  Final pre-commit  ".to_owned());
    mgr1.destroy();
    let mgr2 = cli.rebind_tag_manager()?;
    h.wl_surface.commit();
    assert_no_err(
        "burst-1",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    let wid = newest_window_id(&before, &app.state)?;
    cli.attach_buffer(&mut h, 420, 260)?;
    for _ in 0..5 {
        mgr2.set_toplevel_tag(&h.toplevel, "panel".to_owned());
        mgr2.set_toplevel_tag(&h.toplevel, "tiled".to_owned());
        mgr2.set_toplevel_description(&h.toplevel, "desc\x7fbad".to_owned());
        mgr2.set_toplevel_description(&h.toplevel, "Settled".to_owned());
    }
    mgr2.destroy();
    assert_no_err(
        "burst-2",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;

    if app.state.toplevel_tag.window_metadata(wid)
        != (Some("tiled".to_owned()), Some("Settled".to_owned()))
    {
        return Err(Failure::assert(
            "burst-final-meta",
            format!(
                "unexpected settled metadata: {:?}",
                app.state.toplevel_tag.window_metadata(wid)
            ),
        ));
    }
    if app.state.core.window(wid).is_some_and(|w| w.floating) {
        return Err(Failure::assert(
            "burst-final-tiled",
            "expected tiled after burst",
        ));
    }

    h.destroy_all(&mut cli.data);
    assert_no_err(
        "burst-drop",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    Ok(())
}

fn probe_tag_then_destroy_flush(app: &mut ToplevelTagApp) -> Result<(), Failure> {
    let mut cli = connect_probe_client(app)?;
    let mgr = cli.data.tag_mgr.clone().expect("tag_mgr");
    let count_before = app.state.core.window_order().len();
    let h = cli.create_toplevel(APP_PLAIN, "Flash")?;
    mgr.set_toplevel_tag(&h.toplevel, "pip".to_owned());
    mgr.set_toplevel_description(&h.toplevel, "Transient".to_owned());
    h.destroy_all(&mut cli.data);
    assert_no_err(
        "flash-pump",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    if app.state.core.window_order().len() != count_before {
        return Err(Failure::assert(
            "flash-leak",
            "destroyed unmapped toplevel stayed in core",
        ));
    }
    Ok(())
}

fn probe_sandboxed_e2e(app: &mut ToplevelTagApp) -> Result<(), Failure> {
    let mut creator = connect_probe_client(app)?;
    let sec_mgr = creator.data.sec_ctx_mgr.clone().ok_or_else(|| {
        Failure::assert("sbx-probe-mgr", "missing wp_security_context_manager_v1")
    })?;
    let sock_path = app
        .tmp
        .path()
        .join(format!("probe-sbx-{}.sock", app.next_listener_seq));
    app.next_listener_seq += 1;
    let listener = UnixListener::bind(&sock_path)
        .map_err(|e| Failure::assert("sbx-probe-bind", format!("{e}")))?;
    let (close_read, close_write) =
        UnixStream::pair().map_err(|e| Failure::assert("sbx-probe-pair", format!("{e}")))?;
    let ctx = sec_mgr.create_listener(listener.as_fd(), close_read.as_fd(), &creator.qh, ());
    ctx.set_sandbox_engine("flatpak".to_owned());
    ctx.set_app_id("org.tear.probe.Sandbox".to_owned());
    ctx.set_instance_id("probe-inst".to_owned());
    ctx.commit();
    ctx.destroy();
    drop(listener);
    drop(close_read);

    let dh = app.display.handle();
    app.sec_host.poll(&mut app.state, &dh);
    assert_no_err(
        "sbx-probe-creator",
        pump_pair(&mut app.display, &mut app.state, &mut creator),
    )?;
    app.sec_host.poll(&mut app.state, &dh);

    let stream = UnixStream::connect(&sock_path)
        .map_err(|e| Failure::assert("sbx-probe-conn", format!("{e}")))?;
    let mut sbx = ConnectedTagClient::connect_stream(stream)?;
    for _ in 0..8 {
        app.sec_host.poll(&mut app.state, &dh);
        let _ = pump_pair(&mut app.display, &mut app.state, &mut sbx);
    }
    if sbx.data.tag_global.map(|(_, v)| v) != Some(1) {
        return Err(Failure::assert(
            "sbx-probe-global",
            format!(
                "sandboxed client did not receive v1 global: {:?}",
                sbx.data.tag_global
            ),
        ));
    }

    let before: HashSet<_> = app.state.core.window_order().iter().copied().collect();
    let mut h = sbx.create_toplevel(APP_PLAIN, "Sandboxed")?;
    let mgr = sbx.data.tag_mgr.clone().expect("sbx tag_mgr");
    mgr.set_toplevel_tag(&h.toplevel, "pip".to_owned());
    mgr.set_toplevel_description(&h.toplevel, "Sandboxed PiP".to_owned());
    h.wl_surface.commit();
    assert_no_err(
        "sbx-probe-1",
        pump_pair(&mut app.display, &mut app.state, &mut sbx),
    )?;
    let wid = newest_window_id(&before, &app.state)?;
    sbx.attach_buffer(&mut h, 420, 260)?;
    assert_no_err(
        "sbx-probe-2",
        pump_pair(&mut app.display, &mut app.state, &mut sbx),
    )?;

    if !app.state.core.window(wid).is_some_and(|w| w.floating) {
        return Err(Failure::assert(
            "sbx-probe-float",
            "sandboxed tag=pip did not float",
        ));
    }
    if app.state.toplevel_tag.window_metadata(wid)
        != (Some("pip".to_owned()), Some("Sandboxed PiP".to_owned()))
    {
        return Err(Failure::assert(
            "sbx-probe-meta",
            "sandboxed tag/desc mismatch",
        ));
    }
    drop(h);
    drop(sbx);
    drop(close_write);
    app.sec_host.poll(&mut app.state, &dh);
    pump_server_only(&mut app.display, &mut app.state);
    if app.state.toplevel_tag.window_metadata(wid) != (None, None) {
        return Err(Failure::assert(
            "sbx-probe-cleanup",
            "sandbox disconnect leaked tag metadata",
        ));
    }
    Ok(())
}

fn probe_shared_tag_multi_client(app: &mut ToplevelTagApp) -> Result<(), Failure> {
    let mut c1 = connect_probe_client(app)?;
    let mut c2 = connect_probe_client(app)?;
    let m1 = c1.data.tag_mgr.clone().expect("m1");
    let m2 = c2.data.tag_mgr.clone().expect("m2");

    let b1: HashSet<_> = app.state.core.window_order().iter().copied().collect();
    let mut h1 = c1.create_toplevel(APP_PLAIN, "Shared1")?;
    m1.set_toplevel_tag(&h1.toplevel, "pip".to_owned());
    m1.set_toplevel_description(&h1.toplevel, "First".to_owned());
    h1.wl_surface.commit();
    assert_no_err(
        "shared-1",
        pump_two(&mut app.display, &mut app.state, &mut c1, &mut c2),
    )?;
    let id1 = newest_window_id(&b1, &app.state)?;
    c1.attach_buffer(&mut h1, 420, 260)?;

    let b2: HashSet<_> = app.state.core.window_order().iter().copied().collect();
    let mut h2 = c2.create_toplevel(APP_PLAIN, "Shared2")?;
    m2.set_toplevel_tag(&h2.toplevel, "pip".to_owned());
    m2.set_toplevel_description(&h2.toplevel, "Second".to_owned());
    h2.wl_surface.commit();
    assert_no_err(
        "shared-2",
        pump_two(&mut app.display, &mut app.state, &mut c1, &mut c2),
    )?;
    let id2 = newest_window_id(&b2, &app.state)?;
    c2.attach_buffer(&mut h2, 420, 260)?;
    assert_no_err(
        "shared-3",
        pump_two(&mut app.display, &mut app.state, &mut c1, &mut c2),
    )?;

    m1.set_toplevel_tag(&h1.toplevel, String::new());
    assert_no_err(
        "shared-4",
        pump_two(&mut app.display, &mut app.state, &mut c1, &mut c2),
    )?;
    if app.state.core.window(id1).is_some_and(|w| w.floating) {
        return Err(Failure::assert(
            "shared-c1-tiled",
            "clearing c1 tag did not tile c1",
        ));
    }
    if !app.state.core.window(id2).is_some_and(|w| w.floating)
        || app.state.toplevel_tag.window_metadata(id2)
            != (Some("pip".to_owned()), Some("Second".to_owned()))
    {
        return Err(Failure::assert(
            "shared-c2-crosstalk",
            "c1 update affected c2",
        ));
    }

    drop(h1);
    drop(c1);
    assert_no_err(
        "shared-5",
        pump_pair(&mut app.display, &mut app.state, &mut c2),
    )?;
    if app.state.toplevel_tag.window_metadata(id1) != (None, None) {
        return Err(Failure::assert(
            "shared-c1-cleanup",
            "disconnecting c1 leaked metadata",
        ));
    }
    if app.state.toplevel_tag.window_metadata(id2)
        != (Some("pip".to_owned()), Some("Second".to_owned()))
    {
        return Err(Failure::assert(
            "shared-c2-survived",
            "disconnecting c1 affected c2",
        ));
    }

    h2.destroy_all(&mut c2.data);
    assert_no_err(
        "shared-drop",
        pump_pair(&mut app.display, &mut app.state, &mut c2),
    )?;
    Ok(())
}

fn probe_initial_maximize_reconcile(app: &mut ToplevelTagApp) -> Result<(), Failure> {
    let mut cli = connect_probe_client(app)?;
    let mgr = cli.data.tag_mgr.clone().expect("tag_mgr");
    let before: HashSet<_> = app.state.core.window_order().iter().copied().collect();
    let h = cli.create_toplevel(APP_PLAIN, "InitMax")?;
    h.toplevel.set_maximized();
    h.wl_surface.commit();
    assert_no_err(
        "imax-1",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    let wid = newest_window_id(&before, &app.state)?;
    if app
        .state
        .core
        .window(wid)
        .is_some_and(|w| w.maximized || w.floating)
    {
        return Err(Failure::assert(
            "imax-tiled",
            "tiled window should ignore initial maximize",
        ));
    }

    mgr.set_toplevel_tag(&h.toplevel, "pip".to_owned());
    assert_no_err(
        "imax-2",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    let win = app
        .state
        .core
        .window(wid)
        .ok_or_else(|| Failure::assert("imax-win", "missing window"))?;
    if !win.floating || !win.maximized {
        return Err(Failure::assert(
            "imax-reconciled",
            format!(
                "pending tag=pip should float and apply deferred client maximize (float={}, max={})",
                win.floating, win.maximized
            ),
        ));
    }
    if !cli
        .last_configure(&h)
        .is_some_and(|c| c.has_state(xdg_toplevel::State::Maximized))
    {
        return Err(Failure::assert(
            "imax-cfg",
            "expected Maximized state in configure after reconcile",
        ));
    }

    h.destroy_all(&mut cli.data);
    assert_no_err(
        "imax-drop",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    Ok(())
}

fn check_cond(label: &str, cond: bool, msg: impl Into<String>) -> Result<(), Failure> {
    if cond {
        Ok(())
    } else {
        Err(Failure::assert(label, msg.into()))
    }
}

fn isolated_tag_env(
    name: &str,
    user_rules: &[(&str, &str)],
    include_system_rules: bool,
) -> Result<
    (
        TempDir,
        Display<KylverState>,
        KylverState,
        ConnectedTagClient,
    ),
    Failure,
> {
    let tmp = TempDir::new().map_err(|e| Failure::assert("tag-tmp", format!("{e}")))?;
    let user_dir = tmp.path().join("user-rules");
    fs::create_dir_all(&user_dir).map_err(|e| Failure::assert("tag-mkdir", format!("{e}")))?;
    for (fname, body) in user_rules {
        fs::write(user_dir.join(fname), body.trim_start())
            .map_err(|e| Failure::assert("tag-write-rule", format!("{fname}: {e}")))?;
    }
    let (mut display, mut state) = create_headless_display(name, Size::new(1600, 900))?;
    let mut dirs = Vec::new();
    if include_system_rules {
        dirs.push(repo_rules_dir());
    }
    dirs.push(user_dir.clone());
    state.reload_rules_from_dirs(dirs, Some(user_dir));
    check_cond(
        "tag-rules-errors",
        state.rules_store.last_errors().is_empty(),
        format!("rule errors: {:?}", state.rules_store.last_errors()),
    )?;
    let mut cli = ConnectedTagClient::connect_pair(&mut display)?;
    assert_no_err(
        "tag-iso-conn",
        pump_pair(&mut display, &mut state, &mut cli),
    )?;
    Ok((tmp, display, state, cli))
}

fn probe_lock_overview_grab_guards() -> Result<(), Failure> {
    let rules = [
        (
            "pip.toml",
            r#"
[rule]
id = "pip"
priority = 0
[match]
tag = { mode = "exact", value = "pip" }
[placement]
floating = true
centered = true
initial_size = [420, 260]
"#,
        ),
        (
            "tiled.toml",
            r#"
[rule]
id = "tiled"
priority = 0
[match]
tag = { mode = "exact", value = "tiled" }
[placement]
floating = false
"#,
        ),
    ];
    let (_tmp, mut display, mut state, mut cli) = isolated_tag_env("tag-guards", &rules, false)?;
    let mgr = cli.data.tag_mgr.clone().expect("tag_mgr");
    let before: HashSet<_> = state.core.window_order().iter().copied().collect();
    let mut h_tiled = cli.create_toplevel(APP_PLAIN, "TiledGuard")?;
    h_tiled.wl_surface.commit();
    assert_no_err("lg-t1", pump_pair(&mut display, &mut state, &mut cli))?;
    let wid_tiled = newest_window_id(&before, &state)?;
    cli.attach_buffer(&mut h_tiled, 640, 480)?;
    assert_no_err("lg-t2", pump_pair(&mut display, &mut state, &mut cli))?;

    let before2: HashSet<_> = state.core.window_order().iter().copied().collect();
    let mut h_float = cli.create_toplevel(APP_PLAIN, "FloatGuard")?;
    mgr.set_toplevel_tag(&h_float.toplevel, "pip".to_owned());
    h_float.wl_surface.commit();
    assert_no_err("lg-f1", pump_pair(&mut display, &mut state, &mut cli))?;
    let wid_float = newest_window_id(&before2, &state)?;
    cli.attach_buffer(&mut h_float, 420, 260)?;
    assert_no_err("lg-f2", pump_pair(&mut display, &mut state, &mut cli))?;

    state.dispatch(Action::LockSession);
    mgr.set_toplevel_tag(&h_tiled.toplevel, "pip".to_owned());
    mgr.set_toplevel_tag(&h_float.toplevel, "tiled".to_owned());
    assert_no_err("lg-locked", pump_pair(&mut display, &mut state, &mut cli))?;
    check_cond(
        "lg-locked-tiled",
        state.core.window(wid_tiled).is_some_and(|w| !w.floating),
        "locked tag=pip mutated tiled window behind lockscreen",
    )?;
    check_cond(
        "lg-locked-float",
        state.core.window(wid_float).is_some_and(|w| w.floating),
        "locked tag=tiled mutated floating window behind lockscreen",
    )?;
    check_cond(
        "lg-locked-source",
        state.window_placement_source(wid_tiled) == PlacementSource::Default,
        "locked tag update altered placement_source",
    )?;
    state.dispatch(Action::SessionUnlocked);

    state.dispatch(Action::OpenOverview);
    check_cond(
        "lg-ov-active",
        state.core.is_overview_active(),
        "expected overview active",
    )?;
    mgr.set_toplevel_tag(&h_tiled.toplevel, "pip".to_owned());
    mgr.set_toplevel_tag(&h_float.toplevel, "tiled".to_owned());
    assert_no_err("lg-ov", pump_pair(&mut display, &mut state, &mut cli))?;
    check_cond(
        "lg-ov-blocked",
        state.core.window(wid_tiled).is_some_and(|w| !w.floating)
            && state.core.window(wid_float).is_some_and(|w| w.floating),
        "overview tag update must not mutate floating state",
    )?;
    state.dispatch(Action::CloseOverview {
        mode: CloseOverviewMode::Cancel,
    });

    mgr.set_toplevel_tag(&h_tiled.toplevel, String::new());
    mgr.set_toplevel_tag(&h_float.toplevel, "pip".to_owned());
    assert_no_err("lg-reset", pump_pair(&mut display, &mut state, &mut cli))?;
    let frect = state.core.window(wid_float).unwrap().desired_pose.rect;
    state.dispatch(Action::BeginMove {
        window: wid_float,
        pointer: (frect.x + 20.0, frect.y + 10.0),
    });
    check_cond(
        "lg-grabbed",
        state.core.grabbed_window() == Some(wid_float),
        "expected grab on floating window",
    )?;
    mgr.set_toplevel_tag(&h_float.toplevel, "tiled".to_owned());
    assert_no_err("lg-grab-tag", pump_pair(&mut display, &mut state, &mut cli))?;
    check_cond(
        "lg-grab-preserved",
        state.core.grabbed_window() == Some(wid_float)
            && state.core.window(wid_float).is_some_and(|w| w.floating),
        "mid-grab tag update must not abort grab or re-tile window",
    )?;
    state.dispatch(Action::CancelGrab);

    h_tiled.destroy_all(&mut cli.data);
    h_float.destroy_all(&mut cli.data);
    assert_no_err("lg-drop", pump_pair(&mut display, &mut state, &mut cli))?;
    Ok(())
}

fn probe_end_grab_detach_and_floating_layout_override() -> Result<(), Failure> {
    let rules = [
        (
            "tiled.toml",
            r#"
[rule]
id = "tiled"
priority = 0
[match]
tag = { mode = "exact", value = "tiled" }
[placement]
floating = false
"#,
        ),
        (
            "pip.toml",
            r#"
[rule]
id = "pip"
priority = 0
[match]
tag = { mode = "exact", value = "pip" }
[placement]
floating = true
centered = true
initial_size = [420, 260]
"#,
        ),
    ];
    let (_tmp, mut display, mut state, mut cli) = isolated_tag_env("tag-endgrab", &rules, false)?;
    let mgr = cli.data.tag_mgr.clone().expect("tag_mgr");
    let before: HashSet<_> = state.core.window_order().iter().copied().collect();
    let mut h1 = cli.create_toplevel(APP_PLAIN, "SoleTiled")?;
    mgr.set_toplevel_tag(&h1.toplevel, "tiled".to_owned());
    h1.wl_surface.commit();
    assert_no_err("eg-1", pump_pair(&mut display, &mut state, &mut cli))?;
    let wid1 = newest_window_id(&before, &state)?;
    cli.attach_buffer(&mut h1, 640, 480)?;
    assert_no_err("eg-2", pump_pair(&mut display, &mut state, &mut cli))?;
    check_cond(
        "eg-init-source",
        state.window_placement_source(wid1) == PlacementSource::TagRule,
        format!("got {:?}", state.window_placement_source(wid1)),
    )?;

    state.dispatch(Action::BeginMove {
        window: wid1,
        pointer: (200.0, 200.0),
    });
    check_cond(
        "eg-pre-endgrab-no-override",
        state.window_placement_source(wid1) == PlacementSource::TagRule,
        "BeginMove on tiled window must not stamp UserOverride before EndGrab detach",
    )?;
    state.dispatch(Action::UpdateGrab {
        pointer: (240.0, 240.0),
    });
    check_cond(
        "eg-update-still-tiled",
        state.core.window(wid1).is_some_and(|w| !w.floating),
        "sole tiled window expected to detach on EndGrab",
    )?;
    state.dispatch(Action::EndGrab);
    check_cond(
        "eg-endgrab-detached",
        state.core.window(wid1).is_some_and(|w| w.floating)
            && state.window_placement_source(wid1) == PlacementSource::UserOverride,
        format!(
            "EndGrab detach must float and stamp UserOverride (float={:?}, src={:?})",
            state.core.window(wid1).map(|w| w.floating),
            state.window_placement_source(wid1)
        ),
    )?;
    let detached_rect = state.core.window(wid1).and_then(|w| w.floating_rect);
    mgr.set_toplevel_tag(&h1.toplevel, "pip".to_owned());
    mgr.set_toplevel_tag(&h1.toplevel, "tiled".to_owned());
    assert_no_err("eg-post-tag", pump_pair(&mut display, &mut state, &mut cli))?;
    check_cond(
        "eg-no-snap-back",
        state.core.window(wid1).is_some_and(|w| w.floating)
            && state.core.window(wid1).and_then(|w| w.floating_rect) == detached_rect,
        "tag update snapped detached window back",
    )?;

    // Two tiled windows: EndGrab without detach must NOT stamp UserOverride.
    state.dispatch(Action::SwitchWorkspace(2));
    let before_a: HashSet<_> = state.core.window_order().iter().copied().collect();
    let mut ha = cli.create_toplevel(APP_PLAIN, "PairA")?;
    mgr.set_toplevel_tag(&ha.toplevel, "tiled".to_owned());
    ha.wl_surface.commit();
    assert_no_err("eg-pa", pump_pair(&mut display, &mut state, &mut cli))?;
    let wida = newest_window_id(&before_a, &state)?;
    cli.attach_buffer(&mut ha, 400, 300)?;
    let before_b: HashSet<_> = state.core.window_order().iter().copied().collect();
    let mut hb = cli.create_toplevel(APP_PLAIN, "PairB")?;
    hb.wl_surface.commit();
    assert_no_err("eg-pb", pump_pair(&mut display, &mut state, &mut cli))?;
    let _widb = newest_window_id(&before_b, &state)?;
    cli.attach_buffer(&mut hb, 400, 300)?;
    assert_no_err("eg-pair", pump_pair(&mut display, &mut state, &mut cli))?;
    let ra = state.core.window(wida).unwrap().desired_pose.rect;
    state.dispatch(Action::BeginMove {
        window: wida,
        pointer: (ra.x + 20.0, ra.y + 20.0),
    });
    state.dispatch(Action::UpdateGrab {
        pointer: (ra.x + 40.0, ra.y + 40.0),
    });
    state.dispatch(Action::EndGrab);
    check_cond(
        "eg-pair-no-override",
        state.core.window(wida).is_some_and(|w| !w.floating)
            && state.window_placement_source(wida) == PlacementSource::TagRule,
        "non-detaching tiled EndGrab must not stamp UserOverride",
    )?;

    // Floating-layout workspace: win.floating stays false, yet BeginMove & BeginResize stamp UserOverride.
    let mut layouts = state.core.available_layouts().to_vec();
    if !layouts.iter().any(|id| id == "kylver.floating") {
        layouts.push("kylver.floating".to_owned());
    }
    let default_layout = layouts
        .first()
        .cloned()
        .unwrap_or_else(|| "kylver.master".to_owned());
    state.dispatch(Action::SetAvailableLayouts {
        layouts,
        default_layout,
    });
    state.dispatch(Action::SwitchWorkspace(3));
    state.dispatch(Action::SetWorkspaceLayout("kylver.floating".into()));
    check_cond(
        "eg-fws-layout-active",
        state.core.is_workspace_floating_layout(3),
        "expected workspace 3 to use kylver.floating layout",
    )?;
    let before_f1: HashSet<_> = state.core.window_order().iter().copied().collect();
    let mut hf1 = cli.create_toplevel(APP_PLAIN, "FloatWsMove")?;
    mgr.set_toplevel_tag(&hf1.toplevel, "tiled".to_owned());
    hf1.wl_surface.commit();
    assert_no_err("eg-f1", pump_pair(&mut display, &mut state, &mut cli))?;
    let wf1 = newest_window_id(&before_f1, &state)?;
    cli.attach_buffer(&mut hf1, 480, 320)?;
    let before_f2: HashSet<_> = state.core.window_order().iter().copied().collect();
    let mut hf2 = cli.create_toplevel(APP_PLAIN, "FloatWsResize")?;
    mgr.set_toplevel_tag(&hf2.toplevel, "tiled".to_owned());
    hf2.wl_surface.commit();
    assert_no_err("eg-f2", pump_pair(&mut display, &mut state, &mut cli))?;
    let wf2 = newest_window_id(&before_f2, &state)?;
    cli.attach_buffer(&mut hf2, 480, 320)?;
    assert_no_err("eg-fws", pump_pair(&mut display, &mut state, &mut cli))?;
    check_cond(
        "eg-fws-not-explicit-float",
        state.core.window(wf1).is_some_and(|w| !w.floating)
            && state.core.window(wf2).is_some_and(|w| !w.floating),
        "expected win.floating == false on floating-layout workspace",
    )?;
    let rf1 = state.core.window(wf1).unwrap().desired_pose.rect;
    state.dispatch(Action::BeginMove {
        window: wf1,
        pointer: (rf1.x + 20.0, rf1.y + 20.0),
    });
    state.dispatch(Action::EndGrab);
    check_cond(
        "eg-fws-move-override",
        state.window_placement_source(wf1) == PlacementSource::UserOverride,
        format!(
            "floating-layout move did not stamp UserOverride: {:?}",
            state.window_placement_source(wf1)
        ),
    )?;
    let rf2 = state.core.window(wf2).unwrap().desired_pose.rect;
    state.dispatch(Action::BeginResize {
        window: wf2,
        pointer: (rf2.x + rf2.width, rf2.y + rf2.height),
        edges: Some(ResizeEdges::BOTTOM_RIGHT),
    });
    state.dispatch(Action::EndGrab);
    check_cond(
        "eg-fws-resize-override",
        state.window_placement_source(wf2) == PlacementSource::UserOverride,
        format!(
            "floating-layout resize did not stamp UserOverride: {:?}",
            state.window_placement_source(wf2)
        ),
    )?;
    mgr.set_toplevel_tag(&hf1.toplevel, "pip".to_owned());
    assert_no_err("eg-fws-tag", pump_pair(&mut display, &mut state, &mut cli))?;
    check_cond(
        "eg-fws-source-protected",
        state.window_placement_source(wf1) == PlacementSource::UserOverride,
        "tag=pip overwrote floating-layout UserOverride",
    )?;

    for h in [h1, ha, hb, hf1, hf2] {
        h.destroy_all(&mut cli.data);
    }
    assert_no_err("eg-drop", pump_pair(&mut display, &mut state, &mut cli))?;
    Ok(())
}

fn probe_rule_keying_and_centered_update() -> Result<(), Failure> {
    let rules = [
        (
            "shared-a.toml",
            r#"
[rule]
id = "shared-id"
priority = 0
[match]
tag = { mode = "exact", value = "shared-a" }
[placement]
floating = true
centered = true
initial_size = [400, 260]
"#,
        ),
        (
            "shared-b.toml",
            r#"
[rule]
id = "shared-id"
priority = 0
[match]
tag = { mode = "exact", value = "shared-b" }
[placement]
floating = true
centered = false
initial_size = [520, 320]
"#,
        ),
        (
            "nosize-origin.toml",
            r#"
[rule]
id = "shared-id"
priority = 0
[match]
tag = { mode = "exact", value = "nosize-origin" }
[placement]
floating = true
centered = false
"#,
        ),
        (
            "nosize-center.toml",
            r#"
[rule]
id = "shared-id"
priority = 0
[match]
tag = { mode = "exact", value = "nosize-center" }
[placement]
floating = true
centered = true
"#,
        ),
    ];
    let (_tmp, mut display, mut state, mut cli) = isolated_tag_env("tag-keying", &rules, false)?;
    let mgr = cli.data.tag_mgr.clone().expect("tag_mgr");
    let before: HashSet<_> = state.core.window_order().iter().copied().collect();
    let mut h = cli.create_toplevel(APP_PLAIN, "SharedRuleId")?;
    mgr.set_toplevel_tag(&h.toplevel, "shared-a".to_owned());
    h.wl_surface.commit();
    assert_no_err("rk-1", pump_pair(&mut display, &mut state, &mut cli))?;
    let wid = newest_window_id(&before, &state)?;
    cli.attach_buffer(&mut h, 400, 260)?;
    assert_no_err("rk-2", pump_pair(&mut display, &mut state, &mut cli))?;

    let key_a = state
        .window_placement_rule_id(wid)
        .unwrap_or_default()
        .to_owned();
    check_cond(
        "rk-key-format-a",
        key_a.starts_with("user:") && key_a.ends_with("shared-a.toml"),
        format!("unexpected rule key {key_a:?}"),
    )?;
    let usable = state
        .core
        .usable_rect_for_output(state.core.window(wid).unwrap().output);
    let rect_a = state
        .core
        .window(wid)
        .and_then(|w| w.floating_rect)
        .unwrap();
    check_cond(
        "rk-a-centered",
        rect_a.x > usable.x + 10.0,
        format!("expected shared-a centered, got {rect_a:?}"),
    )?;

    // Distinct file sharing the same [rule] id must still re-evaluate.
    mgr.set_toplevel_tag(&h.toplevel, "shared-b".to_owned());
    assert_no_err("rk-b", pump_pair(&mut display, &mut state, &mut cli))?;
    let key_b = state
        .window_placement_rule_id(wid)
        .unwrap_or_default()
        .to_owned();
    let rect_b = state
        .core
        .window(wid)
        .and_then(|w| w.floating_rect)
        .unwrap();
    check_cond(
        "rk-key-format-b",
        key_b.starts_with("user:") && key_b.ends_with("shared-b.toml") && key_b != key_a,
        format!("expected distinct user:shared-b.toml key, got {key_b:?}"),
    )?;
    check_cond(
        "rk-b-updated",
        (rect_b.x - usable.x).abs() <= 2.0
            && (rect_b.y - usable.y).abs() <= 2.0
            && rect_b.width > rect_a.width + 80.0,
        format!("expected shared-b resized & uncentered: {rect_a:?} -> {rect_b:?}"),
    )?;

    // Float -> float with initial_size = None must reposition on centered=false -> true -> false.
    mgr.set_toplevel_tag(&h.toplevel, "nosize-center".to_owned());
    assert_no_err("rk-nc", pump_pair(&mut display, &mut state, &mut cli))?;
    let rect_nc = state
        .core
        .window(wid)
        .and_then(|w| w.floating_rect)
        .unwrap();
    let exp_cx = usable.x + (usable.width - rect_b.width) * 0.5;
    let exp_cy = usable.y + (usable.height - rect_b.height) * 0.5;
    check_cond(
        "rk-nosize-center",
        (rect_nc.width - rect_b.width).abs() <= 0.5
            && (rect_nc.height - rect_b.height).abs() <= 0.5
            && (rect_nc.x - exp_cx).abs() <= 2.0
            && (rect_nc.y - exp_cy).abs() <= 2.0,
        format!("nosize-center did not center while keeping size: {rect_nc:?}"),
    )?;

    mgr.set_toplevel_tag(&h.toplevel, "nosize-origin".to_owned());
    assert_no_err("rk-no", pump_pair(&mut display, &mut state, &mut cli))?;
    let rect_no = state
        .core
        .window(wid)
        .and_then(|w| w.floating_rect)
        .unwrap();
    check_cond(
        "rk-nosize-origin",
        (rect_no.width - rect_b.width).abs() <= 0.5
            && (rect_no.height - rect_b.height).abs() <= 0.5
            && (rect_no.x - usable.x).abs() <= 2.0
            && (rect_no.y - usable.y).abs() <= 2.0,
        format!("nosize-origin did not move to usable origin while keeping size: {rect_no:?}"),
    )?;

    h.destroy_all(&mut cli.data);
    assert_no_err("rk-drop", pump_pair(&mut display, &mut state, &mut cli))?;
    Ok(())
}

fn probe_raw_sanitization_and_bidi() -> Result<(), Failure> {
    let (_tmp, mut display, mut state, mut cli) = isolated_tag_env("tag-sanitize", &[], false)?;
    let mgr = cli.data.tag_mgr.clone().expect("tag_mgr");
    let before: HashSet<_> = state.core.window_order().iter().copied().collect();
    let mut h = cli.create_toplevel(APP_PLAIN, "Sanitize")?;
    mgr.set_toplevel_tag(&h.toplevel, "  seed  ".to_owned());
    mgr.set_toplevel_description(&h.toplevel, "  desc  ".to_owned());
    h.wl_surface.commit();
    assert_no_err("san-1", pump_pair(&mut display, &mut state, &mut cli))?;
    let wid = newest_window_id(&before, &state)?;
    cli.attach_buffer(&mut h, 400, 300)?;
    assert_no_err("san-2", pump_pair(&mut display, &mut state, &mut cli))?;
    check_cond(
        "san-trim-valid",
        state.toplevel_tag.window_metadata(wid)
            == (Some("seed".to_owned()), Some("desc".to_owned())),
        format!("got {:?}", state.toplevel_tag.window_metadata(wid)),
    )?;

    let bad_tags = [
        format!(" {} ", "a".repeat(MAX_TOPLEVEL_TAG_BYTES)),
        format!("{} ", "a".repeat(MAX_TOPLEVEL_TAG_BYTES)),
        "\nfoo".to_owned(),
        "foo\n".to_owned(),
        "\tfoo".to_owned(),
        "foo\r".to_owned(),
        "a\u{061C}b".to_owned(),
        "a\u{200E}b".to_owned(),
        "a\u{200F}b".to_owned(),
        "a\u{2028}b".to_owned(),
        "a\u{2029}b".to_owned(),
        "a\u{202A}b".to_owned(),
        "a\u{202E}b".to_owned(),
        "a\u{2066}b".to_owned(),
        "a\u{2069}b".to_owned(),
    ];
    for bad in &bad_tags {
        check_cond(
            "san-helper-tag",
            sanitize_toplevel_tag(bad).is_none(),
            format!("helper accepted bad tag {bad:?}"),
        )?;
        mgr.set_toplevel_tag(&h.toplevel, "seed".to_owned());
        mgr.set_toplevel_tag(&h.toplevel, bad.clone());
        assert_no_err(
            "san-wire-tag",
            pump_pair(&mut display, &mut state, &mut cli),
        )?;
        check_cond(
            "san-wire-tag-cleared",
            state.toplevel_tag.window_metadata(wid).0.is_none(),
            format!("wire accepted bad tag {bad:?}"),
        )?;
        let pub_snap = state.public_compositor_snapshot();
        check_cond(
            "san-snap-tag-omitted",
            pub_snap
                .windows
                .iter()
                .find(|w| w.id == wid.0)
                .is_some_and(|w| w.tag.is_none()),
            format!("WindowSummary leaked bad tag {bad:?}"),
        )?;
    }

    let bad_descs = [
        format!(" {} ", "d".repeat(MAX_TOPLEVEL_DESCRIPTION_BYTES)),
        "\tdesc".to_owned(),
        "desc\n".to_owned(),
        "d\u{2028}e".to_owned(),
        "d\u{202E}e".to_owned(),
        "d\u{2066}e".to_owned(),
        "d\u{2069}e".to_owned(),
    ];
    for bad in &bad_descs {
        check_cond(
            "san-helper-desc",
            sanitize_toplevel_description(bad).is_none(),
            format!("helper accepted bad desc {bad:?}"),
        )?;
        mgr.set_toplevel_description(&h.toplevel, "desc".to_owned());
        mgr.set_toplevel_description(&h.toplevel, bad.clone());
        assert_no_err(
            "san-wire-desc",
            pump_pair(&mut display, &mut state, &mut cli),
        )?;
        check_cond(
            "san-wire-desc-cleared",
            state.toplevel_tag.window_metadata(wid).1.is_none(),
            format!("wire accepted bad desc {bad:?}"),
        )?;
    }
    check_cond(
        "san-nul",
        sanitize_toplevel_tag("a\0b").is_none() && sanitize_toplevel_description("a\0b").is_none(),
        "NUL byte accepted",
    )?;

    h.destroy_all(&mut cli.data);
    assert_no_err("san-drop", pump_pair(&mut display, &mut state, &mut cli))?;
    Ok(())
}

fn probe_empty_placement_does_not_shadow() -> Result<(), Failure> {
    let rules = [(
        "meta-only.toml",
        r#"
[rule]
id = "meta-only"
priority = 100
[match]
app_id = { mode = "exact", value = "org.kylver.Settings" }
tag = { mode = "exact", value = "meta-only" }
[placement]
[transparency]
mode = "compositor"
opacity = 0.80
"#,
    )];
    let (_tmp, mut display, mut state, mut cli) =
        isolated_tag_env("tag-empty-placement", &rules, true)?;
    let mgr = cli.data.tag_mgr.clone().expect("tag_mgr");
    let before: HashSet<_> = state.core.window_order().iter().copied().collect();
    let mut h = cli.create_toplevel(APP_SETTINGS, "SettingsMetaOnly")?;
    mgr.set_toplevel_tag(&h.toplevel, "meta-only".to_owned());
    h.wl_surface.commit();
    assert_no_err("ep-1", pump_pair(&mut display, &mut state, &mut cli))?;
    let wid = newest_window_id(&before, &state)?;
    cli.attach_buffer(&mut h, 1200, 760)?;
    assert_no_err("ep-2", pump_pair(&mut display, &mut state, &mut cli))?;

    check_cond(
        "ep-inherits-settings-float",
        state.core.window(wid).is_some_and(|w| w.floating)
            && state.window_placement_source(wid) == PlacementSource::Rule,
        format!(
            "empty [placement] shadowed kylver-settings (float={:?}, src={:?})",
            state.core.window(wid).map(|w| w.floating),
            state.window_placement_source(wid)
        ),
    )?;
    let key = state
        .window_placement_rule_id(wid)
        .unwrap_or_default()
        .to_owned();
    check_cond(
        "ep-rule-key",
        key.starts_with("system:") && key.ends_with("kylver-settings.toml"),
        format!("expected system:kylver-settings.toml, got {key:?}"),
    )?;
    let op = state
        .transparency_rule_match_for_window(wid)
        .and_then(|(_, s)| s.opacity);
    check_cond(
        "ep-transparency-applied",
        op == Some(0.80),
        format!("expected meta-only opacity 0.80, got {op:?}"),
    )?;

    h.destroy_all(&mut cli.data);
    assert_no_err("ep-drop", pump_pair(&mut display, &mut state, &mut cli))?;
    Ok(())
}

fn probe_pending_float_to_tiled_max_reconcile() -> Result<(), Failure> {
    let rules = [
        (
            "float.toml",
            r#"
[rule]
id = "float"
priority = 0
[match]
tag = { mode = "exact", value = "float" }
[placement]
floating = true
centered = true
initial_size = [500, 320]
"#,
        ),
        (
            "tiled.toml",
            r#"
[rule]
id = "tiled"
priority = 0
[match]
tag = { mode = "exact", value = "tiled" }
[placement]
floating = false
"#,
        ),
    ];
    let (_tmp, mut display, mut state, mut cli) =
        isolated_tag_env("tag-pending-f2t", &rules, false)?;
    let mgr = cli.data.tag_mgr.clone().expect("tag_mgr");
    let before: HashSet<_> = state.core.window_order().iter().copied().collect();
    let mut h = cli.create_toplevel(APP_PLAIN, "PendF2T")?;
    mgr.set_toplevel_tag(&h.toplevel, "float".to_owned());
    h.toplevel.set_maximized();
    h.wl_surface.commit();
    assert_no_err("f2t-1", pump_pair(&mut display, &mut state, &mut cli))?;
    let wid = newest_window_id(&before, &state)?;
    check_cond(
        "f2t-initial-float-max",
        state
            .core
            .window(wid)
            .is_some_and(|w| w.floating && w.maximized),
        "expected initial floating+maximized",
    )?;

    mgr.set_toplevel_tag(&h.toplevel, "tiled".to_owned());
    assert_no_err("f2t-2", pump_pair(&mut display, &mut state, &mut cli))?;
    check_cond(
        "f2t-tiled-unmaximized",
        state
            .core
            .window(wid)
            .is_some_and(|w| !w.floating && !w.maximized),
        format!(
            "pending float->tiled must clear deferred maximize: {:?}",
            state.core.window(wid).map(|w| (w.floating, w.maximized))
        ),
    )?;
    check_cond(
        "f2t-cfg-tiled-no-max",
        cli.last_configure(&h)
            .is_some_and(|c| c.is_tiled() && !c.has_state(xdg_toplevel::State::Maximized)),
        "expected tiled configure without Maximized",
    )?;

    mgr.set_toplevel_tag(&h.toplevel, "float".to_owned());
    assert_no_err("f2t-3", pump_pair(&mut display, &mut state, &mut cli))?;
    check_cond(
        "f2t-back-to-float-max",
        state
            .core
            .window(wid)
            .is_some_and(|w| w.floating && w.maximized)
            && cli
                .last_configure(&h)
                .is_some_and(|c| c.has_state(xdg_toplevel::State::Maximized)),
        "pending tiled->float should restore client_maximize intent",
    )?;

    cli.attach_buffer(&mut h, 500, 320)?;
    assert_no_err("f2t-map", pump_pair(&mut display, &mut state, &mut cli))?;
    h.destroy_all(&mut cli.data);
    assert_no_err("f2t-drop", pump_pair(&mut display, &mut state, &mut cli))?;
    Ok(())
}

fn probe_rule_id_none_for_restore_and_modal(app: &mut ToplevelTagApp) -> Result<(), Failure> {
    let mut cli = connect_probe_client(app)?;
    let wm_dialog = cli
        .data
        .wm_dialog
        .clone()
        .ok_or_else(|| Failure::assert("rid-dlg", "missing xdg_wm_dialog_v1"))?;
    let before: HashSet<_> = app.state.core.window_order().iter().copied().collect();
    let mut h_modal = cli.create_toplevel(APP_SETTINGS, "ModalSettings")?;
    let dlg = wm_dialog.get_xdg_dialog(&h_modal.toplevel, &cli.qh, ());
    dlg.set_modal();
    h_modal.dialog = Some(dlg);
    h_modal.wl_surface.commit();
    assert_no_err(
        "rid-1",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    let wid_modal = newest_window_id(&before, &app.state)?;
    cli.attach_buffer(&mut h_modal, 500, 400)?;
    assert_no_err(
        "rid-2",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    check_cond(
        "rid-modal-none",
        app.state.window_placement_source(wid_modal) == PlacementSource::Default
            && app.state.window_placement_rule_id(wid_modal).is_none(),
        format!(
            "modal settings recorded src={:?} rule_id={:?}",
            app.state.window_placement_source(wid_modal),
            app.state.window_placement_rule_id(wid_modal)
        ),
    )?;

    let before_reg: HashSet<_> = app.state.core.window_order().iter().copied().collect();
    let mut h_reg = cli.create_toplevel(APP_SETTINGS, "NormalSettings")?;
    h_reg.wl_surface.commit();
    assert_no_err(
        "rid-3",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    let wid_reg = newest_window_id(&before_reg, &app.state)?;
    cli.attach_buffer(&mut h_reg, 1200, 760)?;
    assert_no_err(
        "rid-4",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    let reg_key = app
        .state
        .window_placement_rule_id(wid_reg)
        .unwrap_or_default()
        .to_owned();
    check_cond(
        "rid-regular-system-key",
        reg_key.starts_with("system:") && reg_key.ends_with("kylver-settings.toml"),
        format!("expected system:kylver-settings.toml, got {reg_key:?}"),
    )?;

    let input = WindowRuleInput {
        app_id: APP_SETTINGS,
        ..WindowRuleInput::default()
    };
    let matched = resolve_placement(app.state.rules_store.rules(), input);
    let (_, src_restore) = resolve_initial_placement_with_source(
        DialogSignals::default(),
        matched,
        Some(InitialPlacement::Tiled),
    );
    check_cond(
        "rid-sr-src",
        src_restore == PlacementSource::SessionRestore,
        "expected SessionRestore",
    )?;

    h_modal.destroy_all(&mut cli.data);
    h_reg.destroy_all(&mut cli.data);
    assert_no_err(
        "rid-drop",
        pump_pair(&mut app.display, &mut app.state, &mut cli),
    )?;
    Ok(())
}
