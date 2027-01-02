// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, HashMap, HashSet};

use kylver_core::{OutputId, WindowId};
use kylver_protocol::wayland::client::zwlr_foreign_toplevel_handle_v1::State as ToplevelState;
use smithay::reexports::wayland_server::Resource;
use tear_host::Failure;
use wayland_client::backend::ObjectId;
use wayland_protocols::ext::workspace::v1::client::{
    ext_workspace_group_handle_v1::GroupCapabilities,
    ext_workspace_handle_v1::{State as WorkspaceState, WorkspaceCapabilities},
};

use super::{ObserverKind, WorkspaceToplevelMgmtApp};

fn check_sandbox_gating(app: &WorkspaceToplevelMgmtApp) -> Result<(), Failure> {
    if let Some((ref sbx, _)) = app.sandboxed
        && (sbx.data.ext_ws_global.is_some() || sbx.data.wlr_ft_global.is_some())
    {
        return Err(Failure::assert(
            "sandbox-leak",
            format!(
                "sandboxed client observed privileged globals: ext_ws={:?} wlr_ft={:?}",
                sbx.data.ext_ws_global, sbx.data.wlr_ft_global
            ),
        ));
    }
    for kind in ObserverKind::ALL {
        let Some(obs) = app.observer(kind) else {
            continue;
        };
        if obs.data.ext_ws_global.map(|(_, v)| v) != Some(1) {
            return Err(Failure::assert(
                "ext-ws-global",
                format!(
                    "{kind:?} expected ext_workspace_manager_v1 v1, got {:?}",
                    obs.data.ext_ws_global
                ),
            ));
        }
        if obs.data.wlr_ft_global.map(|(_, v)| v) != Some(3) {
            return Err(Failure::assert(
                "wlr-ft-global",
                format!(
                    "{kind:?} expected zwlr_foreign_toplevel_manager_v1 v3, got {:?}",
                    obs.data.wlr_ft_global
                ),
            ));
        }
    }
    Ok(())
}

fn server_output_protocol_ids(
    app: &WorkspaceToplevelMgmtApp,
    obs: &super::client::ConnectedObserver,
    output_id: OutputId,
) -> Vec<u32> {
    let Some(server_client) = obs._server_client.as_ref() else {
        return Vec::new();
    };
    let Some(managed) = app
        .state
        .outputs
        .get(output_id)
        .filter(|m| m.is_independent() && m.global.is_some())
    else {
        return Vec::new();
    };
    let mut ids: Vec<u32> = managed
        .wl_output
        .client_outputs(server_client)
        .filter(Resource::is_alive)
        .map(|o| o.id().protocol_id())
        .collect();
    ids.sort_unstable();
    ids.dedup();
    ids
}

fn check_pending_ws_uncommitted(
    app: &WorkspaceToplevelMgmtApp,
    kind: ObserverKind,
    mgr: &super::client::WsManagerRecord,
) -> Result<(), Failure> {
    let Some(pending) = app.pending_ws_checks.get(&kind) else {
        return Ok(());
    };
    if mgr.done_count != pending.done_before {
        return Err(Failure::assert(
            "ws-uncommitted-done",
            format!(
                "{kind:?}: done_count changed before commit ({} -> {})",
                pending.done_before, mgr.done_count
            ),
        ));
    }
    for (&out_id, &expected_ws) in &pending.active_by_output {
        if app
            .state
            .core
            .output(out_id)
            .is_some_and(|o| o.is_independent())
            && app.state.core.active_workspace_on(out_id) != expected_ws
        {
            return Err(Failure::assert(
                "ws-uncommitted-mutation",
                format!(
                    "{kind:?}: output {out_id:?} active workspace mutated before commit ({expected_ws} -> {})",
                    app.state.core.active_workspace_on(out_id)
                ),
            ));
        }
    }
    for (&out_id, &expected_count) in &pending.ws_counts_by_output {
        let actual_count = app
            .state
            .core
            .configured_workspace_summaries_for_output(out_id)
            .len();
        if actual_count != expected_count {
            return Err(Failure::assert(
                "ws-uncommitted-count",
                format!(
                    "{kind:?}: output {out_id:?} workspace count mutated before commit ({expected_count} -> {actual_count})"
                ),
            ));
        }
    }
    Ok(())
}

fn check_ext_ws_observer(
    app: &WorkspaceToplevelMgmtApp,
    kind: ObserverKind,
) -> Result<(), Failure> {
    let Some(obs) = app.observer(kind) else {
        return Ok(());
    };
    let Some(mgr) = obs.data.primary_ws() else {
        return Ok(());
    };
    if let Some(ref msg) = mgr.violation {
        return Err(Failure::assert(
            "ext-ws-lifecycle",
            format!("{kind:?}: {msg}"),
        ));
    }
    if mgr.finished {
        if mgr.events_after_finished {
            return Err(Failure::assert(
                "ext-ws-after-finished",
                format!("{kind:?}: received events after finished"),
            ));
        }
        return Ok(());
    }
    if mgr.done_count < 1 {
        return Err(Failure::assert(
            "ext-ws-initial-done",
            format!("{kind:?}: missing initial done event"),
        ));
    }
    check_pending_ws_uncommitted(app, kind, mgr)?;

    let expected_outputs = app.independent_output_ids();
    let live_groups: Vec<_> = mgr
        .live_groups()
        .into_iter()
        .filter(|(gid, group)| {
            if !group.destroyed_by_client {
                return true;
            }
            mgr.live_workspaces_in_group(gid)
                .first()
                .and_then(|(_, w)| w.id.as_deref())
                .is_some_and(|sid| {
                    expected_outputs
                        .iter()
                        .any(|oid| sid.starts_with(&format!("output-{}:", oid.0)))
                })
        })
        .collect();
    if live_groups.len() != expected_outputs.len() {
        return Err(Failure::assert(
            "ext-ws-group-count",
            format!(
                "{kind:?}: live groups {} != independent outputs {}",
                live_groups.len(),
                expected_outputs.len()
            ),
        ));
    }

    let mut matched_outputs = HashSet::new();
    let mut seen_ws_ids = HashSet::new();
    for (gid, group) in live_groups {
        if group.capabilities != Some(GroupCapabilities::empty()) {
            return Err(Failure::assert(
                "ext-ws-group-caps",
                format!("{kind:?}: unexpected group caps {:?}", group.capabilities),
            ));
        }
        let live_ws = mgr.live_workspaces_in_group(gid);
        let sample_id = live_ws
            .first()
            .and_then(|(_, w)| w.id.as_deref())
            .ok_or_else(|| {
                Failure::assert(
                    "ext-ws-empty-group",
                    format!("{kind:?}: group has no workspaces"),
                )
            })?;
        let output_id = expected_outputs
            .iter()
            .copied()
            .find(|oid| sample_id.starts_with(&format!("output-{}:", oid.0)))
            .ok_or_else(|| {
                Failure::assert(
                    "ext-ws-group-output-id",
                    format!("{kind:?}: group workspace id {sample_id:?} matches no live output"),
                )
            })?;
        if !matched_outputs.insert(output_id) {
            return Err(Failure::assert(
                "ext-ws-dup-group",
                format!("{kind:?}: duplicate group for output {output_id:?}"),
            ));
        }

        if !group.destroyed_by_client {
            let mut got_outs: Vec<u32> = group
                .outputs
                .iter()
                .filter(|id| !obs.data.released_output_ids.contains(*id))
                .map(ObjectId::protocol_id)
                .collect();
            got_outs.sort_unstable();
            got_outs.dedup();
            let want_outs = server_output_protocol_ids(app, obs, output_id);
            if got_outs != want_outs {
                return Err(Failure::assert(
                    "ext-ws-group-outputs",
                    format!(
                        "{kind:?}: output {output_id:?} entered={got_outs:?} != expected={want_outs:?}"
                    ),
                ));
            }
        }

        let summaries = app
            .state
            .core
            .configured_workspace_summaries_for_output(output_id);
        let active_ws = app.state.core.active_workspace_on(output_id);
        let live_ws: Vec<_> = live_ws
            .into_iter()
            .filter(|(_, ws)| {
                if !ws.destroyed_by_client {
                    return true;
                }
                ws.id
                    .as_deref()
                    .and_then(|s| s.strip_prefix(&format!("output-{}:ws-", output_id.0)))
                    .and_then(|s| s.parse::<u32>().ok())
                    .is_some_and(|idx| summaries.iter().any(|s| s.id == idx))
            })
            .collect();
        let prefix = format!("output-{}:ws-", output_id.0);
        let destroyed_for_output = mgr
            .workspaces
            .values()
            .filter(|w| {
                w.destroyed_by_client
                    && !w.removed
                    && w.id
                        .as_deref()
                        .and_then(|s| s.strip_prefix(&prefix))
                        .and_then(|s| s.parse::<u32>().ok())
                        .is_some_and(|idx| summaries.iter().any(|s| s.id == idx))
            })
            .count();
        let expected_ws_count = summaries.len().saturating_sub(destroyed_for_output);
        if (!group.destroyed_by_client && live_ws.len() != expected_ws_count)
            || (group.destroyed_by_client && live_ws.len() > expected_ws_count)
        {
            return Err(Failure::assert(
                "ext-ws-count",
                format!(
                    "{kind:?}: output {output_id:?} live ws {} != expected {expected_ws_count}",
                    live_ws.len(),
                ),
            ));
        }
        let mut seen_coords = HashSet::new();
        for (_, ws) in live_ws {
            if ws.id_count != 1 || ws.id_changed {
                return Err(Failure::assert(
                    "ext-ws-id-stability",
                    format!(
                        "{kind:?}: id_count={} id_changed={} for {:?}",
                        ws.id_count, ws.id_changed, ws.id
                    ),
                ));
            }
            let ws_id = ws
                .id
                .as_deref()
                .ok_or_else(|| Failure::assert("ext-ws-missing-id", "missing workspace id"))?;
            if ws_id.is_empty() || !seen_ws_ids.insert(ws_id.to_owned()) {
                return Err(Failure::assert(
                    "ext-ws-id-unique",
                    format!("{kind:?}: empty or duplicate workspace id {ws_id:?}"),
                ));
            }
            let expected_idx: u32 = ws_id
                .strip_prefix(&format!("output-{}:ws-", output_id.0))
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| {
                    Failure::assert(
                        "ext-ws-id-format",
                        format!("{kind:?}: unexpected workspace id format {ws_id:?}"),
                    )
                })?;
            let Some(summary) = summaries.iter().find(|s| s.id == expected_idx) else {
                return Err(Failure::assert(
                    "ext-ws-extra",
                    format!("{kind:?}: unexpected workspace {expected_idx} on {output_id:?}"),
                ));
            };
            if ws.destroyed_by_client {
                continue;
            }
            if ws.name.as_deref() != Some(expected_idx.to_string().as_str()) {
                return Err(Failure::assert(
                    "ext-ws-name",
                    format!("{kind:?}: name {:?} != {expected_idx}", ws.name),
                ));
            }
            let coord = expected_idx.saturating_sub(1);
            if ws.coordinates.as_deref() != Some(&[coord][..]) || !seen_coords.insert(coord) {
                return Err(Failure::assert(
                    "ext-ws-coords",
                    format!(
                        "{kind:?}: bad coordinates {:?} for ws {expected_idx}",
                        ws.coordinates
                    ),
                ));
            }
            if ws.capabilities != Some(WorkspaceCapabilities::Activate) {
                return Err(Failure::assert(
                    "ext-ws-caps",
                    format!("{kind:?}: unexpected ws caps {:?}", ws.capabilities),
                ));
            }
            let mut want_state = WorkspaceState::empty();
            if summary.active || summary.id == active_ws {
                want_state |= WorkspaceState::Active;
            }
            if app
                .state
                .core
                .workspace_has_urgent_on(output_id, expected_idx)
            {
                want_state |= WorkspaceState::Urgent;
            }
            if ws.state != Some(want_state) {
                return Err(Failure::assert(
                    "ext-ws-state",
                    format!(
                        "{kind:?}: output {output_id:?} ws {expected_idx} state={:?} != want={want_state:?}",
                        ws.state
                    ),
                ));
            }
        }
    }
    Ok(())
}

fn check_ft_observer(app: &WorkspaceToplevelMgmtApp, kind: ObserverKind) -> Result<(), Failure> {
    let Some(obs) = app.observer(kind) else {
        return Ok(());
    };
    let ft = &obs.data.ft;
    if ft.finished {
        if ft.events_after_finished {
            return Err(Failure::assert(
                "ft-after-finished",
                format!("{kind:?}: received events after manager finished"),
            ));
        }
        return Ok(());
    }
    if let Some(ref msg) = ft.parent_creation_violation {
        return Err(Failure::assert("ft-parent-ref", format!("{kind:?}: {msg}")));
    }
    if ft.handles.values().any(|h| h.events_after_closed) {
        return Err(Failure::assert(
            "ft-after-closed",
            format!("{kind:?}: received events after handle closed"),
        ));
    }

    let focused = (!app.state.core.is_locked())
        .then(|| app.state.core.focused_window())
        .flatten();
    let mut expected: BTreeMap<WindowId, (String, String, Option<OutputId>, Vec<ToplevelState>)> =
        BTreeMap::new();
    for entry in app.windows.values() {
        let Some(wid) = entry.win_id else {
            continue;
        };
        let Some(win) = app.state.core.window(wid) else {
            continue;
        };
        let out_id = app.state.core.output_for_window(wid).filter(|&oid| {
            app.state
                .outputs
                .get(oid)
                .is_some_and(|m| m.is_independent() && m.global.is_some())
        });
        let mut states = Vec::new();
        if win.maximized {
            states.push(ToplevelState::Maximized);
        }
        if win.minimized {
            states.push(ToplevelState::Minimized);
        }
        if focused == Some(wid) {
            states.push(ToplevelState::Activated);
        }
        if ft.version >= 2 && win.fullscreen {
            states.push(ToplevelState::Fullscreen);
        }
        expected.insert(
            wid,
            (entry.title.clone(), entry.app_id.clone(), out_id, states),
        );
    }

    let live_handles: Vec<(
        &wayland_client::backend::ObjectId,
        &super::client::FtHandleRecord,
    )> = ft
        .handles
        .iter()
        .filter(|(_, h)| !h.closed && !h.destroyed_by_client)
        .collect();
    if live_handles.len() > expected.len() {
        return Err(Failure::assert(
            "ft-handle-count",
            format!(
                "{kind:?}: live handles {} > expected windows {}",
                live_handles.len(),
                expected.len()
            ),
        ));
    }
    let expected_non_destroyed = expected.len().saturating_sub(
        ft.handles
            .values()
            .filter(|h| h.destroyed_by_client && !h.closed)
            .count(),
    );
    if live_handles.len() < expected_non_destroyed {
        return Err(Failure::assert(
            "ft-handle-missing",
            format!(
                "{kind:?}: live handles {} < expected non-destroyed windows {}",
                live_handles.len(),
                expected_non_destroyed
            ),
        ));
    }

    let mut matched = HashSet::new();
    for (hid, rec) in &live_handles {
        if ft.version < 3 && !rec.parent_events.is_empty() {
            return Err(Failure::assert(
                "ft-v-parent-leak",
                format!("{kind:?} (v{}): received parent event", ft.version),
            ));
        }
        if ft.version < 2 && rec.states.contains(&ToplevelState::Fullscreen) {
            return Err(Failure::assert(
                "ft-v1-fullscreen-leak",
                format!("{kind:?} (v{}): received fullscreen state", ft.version),
            ));
        }
        if rec.destroyed_by_client {
            continue;
        }
        if rec.done_count < 1 {
            return Err(Failure::assert(
                "ft-missing-done",
                format!("{kind:?}: handle {hid:?} has done_count=0"),
            ));
        }
        let (&wid, (want_title, _want_app_id, want_out, want_states)) = expected
            .iter()
            .find(|(wid, (t, a, _, _))| {
                !matched.contains(*wid)
                    && rec.title.as_deref() == Some(t.as_str())
                    && rec.app_id.as_deref() == Some(a.as_str())
            })
            .ok_or_else(|| {
                Failure::assert(
                    "ft-unmatched-handle",
                    format!(
                        "{kind:?}: handle title={:?} app_id={:?} matches no expected window",
                        rec.title, rec.app_id
                    ),
                )
            })?;
        matched.insert(wid);
        let mut got_outs: Vec<u32> = rec
            .outputs
            .iter()
            .filter(|id| !obs.data.released_output_ids.contains(*id))
            .map(ObjectId::protocol_id)
            .collect();
        got_outs.sort_unstable();
        got_outs.dedup();
        let want_outs =
            want_out.map_or_else(Vec::new, |oid| server_output_protocol_ids(app, obs, oid));
        if got_outs != want_outs {
            return Err(Failure::assert(
                "ft-outputs",
                format!(
                    "{kind:?}: window {wid:?} ({want_title}) outputs={got_outs:?} != want={want_outs:?}"
                ),
            ));
        }
        let mut got_states = rec.states.clone();
        got_states.sort_by_key(|s| *s as u32);
        let mut want_sorted = want_states.clone();
        want_sorted.sort_by_key(|s| *s as u32);
        if got_states != want_sorted {
            return Err(Failure::assert(
                "ft-states",
                format!(
                    "{kind:?}: window {wid:?} ({want_title}) states={got_states:?} != want={want_sorted:?}"
                ),
            ));
        }
        if ft.version >= 3
            && let Some(ref pid) = rec.parent
            && !obs.data.destroyed_parent_ft_ids.contains(pid)
            && !ft.handles.contains_key(pid)
        {
            return Err(Failure::assert(
                "ft-dangling-parent",
                format!("{kind:?}: window {wid:?} references unknown parent {pid:?}"),
            ));
        }
    }

    // Verify metadata-matched live handles in case titles are unique (all WindowSlot titles are unique unless renamed identically).
    if ft.version >= 3 {
        let mut win_to_hid: HashMap<WindowId, &ObjectId> = HashMap::new();
        for (hid, rec) in &live_handles {
            if let Some((wid, _)) = app.windows.values().find_map(|entry| {
                let wid = entry.win_id?;
                (rec.title.as_deref() == Some(entry.title.as_str())
                    && rec.app_id.as_deref() == Some(entry.app_id.as_str()))
                .then_some((wid, ()))
            }) {
                win_to_hid.insert(wid, *hid);
            }
        }
        for entry in app.windows.values() {
            let Some(wid) = entry.win_id else {
                continue;
            };
            let Some(&hid) = win_to_hid.get(&wid) else {
                continue;
            };
            let rec = &ft.handles[hid];
            if rec.destroyed_by_client {
                continue;
            }
            let want_parent_wid = entry
                .parent
                .and_then(|ps| app.windows.get(&ps))
                .and_then(|pe| pe.win_id)
                .filter(|&pid| pid != wid && app.state.windows.contains_key(&pid));
            let want_parent_hid = want_parent_wid.and_then(|pid| win_to_hid.get(&pid).copied());
            let want_parent_destroyed =
                want_parent_hid.is_some_and(|pid| obs.data.destroyed_parent_ft_ids.contains(pid));
            let prev_parent_destroyed = rec
                .parent
                .as_ref()
                .is_some_and(|pid| obs.data.destroyed_parent_ft_ids.contains(pid));
            if !want_parent_destroyed
                && !prev_parent_destroyed
                && rec.parent.as_ref() != want_parent_hid
            {
                return Err(Failure::assert(
                    "ft-parent-mismatch",
                    format!(
                        "{kind:?}: window {wid:?} ({}) parent={:?} != want={want_parent_hid:?}",
                        entry.title, rec.parent
                    ),
                ));
            }
        }
    }

    Ok(())
}

pub fn check_invariants(app: &mut WorkspaceToplevelMgmtApp) -> Result<(), Failure> {
    if let Some(fail) = app.recorded_failure.clone() {
        return Err(fail);
    }
    if let Some(ref err) = app.protocol_error {
        return Err(Failure::assert(
            "wayland-protocol-error",
            format!("unexpected Wayland protocol error: {err}"),
        ));
    }
    check_sandbox_gating(app)?;

    let expected_ws_mgrs = app.active_ws_manager_count();
    let actual_ws_mgrs = app.state.ext_workspace.bound_manager_count();
    if actual_ws_mgrs != expected_ws_mgrs {
        return Err(Failure::assert(
            "ext-ws-mgr-count",
            format!("bound ext_workspace managers {actual_ws_mgrs} != expected {expected_ws_mgrs}"),
        ));
    }
    let expected_ft_mgrs = app.active_ft_manager_count();
    let actual_ft_mgrs = app.state.wlr_foreign_toplevel.bound_manager_count();
    if actual_ft_mgrs != expected_ft_mgrs {
        return Err(Failure::assert(
            "wlr-ft-mgr-count",
            format!(
                "bound wlr_foreign_toplevel managers {actual_ft_mgrs} != expected {expected_ft_mgrs}"
            ),
        ));
    }

    for kind in ObserverKind::ALL {
        if kind.has_ext_ws() {
            check_ext_ws_observer(app, kind)?;
        }
        check_ft_observer(app, kind)?;
    }

    // Confirm app.windows matches compositor state.windows.
    let expected_wins: HashSet<WindowId> = app.windows.values().filter_map(|e| e.win_id).collect();
    let actual_wins: HashSet<WindowId> = app.state.windows.keys().copied().collect();
    if expected_wins != actual_wins {
        return Err(Failure::assert(
            "app-window-set",
            format!("expected windows {expected_wins:?} != actual {actual_wins:?}"),
        ));
    }

    if !app.state.core.is_locked()
        && !app.state.core.is_overview_active()
        && !app.independent_output_ids().is_empty()
        && let Some(focused_wid) = app.state.core.focused_window()
    {
        let focused_out = app.state.core.focused_output();
        if app.state.core.output_for_window(focused_wid) != Some(focused_out) {
            return Err(Failure::assert(
                "focused-window-output-mismatch",
                format!(
                    "focused_window {focused_wid:?} is on {:?} while focused_output is {focused_out:?}",
                    app.state.core.output_for_window(focused_wid)
                ),
            ));
        }
    }

    Ok(())
}
