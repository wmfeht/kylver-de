// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_core::{Action, CloseOverviewMode, OutputId, WindowId};
use kylver_protocol::ipc::OutputSummary;
use wayland_client::Proxy;
use wayland_client::protocol::wl_output::WlOutput;

use super::client::ConnectedObserver;
use super::probes;
use super::{
    FullscreenTarget, MgmtAction, ObserverKind, PendingWsCheck, ReconfigKind, UnsupportedWsOp,
    WindowEntry, WindowSlot, WorkspaceToplevelMgmtApp,
};

fn output_by_idx(app: &WorkspaceToplevelMgmtApp, idx: usize) -> Option<OutputId> {
    let list = app.independent_output_ids();
    if list.is_empty() {
        return None;
    }
    Some(list[idx.min(list.len() - 1)])
}

fn ws_group_and_handle_for_output(
    app: &WorkspaceToplevelMgmtApp,
    obs: ObserverKind,
    output_id: OutputId,
) -> Option<(
    wayland_protocols::ext::workspace::v1::client::ext_workspace_group_handle_v1::ExtWorkspaceGroupHandleV1,
    BTreeMap<u32, wayland_protocols::ext::workspace::v1::client::ext_workspace_handle_v1::ExtWorkspaceHandleV1>,
)>{
    let obs_ref = app.observer(obs)?;
    let mgr = obs_ref.data.primary_ws()?;
    let prefix = format!("output-{}:ws-", output_id.0);
    for (gid, group) in mgr.live_groups() {
        let mut ws_map = BTreeMap::new();
        let mut matched = false;
        for (_, ws) in mgr.live_workspaces_in_group(gid) {
            if let Some(id_str) = ws.id.as_deref()
                && let Some(idx) = id_str
                    .strip_prefix(&prefix)
                    .and_then(|s| s.parse::<u32>().ok())
            {
                matched = true;
                if !ws.destroyed_by_client
                    && let Some(ref h) = ws.handle
                {
                    ws_map.insert(idx, h.clone());
                }
            }
        }
        if matched {
            let group_h = group.handle.clone()?;
            if group.destroyed_by_client {
                return None;
            }
            return Some((group_h, ws_map));
        }
    }
    None
}

fn ft_handle_for_slot(
    app: &WorkspaceToplevelMgmtApp,
    obs: ObserverKind,
    slot: WindowSlot,
) -> Option<(
    wayland_client::backend::ObjectId,
    kylver_protocol::wayland::client::zwlr_foreign_toplevel_handle_v1::ZwlrForeignToplevelHandleV1,
)> {
    let entry = app.windows.get(&slot)?;
    let obs_ref = app.observer(obs)?;
    let rec = obs_ref.data.ft.handles.values().find(|r| {
        !r.closed
            && !r.destroyed_by_client
            && r.title.as_deref() == Some(entry.title.as_str())
            && r.app_id.as_deref() == Some(entry.app_id.as_str())
    })?;
    let h = rec.handle.clone()?;
    Some((h.id(), h))
}

fn bound_wl_output_for_id(
    app: &WorkspaceToplevelMgmtApp,
    obs: ObserverKind,
    output_id: OutputId,
) -> Option<WlOutput> {
    let name = app.state.outputs.get(output_id)?.info.name.clone();
    app.observer(obs)?.data.bound_output_by_name(&name)
}

fn record_pending_snapshot(app: &mut WorkspaceToplevelMgmtApp, obs: ObserverKind) {
    if app.pending_ws_checks.contains_key(&obs) {
        return;
    }
    let Some(done_before) = app
        .observer(obs)
        .and_then(|o| o.data.primary_ws())
        .map(|m| m.done_count)
    else {
        return;
    };
    let mut active_by_output = BTreeMap::new();
    let mut ws_counts_by_output = BTreeMap::new();
    for oid in app.independent_output_ids() {
        active_by_output.insert(oid, app.state.core.active_workspace_on(oid));
        ws_counts_by_output.insert(
            oid,
            app.state
                .core
                .configured_workspace_summaries_for_output(oid)
                .len(),
        );
    }
    app.pending_ws_checks.insert(
        obs,
        PendingWsCheck {
            done_before,
            active_by_output,
            ws_counts_by_output,
        },
    );
}

fn clear_pending_snapshots(app: &mut WorkspaceToplevelMgmtApp) {
    app.pending_ws_checks.clear();
}

fn handle_add_output(app: &mut WorkspaceToplevelMgmtApp, mirrored: bool) {
    let seq = app.next_output_seq;
    app.next_output_seq += 1;
    let mirror_of = if mirrored {
        app.primary_output_name()
    } else {
        None
    };
    if mirrored && mirror_of.is_none() {
        return;
    }
    let name = if mirrored {
        format!("MIR-{seq}")
    } else {
        format!("DP-{seq}")
    };
    let x = i32::try_from(1280 * seq).unwrap_or(1280);
    let id = app.state.add_output(OutputSummary {
        name,
        width: 1280,
        height: 720,
        refresh_mhz: 60_000,
        scale_120: 120,
        x,
        y: 0,
        enabled: true,
        mirror_of,
        ..OutputSummary::default()
    });
    if mirrored {
        app.mirrored_outputs.push(id);
    } else {
        app.secondary_outputs.push(id);
    }
    clear_pending_snapshots(app);
    app.pump_all();
}

fn handle_reconfigure_secondary(app: &mut WorkspaceToplevelMgmtApp, kind: ReconfigKind) {
    let Some(&oid) = app.secondary_outputs.first() else {
        return;
    };
    let Some(mut summary) = app.state.outputs.get(oid).map(|m| m.info.clone()) else {
        return;
    };
    let primary_name = app
        .state
        .outputs
        .iter()
        .find(|m| m.id != oid && m.is_independent())
        .map(|m| m.info.name.clone());
    match kind {
        ReconfigKind::Disable => {
            summary.enabled = false;
            summary.mirror_of = None;
        }
        ReconfigKind::Enable => {
            summary.enabled = true;
            summary.mirror_of = None;
        }
        ReconfigKind::MirrorPrimary => {
            let Some(target_name) = primary_name else {
                return;
            };
            summary.enabled = true;
            summary.mirror_of = Some(target_name);
        }
        ReconfigKind::Unmirror => {
            summary.enabled = true;
            summary.mirror_of = None;
        }
        ReconfigKind::Rename => {
            let seq = app.next_output_seq;
            app.next_output_seq += 1;
            summary.name = format!("HDMI-{seq}");
        }
    }
    let _ = app.state.reconfigure_output(oid, summary);
    clear_pending_snapshots(app);
    app.pump_all();
}

fn handle_create_window(
    app: &mut WorkspaceToplevelMgmtApp,
    slot: WindowSlot,
    parent: Option<WindowSlot>,
) {
    if app.windows.contains_key(&slot) {
        return;
    }
    let Some(app_client) = app.app_client.as_ref() else {
        return;
    };
    let parent_tl = parent.and_then(|ps| app.windows.get(&ps).map(|e| &e.handle.toplevel));
    let title = slot.base_title().to_owned();
    let app_id = slot.base_app_id().to_owned();
    let handle = match app_client.create_window(&title, &app_id, parent_tl, true) {
        Ok(h) => h,
        Err(f) => {
            app.recorded_failure = Some(f);
            return;
        }
    };
    let existing: Vec<WindowId> = app.state.windows.keys().copied().collect();
    app.pump_all();
    let new_win = app
        .state
        .windows
        .keys()
        .copied()
        .find(|id| !existing.contains(id));
    app.windows.insert(
        slot,
        WindowEntry {
            handle,
            win_id: new_win,
            title,
            app_id,
            parent: parent.filter(|ps| app.windows.contains_key(ps)),
        },
    );
}

fn handle_destroy_window(app: &mut WorkspaceToplevelMgmtApp, slot: WindowSlot) {
    let Some(entry) = app.windows.remove(&slot) else {
        return;
    };
    for child in app.windows.values_mut() {
        if child.parent == Some(slot) {
            child.parent = None;
        }
    }
    entry.handle.destroy();
    clear_pending_snapshots(app);
    app.pump_all();
}

fn handle_queue_unsupported(
    app: &mut WorkspaceToplevelMgmtApp,
    obs: ObserverKind,
    op: UnsupportedWsOp,
) {
    let Some(oid) = output_by_idx(app, 0) else {
        return;
    };
    let Some((group_h, ws_map)) = ws_group_and_handle_for_output(app, obs, oid) else {
        return;
    };
    let Some(ws1) = ws_map.get(&1).cloned() else {
        return;
    };
    record_pending_snapshot(app, obs);
    match op {
        UnsupportedWsOp::Deactivate => ws1.deactivate(),
        UnsupportedWsOp::AssignSameManager => ws1.assign(&group_h),
        UnsupportedWsOp::CreateWorkspace => group_h.create_workspace("tear-new".to_owned()),
        UnsupportedWsOp::Remove => ws1.remove(),
    }
    app.pump_all();
}

fn handle_set_fullscreen(
    app: &mut WorkspaceToplevelMgmtApp,
    obs: ObserverKind,
    slot: WindowSlot,
    target: FullscreenTarget,
) {
    let Some((_, ft_h)) = ft_handle_for_slot(app, obs, slot) else {
        return;
    };
    let Some(obs_ref) = app.observer(obs) else {
        return;
    };
    if obs_ref.data.ft.version < 2 {
        return;
    }
    let wl_out = match target {
        FullscreenTarget::None => None,
        FullscreenTarget::FirstOutput => {
            let Some(oid) = output_by_idx(app, 0) else {
                return;
            };
            let Some(out) = bound_wl_output_for_id(app, obs, oid) else {
                return;
            };
            Some(out)
        }
        FullscreenTarget::SecondOutput => {
            let list = app.independent_output_ids();
            let Some(&oid) = list.get(1) else {
                return;
            };
            let Some(out) = bound_wl_output_for_id(app, obs, oid) else {
                return;
            };
            Some(out)
        }
        FullscreenTarget::MirroredOutput => {
            let Some(&oid) = app.mirrored_outputs.first() else {
                return;
            };
            let Some(out) = bound_wl_output_for_id(app, obs, oid) else {
                return;
            };
            Some(out)
        }
    };
    ft_h.set_fullscreen(wl_out.as_ref());
    clear_pending_snapshots(app);
    app.pump_all();
}

fn handle_toggle_lock(app: &mut WorkspaceToplevelMgmtApp) {
    let is_locked = app.state.core.is_locked();
    if is_locked {
        if let Some(ref mut locker) = app.locker {
            locker.unlock();
        }
        app.pump_all();
    } else {
        let res = app
            .locker
            .as_mut()
            .map(super::client::ConnectedLocker::lock)
            .transpose();
        if let Err(f) = res {
            app.recorded_failure = Some(f);
            return;
        }
        app.pump_all();
        let _ = app.state.mark_all_outputs_locked_frame_presented();
        app.pump_all();
    }
    clear_pending_snapshots(app);
}

fn handle_reconnect_observer(app: &mut WorkspaceToplevelMgmtApp, obs_kind: ObserverKind) {
    if let Some(old) = app.take_observer(obs_kind) {
        old.release_resources();
    }
    clear_pending_snapshots(app);
    app.pump_all();
    let auto_out = !matches!(obs_kind, ObserverKind::ObsLate);
    let new_obs = ConnectedObserver::connect_pair(
        &mut app.display,
        auto_out,
        obs_kind.has_ext_ws(),
        Some(obs_kind.ft_version()),
    );
    match new_obs {
        Ok(obs) => app.set_observer(obs_kind, obs),
        Err(f) => {
            app.recorded_failure = Some(f);
            return;
        }
    }
    app.pump_all();
}

pub fn apply_action(app: &mut WorkspaceToplevelMgmtApp, action: MgmtAction) {
    match action {
        MgmtAction::AddOutput => handle_add_output(app, false),
        MgmtAction::AddMirroredOutput => handle_add_output(app, true),
        MgmtAction::RemoveSecondaryOutput => {
            if let Some(oid) = app.secondary_outputs.pop() {
                app.state.remove_output(oid);
                clear_pending_snapshots(app);
                app.pump_all();
            }
        }
        MgmtAction::ReconfigureSecondaryOutput { kind } => {
            handle_reconfigure_secondary(app, kind);
        }
        MgmtAction::SetWorkspaceCount { count } => {
            app.state.dispatch(Action::SetWorkspaceCount(count));
            clear_pending_snapshots(app);
            app.pump_all();
        }
        MgmtAction::SwitchWorkspaceDirect { output_idx, ws_idx } => {
            if let Some(oid) = output_by_idx(app, output_idx) {
                app.state.dispatch(Action::SwitchWorkspaceOnOutput {
                    output: oid,
                    workspace: ws_idx,
                });
                clear_pending_snapshots(app);
                app.pump_all();
            }
        }
        MgmtAction::SetUrgent { slot, urgent } => {
            if let Some(wid) = app.windows.get(&slot).and_then(|e| e.win_id) {
                app.state.dispatch(Action::SetUrgent { id: wid, urgent });
                clear_pending_snapshots(app);
                app.pump_all();
            }
        }
        MgmtAction::FocusWindowDirect { slot } => {
            if let Some(wid) = app.windows.get(&slot).and_then(|e| e.win_id) {
                app.state.dispatch(Action::FocusWindow { id: wid });
                clear_pending_snapshots(app);
                app.pump_all();
            }
        }
        MgmtAction::ToggleOverview => {
            if app.state.core.is_overview_active() {
                app.state.dispatch(Action::CloseOverview {
                    mode: CloseOverviewMode::Cancel,
                });
            } else {
                app.state.dispatch(Action::OpenOverview);
            }
            clear_pending_snapshots(app);
            app.pump_all();
        }
        MgmtAction::CreateWindow { slot, parent } => handle_create_window(app, slot, parent),
        MgmtAction::UpdateWindowTitle { slot, alt } => {
            if let Some(entry) = app.windows.get_mut(&slot) {
                let next = if alt {
                    format!("{} *", slot.base_title())
                } else {
                    slot.base_title().to_owned()
                };
                entry.title.clone_from(&next);
                entry.handle.toplevel.set_title(next);
                entry.handle.surface.commit();
                app.pump_all();
            }
        }
        MgmtAction::UpdateWindowAppId { slot, alt } => {
            if let Some(entry) = app.windows.get_mut(&slot) {
                let next = if alt {
                    format!("{}.Alt", slot.base_app_id())
                } else {
                    slot.base_app_id().to_owned()
                };
                entry.app_id.clone_from(&next);
                entry.handle.toplevel.set_app_id(next);
                entry.handle.surface.commit();
                app.pump_all();
            }
        }
        MgmtAction::ReparentWindow { slot, parent } => {
            let creates_cycle = parent.is_some_and(|mut cur| {
                let mut seen = 0;
                while seen < 8 {
                    if cur == slot {
                        return true;
                    }
                    let Some(next) = app.windows.get(&cur).and_then(|e| e.parent) else {
                        return false;
                    };
                    cur = next;
                    seen += 1;
                }
                true
            });
            if creates_cycle {
                return;
            }
            let parent_tl =
                parent.and_then(|ps| app.windows.get(&ps).map(|e| e.handle.toplevel.clone()));
            if let Some(entry) = app.windows.get_mut(&slot) {
                let effective_parent = parent.filter(|_| parent_tl.is_some());
                entry.parent = effective_parent;
                entry.handle.toplevel.set_parent(parent_tl.as_ref());
                entry.handle.surface.commit();
                app.pump_all();
            }
        }
        MgmtAction::MoveWindowToOutput { slot, output_idx } => {
            if let Some(wid) = app.windows.get(&slot).and_then(|e| e.win_id)
                && let Some(oid) = output_by_idx(app, output_idx)
            {
                app.state.dispatch(Action::MoveWindowToOutput {
                    window: wid,
                    output: oid,
                });
                clear_pending_snapshots(app);
                app.pump_all();
            }
        }
        MgmtAction::DestroyWindow { slot } => handle_destroy_window(app, slot),
        MgmtAction::QueueWorkspaceActivate {
            obs,
            output_idx,
            ws_idx,
        } => {
            let Some(oid) = output_by_idx(app, output_idx) else {
                return;
            };
            let Some((_, ws_map)) = ws_group_and_handle_for_output(app, obs, oid) else {
                return;
            };
            let Some(ws_h) = ws_map.get(&ws_idx).cloned() else {
                return;
            };
            record_pending_snapshot(app, obs);
            ws_h.activate();
            app.pump_all();
        }
        MgmtAction::QueueWorkspaceUnsupported { obs, op } => {
            handle_queue_unsupported(app, obs, op);
        }
        MgmtAction::CommitWorkspaceOps { obs } => {
            let mgr = app
                .observer(obs)
                .and_then(|o| o.data.primary_ws())
                .and_then(|m| m.handle.clone());
            if let Some(mgr) = mgr {
                mgr.commit();
                app.pending_ws_checks.remove(&obs);
                clear_pending_snapshots(app);
                app.pump_all();
            }
        }
        MgmtAction::DestroyWorkspaceGroupHandle { obs, output_idx } => {
            let Some(oid) = output_by_idx(app, output_idx) else {
                return;
            };
            let Some((group_h, _)) = ws_group_and_handle_for_output(app, obs, oid) else {
                return;
            };
            let gid = group_h.id();
            group_h.destroy();
            if let Some(g) = app
                .observer_mut(obs)
                .and_then(|o| o.data.primary_ws_mut())
                .and_then(|m| m.groups.get_mut(&gid))
            {
                g.destroyed_by_client = true;
            }
            app.pump_all();
        }
        MgmtAction::DestroyWorkspaceHandle {
            obs,
            output_idx,
            ws_idx,
        } => {
            let Some(oid) = output_by_idx(app, output_idx) else {
                return;
            };
            let Some((_, ws_map)) = ws_group_and_handle_for_output(app, obs, oid) else {
                return;
            };
            let Some(ws_h) = ws_map.get(&ws_idx).cloned() else {
                return;
            };
            let wid = ws_h.id();
            ws_h.destroy();
            if let Some(mgr) = app.observer_mut(obs).and_then(|o| o.data.primary_ws_mut()) {
                if let Some(w) = mgr.workspaces.get_mut(&wid) {
                    w.destroyed_by_client = true;
                }
                if let Some(gid) = mgr.ws_to_group.remove(&wid)
                    && let Some(g) = mgr.groups.get_mut(&gid)
                {
                    g.workspaces.retain(|id| id != &wid);
                }
            }
            app.pump_all();
        }
        MgmtAction::StopAndRebindExtWorkspace { obs } => {
            if let Some(obs_ref) = app.observer_mut(obs)
                && let Some(mgr) = obs_ref.data.primary_ws().and_then(|m| m.handle.clone())
            {
                mgr.stop();
                app.pending_ws_checks.remove(&obs);
            }
            app.pump_all();
            if let Some(obs_ref) = app.observer_mut(obs)
                && let Err(f) = obs_ref.rebind_primary_ws_manager()
            {
                app.recorded_failure = Some(f);
                return;
            }
            app.pump_all();
        }
        MgmtAction::ToplevelActivate { obs, slot } => {
            let Some((_, ft_h)) = ft_handle_for_slot(app, obs, slot) else {
                return;
            };
            let Some(seat) = app
                .observer(obs)
                .and_then(|o| o.data.seats.first().cloned())
            else {
                return;
            };
            ft_h.activate(&seat);
            clear_pending_snapshots(app);
            app.pump_all();
        }
        MgmtAction::ToplevelClose { obs, slot } => {
            let Some((_, ft_h)) = ft_handle_for_slot(app, obs, slot) else {
                return;
            };
            ft_h.close();
            app.pump_all();
        }
        MgmtAction::ToplevelSetMaximized { obs, slot, enabled } => {
            let Some((_, ft_h)) = ft_handle_for_slot(app, obs, slot) else {
                return;
            };
            if enabled {
                ft_h.set_maximized();
            } else {
                ft_h.unset_maximized();
            }
            clear_pending_snapshots(app);
            app.pump_all();
        }
        MgmtAction::XdgSetMinimized { slot } => {
            if let Some(entry) = app.windows.get(&slot) {
                entry.handle.toplevel.set_minimized();
                clear_pending_snapshots(app);
                app.pump_all();
            }
        }
        MgmtAction::ToplevelSetMinimized { obs, slot, enabled } => {
            handle_set_minimized(app, obs, slot, enabled);
        }
        MgmtAction::ToplevelSetFullscreen { obs, slot, target } => {
            handle_set_fullscreen(app, obs, slot, target);
        }
        MgmtAction::ToplevelSetRect { obs, slot, clear } => {
            let Some((_, ft_h)) = ft_handle_for_slot(app, obs, slot) else {
                return;
            };
            let Some(comp) = app.observer(obs).and_then(|o| o.data.compositor.clone()) else {
                return;
            };
            let Some(qh) = app.observer(obs).map(|o| o.qh.clone()) else {
                return;
            };
            let surf = comp.create_surface(&qh, ());
            if clear {
                ft_h.set_rectangle(&surf, 0, 0, 0, 0);
            } else {
                ft_h.set_rectangle(&surf, -4, 12, 100, 40);
            }
            app.pump_all();
            surf.destroy();
            app.pump_all();
        }
        MgmtAction::DestroyToplevelHandle { obs, slot } => {
            let Some((hid, ft_h)) = ft_handle_for_slot(app, obs, slot) else {
                return;
            };
            ft_h.destroy();
            if let Some(obs_ref) = app.observer_mut(obs) {
                obs_ref.data.destroyed_parent_ft_ids.insert(hid.clone());
                if let Some(rec) = obs_ref.data.ft.handles.get_mut(&hid) {
                    rec.destroyed_by_client = true;
                }
            }
            app.pump_all();
        }
        MgmtAction::StopAndRebindForeignToplevel { obs } => {
            if let Some(obs_ref) = app.observer_mut(obs)
                && let Some(mgr) = obs_ref.data.ft.handle.clone()
            {
                mgr.stop();
            }
            app.pump_all();
            if let Some(obs_ref) = app.observer_mut(obs)
                && let Err(f) = obs_ref.rebind_ft_manager(obs.ft_version())
            {
                app.recorded_failure = Some(f);
                return;
            }
            app.pump_all();
        }
        MgmtAction::BindLateOutputs { obs } => {
            if let Some(obs_ref) = app.observer_mut(obs) {
                let _ = obs_ref.bind_unbound_outputs();
            }
            clear_pending_snapshots(app);
            app.pump_all();
        }
        MgmtAction::ReleaseOutputs { obs } => {
            if let Some(obs_ref) = app.observer_mut(obs) {
                obs_ref.release_all_outputs();
            }
            clear_pending_snapshots(app);
            app.pump_all();
        }
        MgmtAction::ReconnectObserver { obs } => handle_reconnect_observer(app, obs),
        MgmtAction::ToggleLock => handle_toggle_lock(app),
        MgmtAction::Probe { kind } => {
            if let Err(f) = probes::run_probe(app, kind) {
                app.recorded_failure = Some(f);
            }
            clear_pending_snapshots(app);
        }
    }
}

fn handle_set_minimized(
    app: &mut WorkspaceToplevelMgmtApp,
    obs: ObserverKind,
    slot: WindowSlot,
    enabled: bool,
) {
    let Some((_, ft_h)) = ft_handle_for_slot(app, obs, slot) else {
        return;
    };
    if enabled {
        ft_h.set_minimized();
    } else {
        ft_h.unset_minimized();
    }
    clear_pending_snapshots(app);
    app.pump_all();
}
