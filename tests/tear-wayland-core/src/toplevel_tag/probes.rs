// SPDX-License-Identifier: MIT

use std::collections::HashSet;
use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};

use kylver_compositor::state::KylverState;
use kylver_core::rules::{
    InitialPlacement, PlacementSource, WindowRuleInput, resolve_initial_placement_with_source,
    resolve_placement,
};
use kylver_core::{Action, ResizeEdges, WindowId};
use smithay::reexports::wayland_server::Display;
use tear_host::Failure;
use wayland_protocols::xdg::shell::client::xdg_toplevel;

use super::client::{
    APP_GLOB, APP_PLAIN, APP_SETTINGS, APP_TAG, ConnectedTagClient, DescPreset, TagPreset,
};
use super::{TagProbeKind, ToplevelTagApp};
use crate::wl_pump::{pump_client_once, pump_server_only};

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
    if r_nosize != r_pip {
        return Err(Failure::assert(
            "trans-nosize-preserve",
            format!("float-nosize unexpectedly changed rect {r_pip:?} -> {r_nosize:?}"),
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
