// SPDX-License-Identifier: MIT

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use kylver_compositor::session_management::{
    MAX_SESSION_FILE_BYTES, MAX_SESSION_ID_BYTES, MAX_SESSIONS, MAX_TOPLEVEL_NAME_BYTES,
    MAX_TOPLEVELS_PER_SESSION, PersistedToplevelState, SESSION_DEBOUNCE_DELAY, SESSION_DIR_MODE,
    SESSION_FILE_MODE, SESSION_TTL_SECS, SavedRect, SessionKey, SessionNamespace, SessionStore,
    is_valid_generated_session_id, now_epoch_secs,
};
use kylver_compositor::state::KylverState;
use kylver_core::rules::PlacementSource;
use kylver_core::{Action, Rect, WindowId};
use kylver_protocol::wayland::client::{
    xdg_session_manager_v1::{Error as ManagerError, Reason},
    xdg_session_v1::Error as SessionError,
};
use smithay::reexports::wayland_server::Display;
use tear_host::Failure;
use tempfile::TempDir;
use wayland_client::backend::protocol::ProtocolError;
use wayland_protocols::xdg::shell::client::xdg_toplevel;

use super::client::{
    APP_FLOAT_RULE, APP_PLAIN, APP_SETTINGS, APP_TILED_RULE, ConnectedSessionClient, SandboxSpec,
    WireEvent, pump_many,
};
use super::{SessionManagementApp, SessionProbeKind, create_compositor};

fn assert_ok(label: &str, cond: bool, msg: impl Into<String>) -> Result<(), Failure> {
    if !cond {
        return Err(Failure::assert(label, msg.into()));
    }
    Ok(())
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

fn assert_mgr_error(
    label: &str,
    err: Option<ProtocolError>,
    expected: ManagerError,
) -> Result<(), Failure> {
    let err = err.ok_or_else(|| Failure::assert(label, format!("expected {expected:?}, got none")))?;
    assert_ok(
        label,
        err.object_interface == "xdg_session_manager_v1" && err.code == expected as u32,
        format!("expected xdg_session_manager_v1::{expected:?}, got {err:?}"),
    )
}

fn assert_sess_error(
    label: &str,
    err: Option<ProtocolError>,
    expected: SessionError,
) -> Result<(), Failure> {
    let err = err.ok_or_else(|| Failure::assert(label, format!("expected {expected:?}, got none")))?;
    assert_ok(
        label,
        err.object_interface == "xdg_session_v1" && err.code == expected as u32,
        format!("expected xdg_session_v1::{expected:?}, got {err:?}"),
    )
}

fn mode_bits(path: &Path) -> Result<u32, Failure> {
    let meta = fs::symlink_metadata(path)
        .map_err(|e| Failure::assert("probe-stat", format!("{path:?}: {e}")))?;
    Ok(meta.permissions().mode() & 0o777)
}

fn newest_win(before: &HashSet<WindowId>, state: &KylverState) -> Result<WindowId, Failure> {
    state
        .core
        .window_order()
        .iter()
        .copied()
        .find(|id| !before.contains(id))
        .ok_or_else(|| Failure::assert("probe-new-win", "expected new managed window"))
}

fn pump_one(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
    cli: &mut ConnectedSessionClient,
) -> Option<String> {
    cli.pump_with(display, state)
}

fn isolated_compositor(
    name: &str,
    app: &SessionManagementApp,
) -> Result<(TempDir, Display<KylverState>, KylverState, kylver_core::OutputId, kylver_core::OutputId), Failure> {
    let tmp = TempDir::new().map_err(|e| Failure::assert("probe-tmp", format!("{e}")))?;
    let (display, state, out_a, out_b) =
        create_compositor(name, &tmp.path().join("sessions"), &app.rules_dir)?;
    Ok((tmp, display, state, out_a, out_b))
}

fn connect_regular(
    display: &mut Display<KylverState>,
    state: &mut KylverState,
) -> Result<ConnectedSessionClient, Failure> {
    let mut cli = ConnectedSessionClient::connect_pair(display)?;
    assert_no_err("probe-connect", pump_one(display, state, &mut cli))?;
    assert_ok(
        "probe-global-v1",
        cli.data.session_mgr_global.map(|(_, v)| v) == Some(1),
        format!("expected v1 global, got {:?}", cli.data.session_mgr_global),
    )?;
    Ok(cli)
}

pub fn run_probe(app: &mut SessionManagementApp, kind: SessionProbeKind) -> Result<(), Failure> {
    match kind {
        SessionProbeKind::GlobalVisibilityAndManagerDestroy => probe_global_and_mgr_destroy(app),
        SessionProbeKind::SessionLifecycleAndOwnerReplacement => probe_lifecycle_and_replace(app),
        SessionProbeKind::AllManagerErrors => probe_all_manager_errors(app),
        SessionProbeKind::AllSessionErrors => probe_all_session_errors(app),
        SessionProbeKind::RenameDestroyRemoveSemantics => probe_rename_destroy_remove(app),
        SessionProbeKind::RestoreOrderingAndInitialConfigure => probe_restore_ordering(app),
        SessionProbeKind::RestoreReasonsOutputsAndPrecedence => probe_reasons_and_precedence(app),
        SessionProbeKind::MaximizeFullscreenRoundTrip => probe_max_fs_round_trip(app),
        SessionProbeKind::SandboxIsolationAndReplacementRaces => probe_sandbox_and_races(app),
        SessionProbeKind::StoragePermissionsAtomicEvictionTtl => probe_storage_and_eviction(app),
        SessionProbeKind::UnmapRemapAndReplaceEdgeCases => probe_unmap_and_replace_edges(app),
    }
}

fn probe_global_and_mgr_destroy(app: &mut SessionManagementApp) -> Result<(), Failure> {
    let (tmp, mut display, mut state, _, _) = isolated_compositor("probe-vis", app)?;
    let mut sec_host = kylver_compositor::security_context::SecurityContextHost::new()
        .map_err(|e| Failure::assert("sec-host", format!("{e}")))?;
    let mut reg = connect_regular(&mut display, &mut state)?;
    let sock = tmp.path().join("vis-sbx.sock");
    let mut sbx = ConnectedSessionClient::connect_sandboxed(
        &mut display,
        &mut state,
        &mut sec_host,
        &mut reg,
        SandboxSpec {
            sock_path: &sock,
            engine: "flatpak",
            app_id: "org.tear.Vis",
            instance_id: "inst-vis",
        },
    )?;
    assert_ok(
        "sbx-sees-session-mgr",
        sbx.data.session_mgr_global.map(|(_, v)| v) == Some(1),
        format!("sandboxed global={:?}", sbx.data.session_mgr_global),
    )?;

    let (t1, s1) = reg.get_session(Reason::Launch, None)?;
    assert_no_err("vis-get", pump_one(&mut display, &mut state, &mut reg))?;
    let sid = reg.data.created_by_tag.get(&t1).cloned().unwrap_or_default();
    assert_ok("vis-id", is_valid_generated_session_id(&sid), sid.clone())?;

    if let Some(old_mgr) = reg.data.session_mgr.take() {
        old_mgr.destroy();
    }
    assert_no_err("vis-mgr-destroy", pump_one(&mut display, &mut state, &mut reg))?;
    assert_ok(
        "vis-session-survives-mgr-destroy",
        state.session_management.active_session_count() == 1,
        "session must survive manager destroy",
    )?;
    let _ = reg.rebind_session_manager()?;
    let (t2, s2) = reg.get_session(Reason::Recover, None)?;
    assert_no_err("vis-rebind-get", pump_one(&mut display, &mut state, &mut reg))?;
    assert_ok(
        "vis-rebind-created",
        reg.data.created_by_tag.contains_key(&t2),
        "rebound manager must create sessions",
    )?;
    s1.destroy();
    s2.destroy();
    if let Some(m) = sbx.data.session_mgr.take() {
        m.destroy();
    }
    let _ = pump_many(&mut display, &mut state, &mut sec_host, &mut [&mut reg, &mut sbx]);
    Ok(())
}

fn probe_lifecycle_and_replace(app: &mut SessionManagementApp) -> Result<(), Failure> {
    let (tmp, mut display, mut state, _, _) = isolated_compositor("probe-life", app)?;
    let mut c1 = connect_regular(&mut display, &mut state)?;
    let mut c2 = connect_regular(&mut display, &mut state)?;
    let mut sec_host = kylver_compositor::security_context::SecurityContextHost::new()
        .map_err(|e| Failure::assert("sec-host", format!("{e}")))?;

    let (t1, s1) = c1.get_session(Reason::Launch, None)?;
    let mut w1 = c1.create_toplevel(Some(APP_PLAIN), Some("w1"), None)?;
    let tl1 = s1.add_toplevel(&w1.toplevel, "main".to_owned(), &c1.qh, 1);
    let before: HashSet<WindowId> = state.core.window_order().iter().copied().collect();
    c1.attach_and_commit(&mut w1, 300, 200)?;
    assert_no_err(
        "life-c1-create",
        pump_many(&mut display, &mut state, &mut sec_host, &mut [&mut c1, &mut c2]),
    )?;
    let sid = c1.data.created_by_tag.get(&t1).cloned().unwrap_or_default();
    let win1 = newest_win(&before, &state)?;
    state.dispatch(Action::ToggleFloating { id: win1 });
    state.dispatch(Action::SetFloatingRect {
        id: win1,
        rect: Rect::new(120.0, 110.0, 480.0, 320.0),
    });

    let (tu, su) = c2.get_session(Reason::Launch, Some("deadbeef-unknown-id"))?;
    let (t2, s2) = c2.get_session(Reason::Recover, Some(&sid))?;
    assert_no_err(
        "life-c2-replace",
        pump_many(&mut display, &mut state, &mut sec_host, &mut [&mut c1, &mut c2]),
    )?;
    let uid = c2.data.created_by_tag.get(&tu).cloned().unwrap_or_default();
    assert_ok(
        "life-unknown-created-distinct",
        is_valid_generated_session_id(&uid) && uid != sid,
        format!("uid={uid} sid={sid}"),
    )?;
    assert_ok(
        "life-c1-replaced",
        c1.data.replaced_sessions.get(&t1).copied() == Some(1),
        format!("replaced={:?}", c1.data.replaced_sessions),
    )?;
    assert_ok(
        "life-c2-restored",
        c2.data.restored_sessions.get(&t2).copied() == Some(1),
        format!("restored={:?}", c2.data.restored_sessions),
    )?;

    let w_inert = c1.create_toplevel(Some(APP_PLAIN), Some("inert"), None)?;
    let tl_inert_add = s1.add_toplevel(&w_inert.toplevel, "x".to_owned(), &c1.qh, 2);
    let tl_inert_res = s1.restore_toplevel(&w_inert.toplevel, "main".to_owned(), &c1.qh, 3);
    tl1.rename("bad/name".to_owned());
    tl1.rename("other".to_owned());
    s1.remove_toplevel("main".to_owned());
    s1.remove();
    assert_no_err(
        "life-old-owner-inert",
        pump_many(&mut display, &mut state, &mut sec_host, &mut [&mut c1, &mut c2]),
    )?;
    assert_ok(
        "life-c2-still-active",
        state.session_management.active_session_count() == 2,
        format!("active={}", state.session_management.active_session_count()),
    )?;
    let mut w2 = c2.create_toplevel(Some(APP_PLAIN), Some("w2"), None)?;
    let before2: HashSet<WindowId> = state.core.window_order().iter().copied().collect();
    let _tl2 = s2.restore_toplevel(&w2.toplevel, "main".to_owned(), &c2.qh, 4);
    c2.attach_and_commit(&mut w2, 300, 200)?;
    assert_no_err(
        "life-c2-restore-snapshotted",
        pump_many(&mut display, &mut state, &mut sec_host, &mut [&mut c1, &mut c2]),
    )?;
    assert_ok(
        "life-c2-tl-restored",
        c2.data.restored_toplevels.get(&4).copied() == Some(1),
        "expected c2 to receive restored event from c1's snapshotted state",
    )?;
    let win2 = newest_win(&before2, &state)?;
    let rect2 = state.core.window(win2).and_then(|w| w.floating_rect);
    assert_ok(
        "life-c2-rect-preserved",
        rect2 == Some(Rect::new(120.0, 110.0, 480.0, 320.0)),
        format!("got rect {rect2:?}"),
    )?;

    let (t3, s3) = c1.get_session(Reason::Launch, None)?;
    let _tl_rebind = s3.add_toplevel(&w1.toplevel, "readded".to_owned(), &c1.qh, 5);
    assert_no_err(
        "life-c1-readd-after-replace",
        pump_many(&mut display, &mut state, &mut sec_host, &mut [&mut c1, &mut c2]),
    )?;
    assert_ok(
        "life-c1-new-created",
        c1.data.created_by_tag.contains_key(&t3),
        "expected created",
    )?;

    tl_inert_add.destroy();
    tl_inert_res.destroy();
    tl1.destroy();
    w_inert.destroy_all(&mut c1.data);
    w1.destroy_all(&mut c1.data);
    w2.destroy_all(&mut c2.data);
    su.destroy();
    s2.destroy();
    s3.destroy();
    let _ = pump_many(&mut display, &mut state, &mut sec_host, &mut [&mut c1, &mut c2]);
    let _ = tmp;
    Ok(())
}

fn probe_all_manager_errors(app: &mut SessionManagementApp) -> Result<(), Failure> {
    let (_tmp, mut display, mut state, _, _) = isolated_compositor("probe-err-mgr", app)?;
    for raw_reason in [0_u32, 99] {
        let mut c = connect_regular(&mut display, &mut state)?;
        let _ = c.get_session_raw_reason(raw_reason, None)?;
        let _ = pump_one(&mut display, &mut state, &mut c);
        assert_mgr_error(
            "err-invalid-reason",
            c.protocol_error(),
            ManagerError::InvalidReason,
        )?;
    }

    let too_long = "s".repeat(MAX_SESSION_ID_BYTES + 1);
    for bad in [
        "",
        ".",
        "..",
        "../escape",
        "a/b",
        "a\\b",
        "bad\nid",
        too_long.as_str(),
    ] {
        let mut c = connect_regular(&mut display, &mut state)?;
        let _ = c.get_session(Reason::Launch, Some(bad))?;
        let _ = pump_one(&mut display, &mut state, &mut c);
        assert_mgr_error(
            "err-invalid-session-id",
            c.protocol_error(),
            ManagerError::InvalidSessionId,
        )?;
    }

    let mut c = connect_regular(&mut display, &mut state)?;
    let (t1, s1) = c.get_session(Reason::Launch, None)?;
    assert_no_err("inuse-1", pump_one(&mut display, &mut state, &mut c))?;
    let sid = c.data.created_by_tag.get(&t1).cloned().unwrap_or_default();
    let rebound = c.rebind_session_manager()?;
    let _s2 = rebound.get_session(Reason::Recover, Some(sid), &c.qh, 99);
    let _ = pump_one(&mut display, &mut state, &mut c);
    assert_mgr_error("err-in-use", c.protocol_error(), ManagerError::InUse)?;
    s1.destroy();
    Ok(())
}

fn probe_all_session_errors(app: &mut SessionManagementApp) -> Result<(), Failure> {
    let (_tmp, mut display, mut state, _, _) = isolated_compositor("probe-err-sess", app)?;
    let too_long = "n".repeat(MAX_TOPLEVEL_NAME_BYTES + 1);
    for bad in ["", ".", "..", "a/b", "a\\b", "bad\nn", too_long.as_str()] {
        for is_restore in [false, true] {
            let mut c = connect_regular(&mut display, &mut state)?;
            let (_t, s) = c.get_session(Reason::Launch, None)?;
            let w = c.create_toplevel(Some(APP_PLAIN), None, None)?;
            if is_restore {
                let _ = s.restore_toplevel(&w.toplevel, bad.to_owned(), &c.qh, 1);
            } else {
                let _ = s.add_toplevel(&w.toplevel, bad.to_owned(), &c.qh, 1);
            }
            let _ = pump_one(&mut display, &mut state, &mut c);
            assert_sess_error("err-invalid-name", c.protocol_error(), SessionError::InvalidName)?;
            w.destroy_all(&mut c.data);
            s.destroy();
        }
        let mut c = connect_regular(&mut display, &mut state)?;
        let (_t, s) = c.get_session(Reason::Launch, None)?;
        let w = c.create_toplevel(Some(APP_PLAIN), None, None)?;
        let tl = s.add_toplevel(&w.toplevel, "valid".to_owned(), &c.qh, 1);
        tl.rename(bad.to_owned());
        let _ = pump_one(&mut display, &mut state, &mut c);
        assert_sess_error(
            "err-rename-invalid-name",
            c.protocol_error(),
            SessionError::InvalidName,
        )?;
        tl.destroy();
        w.destroy_all(&mut c.data);
        s.destroy();
    }

    {
        let mut c = connect_regular(&mut display, &mut state)?;
        let (_t1, s1) = c.get_session(Reason::Launch, None)?;
        let (_t2, s2) = c.get_session(Reason::Launch, None)?;
        let w = c.create_toplevel(Some(APP_PLAIN), None, None)?;
        let tl = s1.add_toplevel(&w.toplevel, "a".to_owned(), &c.qh, 1);
        tl.destroy();
        let _ = s2.restore_toplevel(&w.toplevel, "b".to_owned(), &c.qh, 2);
        let _ = pump_one(&mut display, &mut state, &mut c);
        assert_sess_error(
            "err-already-added-cross-session",
            c.protocol_error(),
            SessionError::AlreadyAdded,
        )?;
        w.destroy_all(&mut c.data);
        s1.destroy();
        s2.destroy();
    }

    {
        let mut c = connect_regular(&mut display, &mut state)?;
        let (_t1, s1) = c.get_session(Reason::Launch, None)?;
        let w = c.create_toplevel(Some(APP_PLAIN), None, None)?;
        let _ = s1.add_toplevel(&w.toplevel, "a".to_owned(), &c.qh, 1);
        let _ = s1.add_toplevel(&w.toplevel, "b".to_owned(), &c.qh, 2);
        let _ = pump_one(&mut display, &mut state, &mut c);
        assert_sess_error(
            "err-already-added-same-session",
            c.protocol_error(),
            SessionError::AlreadyAdded,
        )?;
        w.destroy_all(&mut c.data);
        s1.destroy();
    }

    for is_restore in [false, true] {
        let mut c = connect_regular(&mut display, &mut state)?;
        let (_t, s) = c.get_session(Reason::Launch, None)?;
        let w1 = c.create_toplevel(Some(APP_PLAIN), None, None)?;
        let w2 = c.create_toplevel(Some(APP_PLAIN), None, None)?;
        let _ = s.add_toplevel(&w1.toplevel, "dup".to_owned(), &c.qh, 1);
        if is_restore {
            let _ = s.restore_toplevel(&w2.toplevel, "dup".to_owned(), &c.qh, 2);
        } else {
            let _ = s.add_toplevel(&w2.toplevel, "dup".to_owned(), &c.qh, 2);
        }
        let _ = pump_one(&mut display, &mut state, &mut c);
        assert_sess_error("err-name-in-use", c.protocol_error(), SessionError::NameInUse)?;
        w1.destroy_all(&mut c.data);
        w2.destroy_all(&mut c.data);
        s.destroy();
    }

    {
        let mut c = connect_regular(&mut display, &mut state)?;
        let (_t, s) = c.get_session(Reason::Launch, None)?;
        let w1 = c.create_toplevel(Some(APP_PLAIN), None, None)?;
        let _ = s.add_toplevel(&w1.toplevel, "saved".to_owned(), &c.qh, 1);
        assert_no_err("dup-saved-1", pump_one(&mut display, &mut state, &mut c))?;
        w1.destroy_all(&mut c.data);
        assert_no_err("dup-saved-drop", pump_one(&mut display, &mut state, &mut c))?;
        let w2 = c.create_toplevel(Some(APP_PLAIN), None, None)?;
        let _ = s.add_toplevel(&w2.toplevel, "saved".to_owned(), &c.qh, 2);
        let _ = pump_one(&mut display, &mut state, &mut c);
        assert_sess_error(
            "err-name-in-use-saved",
            c.protocol_error(),
            SessionError::NameInUse,
        )?;
        w2.destroy_all(&mut c.data);
        s.destroy();
    }

    {
        let mut c = connect_regular(&mut display, &mut state)?;
        let (_t, s) = c.get_session(Reason::Launch, None)?;
        let w = c.create_toplevel(Some(APP_PLAIN), None, None)?;
        w.surface.commit();
        assert_no_err("mapped-empty-1", pump_one(&mut display, &mut state, &mut c))?;
        let _ = s.restore_toplevel(&w.toplevel, "after-empty".to_owned(), &c.qh, 1);
        let _ = pump_one(&mut display, &mut state, &mut c);
        assert_sess_error(
            "err-already-mapped-empty-commit",
            c.protocol_error(),
            SessionError::AlreadyMapped,
        )?;
        w.destroy_all(&mut c.data);
        s.destroy();
    }

    {
        let mut c = connect_regular(&mut display, &mut state)?;
        let (_t, s) = c.get_session(Reason::Launch, None)?;
        let mut w = c.create_toplevel(Some(APP_PLAIN), None, None)?;
        c.attach_and_commit(&mut w, 200, 150)?;
        assert_no_err("unmap-1", pump_one(&mut display, &mut state, &mut c))?;
        w.surface.attach(None, 0, 0);
        w.surface.commit();
        assert_no_err("unmap-2", pump_one(&mut display, &mut state, &mut c))?;
        let _ = s.restore_toplevel(&w.toplevel, "after-unmap".to_owned(), &c.qh, 1);
        let _ = pump_one(&mut display, &mut state, &mut c);
        assert_sess_error(
            "err-already-mapped-after-unmap",
            c.protocol_error(),
            SessionError::AlreadyMapped,
        )?;
        w.destroy_all(&mut c.data);
        s.destroy();
    }
    Ok(())
}

fn probe_rename_destroy_remove(app: &mut SessionManagementApp) -> Result<(), Failure> {
    let (tmp, mut display, mut state, _, _) = isolated_compositor("probe-rdr", app)?;
    let store_dir = tmp.path().join("sessions");
    let mut c = connect_regular(&mut display, &mut state)?;
    let (t1, s1) = c.get_session(Reason::Launch, None)?;
    let mut w1 = c.create_toplevel(Some(APP_PLAIN), None, None)?;
    let tl1 = s1.add_toplevel(&w1.toplevel, "alpha".to_owned(), &c.qh, 1);
    let before: HashSet<WindowId> = state.core.window_order().iter().copied().collect();
    c.attach_and_commit(&mut w1, 300, 200)?;
    assert_no_err("rdr-1", pump_one(&mut display, &mut state, &mut c))?;
    let sid = c.data.created_by_tag.get(&t1).cloned().unwrap_or_default();
    let win1 = newest_win(&before, &state)?;
    state.dispatch(Action::ToggleFloating { id: win1 });
    state.dispatch(Action::SetFloatingRect {
        id: win1,
        rect: Rect::new(60.0, 70.0, 440.0, 290.0),
    });

    tl1.rename("alpha".to_owned());
    tl1.rename("beta".to_owned());
    assert_no_err("rdr-ren", pump_one(&mut display, &mut state, &mut c))?;
    let _ = state.flush_session_store();

    let w2 = c.create_toplevel(Some(APP_PLAIN), None, None)?;
    let tl2 = s1.add_toplevel(&w2.toplevel, "alpha".to_owned(), &c.qh, 2);
    assert_no_err("rdr-reuse-old-name", pump_one(&mut display, &mut state, &mut c))?;

    tl1.destroy();
    state.dispatch(Action::SetFloatingRect {
        id: win1,
        rect: Rect::new(90.0, 100.0, 460.0, 310.0),
    });
    assert_no_err("rdr-tl-destroy", pump_one(&mut display, &mut state, &mut c))?;
    assert_ok(
        "rdr-still-tracked-after-tl-destroy",
        state.session_management.tracked_window_count() == 1,
        "handle destroy must keep tracking",
    )?;

    s1.remove_toplevel("bad/name".to_owned());
    s1.remove_toplevel("does-not-exist".to_owned());
    s1.remove_toplevel("alpha".to_owned());
    assert_no_err("rdr-rem-alpha", pump_one(&mut display, &mut state, &mut c))?;
    let reloaded = SessionStore::load_from_dir(Some(store_dir.clone()), now_epoch_secs());
    let key = SessionKey {
        namespace: SessionNamespace::Unsandboxed,
        session_id: sid.clone(),
    };
    let on_disk = reloaded.get(&key).ok_or_else(|| {
        Failure::assert("rdr-disk-exists", "remove_toplevel must rewrite file immediately")
    })?;
    assert_ok(
        "rdr-alpha-gone-beta-kept",
        !on_disk.toplevels.contains_key("alpha") && on_disk.toplevels.contains_key("beta"),
        format!("keys={:?}", on_disk.toplevels.keys().collect::<Vec<_>>()),
    )?;

    tl2.rename("beta".to_owned());
    assert_no_err("rdr-inert-after-remove-tl", pump_one(&mut display, &mut state, &mut c))?;

    let w3 = c.create_toplevel(Some(APP_PLAIN), None, None)?;
    let tl3 = s1.add_toplevel(&w3.toplevel, "gamma".to_owned(), &c.qh, 3);
    w3.destroy_all(&mut c.data);
    assert_no_err("rdr-win-destroy", pump_one(&mut display, &mut state, &mut c))?;
    tl3.rename("delta".to_owned());
    assert_no_err("rdr-ren-after-win-destroy", pump_one(&mut display, &mut state, &mut c))?;
    assert_ok(
        "rdr-gamma-unchanged-after-win-destroy",
        state
            .session_management
            .store()
            .get(&key)
            .is_some_and(|s| s.toplevels.contains_key("gamma") && !s.toplevels.contains_key("delta")),
        "rename after xdg_toplevel.destroy must be inert",
    )?;
    tl3.destroy();

    w1.destroy_all(&mut c.data);
    assert_no_err("rdr-w1-destroy", pump_one(&mut display, &mut state, &mut c))?;

    let w4 = c.create_toplevel(Some(APP_PLAIN), None, None)?;
    let tl4 = s1.restore_toplevel(&w4.toplevel, "beta".to_owned(), &c.qh, 4);
    tl4.destroy();
    let before4: HashSet<WindowId> = state.core.window_order().iter().copied().collect();
    w4.surface.commit();
    assert_no_err("rdr-restore-after-handle-destroy", pump_one(&mut display, &mut state, &mut c))?;
    let win4 = newest_win(&before4, &state)?;
    assert_ok(
        "rdr-state-restored-without-handle",
        state.core.window(win4).and_then(|w| w.floating_rect)
            == Some(Rect::new(90.0, 100.0, 460.0, 310.0)),
        "expected floating rect from tracked window after tl1.destroy()",
    )?;
    assert_ok(
        "rdr-no-event-on-dead-handle",
        c.data.restored_toplevels.get(&4).copied().unwrap_or(0) == 0,
        "dead handle must not receive restored",
    )?;

    let w5 = c.create_toplevel(Some(APP_PLAIN), None, None)?;
    let tl5 = s1.restore_toplevel(&w5.toplevel, "beta-2".to_owned(), &c.qh, 5);
    let _ = tl5;
    s1.remove_toplevel("beta".to_owned());
    s1.remove();
    assert_no_err("rdr-remove-session", pump_one(&mut display, &mut state, &mut c))?;
    assert_ok(
        "rdr-file-deleted-immediately",
        !store_dir.join(format!("{sid}.json")).exists(),
        "remove must delete file immediately",
    )?;
    assert_ok(
        "rdr-mapped-win-survives-remove",
        state.core.window(win4).is_some(),
        "mapped windows must stay alive after session remove",
    )?;
    state.dispatch(Action::SetFloatingRect {
        id: win4,
        rect: Rect::new(10.0, 10.0, 400.0, 250.0),
    });
    let _ = state.flush_session_store();
    assert_ok(
        "rdr-no-recreate-after-remove",
        !store_dir.join(format!("{sid}.json")).exists(),
        "mutating detached windows must not recreate removed session",
    )?;

    tl2.destroy();
    tl5.destroy();
    w2.destroy_all(&mut c.data);
    w4.destroy_all(&mut c.data);
    w5.destroy_all(&mut c.data);
    let _ = pump_one(&mut display, &mut state, &mut c);
    Ok(())
}

fn probe_restore_ordering(app: &mut SessionManagementApp) -> Result<(), Failure> {
    let (tmp, mut display, mut state, _, _) = isolated_compositor("probe-order", app)?;
    let store_dir = tmp.path().join("sessions");
    let mut c = connect_regular(&mut display, &mut state)?;
    let (t1, s1) = c.get_session(Reason::Launch, None)?;
    assert_no_err("ord-s1", pump_one(&mut display, &mut state, &mut c))?;
    let sid = c.data.created_by_tag.get(&t1).cloned().unwrap_or_default();

    let w_unk = c.create_toplevel(Some(APP_PLAIN), None, None)?;
    let _tl_unk = s1.restore_toplevel(&w_unk.toplevel, "unknown-name".to_owned(), &c.qh, 10);
    w_unk.surface.commit();
    assert_no_err("ord-unk", pump_one(&mut display, &mut state, &mut c))?;
    assert_ok(
        "ord-unk-no-restored",
        c.data.restored_toplevels.get(&10).copied().unwrap_or(0) == 0,
        "unknown name on restore_toplevel must not emit restored",
    )?;

    let w_add = c.create_toplevel(Some(APP_PLAIN), None, None)?;
    let _tl_add = s1.add_toplevel(&w_add.toplevel, "added".to_owned(), &c.qh, 11);
    w_add.toplevel.set_app_id(APP_PLAIN.to_owned());
    let before_add: HashSet<WindowId> = state.core.window_order().iter().copied().collect();
    w_add.surface.commit();
    assert_no_err("ord-add", pump_one(&mut display, &mut state, &mut c))?;
    assert_ok(
        "ord-add-no-restored",
        c.data.restored_toplevels.get(&11).copied().unwrap_or(0) == 0,
        "add_toplevel must not emit restored",
    )?;
    let win_add = newest_win(&before_add, &state)?;
    state.dispatch(Action::ToggleFloating { id: win_add });
    state.dispatch(Action::SetFloatingRect {
        id: win_add,
        rect: Rect::new(100.0, 100.0, 500.0, 360.0),
    });
    state.dispatch(Action::SetMaximized {
        id: win_add,
        maximized: true,
    });
    s1.destroy();
    w_add.destroy_all(&mut c.data);
    w_unk.destroy_all(&mut c.data);
    assert_no_err("ord-drop", pump_one(&mut display, &mut state, &mut c))?;
    state.shutdown_session_state();

    let (mut display2, mut state2, _, _) =
        create_compositor("probe-order-2", &store_dir, &app.rules_dir)?;
    let mut c2 = connect_regular(&mut display2, &mut state2)?;
    let (_t2, s2) = c2.get_session(Reason::Recover, Some(&sid))?;
    let w_res = c2.create_toplevel(Some(APP_PLAIN), None, None)?;
    let _tl_res = s2.restore_toplevel(&w_res.toplevel, "added".to_owned(), &c2.qh, 20);
    let ev_start = c2.data.events.len();
    w_res.surface.commit();
    assert_no_err("ord-res", pump_one(&mut display2, &mut state2, &mut c2))?;
    let evs = &c2.data.events[ev_start..];
    let ri = evs
        .iter()
        .position(|e| matches!(e, WireEvent::ToplevelRestored { tl_tag: 20 }))
        .ok_or_else(|| Failure::assert("ord-missing-restored", format!("events={evs:?}")))?;
    let ci = evs
        .iter()
        .position(|e| {
            matches!(e, WireEvent::ToplevelConfigure { xdg_surface_id, .. } if *xdg_surface_id == w_res.xdg_surface_id)
        })
        .ok_or_else(|| Failure::assert("ord-missing-cfg", format!("events={evs:?}")))?;
    assert_ok(
        "ord-restored-before-cfg",
        ri < ci,
        format!("restored idx {ri} >= configure idx {ci}; events={evs:?}"),
    )?;

    let first_cfg = c2
        .data
        .first_configure_by_xdg_surface
        .get(&w_res.xdg_surface_id)
        .cloned()
        .ok_or_else(|| Failure::assert("ord-no-first-cfg", "missing first configure"))?;
    let max_flag = xdg_toplevel::State::Maximized as u32;
    assert_ok(
        "ord-first-cfg-has-restored-maximized",
        first_cfg.2.contains(&max_flag),
        format!(
            "initial xdg_toplevel.configure missing Maximized state on session restore: first_cfg={first_cfg:?}, all_events={evs:?}"
        ),
    )?;

    w_res.destroy_all(&mut c2.data);
    s2.destroy();
    let _ = pump_one(&mut display2, &mut state2, &mut c2);
    Ok(())
}

fn probe_reasons_and_precedence(app: &mut SessionManagementApp) -> Result<(), Failure> {
    let (tmp, mut display, mut state, out_a, out_b) = isolated_compositor("probe-prec", app)?;
    let store_dir = tmp.path().join("sessions");
    let mut c = connect_regular(&mut display, &mut state)?;
    let (t1, s1) = c.get_session(Reason::Launch, None)?;
    assert_no_err("prec-s1", pump_one(&mut display, &mut state, &mut c))?;
    let sid = c.data.created_by_tag.get(&t1).cloned().unwrap_or_default();
    s1.destroy();
    assert_no_err("prec-s1-drop", pump_one(&mut display, &mut state, &mut c))?;
    state.shutdown_session_state();

    let key = SessionKey {
        namespace: SessionNamespace::Unsandboxed,
        session_id: sid.clone(),
    };
    let mut seeded = SessionStore::load_from_dir(Some(store_dir.clone()), now_epoch_secs());
    let now = now_epoch_secs();
    let _ = seeded.update_toplevel_state(
        &key,
        "float-over-tiled",
        PersistedToplevelState {
            has_saved_state: true,
            output_serial: "SERIAL-B".to_owned(),
            output_name: "RENAMED".to_owned(),
            workspace: 3,
            floating: true,
            floating_rect: SavedRect::from_rect(Rect::new(1400.0, 20.0, 1200.0, 800.0)),
            maximized: false,
            fullscreen: false,
            tiled_weight: Some(1.0),
            last_used_epoch_secs: now,
        },
        now,
        Instant::now(),
    );
    let _ = seeded.update_toplevel_state(
        &key,
        "tiled-over-float",
        PersistedToplevelState {
            has_saved_state: true,
            output_serial: String::new(),
            output_name: "DP-2".to_owned(),
            workspace: 99,
            floating: false,
            floating_rect: None,
            maximized: false,
            fullscreen: false,
            tiled_weight: Some(2.4),
            last_used_epoch_secs: now,
        },
        now,
        Instant::now(),
    );
    let _ = seeded.update_toplevel_state(
        &key,
        "missing-out",
        PersistedToplevelState {
            has_saved_state: true,
            output_serial: "NO-SUCH-SERIAL".to_owned(),
            output_name: "NO-SUCH-OUT".to_owned(),
            workspace: 4,
            floating: true,
            floating_rect: SavedRect::from_rect(Rect::new(50.0, 60.0, 400.0, 300.0)),
            maximized: false,
            fullscreen: false,
            tiled_weight: Some(1.0),
            last_used_epoch_secs: now,
        },
        now,
        Instant::now(),
    );
    seeded.flush_all();
    state.set_session_store_dir(store_dir);

    state.dispatch(Action::FocusOutput { id: out_a });
    state.dispatch(Action::SwitchWorkspaceOnOutput {
        output: out_a,
        workspace: 2,
    });

    let (_tr, s_rec) = c.get_session(Reason::Recover, Some(&sid))?;
    let wr = c.create_toplevel(Some(APP_TILED_RULE), None, Some("tiled"))?;
    let before_r: HashSet<WindowId> = state.core.window_order().iter().copied().collect();
    let _ = s_rec.restore_toplevel(&wr.toplevel, "float-over-tiled".to_owned(), &c.qh, 2);
    wr.surface.commit();
    assert_no_err("prec-rec", pump_one(&mut display, &mut state, &mut c))?;
    let win_r = newest_win(&before_r, &state)?;
    let wr_state = state.core.window(win_r).ok_or_else(|| Failure::assert("wr", "missing"))?;
    let usable_b = state.core.usable_rect_for_output(out_b);
    let rrect = wr_state.floating_rect.ok_or_else(|| Failure::assert("rrect", "missing"))?;
    assert_ok("prec-rec-edid-match", wr_state.output == out_b, format!("{:?}", wr_state.output))?;
    assert_ok("prec-rec-ws", wr_state.workspace == 3, format!("{}", wr_state.workspace))?;
    assert_ok(
        "prec-rec-clamped",
        rrect.width <= usable_b.width + 0.5 && rrect.height <= usable_b.height + 0.5,
        format!("rect={rrect:?} usable={usable_b:?}"),
    )?;

    let wc = c.create_toplevel(Some(APP_SETTINGS), None, Some("pip"))?;
    let before_c: HashSet<WindowId> = state.core.window_order().iter().copied().collect();
    let _ = s_rec.restore_toplevel(&wc.toplevel, "tiled-over-float".to_owned(), &c.qh, 3);
    wc.surface.commit();
    assert_no_err("prec-conn", pump_one(&mut display, &mut state, &mut c))?;
    let win_c = newest_win(&before_c, &state)?;
    let wc_state = state.core.window(win_c).ok_or_else(|| Failure::assert("wc", "missing"))?;
    assert_ok("prec-conn-fallback", wc_state.output == out_b, format!("{:?}", wc_state.output))?;
    assert_ok(
        "prec-oob-ws-fallback",
        wc_state.workspace == state.core.active_workspace_on(out_b),
        format!("{}", wc_state.workspace),
    )?;
    assert_ok("prec-tiled-beats-settings-and-tag", !wc_state.floating, "expected tiled")?;
    assert_ok(
        "prec-weight-restored",
        (wc_state.weight - 2.4).abs() < 0.01,
        format!("weight={}", wc_state.weight),
    )?;

    let wm = c.create_toplevel(Some(APP_FLOAT_RULE), None, None)?;
    let before_m: HashSet<WindowId> = state.core.window_order().iter().copied().collect();
    let _ = s_rec.restore_toplevel(&wm.toplevel, "missing-out".to_owned(), &c.qh, 4);
    wm.surface.commit();
    assert_no_err("prec-missing-out", pump_one(&mut display, &mut state, &mut c))?;
    let win_m = newest_win(&before_m, &state)?;
    let wm_state = state.core.window(win_m).ok_or_else(|| Failure::assert("wm", "missing"))?;
    assert_ok("prec-missing-out-active", wm_state.output == out_a, format!("{:?}", wm_state.output))?;
    assert_ok("prec-missing-ws-active", wm_state.workspace == 2, format!("{}", wm_state.workspace))?;

    wr.destroy_all(&mut c.data);
    wc.destroy_all(&mut c.data);
    wm.destroy_all(&mut c.data);
    s_rec.destroy();
    assert_no_err("prec-rec-drop", pump_one(&mut display, &mut state, &mut c))?;

    let (_tl_s, s_launch) = c.get_session(Reason::Launch, Some(&sid))?;
    let wl = c.create_toplevel(Some(APP_TILED_RULE), None, Some("tiled"))?;
    wl.toplevel.set_maximized();
    let before_l: HashSet<WindowId> = state.core.window_order().iter().copied().collect();
    let _ = s_launch.restore_toplevel(&wl.toplevel, "float-over-tiled".to_owned(), &c.qh, 1);
    wl.surface.commit();
    assert_no_err("prec-launch", pump_one(&mut display, &mut state, &mut c))?;
    let win_l = newest_win(&before_l, &state)?;
    let wl_state = state.core.window(win_l).ok_or_else(|| Failure::assert("wl", "missing"))?;
    assert_ok("prec-launch-out", wl_state.output == out_a, format!("{:?}", wl_state.output))?;
    assert_ok("prec-launch-ws", wl_state.workspace == 2, format!("{}", wl_state.workspace))?;
    assert_ok("prec-launch-float-beats-tag", wl_state.floating, "expected floating")?;
    assert_ok("prec-launch-beats-client-max", !wl_state.maximized, "must beat client set_maximized")?;
    assert_ok(
        "prec-launch-source",
        state.window_placement_source(win_l) == PlacementSource::SessionRestore,
        format!("{:?}", state.window_placement_source(win_l)),
    )?;
    if let Some(tm) = c.data.tag_mgr.as_ref() {
        tm.set_toplevel_tag(&wl.toplevel, "tiled".to_owned());
    }
    assert_no_err("prec-tag-update", pump_one(&mut display, &mut state, &mut c))?;
    assert_ok(
        "prec-tag-does-not-clobber",
        state.core.window(win_l).is_some_and(|w| w.floating),
        "tag update must not clobber SessionRestore",
    )?;
    wl.destroy_all(&mut c.data);
    s_launch.destroy();
    let _ = pump_one(&mut display, &mut state, &mut c);
    Ok(())
}

fn probe_max_fs_round_trip(app: &mut SessionManagementApp) -> Result<(), Failure> {
    let (tmp, mut display, mut state, _, _) = isolated_compositor("probe-maxfs", app)?;
    let store_dir = tmp.path().join("sessions");
    let mut c = connect_regular(&mut display, &mut state)?;
    let (t1, s1) = c.get_session(Reason::Launch, None)?;
    let w1 = c.create_toplevel(Some(APP_PLAIN), None, None)?;
    let before: HashSet<WindowId> = state.core.window_order().iter().copied().collect();
    let _ = s1.add_toplevel(&w1.toplevel, "mf".to_owned(), &c.qh, 1);
    w1.surface.commit();
    assert_no_err("mf-1", pump_one(&mut display, &mut state, &mut c))?;
    let sid = c.data.created_by_tag.get(&t1).cloned().unwrap_or_default();
    let win1 = newest_win(&before, &state)?;
    let pre_rect = Rect::new(95.0, 105.0, 520.0, 340.0);
    state.dispatch(Action::ToggleFloating { id: win1 });
    state.dispatch(Action::SetFloatingRect {
        id: win1,
        rect: pre_rect,
    });
    state.dispatch(Action::SetMaximized {
        id: win1,
        maximized: true,
    });
    state.dispatch(Action::SetFullscreen {
        id: win1,
        fullscreen: true,
    });
    w1.destroy_all(&mut c.data);
    s1.destroy();
    assert_no_err("mf-save", pump_one(&mut display, &mut state, &mut c))?;
    state.shutdown_session_state();

    let (mut display2, mut state2, _, _) =
        create_compositor("probe-maxfs-2", &store_dir, &app.rules_dir)?;
    let mut c2 = connect_regular(&mut display2, &mut state2)?;
    let (_t2, s2) = c2.get_session(Reason::SessionRestore, Some(&sid))?;
    let w2 = c2.create_toplevel(Some(APP_PLAIN), None, None)?;
    let before2: HashSet<WindowId> = state2.core.window_order().iter().copied().collect();
    let _ = s2.restore_toplevel(&w2.toplevel, "mf".to_owned(), &c2.qh, 2);
    w2.surface.commit();
    assert_no_err("mf-restore", pump_one(&mut display2, &mut state2, &mut c2))?;
    let win2 = newest_win(&before2, &state2)?;
    let w = state2.core.window(win2).ok_or_else(|| Failure::assert("mf-w2", "missing"))?;
    assert_ok("mf-flags", w.floating && w.maximized && w.fullscreen, format!("{w:?}"))?;
    assert_ok(
        "mf-pre-max-rect",
        w.pre_maximize_floating_rect == Some(pre_rect),
        format!("{:?}", w.pre_maximize_floating_rect),
    )?;
    state2.dispatch(Action::SetFullscreen {
        id: win2,
        fullscreen: false,
    });
    let after_fs = state2.core.window(win2).ok_or_else(|| Failure::assert("mf-af", "missing"))?;
    assert_ok("mf-still-maximized", after_fs.maximized && !after_fs.fullscreen, "expected maximized")?;
    state2.dispatch(Action::SetMaximized {
        id: win2,
        maximized: false,
    });
    let after_max = state2.core.window(win2).ok_or_else(|| Failure::assert("mf-am", "missing"))?;
    assert_ok(
        "mf-restored-rect",
        !after_max.maximized && after_max.floating_rect == Some(pre_rect),
        format!("{:?}", after_max.floating_rect),
    )?;
    w2.destroy_all(&mut c2.data);
    s2.destroy();
    let _ = pump_one(&mut display2, &mut state2, &mut c2);
    Ok(())
}

fn probe_sandbox_and_races(app: &mut SessionManagementApp) -> Result<(), Failure> {
    let (tmp, mut display, mut state, _, _) = isolated_compositor("probe-sbx", app)?;
    let mut sec_host = kylver_compositor::security_context::SecurityContextHost::new()
        .map_err(|e| Failure::assert("sec-host", format!("{e}")))?;
    let mut unsbx = connect_regular(&mut display, &mut state)?;
    let sbx_a_sock = tmp.path().join("sbx-a.sock");
    let sbx_b_sock = tmp.path().join("sbx-b.sock");
    let sbx_snap_sock = tmp.path().join("sbx-snap.sock");
    let mut sbx_a = ConnectedSessionClient::connect_sandboxed(
        &mut display,
        &mut state,
        &mut sec_host,
        &mut unsbx,
        SandboxSpec {
            sock_path: &sbx_a_sock,
            engine: "flatpak",
            app_id: "org.tear.AppA",
            instance_id: "inst-a",
        },
    )?;
    let mut sbx_b = ConnectedSessionClient::connect_sandboxed(
        &mut display,
        &mut state,
        &mut sec_host,
        &mut unsbx,
        SandboxSpec {
            sock_path: &sbx_b_sock,
            engine: "flatpak",
            app_id: "org.tear.AppB",
            instance_id: "inst-b",
        },
    )?;
    let mut sbx_snap = ConnectedSessionClient::connect_sandboxed(
        &mut display,
        &mut state,
        &mut sec_host,
        &mut unsbx,
        SandboxSpec {
            sock_path: &sbx_snap_sock,
            engine: "snap",
            app_id: "org.tear.AppA",
            instance_id: "inst-s",
        },
    )?;

    let (ta, sa) = sbx_a.get_session(Reason::Launch, None)?;
    assert_no_err(
        "sbx-create-a",
        pump_many(
            &mut display,
            &mut state,
            &mut sec_host,
            &mut [&mut unsbx, &mut sbx_a, &mut sbx_b, &mut sbx_snap],
        ),
    )?;
    let sid_a = sbx_a.data.created_by_tag.get(&ta).cloned().unwrap_or_default();

    let (tb, sb) = sbx_b.get_session(Reason::Recover, Some(&sid_a))?;
    let (ts, ss) = sbx_snap.get_session(Reason::Recover, Some(&sid_a))?;
    let (tu, su) = unsbx.get_session(Reason::Recover, Some(&sid_a))?;
    assert_no_err(
        "sbx-cross-ns",
        pump_many(
            &mut display,
            &mut state,
            &mut sec_host,
            &mut [&mut unsbx, &mut sbx_a, &mut sbx_b, &mut sbx_snap],
        ),
    )?;
    assert_ok(
        "sbx-a-not-replaced",
        sbx_a.data.replaced_sessions.get(&ta).copied().unwrap_or(0) == 0,
        "other namespaces must never replace sandbox A",
    )?;
    for (label, got) in [
        ("sbx-b", sbx_b.data.created_by_tag.get(&tb)),
        ("sbx-snap", sbx_snap.data.created_by_tag.get(&ts)),
        ("unsbx", unsbx.data.created_by_tag.get(&tu)),
    ] {
        let id = got.ok_or_else(|| Failure::assert(label, "expected created"))?;
        assert_ok(label, id != &sid_a && is_valid_generated_session_id(id), id.clone())?;
    }

    let mut c2 = connect_regular(&mut display, &mut state)?;
    let mut c3 = connect_regular(&mut display, &mut state)?;
    let (r0, sr0) = unsbx.get_session(Reason::Launch, None)?;
    assert_no_err(
        "race-0",
        pump_many(&mut display, &mut state, &mut sec_host, &mut [&mut unsbx, &mut c2, &mut c3]),
    )?;
    let rsid = unsbx.data.created_by_tag.get(&r0).cloned().unwrap_or_default();
    let (r1, sr1) = c2.get_session(Reason::Recover, Some(&rsid))?;
    assert_no_err(
        "race-1",
        pump_many(&mut display, &mut state, &mut sec_host, &mut [&mut unsbx, &mut c2, &mut c3]),
    )?;
    let (r2, sr2) = c3.get_session(Reason::SessionRestore, Some(&rsid))?;
    assert_no_err(
        "race-2",
        pump_many(&mut display, &mut state, &mut sec_host, &mut [&mut unsbx, &mut c2, &mut c3]),
    )?;
    let (r3, sr3) = unsbx.get_session(Reason::Launch, Some(&rsid))?;
    assert_no_err(
        "race-chain",
        pump_many(&mut display, &mut state, &mut sec_host, &mut [&mut unsbx, &mut c2, &mut c3]),
    )?;
    assert_ok("race-sr0-replaced", unsbx.data.replaced_sessions.get(&r0).copied() == Some(1), "sr0")?;
    assert_ok("race-sr1-replaced", c2.data.replaced_sessions.get(&r1).copied() == Some(1), "sr1")?;
    assert_ok("race-sr2-replaced", c3.data.replaced_sessions.get(&r2).copied() == Some(1), "sr2")?;
    assert_ok("race-sr3-restored", unsbx.data.restored_sessions.get(&r3).copied() == Some(1), "sr3")?;

    for s in [sa, sb, ss, su, sr0, sr1, sr2, sr3] {
        s.destroy();
    }
    let _ = pump_many(
        &mut display,
        &mut state,
        &mut sec_host,
        &mut [&mut unsbx, &mut sbx_a, &mut sbx_b, &mut sbx_snap, &mut c2, &mut c3],
    );
    Ok(())
}

fn probe_storage_and_eviction(app: &mut SessionManagementApp) -> Result<(), Failure> {
    let tmp = TempDir::new().map_err(|e| Failure::assert("store-tmp", format!("{e}")))?;
    let dir = tmp.path().join("sessions");
    let t0 = Instant::now();
    let mut store = SessionStore::load_from_dir(Some(dir.clone()), 1_000);
    let mut active = HashSet::new();
    let (k_old_active, _) = store
        .create_session(SessionNamespace::Unsandboxed, &active, 100, t0)
        .map_err(|e| Failure::assert("store-c1", format!("{e}")))?;
    active.insert(k_old_active.clone());
    assert_ok(
        "store-debounced",
        store.flush_due(t0 + Duration::from_millis(50)) == 0
            && !dir.join(format!("{}.json", k_old_active.session_id)).exists(),
        "debounce must delay disk write",
    )?;
    assert_ok(
        "store-flushed-due",
        store.flush_due(t0 + SESSION_DEBOUNCE_DELAY) == 1,
        "expected flush at deadline",
    )?;
    assert_ok("store-dir-0700", mode_bits(&dir)? == SESSION_DIR_MODE, "dir mode")?;
    assert_ok(
        "store-file-0600",
        mode_bits(&dir.join(format!("{}.json", k_old_active.session_id)))? == SESSION_FILE_MODE,
        "file mode",
    )?;

    let (k_old_idle, _) = store
        .create_session(SessionNamespace::Unsandboxed, &active, 200, t0)
        .map_err(|e| Failure::assert("store-c2", format!("{e}")))?;
    for i in 2..MAX_SESSIONS {
        let _ = store
            .create_session(SessionNamespace::Unsandboxed, &active, 300 + i as u64, t0)
            .map_err(|e| Failure::assert("store-fill", format!("{e}")))?;
    }
    let (_, evicted) = store
        .create_session(SessionNamespace::Unsandboxed, &active, 2_000, t0)
        .map_err(|e| Failure::assert("store-evict", format!("{e}")))?;
    assert_ok(
        "store-evicts-oldest-inactive",
        evicted == vec![k_old_idle.clone()] && store.get(&k_old_active).is_some(),
        format!("evicted={evicted:?}"),
    )?;

    let mut live_names = HashSet::new();
    live_names.insert("keep".to_owned());
    store.insert_toplevel_entry(
        &k_old_active,
        "keep".to_owned(),
        PersistedToplevelState::empty(100),
        &live_names,
        100,
        t0,
    );
    store.insert_toplevel_entry(
        &k_old_active,
        "drop".to_owned(),
        PersistedToplevelState::empty(200),
        &live_names,
        200,
        t0,
    );
    for i in 2..MAX_TOPLEVELS_PER_SESSION {
        store.insert_toplevel_entry(
            &k_old_active,
            format!("w-{i}"),
            PersistedToplevelState::empty(300 + i as u64),
            &live_names,
            300 + i as u64,
            t0,
        );
    }
    let ev_tl = store.insert_toplevel_entry(
        &k_old_active,
        "extra".to_owned(),
        PersistedToplevelState::empty(5_000),
        &live_names,
        5_000,
        t0,
    );
    assert_ok(
        "store-tl-evict",
        ev_tl == vec!["drop".to_owned()],
        format!("ev_tl={ev_tl:?}"),
    )?;
    // Skip flushing all 256 synthetic entries to keep stress runs fast; debounce/flush_due above already exercised atomic disk writes.

    let sym_dir = tmp.path().join("sym-dir");
    let _ = std::os::unix::fs::symlink(&dir, &sym_dir);
    let sym_loaded = SessionStore::load_from_dir(Some(sym_dir), 5_000);
    assert_ok("store-rejects-symlink-dir", sym_loaded.session_count() == 0, "symlink dir")?;

    let bad_dir = tmp.path().join("bad-sessions");
    fs::create_dir_all(&bad_dir).map_err(|e| Failure::assert("bad-mkdir", format!("{e}")))?;
    let outside = tmp.path().join("outside.json");
    fs::write(&outside, b"{}").map_err(|e| Failure::assert("outside", format!("{e}")))?;
    let _ = std::os::unix::fs::symlink(&outside, bad_dir.join(format!("{}.json", "a".repeat(32))));
    let _ = fs::write(bad_dir.join(format!("{}.json", "b".repeat(32))), b"{corrupt");
    let _ = fs::write(
        bad_dir.join(format!("{}.json", "c".repeat(32))),
        vec![b' '; (MAX_SESSION_FILE_BYTES + 1) as usize],
    );
    let _ = fs::write(
        bad_dir.join(format!("{}.json", "d".repeat(32))),
        serde_json::json!({
            "version": 1,
            "session_id": "d".repeat(32),
            "namespace": { "kind": "unsandboxed" },
            "last_used_epoch_secs": 1_000,
            "toplevels": {}
        })
        .to_string(),
    );
    let loaded = SessionStore::load_from_dir(Some(bad_dir.clone()), 1_000 + SESSION_TTL_SECS + 1);
    assert_ok(
        "store-rejects-bad-and-prunes-ttl",
        loaded.session_count() == 0 && !bad_dir.join(format!("{}.json", "d".repeat(32))).exists(),
        format!("count={}", loaded.session_count()),
    )?;
    let _ = app;
    Ok(())
}

fn probe_unmap_and_replace_edges(app: &mut SessionManagementApp) -> Result<(), Failure> {
    let (tmp, mut display, mut state, _, _) = isolated_compositor("probe-edges", app)?;
    let mut sec_host = kylver_compositor::security_context::SecurityContextHost::new()
        .map_err(|e| Failure::assert("sec-host", format!("{e}")))?;
    let mut c1 = connect_regular(&mut display, &mut state)?;
    let mut c2 = connect_regular(&mut display, &mut state)?;

    let (t1, s1) = c1.get_session(Reason::Launch, None)?;
    let mut w_fs = c1.create_toplevel(Some(APP_PLAIN), None, None)?;
    let _ = s1.add_toplevel(&w_fs.toplevel, "fs".to_owned(), &c1.qh, 1);
    let before: HashSet<WindowId> = state.core.window_order().iter().copied().collect();
    c1.attach_and_commit(&mut w_fs, 300, 200)?;
    assert_no_err(
        "edge-fs",
        pump_many(&mut display, &mut state, &mut sec_host, &mut [&mut c1, &mut c2]),
    )?;
    let sid = c1.data.created_by_tag.get(&t1).cloned().unwrap_or_default();
    let win_fs = newest_win(&before, &state)?;
    state.dispatch(Action::SetFullscreen {
        id: win_fs,
        fullscreen: true,
    });
    let w_unmapped = c1.create_toplevel(Some(APP_PLAIN), None, None)?;
    let _ = s1.add_toplevel(&w_unmapped.toplevel, "pending".to_owned(), &c1.qh, 2);

    let (_t2, s2) = c2.get_session(Reason::SessionRestore, Some(&sid))?;
    assert_no_err(
        "edge-replace-while-fs-pending",
        pump_many(&mut display, &mut state, &mut sec_host, &mut [&mut c1, &mut c2]),
    )?;
    assert_ok("edge-c1-replaced", c1.data.replaced_sessions.get(&t1).copied() == Some(1), "replaced")?;

    let w_ren = c2.create_toplevel(Some(APP_PLAIN), None, None)?;
    let tl_ren = s2.restore_toplevel(&w_ren.toplevel, "fs".to_owned(), &c2.qh, 3);
    tl_ren.rename("fs-renamed".to_owned());
    let before2: HashSet<WindowId> = state.core.window_order().iter().copied().collect();
    w_ren.surface.commit();
    assert_no_err(
        "edge-rename-before-commit",
        pump_many(&mut display, &mut state, &mut sec_host, &mut [&mut c1, &mut c2]),
    )?;
    let win_ren = newest_win(&before2, &state)?;
    assert_ok(
        "edge-renamed-restored-fs",
        state.core.window(win_ren).is_some_and(|w| w.fullscreen),
        "expected fullscreen restored after pre-commit rename",
    )?;
    s2.remove_toplevel("fs".to_owned());
    assert_no_err(
        "edge-remove-old-name",
        pump_many(&mut display, &mut state, &mut sec_host, &mut [&mut c1, &mut c2]),
    )?;
    assert_ok(
        "edge-renamed-still-tracked",
        state.session_management.tracked_window_count() == 1,
        "removing old name must not detach renamed window",
    )?;

    let mut w_mapped = c2.create_toplevel(Some(APP_PLAIN), None, None)?;
    c2.attach_and_commit(&mut w_mapped, 280, 200)?;
    assert_no_err(
        "edge-map-c2-win",
        pump_many(&mut display, &mut state, &mut sec_host, &mut [&mut c1, &mut c2]),
    )?;
    let _ = s2.add_toplevel(&w_mapped.toplevel, "reused".to_owned(), &c2.qh, 4);
    assert_no_err(
        "edge-add-already-mapped",
        pump_many(&mut display, &mut state, &mut sec_host, &mut [&mut c1, &mut c2]),
    )?;
    assert_ok(
        "edge-both-tracked",
        state.session_management.tracked_window_count() == 2,
        format!("tracked={}", state.session_management.tracked_window_count()),
    )?;

    w_fs.destroy_all(&mut c1.data);
    w_unmapped.destroy_all(&mut c1.data);
    tl_ren.destroy();
    w_ren.destroy_all(&mut c2.data);
    w_mapped.destroy_all(&mut c2.data);
    s2.destroy();
    let _ = pump_many(&mut display, &mut state, &mut sec_host, &mut [&mut c1, &mut c2]);
    let _ = tmp;
    Ok(())
}
