// SPDX-License-Identifier: MIT

use std::collections::HashSet;
use std::time::Instant;

use kylver_compositor::security_context::SecurityContextHost;
use kylver_compositor::session_management::{SESSION_DEBOUNCE_DELAY, is_valid_generated_session_id};
use kylver_core::{Action, Rect, WindowId};
use tear_host::Failure;

use super::client::{ConnectedSessionClient, WireEvent};
use super::probes::run_probe;
use super::{
    BindingEntry, ClientKind, MutationKind, NamePreset, SavedToplevelModel, SessionAction,
    SessionEntry, SessionManagementApp, SessionSlot, WindowEntry, WindowSlot, WireReason,
    create_compositor,
};

fn newest_window_id(before: &HashSet<WindowId>, app: &SessionManagementApp) -> Option<WindowId> {
    app.state
        .core
        .window_order()
        .iter()
        .copied()
        .find(|id| !before.contains(id))
}

fn mark_session_replaced_in_model(app: &mut SessionManagementApp, target_slot: SessionSlot) {
    if let Some(entry) = app.sessions.get_mut(&target_slot) {
        entry.alive = false;
        entry.replaced = true;
    }
    for win in app.windows.values_mut() {
        if win
            .binding
            .as_ref()
            .is_some_and(|b| b.session_slot == target_slot)
        {
            win.binding = None;
        }
    }
}

fn clear_bindings_for_session(app: &mut SessionManagementApp, target_slot: SessionSlot) {
    for win in app.windows.values_mut() {
        if win
            .binding
            .as_ref()
            .is_some_and(|b| b.session_slot == target_slot)
        {
            win.binding = None;
        }
    }
}

pub fn apply_action(app: &mut SessionManagementApp, action: SessionAction) -> Result<(), Failure> {
    if let Some(err) = app.recorded_failure.clone() {
        return Err(err);
    }
    match action {
        SessionAction::ConnectClient { client } => connect_client(app, client),
        SessionAction::DisconnectClient { client } => disconnect_client(app, client),
        SessionAction::DestroyAndRebindManager { client } => destroy_and_rebind_mgr(app, client),
        SessionAction::OpenSession {
            slot,
            reason,
            known_from_slot,
            unknown_id,
        } => open_session(app, slot, reason, known_from_slot, unknown_id),
        SessionAction::DestroySession { slot } => destroy_session(app, slot),
        SessionAction::RemoveSession { slot } => remove_session(app, slot),
        SessionAction::CreateToplevel {
            slot,
            map_now,
            tag_pip,
        } => create_toplevel(app, slot, map_now, tag_pip),
        SessionAction::BindToplevel {
            session,
            window,
            name,
            restore,
        } => bind_toplevel(app, session, window, name, restore),
        SessionAction::MapPending { window } => map_pending(app, window),
        SessionAction::DestroyToplevelHandle { window } => destroy_toplevel_handle(app, window),
        SessionAction::RenameToplevel { window, name } => rename_toplevel(app, window, name),
        SessionAction::RemoveToplevel { session, name } => remove_toplevel(app, session, name),
        SessionAction::DestroyToplevel { window } => destroy_toplevel(app, window),
        SessionAction::MutateWindow { window, kind } => mutate_window(app, window, kind),
        SessionAction::FlushDue => {
            let _ = app
                .state
                .session_management
                .flush_due(Instant::now() + SESSION_DEBOUNCE_DELAY);
            Ok(())
        }
        SessionAction::RestartCompositor => restart_compositor(app),
        SessionAction::Probe { kind } => {
            let res = run_probe(app, kind);
            if let Err(ref fail) = res {
                app.recorded_failure = Some(fail.clone());
            }
            res
        }
    }
}

fn connect_client(app: &mut SessionManagementApp, kind: ClientKind) -> Result<(), Failure> {
    if app.clients.contains_key(&kind) {
        return Ok(());
    }
    let client = match kind.sandbox_identity() {
        None => ConnectedSessionClient::connect_pair(&mut app.display)?,
        Some((engine, app_id)) => {
            let Some(mut creator) = app.clients.remove(&ClientKind::RegularA) else {
                return Ok(());
            };
            let sock = app
                .tmp
                .path()
                .join(format!("model-sbx-{}.sock", app.next_listener_seq));
            app.next_listener_seq += 1;
            let instance_id = format!("inst-{}", app.next_listener_seq);
            let res = ConnectedSessionClient::connect_sandboxed(
                &mut app.display,
                &mut app.state,
                &mut app.sec_host,
                &mut creator,
                super::client::SandboxSpec {
                    sock_path: &sock,
                    engine,
                    app_id,
                    instance_id: &instance_id,
                },
            );
            app.clients.insert(ClientKind::RegularA, creator);
            res?
        }
    };
    app.clients.insert(kind, client);
    app.pump_all();
    Ok(())
}

fn disconnect_client(app: &mut SessionManagementApp, kind: ClientKind) -> Result<(), Failure> {
    let win_slots: Vec<WindowSlot> = app
        .windows
        .keys()
        .copied()
        .filter(|ws| ws.client() == kind)
        .collect();
    for ws in win_slots {
        if let Some(mut entry) = app.windows.remove(&ws) {
            if let Some(b) = entry.binding.take()
                && let Some(h) = b.handle
            {
                h.destroy();
            }
            if let Some(cli) = app.clients.get_mut(&kind) {
                entry.handle.destroy_all(&mut cli.data);
            }
        }
    }
    let sess_slots: Vec<SessionSlot> = app
        .sessions
        .keys()
        .copied()
        .filter(|ss| ss.client() == kind)
        .collect();
    for ss in sess_slots {
        if let Some(entry) = app.sessions.remove(&ss) {
            if entry.alive {
                clear_bindings_for_session(app, ss);
            }
            entry.resource.destroy();
        }
    }
    app.pump_all();
    app.clients.remove(&kind);
    app.pump_all();
    Ok(())
}

fn destroy_and_rebind_mgr(app: &mut SessionManagementApp, kind: ClientKind) -> Result<(), Failure> {
    let Some(cli) = app.clients.get_mut(&kind) else {
        return Ok(());
    };
    if let Some(old_mgr) = cli.data.session_mgr.take() {
        old_mgr.destroy();
    }
    app.pump_all();
    if let Some(cli) = app.clients.get_mut(&kind) {
        let _ = cli.rebind_session_manager()?;
    }
    app.pump_all();
    Ok(())
}

fn open_session(
    app: &mut SessionManagementApp,
    slot: SessionSlot,
    reason: WireReason,
    known_from_slot: Option<SessionSlot>,
    unknown_id: bool,
) -> Result<(), Failure> {
    let client_kind = slot.client();
    let ns = client_kind.namespace_key();
    let requested_id: Option<String> = if unknown_id {
        Some("unknown-session-id-from-model".to_owned())
    } else if let Some(src) = known_from_slot {
        app.sessions.get(&src).map(|e| e.session_id.clone())
    } else {
        None
    };

    let expect_restore = requested_id
        .as_ref()
        .is_some_and(|sid| app.saved_sessions.contains_key(&(ns, sid.clone())));
    let displaced_slot = if expect_restore {
        let sid = requested_id.as_deref().unwrap_or("");
        app.sessions
            .iter()
            .find(|(_, e)| e.alive && e.namespace_key == ns && e.session_id == sid)
            .map(|(&s, _)| s)
    } else {
        None
    };

    if let Some(victim) = displaced_slot
        && victim.client() == client_kind
    {
        return Ok(());
    }

    let (tag, res) = {
        let Some(cli) = app.clients.get_mut(&client_kind) else {
            return Ok(());
        };
        cli.get_session(reason.to_wire(), requested_id.as_deref())?
    };
    app.pump_all();

    let (created_id, restored_count) = {
        let Some(cli) = app.clients.get(&client_kind) else {
            return Ok(());
        };
        (
            cli.data.created_by_tag.get(&tag).cloned(),
            cli.data.restored_sessions.get(&tag).copied().unwrap_or(0),
        )
    };

    if expect_restore {
        if restored_count != 1 || created_id.is_some() {
            return Err(Failure::assert(
                "model-expected-session-restored",
                format!(
                    "{slot:?} expected restored=1 created=None, got restored={restored_count} created={created_id:?}"
                ),
            ));
        }
        let sid = requested_id.unwrap_or_default();
        if let Some(victim) = displaced_slot {
            let v_tag = app.sessions.get(&victim).map(|e| e.tag).unwrap_or(0);
            let v_replaced = app
                .clients
                .get(&victim.client())
                .and_then(|c| c.data.replaced_sessions.get(&v_tag).copied())
                .unwrap_or(0);
            if v_replaced != 1 {
                return Err(Failure::assert(
                    "model-expected-replaced",
                    format!("{victim:?} expected replaced=1, got {v_replaced}"),
                ));
            }
            mark_session_replaced_in_model(app, victim);
        }
        if let Some(prev) = app.sessions.remove(&slot) {
            prev.resource.destroy();
        }
        app.sessions.insert(
            slot,
            SessionEntry {
                resource: res,
                tag,
                session_id: sid,
                namespace_key: ns,
                alive: true,
                replaced: false,
            },
        );
    } else {
        let Some(sid) = created_id else {
            return Err(Failure::assert(
                "model-expected-session-created",
                format!("{slot:?} expected created event, got restored={restored_count}"),
            ));
        };
        if !is_valid_generated_session_id(&sid) {
            return Err(Failure::assert(
                "model-invalid-session-id",
                format!("generated invalid 128-bit hex session_id: {sid}"),
            ));
        }
        app.record_created_id(ns, sid.clone())?;
        if let Some(prev) = app.sessions.remove(&slot) {
            prev.resource.destroy();
        }
        app.sessions.insert(
            slot,
            SessionEntry {
                resource: res,
                tag,
                session_id: sid,
                namespace_key: ns,
                alive: true,
                replaced: false,
            },
        );
    }
    Ok(())
}

fn destroy_session(app: &mut SessionManagementApp, slot: SessionSlot) -> Result<(), Failure> {
    let Some(mut entry) = app.sessions.remove(&slot) else {
        return Ok(());
    };
    entry.alive = false;
    clear_bindings_for_session(app, slot);
    entry.resource.destroy();
    app.pump_all();
    app.sessions.insert(slot, entry);
    Ok(())
}

fn remove_session(app: &mut SessionManagementApp, slot: SessionSlot) -> Result<(), Failure> {
    let Some(mut entry) = app.sessions.remove(&slot) else {
        return Ok(());
    };
    let was_alive = entry.alive;
    let key = (entry.namespace_key, entry.session_id.clone());
    entry.alive = false;
    clear_bindings_for_session(app, slot);
    entry.resource.remove();
    app.pump_all();
    if was_alive {
        app.saved_sessions.remove(&key);
        let path = app.store_dir.join(format!("{}.json", key.1));
        if path.exists() {
            return Err(Failure::assert(
                "remove-left-file-on-disk",
                format!("session file still exists after remove: {path:?}"),
            ));
        }
    }
    Ok(())
}

fn create_toplevel(
    app: &mut SessionManagementApp,
    slot: WindowSlot,
    map_now: bool,
    tag_pip: bool,
) -> Result<(), Failure> {
    if app.windows.contains_key(&slot) {
        return Ok(());
    }
    let before: HashSet<WindowId> = app.state.core.window_order().iter().copied().collect();
    let tag = tag_pip.then_some("pip");
    let mut handle = {
        let Some(cli) = app.clients.get_mut(&slot.client()) else {
            return Ok(());
        };
        cli.create_toplevel(Some(slot.app_id()), Some("Tear Session Win"), tag)?
    };
    let win_id = if map_now {
        if let Some(cli) = app.clients.get_mut(&slot.client()) {
            cli.attach_and_commit(&mut handle, 320, 240)?;
        }
        app.pump_all();
        newest_window_id(&before, app)
    } else {
        app.pump_all();
        None
    };
    app.windows.insert(
        slot,
        WindowEntry {
            handle,
            win_id,
            committed: map_now,
            binding: None,
            expected_source_session_restore: false,
        },
    );
    Ok(())
}

fn bind_toplevel(
    app: &mut SessionManagementApp,
    session_slot: SessionSlot,
    window_slot: WindowSlot,
    name: NamePreset,
    restore: bool,
) -> Result<(), Failure> {
    let Some(sess) = app.sessions.get(&session_slot) else {
        return Ok(());
    };
    if !sess.alive {
        return Ok(());
    }
    let sess_key = (sess.namespace_key, sess.session_id.clone());
    let name_live = app.windows.values().any(|w| {
        w.binding
            .as_ref()
            .is_some_and(|b| b.session_slot == session_slot && b.name == name.as_str())
    });
    if name_live {
        return Ok(());
    }
    let saved_entry = app
        .saved_sessions
        .get(&sess_key)
        .and_then(|s| s.toplevels.get(name.as_str()))
        .cloned();
    if !restore && saved_entry.is_some() {
        return Ok(());
    }
    let expected_restored_event = restore && saved_entry.as_ref().is_some_and(|e| e.has_saved_state);

    let (tl_tag, tl_res) = {
        let Some(cli) = app.clients.get_mut(&window_slot.client()) else {
            return Ok(());
        };
        let Some(win) = app.windows.get(&window_slot) else {
            return Ok(());
        };
        if win.binding.is_some() || (restore && win.committed) {
            return Ok(());
        }
        let tl_tag = cli.alloc_tag();
        let tl_res = if restore {
            sess.resource.restore_toplevel(
                &win.handle.toplevel,
                name.as_str().to_owned(),
                &cli.qh,
                tl_tag,
            )
        } else {
            sess.resource.add_toplevel(
                &win.handle.toplevel,
                name.as_str().to_owned(),
                &cli.qh,
                tl_tag,
            )
        };
        (tl_tag, tl_res)
    };
    app.pump_all();

    let is_committed = app.windows.get(&window_slot).is_some_and(|w| w.committed);
    if !expected_restored_event {
        app.saved_sessions
            .entry(sess_key)
            .or_default()
            .toplevels
            .entry(name.as_str().to_owned())
            .or_insert(SavedToplevelModel {
                has_saved_state: is_committed,
            });
    }
    if let Some(win) = app.windows.get_mut(&window_slot) {
        win.binding = Some(BindingEntry {
            session_slot,
            name: name.as_str().to_owned(),
            handle: Some(tl_res),
            tl_tag,
            was_restore: restore,
            expected_restored_event,
        });
    }
    Ok(())
}

fn map_pending(app: &mut SessionManagementApp, window_slot: WindowSlot) -> Result<(), Failure> {
    let before: HashSet<WindowId> = app.state.core.window_order().iter().copied().collect();
    let Some(mut win) = app.windows.remove(&window_slot) else {
        return Ok(());
    };
    if win.committed {
        app.windows.insert(window_slot, win);
        return Ok(());
    }
    let xs_id = win.handle.xdg_surface_id;
    let ev_start = app
        .clients
        .get(&window_slot.client())
        .map_or(0, |c| c.data.events.len());
    if let Some(cli) = app.clients.get_mut(&window_slot.client()) {
        cli.attach_and_commit(&mut win.handle, 320, 240)?;
    }
    app.pump_all();
    win.committed = true;
    win.win_id = newest_window_id(&before, app);

    if let Some(ref binding) = win.binding {
        let sess_key = app
            .sessions
            .get(&binding.session_slot)
            .filter(|s| s.alive)
            .map(|s| (s.namespace_key, s.session_id.clone()));
        let cli_events = app
            .clients
            .get(&window_slot.client())
            .map(|c| &c.data.events[ev_start..])
            .unwrap_or(&[]);
        let restored_idx = cli_events.iter().position(|e| {
            matches!(e, WireEvent::ToplevelRestored { tl_tag } if *tl_tag == binding.tl_tag)
        });
        let cfg_idx = cli_events.iter().position(|e| {
            matches!(e, WireEvent::ToplevelConfigure { xdg_surface_id, .. } if *xdg_surface_id == xs_id)
        });

        let should_expect_event = binding.expected_restored_event && binding.handle.is_some();
        if should_expect_event {
            let Some(ri) = restored_idx else {
                return Err(Failure::assert(
                    "missing-toplevel-restored",
                    format!("{window_slot:?} expected restored event on commit"),
                ));
            };
            if let Some(ci) = cfg_idx
                && ri >= ci
            {
                return Err(Failure::assert(
                    "restored-after-configure",
                    format!("{window_slot:?} restored idx {ri} >= configure idx {ci}"),
                ));
            }
            win.expected_source_session_restore = true;
        } else if restored_idx.is_some() {
            return Err(Failure::assert(
                "unexpected-toplevel-restored",
                format!(
                    "{window_slot:?} received unexpected restored event (was_restore={}, expected={})",
                    binding.was_restore, binding.expected_restored_event
                ),
            ));
        }

        if let Some(sk) = sess_key
            && let Some(sess_model) = app.saved_sessions.get_mut(&sk)
        {
            sess_model.toplevels.insert(
                binding.name.clone(),
                SavedToplevelModel {
                    has_saved_state: true,
                },
            );
        }
    }

    app.windows.insert(window_slot, win);
    Ok(())
}

fn destroy_toplevel_handle(
    app: &mut SessionManagementApp,
    window_slot: WindowSlot,
) -> Result<(), Failure> {
    if let Some(win) = app.windows.get_mut(&window_slot)
        && let Some(ref mut binding) = win.binding
        && let Some(handle) = binding.handle.take()
    {
        handle.destroy();
    }
    app.pump_all();
    Ok(())
}

fn rename_toplevel(
    app: &mut SessionManagementApp,
    window_slot: WindowSlot,
    new_name: NamePreset,
) -> Result<(), Failure> {
    let Some((sess_slot, old_name, handle_alive)) = app.windows.get(&window_slot).and_then(|w| {
        let b = w.binding.as_ref()?;
        Some((b.session_slot, b.name.clone(), b.handle.is_some()))
    }) else {
        return Ok(());
    };
    if !handle_alive {
        return Ok(());
    }
    let Some(sess) = app.sessions.get(&sess_slot) else {
        return Ok(());
    };
    if !sess.alive {
        return Ok(());
    }
    let sess_key = (sess.namespace_key, sess.session_id.clone());
    if new_name.as_str() != old_name {
        let taken_saved = app
            .saved_sessions
            .get(&sess_key)
            .is_some_and(|s| s.toplevels.contains_key(new_name.as_str()));
        let taken_live = app.windows.values().any(|w| {
            w.binding
                .as_ref()
                .is_some_and(|b| b.session_slot == sess_slot && b.name == new_name.as_str())
        });
        if taken_saved || taken_live {
            return Ok(());
        }
    }
    if let Some(win) = app.windows.get(&window_slot)
        && let Some(ref b) = win.binding
        && let Some(ref h) = b.handle
    {
        h.rename(new_name.as_str().to_owned());
    }
    app.pump_all();
    if new_name.as_str() != old_name {
        if let Some(sess_model) = app.saved_sessions.get_mut(&sess_key)
            && let Some(saved) = sess_model.toplevels.remove(&old_name)
        {
            sess_model
                .toplevels
                .insert(new_name.as_str().to_owned(), saved);
        }
        if let Some(win) = app.windows.get_mut(&window_slot)
            && let Some(ref mut b) = win.binding
        {
            b.name = new_name.as_str().to_owned();
        }
    }
    Ok(())
}

fn remove_toplevel(
    app: &mut SessionManagementApp,
    session_slot: SessionSlot,
    name: NamePreset,
) -> Result<(), Failure> {
    let Some(sess) = app.sessions.get(&session_slot) else {
        return Ok(());
    };
    if !sess.alive {
        return Ok(());
    }
    let sess_key = (sess.namespace_key, sess.session_id.clone());
    sess.resource.remove_toplevel(name.as_str().to_owned());
    app.pump_all();
    for win in app.windows.values_mut() {
        if win
            .binding
            .as_ref()
            .is_some_and(|b| b.session_slot == session_slot && b.name == name.as_str())
            && let Some(b) = win.binding.take()
            && let Some(h) = b.handle
        {
            h.destroy();
        }
    }
    if let Some(sess_model) = app.saved_sessions.get_mut(&sess_key) {
        sess_model.toplevels.remove(name.as_str());
    }
    Ok(())
}

fn destroy_toplevel(app: &mut SessionManagementApp, window_slot: WindowSlot) -> Result<(), Failure> {
    let Some(mut entry) = app.windows.remove(&window_slot) else {
        return Ok(());
    };
    if let Some(b) = entry.binding.take()
        && let Some(h) = b.handle
    {
        h.destroy();
    }
    if let Some(cli) = app.clients.get_mut(&window_slot.client()) {
        entry.handle.destroy_all(&mut cli.data);
    }
    app.pump_all();
    Ok(())
}

fn mutate_window(
    app: &mut SessionManagementApp,
    window_slot: WindowSlot,
    kind: MutationKind,
) -> Result<(), Failure> {
    let Some(win_id) = app.windows.get(&window_slot).and_then(|w| w.win_id) else {
        return Ok(());
    };
    let Some(win) = app.state.core.window(win_id) else {
        return Ok(());
    };
    let cur_max = win.maximized;
    let cur_fs = win.fullscreen;
    let cur_out = win.output;
    match kind {
        MutationKind::ToggleFloating => app.state.dispatch(Action::ToggleFloating { id: win_id }),
        MutationKind::SetFloatingRectA => app.state.dispatch(Action::SetFloatingRect {
            id: win_id,
            rect: Rect::new(80.0, 90.0, 500.0, 320.0),
        }),
        MutationKind::SetFloatingRectB => app.state.dispatch(Action::SetFloatingRect {
            id: win_id,
            rect: Rect::new(140.0, 120.0, 620.0, 410.0),
        }),
        MutationKind::ToggleMaximized => app.state.dispatch(Action::SetMaximized {
            id: win_id,
            maximized: !cur_max,
        }),
        MutationKind::ToggleFullscreen => app.state.dispatch(Action::SetFullscreen {
            id: win_id,
            fullscreen: !cur_fs,
        }),
        MutationKind::MoveWorkspace2 => app.state.dispatch(Action::MoveWindowsToWorkspace {
            windows: vec![win_id],
            workspace: 2,
        }),
        MutationKind::MoveOtherOutput => {
            let next_out = if cur_out == app.out_a {
                app.out_b
            } else {
                app.out_a
            };
            app.state.dispatch(Action::MoveWindowToOutput {
                window: win_id,
                output: next_out,
            });
        }
        MutationKind::SetWeightWide => {
            if app.state.core.set_window_weight(win_id, 2.25) {
                app.state.dispatch(Action::Relayout);
            }
        }
        MutationKind::SetTagPip => {
            if let Some(cli) = app.clients.get(&window_slot.client())
                && let Some(tag_mgr) = cli.data.tag_mgr.as_ref()
                && let Some(entry) = app.windows.get(&window_slot)
            {
                tag_mgr.set_toplevel_tag(&entry.handle.toplevel, "pip".to_owned());
            }
        }
    }
    app.pump_all();
    app.check_expected_source(window_slot)?;
    Ok(())
}

fn restart_compositor(app: &mut SessionManagementApp) -> Result<(), Failure> {
    app.clear_clients_and_live_handles();
    app.state.shutdown_session_state();
    let (display, state, out_a, out_b) =
        create_compositor("tear-session-mgmt-restart", &app.store_dir, &app.rules_dir)?;
    app.display = display;
    app.state = state;
    app.out_a = out_a;
    app.out_b = out_b;
    let sec_host = SecurityContextHost::new()
        .map_err(|e| Failure::assert("sec-host-restart", format!("{e}")))?;
    app.sec_host = sec_host;
    let reg_a = ConnectedSessionClient::connect_pair(&mut app.display)?;
    app.clients.insert(ClientKind::RegularA, reg_a);
    app.active_protocol_error = None;
    app.pump_all();
    Ok(())
}
