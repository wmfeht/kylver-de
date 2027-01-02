// SPDX-License-Identifier: MIT

use std::collections::HashSet;
use std::os::fd::AsFd;
use std::os::unix::net::{UnixListener, UnixStream};

use kylver_core::rules::PlacementSource;
use kylver_core::{Action, ResizeEdges, WindowId};
use tear_host::Failure;

use super::client::{ConnectedTagClient, DescPreset, TagPreset};
use super::{
    ClientKind, SlotEntry, ToplevelTagAction, ToplevelTagApp, WindowSlot, expected_rule_for, probes,
};

pub fn apply_action(app: &mut ToplevelTagApp, action: ToplevelTagAction) -> Result<(), Failure> {
    match action {
        ToplevelTagAction::ConnectClient { client } => connect_client(app, client),
        ToplevelTagAction::DisconnectClient { client } => disconnect_client(app, client),
        ToplevelTagAction::DestroyAndRebindManager { client } => {
            destroy_and_rebind_manager(app, client)
        }
        ToplevelTagAction::CreatePreCommit {
            slot,
            tag,
            desc,
            map_now,
        } => create_pre_commit(app, slot, tag, desc, map_now),
        ToplevelTagAction::MapPending { slot } => map_pending(app, slot),
        ToplevelTagAction::SetTag { slot, tag } => set_tag(app, slot, tag),
        ToplevelTagAction::SetDescription { slot, desc } => set_description(app, slot, desc),
        ToplevelTagAction::ToggleFloating { slot } => toggle_floating(app, slot),
        ToplevelTagAction::BeginMove { slot } => begin_move(app, slot),
        ToplevelTagAction::BeginResize { slot } => begin_resize(app, slot),
        ToplevelTagAction::SetSessionRestore { slot } => set_session_restore(app, slot),
        ToplevelTagAction::ToggleFullscreen { slot } => toggle_fullscreen(app, slot),
        ToplevelTagAction::ToggleMaximized { slot } => toggle_maximized(app, slot),
        ToplevelTagAction::ToggleStashed { slot } => toggle_stashed(app, slot),
        ToplevelTagAction::ToggleModal { slot } => toggle_modal(app, slot),
        ToplevelTagAction::UnmapAndRemap { slot, new_tag } => unmap_and_remap(app, slot, new_tag),
        ToplevelTagAction::DestroyToplevel { slot } => destroy_toplevel(app, slot),
        ToplevelTagAction::Probe { kind } => {
            let res = probes::run_probe(app, kind);
            sync_all_slot_modes(app);
            res
        }
    }
}

fn sync_all_slot_modes(app: &mut ToplevelTagApp) {
    for entry in app.slots.values_mut() {
        if let Some(wid) = entry.win_id
            && let Some(w) = app.state.core.window(wid)
        {
            entry.fullscreen = w.fullscreen;
            entry.maximized = w.maximized;
            entry.stashed = w.stashed;
        }
    }
}

fn sync_other_slot_modes(app: &mut ToplevelTagApp, excluded: WindowSlot) {
    for (&slot, entry) in &mut app.slots {
        if slot == excluded {
            continue;
        }
        if let Some(wid) = entry.win_id
            && let Some(w) = app.state.core.window(wid)
        {
            entry.fullscreen = w.fullscreen;
            entry.maximized = w.maximized;
            entry.stashed = w.stashed;
        }
    }
}

fn ensure_sandbox_listener(app: &mut ToplevelTagApp) -> Result<(), Failure> {
    if app.sandbox_listener.is_some() {
        return Ok(());
    }
    let Some(ref creator) = app.regular else {
        return Ok(());
    };
    let Some(ref mgr) = creator.data.sec_ctx_mgr else {
        return Ok(());
    };
    let seq = app.next_listener_seq;
    app.next_listener_seq += 1;
    let sock_path = app.tmp.path().join(format!("tag-sbx-{seq}.sock"));
    let listener = UnixListener::bind(&sock_path)
        .map_err(|e| Failure::assert("sbx-bind", format!("bind sandbox listener: {e}")))?;
    let (close_read, close_write) = UnixStream::pair()
        .map_err(|e| Failure::assert("close-pair", format!("close_fd pair: {e}")))?;
    let sec_ctx = mgr.create_listener(listener.as_fd(), close_read.as_fd(), &creator.qh, ());
    sec_ctx.set_sandbox_engine("flatpak".to_owned());
    sec_ctx.set_app_id(format!("org.tear.sandbox.{seq}"));
    sec_ctx.set_instance_id(format!("tag-inst-{seq}"));
    sec_ctx.commit();
    sec_ctx.destroy();
    drop(listener);
    drop(close_read);
    app.sandbox_listener = Some((sock_path, close_write));
    app.pump_all();
    Ok(())
}

fn connect_client(app: &mut ToplevelTagApp, kind: ClientKind) -> Result<(), Failure> {
    if app.client_connected(kind) {
        return Ok(());
    }
    match kind {
        ClientKind::Regular => {
            app.regular = Some(ConnectedTagClient::connect_pair(&mut app.display)?);
        }
        ClientKind::External => {
            app.external = Some(ConnectedTagClient::connect_pair(&mut app.display)?);
        }
        ClientKind::Sandboxed => {
            ensure_sandbox_listener(app)?;
            let Some((ref sock_path, _)) = app.sandbox_listener else {
                return Ok(());
            };
            let stream = UnixStream::connect(sock_path)
                .map_err(|e| Failure::assert("sbx-connect", format!("connect sandbox: {e}")))?;
            app.sandboxed = Some(ConnectedTagClient::connect_stream(stream)?);
        }
    }
    app.pump_all();
    Ok(())
}

fn disconnect_client(app: &mut ToplevelTagApp, kind: ClientKind) -> Result<(), Failure> {
    let slots_to_drop: Vec<WindowSlot> = app
        .slots
        .keys()
        .copied()
        .filter(|s| s.client() == kind)
        .collect();
    for slot in slots_to_drop {
        if let Some(entry) = app.slots.remove(&slot) {
            if let Some(wid) = entry.win_id {
                app.retired_window_ids.push(wid);
            }
            if let Some(cli) = app.client_mut(kind) {
                entry.handle.destroy_all(&mut cli.data);
            }
        }
    }
    match kind {
        ClientKind::Regular => {
            app.regular.take();
            app.sandbox_listener.take();
        }
        ClientKind::External => {
            app.external.take();
        }
        ClientKind::Sandboxed => {
            app.sandboxed.take();
        }
    }
    app.pump_all();
    sync_all_slot_modes(app);
    Ok(())
}

fn destroy_and_rebind_manager(app: &mut ToplevelTagApp, kind: ClientKind) -> Result<(), Failure> {
    let Some(cli) = app.client_mut(kind) else {
        return Ok(());
    };
    if let Some(old_mgr) = cli.data.tag_mgr.take() {
        old_mgr.destroy();
    }
    app.pump_all();
    let Some(cli) = app.client_mut(kind) else {
        return Ok(());
    };
    let fresh = cli.rebind_tag_manager()?;
    cli.data.tag_mgr = Some(fresh);
    app.pump_all();
    Ok(())
}

fn create_pre_commit(
    app: &mut ToplevelTagApp,
    slot: WindowSlot,
    tag: Option<TagPreset>,
    desc: Option<DescPreset>,
    map_now: bool,
) -> Result<(), Failure> {
    if app.slots.contains_key(&slot) {
        return Ok(());
    }
    let kind = slot.client();
    let before: HashSet<WindowId> = app.state.core.window_order().iter().copied().collect();
    let Some(cli) = app.client_mut(kind) else {
        return Ok(());
    };
    let mut handle = cli.create_toplevel(slot.app_id(), slot.title())?;
    let expected_tag = if let Some(t) = tag {
        if let Some(ref mgr) = cli.data.tag_mgr {
            mgr.set_toplevel_tag(&handle.toplevel, t.raw());
        }
        t.expected()
    } else {
        None
    };
    let expected_desc = if let Some(d) = desc {
        if let Some(ref mgr) = cli.data.tag_mgr {
            mgr.set_toplevel_description(&handle.toplevel, d.raw());
        }
        d.expected()
    } else {
        None
    };
    handle.wl_surface.commit();
    app.pump_all();

    let created_id = app
        .state
        .core
        .window_order()
        .iter()
        .copied()
        .find(|id| !before.contains(id));

    let expected = expected_rule_for(slot.app_id(), expected_tag.as_deref());
    let cfg_size = app
        .client_mut(kind)
        .and_then(|cli| cli.last_configure(&handle))
        .filter(|cfg| cfg.width > 0 && cfg.height > 0)
        .map(|cfg| (cfg.width, cfg.height));
    let (buf_w, buf_h) = if let Some((cw, ch)) = cfg_size {
        if expected.floating
            && let Some((rw, rh)) = expected.initial_size
            && (cw - rw as i32).abs() > 2
            && (ch - rh as i32).abs() > 2
        {
            app.recorded_failure = Some(Failure::assert(
                "precommit-configure-size",
                format!(
                    "{slot:?}: initial configure ({cw}, {ch}) != rule initial_size ({rw}, {rh})"
                ),
            ));
        }
        (cw, ch)
    } else {
        (640, 480)
    };

    if map_now && let Some(cli) = app.client_mut(kind) {
        cli.attach_buffer(&mut handle, buf_w, buf_h)?;
        app.pump_all();
    }

    let (floating, fullscreen, maximized, stashed) = created_id
        .and_then(|id| app.state.core.window(id))
        .map(|w| (w.floating, w.fullscreen, w.maximized, w.stashed))
        .unwrap_or((expected.floating, false, false, false));

    let entry = SlotEntry {
        handle,
        win_id: created_id,
        expected_tag,
        expected_desc,
        mapped: map_now,
        floating,
        fullscreen,
        maximized,
        stashed,
        modal: false,
        source: expected.source,
        active_rule_id: expected.rule_id,
        user_moved_or_resized: false,
        expected_rule_size: expected.initial_size,
        expected_centered: expected.floating.then_some(expected.centered),
    };
    app.slots.insert(slot, entry);
    sync_all_slot_modes(app);
    Ok(())
}

fn map_pending(app: &mut ToplevelTagApp, slot: WindowSlot) -> Result<(), Failure> {
    let Some(mut entry) = app.slots.remove(&slot) else {
        return Ok(());
    };
    if !entry.mapped
        && let Some(cli) = app.client_mut(slot.client())
    {
        let (buf_w, buf_h) = cli
            .last_configure(&entry.handle)
            .filter(|c| c.width > 0 && c.height > 0)
            .map_or((640, 480), |c| (c.width, c.height));
        cli.attach_buffer(&mut entry.handle, buf_w, buf_h)?;
        entry.mapped = true;
        app.pump_all();
    }
    app.slots.insert(slot, entry);
    sync_all_slot_modes(app);
    Ok(())
}

fn set_tag(app: &mut ToplevelTagApp, slot: WindowSlot, tag: TagPreset) -> Result<(), Failure> {
    let Some(entry) = app.slots.get(&slot) else {
        return Ok(());
    };
    let prev_tag = entry.expected_tag.clone();
    let prev_win_id = entry.win_id;
    let prev_rev = app.state.state_revision;
    let prev_redraw = app.state.needs_redraw;
    let prev_floating = entry.floating;
    let prev_source = entry.source;
    let prev_rule_size = entry.expected_rule_size;
    let prev_centered = entry.expected_centered;
    let toplevel = entry.handle.toplevel.clone();
    let guarded = entry.fullscreen
        || entry.maximized
        || entry.stashed
        || entry.modal
        || !entry.source.allows_rule_reevaluation();
    let kind = slot.client();
    let Some(cli) = app.client_mut(kind) else {
        return Ok(());
    };
    if let Some(ref mgr) = cli.data.tag_mgr {
        mgr.set_toplevel_tag(&toplevel, tag.raw());
    }
    let next_tag = tag.expected();
    app.pump_all();

    if prev_tag == next_tag && prev_win_id.is_some() && app.state.state_revision != prev_rev {
        app.recorded_failure = Some(Failure::assert(
            "tag-noop-revision-churn",
            format!("no-op tag update {tag:?} bumped state_revision for {slot:?}"),
        ));
    }
    if prev_tag == next_tag && !prev_redraw && app.state.needs_redraw && prev_win_id.is_some() {
        app.recorded_failure = Some(Failure::assert(
            "tag-noop-redraw-churn",
            format!("no-op tag update {tag:?} set needs_redraw for {slot:?}"),
        ));
    }

    let Some(entry) = app.slots.get_mut(&slot) else {
        return Ok(());
    };
    entry.expected_tag = next_tag.clone();
    if prev_tag == next_tag {
        return Ok(());
    }
    if guarded {
        entry.floating = prev_floating;
        entry.source = prev_source;
        entry.expected_rule_size = prev_rule_size;
        entry.expected_centered = prev_centered;
        return Ok(());
    }
    let Some(win_id) = prev_win_id else {
        return Ok(());
    };
    let prev_rule_id = entry.active_rule_id;
    let next_outcome = expected_rule_for(slot.app_id(), next_tag.as_deref());
    let rule_changed = prev_rule_id != next_outcome.rule_id;
    let is_pending = app
        .state
        .core
        .window(win_id)
        .is_some_and(|w| w.committed_size.width == 0 || w.committed_size.height == 0);
    entry.source = next_outcome.source;
    entry.active_rule_id = next_outcome.rule_id;
    let centered_changed = prev_centered != Some(next_outcome.centered);
    if !next_outcome.floating {
        entry.floating = false;
        entry.expected_rule_size = None;
        entry.expected_centered = None;
        entry.user_moved_or_resized = false;
    } else if !prev_floating
        || is_pending
        || (rule_changed && (next_outcome.initial_size.is_some() || centered_changed))
    {
        entry.floating = true;
        if next_outcome.initial_size.is_some() || !prev_floating || is_pending {
            entry.expected_rule_size = next_outcome.initial_size;
        }
        entry.expected_centered = Some(next_outcome.centered);
        entry.user_moved_or_resized = false;
    }
    sync_other_slot_modes(app, slot);
    Ok(())
}

fn set_description(
    app: &mut ToplevelTagApp,
    slot: WindowSlot,
    desc: DescPreset,
) -> Result<(), Failure> {
    let Some(entry) = app.slots.get(&slot) else {
        return Ok(());
    };
    let prev_desc = entry.expected_desc.clone();
    let prev_floating = entry.floating;
    let prev_rect = entry
        .win_id
        .and_then(|id| app.state.core.window(id))
        .and_then(|w| w.floating_rect);
    let prev_source = entry.source;
    let prev_rev = app.state.state_revision;
    let prev_redraw = app.state.needs_redraw;
    let win_id = entry.win_id;
    let toplevel = entry.handle.toplevel.clone();
    let Some(cli) = app.client_mut(slot.client()) else {
        return Ok(());
    };
    if let Some(ref mgr) = cli.data.tag_mgr {
        mgr.set_toplevel_description(&toplevel, desc.raw());
    }
    let next_desc = desc.expected();
    app.pump_all();

    if let Some(id) = win_id {
        let now_floating = app.state.core.window(id).is_some_and(|w| w.floating);
        let now_rect = app.state.core.window(id).and_then(|w| w.floating_rect);
        let now_source = app.state.window_placement_source(id);
        if now_floating != prev_floating || now_rect != prev_rect || now_source != prev_source {
            app.recorded_failure = Some(Failure::assert(
                "desc-placement-noop",
                format!("description-only update mutated placement on {slot:?}"),
            ));
        }
        if prev_desc != next_desc && app.state.state_revision == prev_rev {
            app.recorded_failure = Some(Failure::assert(
                "desc-revision-bump",
                format!("description change did not bump state_revision on {slot:?}"),
            ));
        }
        if !prev_redraw && app.state.needs_redraw {
            app.recorded_failure = Some(Failure::assert(
                "desc-redraw-noop",
                format!("description-only update set needs_redraw on {slot:?}"),
            ));
        }
    }
    if let Some(entry) = app.slots.get_mut(&slot) {
        entry.expected_desc = next_desc;
    }
    Ok(())
}

fn toggle_floating(app: &mut ToplevelTagApp, slot: WindowSlot) -> Result<(), Failure> {
    let Some(win_id) = app.slots.get(&slot).and_then(|e| e.win_id) else {
        return Ok(());
    };
    let Some(win) = app.state.core.window(win_id) else {
        return Ok(());
    };
    let was_stashed = win.stashed;
    let prev_source = app.state.window_placement_source(win_id);
    app.state.dispatch(Action::ToggleFloating { id: win_id });
    app.pump_all();
    if let Some(entry) = app.slots.get_mut(&slot)
        && let Some(w) = app.state.core.window(win_id)
    {
        entry.floating = w.floating;
        entry.maximized = w.maximized;
        if !was_stashed {
            entry.user_moved_or_resized = true;
            entry.expected_rule_size = None;
            entry.expected_centered = None;
            if prev_source != PlacementSource::SessionRestore {
                entry.source = PlacementSource::UserOverride;
            }
        }
    }
    sync_all_slot_modes(app);
    Ok(())
}

fn begin_move(app: &mut ToplevelTagApp, slot: WindowSlot) -> Result<(), Failure> {
    let Some(win_id) = app.slots.get(&slot).and_then(|e| e.win_id) else {
        return Ok(());
    };
    let Some(win) = app.state.core.window(win_id) else {
        return Ok(());
    };
    let is_floating = win.floating;
    let is_grabbable = !win.stashed && !win.fullscreen && !app.state.core.is_overview_active();
    let ptr = (
        win.desired_pose.rect.x + win.desired_pose.rect.width * 0.5,
        win.desired_pose.rect.y + 10.0,
    );
    let prev_source = app.state.window_placement_source(win_id);
    app.state.dispatch(Action::BeginMove {
        window: win_id,
        pointer: ptr,
    });
    app.state.dispatch(Action::EndGrab);
    app.pump_all();
    if let Some(entry) = app.slots.get_mut(&slot)
        && is_floating
        && is_grabbable
    {
        entry.user_moved_or_resized = true;
        entry.expected_rule_size = None;
        entry.expected_centered = None;
        if prev_source != PlacementSource::SessionRestore {
            entry.source = PlacementSource::UserOverride;
        }
    }
    sync_all_slot_modes(app);
    Ok(())
}

fn begin_resize(app: &mut ToplevelTagApp, slot: WindowSlot) -> Result<(), Failure> {
    let Some(win_id) = app.slots.get(&slot).and_then(|e| e.win_id) else {
        return Ok(());
    };
    let Some(win) = app.state.core.window(win_id) else {
        return Ok(());
    };
    let is_grabbable = !win.stashed && !win.fullscreen && !app.state.core.is_overview_active();
    let ptr = (
        win.desired_pose.rect.x + win.desired_pose.rect.width,
        win.desired_pose.rect.y + win.desired_pose.rect.height,
    );
    let prev_source = app.state.window_placement_source(win_id);
    app.state.dispatch(Action::BeginResize {
        window: win_id,
        pointer: ptr,
        edges: Some(ResizeEdges::BOTTOM_RIGHT),
    });
    app.state.dispatch(Action::EndGrab);
    app.pump_all();
    let now_floating = app.state.core.window(win_id).is_some_and(|w| w.floating);
    if let Some(entry) = app.slots.get_mut(&slot)
        && is_grabbable
        && now_floating
    {
        entry.floating = true;
        entry.user_moved_or_resized = true;
        entry.expected_rule_size = None;
        entry.expected_centered = None;
        if prev_source != PlacementSource::SessionRestore {
            entry.source = PlacementSource::UserOverride;
        }
    }
    sync_all_slot_modes(app);
    Ok(())
}

fn set_session_restore(app: &mut ToplevelTagApp, slot: WindowSlot) -> Result<(), Failure> {
    let Some(win_id) = app.slots.get(&slot).and_then(|e| e.win_id) else {
        return Ok(());
    };
    app.state
        .record_window_placement(win_id, PlacementSource::SessionRestore, None);
    if let Some(entry) = app.slots.get_mut(&slot) {
        entry.source = PlacementSource::SessionRestore;
    }
    Ok(())
}

fn toggle_fullscreen(app: &mut ToplevelTagApp, slot: WindowSlot) -> Result<(), Failure> {
    let Some(win_id) = app.slots.get(&slot).and_then(|e| e.win_id) else {
        return Ok(());
    };
    let Some(win) = app.state.core.window(win_id) else {
        return Ok(());
    };
    let target = !win.fullscreen;
    app.state.dispatch(Action::SetFullscreen {
        id: win_id,
        fullscreen: target,
    });
    app.pump_all();
    if let Some(entry) = app.slots.get_mut(&slot)
        && let Some(w) = app.state.core.window(win_id)
    {
        entry.fullscreen = w.fullscreen;
    }
    sync_all_slot_modes(app);
    Ok(())
}

fn toggle_maximized(app: &mut ToplevelTagApp, slot: WindowSlot) -> Result<(), Failure> {
    let Some(win_id) = app.slots.get(&slot).and_then(|e| e.win_id) else {
        return Ok(());
    };
    let Some(win) = app.state.core.window(win_id) else {
        return Ok(());
    };
    let target = !win.maximized;
    app.state.dispatch(Action::SetMaximized {
        id: win_id,
        maximized: target,
    });
    app.pump_all();
    if let Some(entry) = app.slots.get_mut(&slot)
        && let Some(w) = app.state.core.window(win_id)
    {
        entry.maximized = w.maximized;
    }
    sync_all_slot_modes(app);
    Ok(())
}

fn toggle_stashed(app: &mut ToplevelTagApp, slot: WindowSlot) -> Result<(), Failure> {
    let Some(win_id) = app.slots.get(&slot).and_then(|e| e.win_id) else {
        return Ok(());
    };
    let Some(win) = app.state.core.window(win_id) else {
        return Ok(());
    };
    if win.stashed {
        let target_workspace = win.workspace;
        app.state.dispatch(Action::UnstashWindow {
            id: win_id,
            target_workspace,
        });
    } else {
        app.state.dispatch(Action::StashWindow(win_id));
    }
    app.pump_all();
    sync_all_slot_modes(app);
    Ok(())
}

fn toggle_modal(app: &mut ToplevelTagApp, slot: WindowSlot) -> Result<(), Failure> {
    let Some(mut entry) = app.slots.remove(&slot) else {
        return Ok(());
    };
    let kind = slot.client();
    let want_modal = !entry.modal;
    if let Some(cli) = app.client_mut(kind) {
        if want_modal {
            if entry.handle.dialog.is_none()
                && let Some(ref wm_dialog) = cli.data.wm_dialog
            {
                let dlg = wm_dialog.get_xdg_dialog(&entry.handle.toplevel, &cli.qh, ());
                entry.handle.dialog = Some(dlg);
            }
            if let Some(ref dlg) = entry.handle.dialog {
                dlg.set_modal();
                entry.modal = true;
            }
        } else {
            if let Some(ref dlg) = entry.handle.dialog {
                dlg.unset_modal();
            }
            entry.modal = false;
        }
        app.pump_all();
    }
    if let Some(wid) = entry.win_id
        && let Some(w) = app.state.core.window(wid)
    {
        entry.floating = w.floating;
        entry.maximized = w.maximized;
        entry.fullscreen = w.fullscreen;
        entry.source = app.state.window_placement_source(wid);
        if want_modal {
            entry.expected_rule_size = None;
            entry.expected_centered = None;
        }
    }
    app.slots.insert(slot, entry);
    sync_all_slot_modes(app);
    Ok(())
}

fn unmap_and_remap(
    app: &mut ToplevelTagApp,
    slot: WindowSlot,
    new_tag: Option<TagPreset>,
) -> Result<(), Failure> {
    let Some(mut entry) = app.slots.remove(&slot) else {
        return Ok(());
    };
    if let Some(old_id) = entry.win_id.take() {
        app.retired_window_ids.push(old_id);
    }
    let kind = slot.client();
    let before: HashSet<WindowId> = app.state.core.window_order().iter().copied().collect();
    if app.client_mut(kind).is_some() {
        let old_buf = entry.handle.buffer.take();
        entry.handle.wl_surface.attach(None, 0, 0);
        entry.handle.wl_surface.commit();
        if let Some(buf) = old_buf {
            buf.destroy();
        }
        entry.handle.mapped = false;
        app.pump_all();
    }
    if let Some(wid) = app.retired_window_ids.last().copied() {
        let meta = app.state.toplevel_tag.window_metadata(wid);
        let src = app.state.window_placement_source(wid);
        if meta != (None, None) || src != PlacementSource::Default {
            app.recorded_failure = Some(Failure::assert(
                "unmap-cleanup",
                format!("stale metadata/source after unmap of {slot:?}: meta={meta:?} src={src:?}"),
            ));
        }
    }
    let next_tag = if let Some(t) = new_tag {
        if let Some(cli) = app.client_mut(kind)
            && let Some(ref mgr) = cli.data.tag_mgr
        {
            mgr.set_toplevel_tag(&entry.handle.toplevel, t.raw());
        }
        t.expected()
    } else {
        entry.expected_tag.clone()
    };
    let expected = expected_rule_for(slot.app_id(), next_tag.as_deref());
    if let Some(cli) = app.client_mut(kind) {
        let (buf_w, buf_h) = expected
            .initial_size
            .filter(|_| expected.floating && !entry.modal)
            .map_or((640, 480), |(w, h)| (w as i32, h as i32));
        cli.attach_buffer(&mut entry.handle, buf_w, buf_h)?;
        entry.handle.mapped = true;
        app.pump_all();
    }
    let new_id = app
        .state
        .core
        .window_order()
        .iter()
        .copied()
        .find(|id| !before.contains(id));
    entry.win_id = new_id;
    entry.expected_tag = next_tag;
    entry.mapped = true;
    entry.fullscreen = false;
    entry.maximized = false;
    entry.stashed = false;
    entry.user_moved_or_resized = false;
    entry.expected_rule_size = if entry.modal {
        None
    } else {
        expected.initial_size
    };
    entry.expected_centered = if entry.modal {
        None
    } else {
        expected.floating.then_some(expected.centered)
    };
    if let Some(wid) = new_id
        && let Some(w) = app.state.core.window(wid)
    {
        entry.floating = w.floating;
        entry.source = app.state.window_placement_source(wid);
    } else {
        entry.floating = expected.floating || entry.modal;
        entry.source = if entry.modal {
            PlacementSource::Default
        } else {
            expected.source
        };
    }
    entry.active_rule_id = if entry.modal { None } else { expected.rule_id };
    app.slots.insert(slot, entry);
    sync_all_slot_modes(app);
    Ok(())
}

fn destroy_toplevel(app: &mut ToplevelTagApp, slot: WindowSlot) -> Result<(), Failure> {
    let Some(entry) = app.slots.remove(&slot) else {
        return Ok(());
    };
    if let Some(wid) = entry.win_id {
        app.retired_window_ids.push(wid);
    }
    if let Some(cli) = app.client_mut(slot.client()) {
        entry.handle.destroy_all(&mut cli.data);
    }
    app.pump_all();
    sync_all_slot_modes(app);
    Ok(())
}
