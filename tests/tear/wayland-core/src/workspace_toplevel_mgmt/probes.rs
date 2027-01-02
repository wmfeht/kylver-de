// SPDX-License-Identifier: MIT

mod minimize;

use kylver_compositor::security_context::SecurityContextHost;
use kylver_compositor::state::KylverState;
use kylver_core::{Action, OutputId, Size};
use kylver_protocol::ipc::OutputSummary;
use kylver_protocol::wayland::client::zwlr_foreign_toplevel_handle_v1::{
    Error as HandleError, State as ToplevelState,
};
use smithay::reexports::wayland_server::Display;
use tear_host::Failure;
use tempfile::TempDir;
use wayland_client::Proxy;
use wayland_protocols::ext::workspace::v1::client::{
    ext_workspace_group_handle_v1::GroupCapabilities,
    ext_workspace_handle_v1::{State as WorkspaceState, WorkspaceCapabilities},
};

use super::client::{ConnectedApp, ConnectedLocker, ConnectedObserver, WsLifecycleEvent};
use super::{ProbeKind, WorkspaceToplevelMgmtApp};
use kylver_tear_support::wayland::{create_headless_display, pump_client_once, pump_server_only};

struct MiniEnv {
    tmp: TempDir,
    display: Display<KylverState>,
    state: KylverState,
    sec_host: SecurityContextHost,
    seq: u32,
}

impl MiniEnv {
    fn new(name: &str) -> Result<Self, Failure> {
        let tmp =
            TempDir::new().map_err(|e| Failure::assert("mini-tmp", format!("TempDir: {e}")))?;
        let (display, state) = create_headless_display(name, Size::new(1280, 720))?;
        let sec_host = SecurityContextHost::new()
            .map_err(|e| Failure::assert("mini-sec", format!("SecurityContextHost::new: {e}")))?;
        Ok(Self {
            tmp,
            display,
            state,
            sec_host,
            seq: 1,
        })
    }

    fn next_sock(&mut self, prefix: &str) -> std::path::PathBuf {
        let s = self.seq;
        self.seq += 1;
        self.tmp.path().join(format!("{prefix}-{s}.sock"))
    }

    fn pump_obs(&mut self, obs: &mut ConnectedObserver) -> Option<String> {
        let dh = self.display.handle();
        let mut first_err = None;
        for _ in 0..8 {
            let _ = obs.conn.flush();
            self.sec_host.poll(&mut self.state, &dh);
            pump_server_only(&mut self.display, &mut self.state);
            if let Some(err) = pump_client_once(&obs.conn, &mut obs.queue, &mut obs.data)
                && first_err.is_none()
            {
                first_err = Some(err);
            }
        }
        first_err
    }

    fn pump_app_obs(
        &mut self,
        app: &mut ConnectedApp,
        obs: &mut ConnectedObserver,
    ) -> Option<String> {
        let dh = self.display.handle();
        let mut first_err = None;
        for _ in 0..8 {
            let _ = app.conn.flush();
            let _ = obs.conn.flush();
            self.sec_host.poll(&mut self.state, &dh);
            pump_server_only(&mut self.display, &mut self.state);
            if let Some(err) = pump_client_once(&app.conn, &mut app.queue, &mut app.data)
                && first_err.is_none()
            {
                first_err = Some(err);
            }
            if let Some(err) = pump_client_once(&obs.conn, &mut obs.queue, &mut obs.data)
                && first_err.is_none()
            {
                first_err = Some(err);
            }
        }
        first_err
    }

    fn pump_app_obs_locker(
        &mut self,
        app: &mut ConnectedApp,
        obs: &mut ConnectedObserver,
        locker: &mut ConnectedLocker,
    ) -> Option<String> {
        let mut first_err = None;
        for _ in 0..8 {
            let _ = app.conn.flush();
            let _ = obs.conn.flush();
            let _ = locker.conn.flush();
            pump_server_only(&mut self.display, &mut self.state);
            for err in [
                pump_client_once(&app.conn, &mut app.queue, &mut app.data),
                pump_client_once(&obs.conn, &mut obs.queue, &mut obs.data),
                pump_client_once(&locker.conn, &mut locker.queue, &mut locker.data),
            ]
            .into_iter()
            .flatten()
            {
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }
        first_err
    }

    fn add_output(&mut self, name: &str, x: i32, mirror_of: Option<&str>) -> OutputId {
        self.state.add_output(OutputSummary {
            name: name.to_owned(),
            width: 1280,
            height: 720,
            refresh_mhz: 60_000,
            scale_120: 120,
            x,
            y: 0,
            enabled: true,
            mirror_of: mirror_of.map(str::to_owned),
            ..OutputSummary::default()
        })
    }
}

fn check(cond: bool, tag: &str, msg: impl Into<String>) -> Result<(), Failure> {
    if cond {
        Ok(())
    } else {
        Err(Failure::assert(tag, msg.into()))
    }
}

fn no_err(tag: &str, err: Option<String>) -> Result<(), Failure> {
    match err {
        None => Ok(()),
        Some(e) => Err(Failure::assert(
            tag,
            format!("unexpected protocol error: {e}"),
        )),
    }
}

fn ws_handle_by_name(
    obs: &ConnectedObserver,
    mgr_tag: u8,
    group_idx: usize,
    ws_name: &str,
) -> Result<
    wayland_protocols::ext::workspace::v1::client::ext_workspace_handle_v1::ExtWorkspaceHandleV1,
    Failure,
> {
    let mgr = obs
        .data
        .ws_managers
        .get(&mgr_tag)
        .ok_or_else(|| Failure::assert("probe-ws-mgr", "missing ws manager"))?;
    let (gid, _) = mgr
        .live_groups()
        .into_iter()
        .nth(group_idx)
        .ok_or_else(|| Failure::assert("probe-ws-group", "missing ws group"))?;
    let (_, rec) = mgr
        .ws_by_name(gid, ws_name)
        .ok_or_else(|| Failure::assert("probe-ws-name", format!("missing ws {ws_name}")))?;
    rec.handle
        .clone()
        .ok_or_else(|| Failure::assert("probe-ws-handle", "missing ws handle"))
}

fn probe_sandbox_gating() -> Result<(), Failure> {
    let mut env = MiniEnv::new("probe-sbx")?;
    let mut creator = ConnectedApp::connect(&mut env.display)?;
    let mut unsandboxed = ConnectedObserver::connect_pair(&mut env.display, true, true, Some(3))?;
    no_err("sbx-init", env.pump_app_obs(&mut creator, &mut unsandboxed))?;

    let sock = env.next_sock("sbx");
    let (stream, close_write) = creator.create_sandboxed_stream(
        &mut env.display,
        &mut env.state,
        &mut env.sec_host,
        sock,
        "org.tear.SandboxedBar",
        "inst-sbx",
    )?;
    let mut sbx = ConnectedObserver::connect_stream(stream, true, false, None)?;
    no_err("sbx-pump", env.pump_obs(&mut sbx))?;

    check(
        unsandboxed.data.ext_ws_global.map(|(_, v)| v) == Some(1),
        "sbx-unsbx-ws",
        "unsandboxed client must see ext_workspace_manager_v1 v1",
    )?;
    check(
        unsandboxed.data.wlr_ft_global.map(|(_, v)| v) == Some(3),
        "sbx-unsbx-ft",
        "unsandboxed client must see zwlr_foreign_toplevel_manager_v1 v3",
    )?;
    check(
        sbx.data.ext_ws_global.is_none(),
        "sbx-hide-ws",
        "sandboxed client must not see ext_workspace_manager_v1",
    )?;
    check(
        sbx.data.wlr_ft_global.is_none(),
        "sbx-hide-ft",
        "sandboxed client must not see zwlr_foreign_toplevel_manager_v1",
    )?;

    sbx.release_resources();
    drop(close_write);
    unsandboxed.release_resources();
    Ok(())
}

fn probe_ext_ws_init_and_late_bind() -> Result<(), Failure> {
    let mut env = MiniEnv::new("probe-ws-init")?;
    let mut obs = ConnectedObserver::connect_pair(&mut env.display, false, true, None)?;
    no_err("ws-init", env.pump_obs(&mut obs))?;

    let mgr = obs
        .data
        .primary_ws()
        .ok_or_else(|| Failure::assert("ws-mgr", "missing"))?;
    check(
        mgr.done_count == 1,
        "ws-init-done",
        "expected 1 initial done",
    )?;
    check(
        matches!(mgr.event_log.last(), Some(WsLifecycleEvent::Done)),
        "ws-init-ends-done",
        "initial batch must end in done",
    )?;
    let live_groups = mgr.live_groups();
    check(live_groups.len() == 1, "ws-init-group", "expected 1 group")?;
    let (gid, group) = live_groups[0];
    check(
        group.capabilities == Some(GroupCapabilities::empty()),
        "ws-init-gcaps",
        "expected empty group capabilities",
    )?;
    check(
        group.outputs.is_empty(),
        "ws-init-no-out",
        "late client should have no entered outputs yet",
    )?;
    for idx in 1..=5_u32 {
        let (_, ws) = mgr
            .ws_by_name(gid, &idx.to_string())
            .ok_or_else(|| Failure::assert("ws-init-missing", format!("missing ws {idx}")))?;
        check(
            ws.coordinates.as_deref() == Some(&[idx - 1][..]),
            "ws-init-coords",
            "bad 1D coordinates",
        )?;
        check(
            ws.capabilities == Some(WorkspaceCapabilities::Activate),
            "ws-init-wcaps",
            "expected Activate capability",
        )?;
        let expected = if idx == 1 {
            WorkspaceState::Active
        } else {
            WorkspaceState::empty()
        };
        check(
            ws.state == Some(expected),
            "ws-init-state",
            "bad initial ws state",
        )?;
    }

    let first_gid = gid.clone();
    let done_before = mgr.done_count;
    let first_out = obs.bind_unbound_outputs();
    check(
        first_out.len() == 1,
        "ws-late-bind-count",
        "expected 1 output",
    )?;
    no_err("ws-late-bind", env.pump_obs(&mut obs))?;
    let mgr = obs.data.primary_ws().unwrap();
    check(
        mgr.groups[&first_gid].outputs == vec![first_out[0].id()],
        "ws-late-enter",
        "expected output_enter on late bind",
    )?;
    check(
        mgr.done_count == done_before + 1,
        "ws-late-done",
        "expected done after late bind",
    )?;

    obs.release_all_outputs();
    no_err("ws-release", env.pump_obs(&mut obs))?;
    let re_outs = obs.bind_unbound_outputs();
    no_err("ws-rebind", env.pump_obs(&mut obs))?;
    let mgr = obs.data.primary_ws().unwrap();
    check(
        mgr.groups[&first_gid].outputs.contains(&re_outs[0].id()),
        "ws-rebind-enter",
        "expected output_enter after release + rebind",
    )?;
    check(
        mgr.violation.is_none(),
        "ws-init-viol",
        format!("{:?}", mgr.violation),
    )?;
    obs.release_resources();
    Ok(())
}

fn assert_ws_leave_and_removed_before_group_removed(
    log: &[WsLifecycleEvent],
    expected_ws_count: usize,
) -> Result<(), Failure> {
    let group_removed_pos = log
        .iter()
        .position(|e| matches!(e, WsLifecycleEvent::GroupRemoved(_)))
        .ok_or_else(|| Failure::assert("ws-topo-grem", "missing GroupRemoved"))?;
    let leave_count = log[..group_removed_pos]
        .iter()
        .filter(|e| matches!(e, WsLifecycleEvent::WorkspaceLeave { .. }))
        .count();
    let ws_rem_count = log[..group_removed_pos]
        .iter()
        .filter(|e| matches!(e, WsLifecycleEvent::WorkspaceRemoved(_)))
        .count();
    check(
        leave_count == expected_ws_count && ws_rem_count == expected_ws_count,
        "ws-topo-order",
        format!(
            "expected {expected_ws_count} leaves and ws_removed before group_removed, got leaves={leave_count} ws_rem={ws_rem_count} log={log:?}"
        ),
    )?;
    check(
        matches!(log.last(), Some(WsLifecycleEvent::Done)),
        "ws-topo-done",
        "topology batch must end in done",
    )?;
    Ok(())
}

fn probe_ext_ws_topology_and_rename() -> Result<(), Failure> {
    let mut env = MiniEnv::new("probe-ws-topo")?;
    let mut obs = ConnectedObserver::connect_pair(&mut env.display, true, true, None)?;
    no_err("ws-topo-init", env.pump_obs(&mut obs))?;

    let _mir = env.add_output("MIR-1", 0, Some("kylver-0"));
    no_err("ws-topo-mir", env.pump_obs(&mut obs))?;
    check(
        obs.data.primary_ws().unwrap().live_groups().len() == 1,
        "ws-topo-no-mir-group",
        "mirrored output must not create group",
    )?;

    let out2 = env.add_output("DP-2", 1280, None);
    no_err("ws-topo-add2", env.pump_obs(&mut obs))?;
    check(
        obs.data.primary_ws().unwrap().live_groups().len() == 2,
        "ws-topo-add2-cnt",
        "expected 2 groups",
    )?;

    // Mirror DP-2 -> must emit workspace_leave + ws_removed strictly before group_removed.
    obs.data.primary_ws_mut().unwrap().reset_event_log();
    let mut info = env.state.outputs.get(out2).unwrap().info.clone();
    info.mirror_of = Some("kylver-0".to_owned());
    env.state
        .reconfigure_output(out2, info)
        .map_err(|e| Failure::assert("ws-topo-mirror", e))?;
    no_err("ws-topo-mirror-pump", env.pump_obs(&mut obs))?;
    assert_ws_leave_and_removed_before_group_removed(&obs.data.primary_ws().unwrap().event_log, 5)?;

    // Unmirror -> group returns.
    let mut info = env.state.outputs.get(out2).unwrap().info.clone();
    info.mirror_of = None;
    env.state
        .reconfigure_output(out2, info)
        .map_err(|e| Failure::assert("ws-topo-unmirror", e))?;
    no_err("ws-topo-unmirror-pump", env.pump_obs(&mut obs))?;
    check(
        obs.data.primary_ws().unwrap().live_groups().len() == 2,
        "ws-topo-unmirror-cnt",
        "expected 2 groups after unmirror",
    )?;

    // Disable -> leave + ws_removed before group_removed.
    obs.data.primary_ws_mut().unwrap().reset_event_log();
    let mut info = env.state.outputs.get(out2).unwrap().info.clone();
    info.enabled = false;
    env.state
        .reconfigure_output(out2, info)
        .map_err(|e| Failure::assert("ws-topo-disable", e))?;
    no_err("ws-topo-disable-pump", env.pump_obs(&mut obs))?;
    assert_ws_leave_and_removed_before_group_removed(&obs.data.primary_ws().unwrap().event_log, 5)?;

    // Re-enable then rename -> old wl_output left, new wl_output entered.
    let mut info = env.state.outputs.get(out2).unwrap().info.clone();
    info.enabled = true;
    env.state
        .reconfigure_output(out2, info)
        .map_err(|e| Failure::assert("ws-topo-reenable", e))?;
    no_err("ws-topo-reenable-pump", env.pump_obs(&mut obs))?;
    obs.data.primary_ws_mut().unwrap().reset_event_log();
    let mut info = env.state.outputs.get(out2).unwrap().info.clone();
    info.name = "DP-2-NEW".to_owned();
    env.state
        .reconfigure_output(out2, info)
        .map_err(|e| Failure::assert("ws-topo-rename", e))?;
    no_err("ws-topo-rename-pump", env.pump_obs(&mut obs))?;
    let log = &obs.data.primary_ws().unwrap().event_log;
    check(
        log.iter()
            .any(|e| matches!(e, WsLifecycleEvent::GroupOutputLeave { .. })),
        "ws-topo-rename-leave",
        "rename must emit output_leave for retired global",
    )?;
    check(
        log.iter()
            .any(|e| matches!(e, WsLifecycleEvent::GroupOutputEnter { .. })),
        "ws-topo-rename-enter",
        "rename must emit output_enter for new global",
    )?;

    // Remove output -> leave + ws_removed before group_removed.
    obs.data.primary_ws_mut().unwrap().reset_event_log();
    env.state.remove_output(out2);
    no_err("ws-topo-rem-pump", env.pump_obs(&mut obs))?;
    assert_ws_leave_and_removed_before_group_removed(&obs.data.primary_ws().unwrap().event_log, 5)?;
    check(
        obs.data.primary_ws().unwrap().violation.is_none(),
        "ws-topo-viol",
        format!("{:?}", obs.data.primary_ws().unwrap().violation),
    )?;
    obs.release_resources();
    Ok(())
}

fn probe_ext_ws_commit_cap_and_isolation() -> Result<(), Failure> {
    let mut env = MiniEnv::new("probe-ws-commit")?;
    let mut obs = ConnectedObserver::connect_pair(&mut env.display, true, true, None)?;
    let mut other = ConnectedObserver::connect_pair(&mut env.display, true, true, None)?;
    no_err("ws-com-init", env.pump_obs(&mut obs))?;
    no_err("ws-com-init2", env.pump_obs(&mut other))?;

    // Bind a SECOND manager on the SAME client for true wire-level cross-manager assign.
    let tag2 = obs.bind_extra_ws_manager()?;
    no_err("ws-com-extra", env.pump_obs(&mut obs))?;
    check(
        env.state.ext_workspace.bound_manager_count() == 3,
        "ws-com-mgr-cnt",
        "expected 3 bound ext_workspace managers",
    )?;

    let mgr1 = obs.data.ws_managers[&0].handle.clone().unwrap();
    let g1_id = obs.data.ws_managers[&0].live_groups()[0].0.clone();
    let g1 = obs.data.ws_managers[&0].groups[&g1_id]
        .handle
        .clone()
        .unwrap();
    let g2_id = obs.data.ws_managers[&tag2].live_groups()[0].0.clone();
    let g2 = obs.data.ws_managers[&tag2].groups[&g2_id]
        .handle
        .clone()
        .unwrap();

    let ws1 = ws_handle_by_name(&obs, 0, 0, "1")?;
    let ws2 = ws_handle_by_name(&obs, 0, 0, "2")?;
    let ws3 = ws_handle_by_name(&obs, 0, 0, "3")?;
    let ws4 = ws_handle_by_name(&obs, 0, 0, "4")?;
    let ws5 = ws_handle_by_name(&obs, 0, 0, "5")?;

    // Multiple activations in one commit -> zero mutation and zero done before commit, 1 done after.
    let done_before = obs.data.ws_managers[&0].done_count;
    let other_done_before = other.data.ws_managers[&0].done_count;
    obs.data.ws_managers.get_mut(&0).unwrap().reset_event_log();
    ws2.activate();
    ws4.activate();
    ws3.activate();
    no_err("ws-com-pre", env.pump_obs(&mut obs))?;
    check(
        env.state.core.active_workspace() == 1,
        "ws-com-no-early-mut",
        "workspace mutated before commit",
    )?;
    check(
        obs.data.ws_managers[&0].done_count == done_before,
        "ws-com-no-early-done",
        "done emitted before commit",
    )?;
    mgr1.commit();
    no_err("ws-com-commit", env.pump_obs(&mut obs))?;
    no_err("ws-com-other", env.pump_obs(&mut other))?;
    check(
        env.state.core.active_workspace() == 3,
        "ws-com-applied",
        "expected ws 3 active",
    )?;
    check(
        obs.data.ws_managers[&0].done_count == done_before + 1,
        "ws-com-one-done",
        "expected exactly 1 done on multi-activate commit",
    )?;
    check(
        other.data.ws_managers[&0].done_count == other_done_before + 1,
        "ws-com-other-done",
        "other manager should receive 1 atomic delta",
    )?;

    // Net-noop commit (4 -> 3 starting at 3) emits 0 done events.
    let done_noop = obs.data.ws_managers[&0].done_count;
    ws4.activate();
    ws3.activate();
    mgr1.commit();
    no_err("ws-com-noop", env.pump_obs(&mut obs))?;
    check(
        obs.data.ws_managers[&0].done_count == done_noop,
        "ws-com-noop-done",
        "net-noop commit must not emit done",
    )?;

    // Unsupported ops & same-client cross-manager assign ignored gracefully.
    ws1.deactivate();
    ws2.assign(&g1);
    ws2.assign(&g2);
    g1.create_workspace("dev".to_owned());
    ws5.remove();
    mgr1.commit();
    no_err("ws-com-unsup", env.pump_obs(&mut obs))?;
    check(
        env.state.core.active_workspace() == 3 && env.state.core.workspace_count() == 5,
        "ws-com-unsup-noop",
        "unsupported ops must be ignored",
    )?;

    // Removed/stale handle ignored on commit.
    env.state.dispatch(Action::SetWorkspaceCount(6));
    no_err("ws-com-grow", env.pump_obs(&mut obs))?;
    let ws6 = ws_handle_by_name(&obs, 0, 0, "6")?;
    ws6.activate();
    env.state.dispatch(Action::SetWorkspaceCount(5));
    no_err("ws-com-shrink", env.pump_obs(&mut obs))?;
    mgr1.commit();
    no_err("ws-com-stale", env.pump_obs(&mut obs))?;
    check(
        env.state.core.active_workspace() == 3,
        "ws-com-stale-ignored",
        "stale ws activated",
    )?;

    // Destroyed handle ignored on commit.
    let ws4_id = ws4.id();
    ws4.activate();
    ws4.destroy();
    obs.data
        .ws_managers
        .get_mut(&0)
        .unwrap()
        .workspaces
        .get_mut(&ws4_id)
        .unwrap()
        .destroyed_by_client = true;
    mgr1.commit();
    no_err("ws-com-destroyed", env.pump_obs(&mut obs))?;
    check(
        env.state.core.active_workspace() == 3,
        "ws-com-destroyed-ignored",
        "destroyed ws handle should not activate on commit",
    )?;

    // Queue cap (MAX_PENDING_WORKSPACE_OPS = 1024): 1024th op (ws2) runs, 1025th (ws5) dropped!
    for _ in 0..1023 {
        ws1.activate();
    }
    ws2.activate(); // op #1024
    ws5.activate(); // op #1025 -> dropped!
    mgr1.commit();
    no_err("ws-com-cap", env.pump_obs(&mut obs))?;
    check(
        env.state.core.active_workspace() == 2,
        "ws-com-cap-enforced",
        format!(
            "expected queue cap to keep op #1024 (ws 2) and drop #1025 (ws 5), got ws {}",
            env.state.core.active_workspace()
        ),
    )?;

    // Overflow resets after commit so subsequent activate(ws5) works.
    ws5.activate();
    mgr1.commit();
    no_err("ws-com-post-cap", env.pump_obs(&mut obs))?;
    check(
        env.state.core.active_workspace() == 5,
        "ws-com-cap-reset",
        "overflow flag must reset on commit",
    )?;

    obs.release_resources();
    other.release_resources();
    Ok(())
}

fn probe_ext_ws_urgency_and_stop() -> Result<(), Failure> {
    let mut env = MiniEnv::new("probe-ws-urg")?;
    let mut app = ConnectedApp::connect(&mut env.display)?;
    let mut obs = ConnectedObserver::connect_pair(&mut env.display, true, true, None)?;
    no_err("ws-urg-init", env.pump_app_obs(&mut app, &mut obs))?;

    let w1 = app.create_window("Urg", "org.tear.Urg", None, true)?;
    no_err("ws-urg-map", env.pump_app_obs(&mut app, &mut obs))?;
    let win_id = *env.state.windows.keys().next().unwrap();

    // Urgency on focused visible window is ignored.
    env.state.dispatch(Action::SetUrgent {
        id: win_id,
        urgent: true,
    });
    no_err("ws-urg-foc", env.pump_app_obs(&mut app, &mut obs))?;
    let g1_id = obs.data.primary_ws().unwrap().live_groups()[0].0.clone();
    check(
        obs.data
            .primary_ws()
            .unwrap()
            .ws_by_name(&g1_id, "1")
            .unwrap()
            .1
            .state
            == Some(WorkspaceState::Active),
        "ws-urg-foc-ignored",
        "urgent on focused visible window should be ignored",
    )?;

    // Switch to ws 2, set urgent on ws 1 window -> ws 1 Urgent.
    env.state.dispatch(Action::SwitchWorkspace(2));
    env.state.dispatch(Action::SetUrgent {
        id: win_id,
        urgent: true,
    });
    no_err("ws-urg-set", env.pump_app_obs(&mut app, &mut obs))?;
    check(
        obs.data
            .primary_ws()
            .unwrap()
            .ws_by_name(&g1_id, "1")
            .unwrap()
            .1
            .state
            == Some(WorkspaceState::Urgent),
        "ws-urg-flag",
        "expected Urgent bit on ws 1",
    )?;

    // Focus clears urgency.
    env.state.dispatch(Action::SwitchWorkspace(1));
    env.state.dispatch(Action::FocusWindow { id: win_id });
    no_err("ws-urg-clear", env.pump_app_obs(&mut app, &mut obs))?;
    check(
        obs.data
            .primary_ws()
            .unwrap()
            .ws_by_name(&g1_id, "1")
            .unwrap()
            .1
            .state
            == Some(WorkspaceState::Active),
        "ws-urg-cleared",
        "focus must clear Urgent bit",
    )?;

    // Closing urgent window on inactive ws clears urgency.
    env.state.dispatch(Action::SwitchWorkspace(2));
    env.state.dispatch(Action::SetUrgent {
        id: win_id,
        urgent: true,
    });
    no_err("ws-urg-set2", env.pump_app_obs(&mut app, &mut obs))?;
    w1.destroy();
    no_err("ws-urg-close", env.pump_app_obs(&mut app, &mut obs))?;
    check(
        obs.data
            .primary_ws()
            .unwrap()
            .ws_by_name(&g1_id, "1")
            .unwrap()
            .1
            .state
            == Some(WorkspaceState::empty()),
        "ws-urg-close-clears",
        "closing urgent window must clear Urgent bit",
    )?;

    // Stop discards pending ops and emits finished.
    let mgr = obs.data.primary_ws().unwrap().handle.clone().unwrap();
    let ws3 = ws_handle_by_name(&obs, 0, 0, "3")?;
    ws3.activate();
    mgr.stop();
    no_err("ws-stop", env.pump_app_obs(&mut app, &mut obs))?;
    check(
        obs.data.primary_ws().unwrap().finished,
        "ws-stop-fin",
        "expected finished",
    )?;
    check(
        env.state.core.active_workspace() == 2,
        "ws-stop-discard",
        "stop must discard pending ops",
    )?;
    check(
        env.state.ext_workspace.bound_manager_count() == 0,
        "ws-stop-cnt",
        "manager should be removed on stop",
    )?;

    // Old workspace handle after stop is ignored.
    ws3.activate();
    no_err("ws-post-stop-handle", env.pump_app_obs(&mut app, &mut obs))?;
    check(
        env.state.core.active_workspace() == 2,
        "ws-post-stop-noop",
        "old ws handle must be inert after stop",
    )?;

    // wayland-backend-rs removes the object on destructor event `finished`, so a subsequent
    // request in the same flush fails signature lookup and kills the client with EPROTO.
    let mut bad = ConnectedObserver::connect_pair(&mut env.display, true, true, None)?;
    no_err("ws-bad-init", env.pump_obs(&mut bad))?;
    let bad_mgr = bad.data.primary_ws().unwrap().handle.clone().unwrap();
    let ws4 = ws_handle_by_name(&bad, 0, 0, "4")?;
    ws4.activate();
    bad_mgr.stop();
    bad_mgr.commit();
    let proto_err = env.pump_obs(&mut bad);
    let _ = bad.conn.flush();
    let srv_err = env.display.dispatch_clients(&mut env.state).is_err();
    let _ = env.display.flush_clients();
    let flush_err = bad.conn.flush().is_err();
    let read_err = bad.queue.prepare_read().is_some_and(|g| match g.read() {
        Ok(0) => true,
        Err(wayland_client::backend::WaylandError::Io(e))
            if e.kind() == std::io::ErrorKind::WouldBlock =>
        {
            false
        }
        Err(_) => true,
        Ok(_) => false,
    });
    check(
        proto_err.is_some() || srv_err || flush_err || read_err,
        "ws-post-stop-commit-err",
        "sending commit after stop must raise protocol error or disconnect client",
    )?;
    check(
        env.state.core.active_workspace() == 2,
        "ws-post-stop-commit-noop",
        "commit sent after stop must not apply queued ops",
    )?;

    obs.release_resources();
    Ok(())
}

fn probe_ft_version_gating() -> Result<(), Failure> {
    let mut env = MiniEnv::new("probe-ft-ver")?;
    let mut app = ConnectedApp::connect(&mut env.display)?;
    let mut v1 = ConnectedObserver::connect_pair(&mut env.display, true, false, Some(1))?;
    let mut v2 = ConnectedObserver::connect_pair(&mut env.display, true, false, Some(2))?;
    let mut v3 = ConnectedObserver::connect_pair(&mut env.display, true, false, Some(3))?;
    for _ in 0..8 {
        let _ = app.conn.flush();
        let _ = v1.conn.flush();
        let _ = v2.conn.flush();
        let _ = v3.conn.flush();
        pump_server_only(&mut env.display, &mut env.state);
        no_err(
            "ft-v-a",
            pump_client_once(&app.conn, &mut app.queue, &mut app.data),
        )?;
        no_err(
            "ft-v-1",
            pump_client_once(&v1.conn, &mut v1.queue, &mut v1.data),
        )?;
        no_err(
            "ft-v-2",
            pump_client_once(&v2.conn, &mut v2.queue, &mut v2.data),
        )?;
        no_err(
            "ft-v-3",
            pump_client_once(&v3.conn, &mut v3.queue, &mut v3.data),
        )?;
    }

    let w1 = app.create_window("Parent", "org.tear.P", None, true)?;
    let w2 = app.create_window("Child", "org.tear.C", Some(&w1.toplevel), true)?;
    for _ in 0..8 {
        let _ = app.conn.flush();
        pump_server_only(&mut env.display, &mut env.state);
        no_err(
            "ft-v-a2",
            pump_client_once(&app.conn, &mut app.queue, &mut app.data),
        )?;
        no_err(
            "ft-v-12",
            pump_client_once(&v1.conn, &mut v1.queue, &mut v1.data),
        )?;
        no_err(
            "ft-v-22",
            pump_client_once(&v2.conn, &mut v2.queue, &mut v2.data),
        )?;
        no_err(
            "ft-v-32",
            pump_client_once(&v3.conn, &mut v3.queue, &mut v3.data),
        )?;
    }

    let win1 = env
        .state
        .windows
        .keys()
        .copied()
        .find(|&id| {
            env.state
                .core
                .window(id)
                .is_some_and(|w| w.title == "Parent")
        })
        .unwrap();
    // Focus Parent first so fullscreen toggle does not trigger a legitimate Activated change on v1.
    env.state.dispatch(Action::FocusWindow { id: win1 });
    for _ in 0..8 {
        pump_server_only(&mut env.display, &mut env.state);
        no_err(
            "ft-v-f1",
            pump_client_once(&v1.conn, &mut v1.queue, &mut v1.data),
        )?;
        no_err(
            "ft-v-f2",
            pump_client_once(&v2.conn, &mut v2.queue, &mut v2.data),
        )?;
        no_err(
            "ft-v-f3",
            pump_client_once(&v3.conn, &mut v3.queue, &mut v3.data),
        )?;
    }
    let v1_done_before = v1.data.ft.by_title("Parent").unwrap().done_count;
    let v2_done_before = v2.data.ft.by_title("Parent").unwrap().done_count;
    env.state.dispatch(Action::SetFullscreen {
        id: win1,
        fullscreen: true,
    });
    for _ in 0..8 {
        pump_server_only(&mut env.display, &mut env.state);
        no_err(
            "ft-v-13",
            pump_client_once(&v1.conn, &mut v1.queue, &mut v1.data),
        )?;
        no_err(
            "ft-v-23",
            pump_client_once(&v2.conn, &mut v2.queue, &mut v2.data),
        )?;
        no_err(
            "ft-v-33",
            pump_client_once(&v3.conn, &mut v3.queue, &mut v3.data),
        )?;
    }

    check(
        !v1.data
            .ft
            .by_title("Parent")
            .unwrap()
            .states
            .contains(&ToplevelState::Fullscreen),
        "ft-v1-no-fs",
        "v1 must not receive Fullscreen state",
    )?;
    check(
        v1.data.ft.by_title("Parent").unwrap().done_count == v1_done_before,
        "ft-v1-no-spurious-done",
        "v1 must not receive spurious done on fullscreen toggle",
    )?;
    check(
        v2.data
            .ft
            .by_title("Parent")
            .unwrap()
            .states
            .contains(&ToplevelState::Fullscreen),
        "ft-v2-has-fs",
        "v2 must receive Fullscreen state",
    )?;
    check(
        v2.data.ft.by_title("Parent").unwrap().done_count == v2_done_before + 1,
        "ft-v2-done",
        "v2 must receive done on fullscreen toggle",
    )?;
    check(
        v1.data
            .ft
            .by_title("Child")
            .unwrap()
            .parent_events
            .is_empty(),
        "ft-v1-no-parent",
        "v1 must not receive parent event",
    )?;
    check(
        v2.data
            .ft
            .by_title("Child")
            .unwrap()
            .parent_events
            .is_empty(),
        "ft-v2-no-parent",
        "v2 must not receive parent event",
    )?;
    let v3_parent_id = v3.data.ft.id_by_title("Parent").unwrap();
    check(
        v3.data.ft.by_title("Child").unwrap().parent.as_ref() == Some(&v3_parent_id),
        "ft-v3-has-parent",
        "v3 must receive valid parent handle",
    )?;

    w2.destroy();
    w1.destroy();
    v1.release_resources();
    v2.release_resources();
    v3.release_resources();
    Ok(())
}

fn probe_ft_parent_lifecycle() -> Result<(), Failure> {
    let mut env = MiniEnv::new("probe-ft-parent")?;
    let mut app = ConnectedApp::connect(&mut env.display)?;
    let mut obs = ConnectedObserver::connect_pair(&mut env.display, true, false, Some(3))?;
    no_err("ft-par-init", env.pump_app_obs(&mut app, &mut obs))?;

    // Child mapped before parent maps -> initially no parent; once parent maps, parent updates!
    let p_early = app.create_window("EarlyParent", "org.tear.EP", None, false)?;
    let c_early = app.create_window("EarlyChild", "org.tear.EC", Some(&p_early.toplevel), true)?;
    no_err("ft-par-early-c", env.pump_app_obs(&mut app, &mut obs))?;
    check(
        obs.data.ft.by_title("EarlyChild").unwrap().parent.is_none(),
        "ft-par-unmapped-parent",
        "child with unmapped parent should have parent=None initially",
    )?;
    p_early.surface.commit();
    no_err("ft-par-early-p", env.pump_app_obs(&mut app, &mut obs))?;
    let ep_id = obs.data.ft.id_by_title("EarlyParent").unwrap();
    check(
        obs.data.ft.by_title("EarlyChild").unwrap().parent.as_ref() == Some(&ep_id),
        "ft-par-late-parent-map",
        "child should learn parent once parent maps",
    )?;

    // Client destroys parent handle A1, then child reparents to None then back to A1 -> no parent(None) emitted.
    let p1 = app.create_window("P1", "org.tear.P1", None, true)?;
    let p2 = app.create_window("P2", "org.tear.P2", None, true)?;
    no_err("ft-par-p1p2", env.pump_app_obs(&mut app, &mut obs))?;
    obs.data
        .ft
        .by_title("P1")
        .unwrap()
        .handle
        .clone()
        .unwrap()
        .destroy();
    obs.data
        .ft
        .by_title("P2")
        .unwrap()
        .handle
        .clone()
        .unwrap()
        .destroy();
    no_err("ft-par-destroy-p", env.pump_app_obs(&mut app, &mut obs))?;

    let c2 = app.create_window("C2", "org.tear.C2", Some(&p1.toplevel), true)?;
    no_err("ft-par-c2", env.pump_app_obs(&mut app, &mut obs))?;
    check(
        obs.data.ft.by_title("C2").unwrap().parent_events.is_empty(),
        "ft-par-destroyed-no-none",
        "child of client-destroyed parent handle must not emit parent(None)",
    )?;

    // Reparent C2 from live EarlyParent -> client-destroyed P1 -> clears stale EarlyParent with parent(None).
    c2.toplevel.set_parent(Some(&p_early.toplevel));
    c2.surface.commit();
    no_err("ft-par-set-ep", env.pump_app_obs(&mut app, &mut obs))?;
    check(
        obs.data.ft.by_title("C2").unwrap().parent.as_ref() == Some(&ep_id),
        "ft-par-got-ep",
        "expected EarlyParent",
    )?;
    c2.toplevel.set_parent(Some(&p1.toplevel));
    c2.surface.commit();
    no_err("ft-par-switch-dead", env.pump_app_obs(&mut app, &mut obs))?;
    check(
        obs.data.ft.by_title("C2").unwrap().parent.is_none(),
        "ft-par-cleared-stale",
        "switching from live parent to destroyed-handle parent must clear stale parent",
    )?;

    // Closing live parent window emits closed on parent and parent(None) + done on child.
    let done_before = obs.data.ft.by_title("EarlyChild").unwrap().done_count;
    p_early.destroy();
    no_err("ft-par-close-p", env.pump_app_obs(&mut app, &mut obs))?;
    check(
        obs.data.ft.handles[&ep_id].closed,
        "ft-par-p-closed",
        "parent handle should be closed",
    )?;
    check(
        obs.data.ft.by_title("EarlyChild").unwrap().parent.is_none(),
        "ft-par-c-cleared",
        "closing parent must send parent(None) to child",
    )?;
    check(
        obs.data.ft.by_title("EarlyChild").unwrap().done_count > done_before,
        "ft-par-c-done",
        "child must receive done after parent(None)",
    )?;

    c_early.destroy();
    c2.destroy();
    p1.destroy();
    p2.destroy();
    obs.release_resources();
    Ok(())
}

fn probe_ft_activate_edge_cases() -> Result<(), Failure> {
    let mut env = MiniEnv::new("probe-ft-act")?;
    let mut app = ConnectedApp::connect(&mut env.display)?;
    let mut obs = ConnectedObserver::connect_pair(&mut env.display, true, false, Some(3))?;
    no_err("ft-act-init", env.pump_app_obs(&mut app, &mut obs))?;

    let w1 = app.create_window("ActA", "org.tear.ActA", None, true)?;
    let w2 = app.create_window("ActB", "org.tear.ActB", None, true)?;
    no_err("ft-act-map", env.pump_app_obs(&mut app, &mut obs))?;
    let out2 = env.add_output("DP-2", 1280, None);
    no_err("ft-act-out2", env.pump_app_obs(&mut app, &mut obs))?;

    let win_b = env
        .state
        .windows
        .keys()
        .copied()
        .find(|&id| env.state.core.window(id).is_some_and(|w| w.title == "ActB"))
        .unwrap();
    let win_a = env
        .state
        .windows
        .keys()
        .copied()
        .find(|&id| env.state.core.window(id).is_some_and(|w| w.title == "ActA"))
        .unwrap();

    // Cross-output + cross-workspace + overview cancel with NO intermediate Activated flicker.
    env.state.dispatch(Action::SwitchWorkspaceOnOutput {
        output: out2,
        workspace: 2,
    });
    env.state.dispatch(Action::MoveWindowToOutput {
        window: win_b,
        output: out2,
    });
    env.state.dispatch(Action::SwitchWorkspaceOnOutput {
        output: out2,
        workspace: 3,
    });
    env.state.dispatch(Action::FocusWindow { id: win_a });
    env.state.dispatch(Action::OpenOverview);
    no_err("ft-act-setup", env.pump_app_obs(&mut app, &mut obs))?;

    let win_b_ws = env.state.core.window(win_b).unwrap().workspace;
    obs.data.ft.reset_counters();
    let h_b = obs
        .data
        .ft
        .by_title("ActB")
        .unwrap()
        .handle
        .clone()
        .unwrap();
    let seat = obs.data.seats[0].clone();
    h_b.activate(&seat);
    no_err("ft-act-fire", env.pump_app_obs(&mut app, &mut obs))?;
    check(
        !env.state.core.is_overview_active(),
        "ft-act-ov",
        "overview must close",
    )?;
    check(
        env.state.core.focused_window() == Some(win_b),
        "ft-act-foc",
        "ActB must be focused",
    )?;
    check(
        env.state.core.active_workspace_on(out2) == win_b_ws,
        "ft-act-ws",
        format!(
            "ActB workspace ({win_b_ws}) must be active, got {}",
            env.state.core.active_workspace_on(out2)
        ),
    )?;
    check(
        obs.data.ft.by_title("ActB").unwrap().state_event_count == 1,
        "ft-act-no-flicker-b",
        format!(
            "expected 1 state event on ActB, got {}",
            obs.data.ft.by_title("ActB").unwrap().state_event_count
        ),
    )?;
    check(
        obs.data.ft.by_title("ActA").unwrap().state_event_count <= 1,
        "ft-act-no-flicker-a",
        format!(
            "expected <=1 state event on ActA, got {}",
            obs.data.ft.by_title("ActA").unwrap().state_event_count
        ),
    )?;

    // Foreign seat rejected cleanly on real wire.
    let mut foreign_seat = env
        .state
        .seat_state
        .new_wl_seat(&env.display.handle(), "foreign-seat");
    let _foreign_global = foreign_seat.add_keyboard(Default::default(), 200, 25);
    no_err("ft-act-fseat-sync", env.pump_app_obs(&mut app, &mut obs))?;
    check(
        obs.data.seats.len() >= 2,
        "ft-act-fseat-bound",
        "expected foreign seat global",
    )?;
    let fseat = obs.data.seats.last().unwrap().clone();
    let h_a = obs
        .data
        .ft
        .by_title("ActA")
        .unwrap()
        .handle
        .clone()
        .unwrap();
    h_a.activate(&fseat);
    no_err("ft-act-fseat-fire", env.pump_app_obs(&mut app, &mut obs))?;
    check(
        env.state.core.focused_window() == Some(win_b),
        "ft-act-fseat-rejected",
        "foreign seat must not activate window",
    )?;

    // Stashed window whose origin output was removed and workspace_count shrunk still activates cleanly.
    env.state.dispatch(Action::StashWindow(win_b));
    env.state.remove_output(out2);
    env.state.dispatch(Action::SetWorkspaceCount(2));
    no_err("ft-act-stash-rem", env.pump_app_obs(&mut app, &mut obs))?;
    h_b.activate(&seat);
    no_err("ft-act-stash-restore", env.pump_app_obs(&mut app, &mut obs))?;
    check(
        !env.state.core.window(win_b).unwrap().stashed,
        "ft-act-unstashed",
        "stashed window must unstash on activate",
    )?;
    check(
        env.state.core.focused_window() == Some(win_b),
        "ft-act-restored-foc",
        "unstashed window must be focused on activate",
    )?;

    w2.destroy();
    w1.destroy();
    obs.release_resources();
    Ok(())
}

fn probe_ft_fullscreen_and_rect_errors() -> Result<(), Failure> {
    let mut env = MiniEnv::new("probe-ft-fs-rect")?;
    let mut app = ConnectedApp::connect(&mut env.display)?;
    let mut obs = ConnectedObserver::connect_pair(&mut env.display, true, false, Some(3))?;
    no_err("ft-fs-init", env.pump_app_obs(&mut app, &mut obs))?;

    let w1 = app.create_window("FsRect", "org.tear.FR", None, true)?;
    no_err("ft-fs-map", env.pump_app_obs(&mut app, &mut obs))?;
    let win_id = *env.state.windows.keys().next().unwrap();
    let h = obs
        .data
        .ft
        .by_title("FsRect")
        .unwrap()
        .handle
        .clone()
        .unwrap();

    // Bind MIR-1 while independent, then reconfigure it to mirror kylver-0 so we hold a real wl_output.
    let mir_id = env.add_output("MIR-1", 2560, None);
    let out2_id = env.add_output("DP-2", 1280, None);
    no_err("ft-fs-outs", env.pump_app_obs(&mut app, &mut obs))?;
    let mir_wl = obs.data.bound_output_by_name("MIR-1").unwrap();
    let out2_wl = obs.data.bound_output_by_name("DP-2").unwrap();
    let mut mir_info = env.state.outputs.get(mir_id).unwrap().info.clone();
    mir_info.mirror_of = Some("kylver-0".to_owned());
    env.state
        .reconfigure_output(mir_id, mir_info)
        .map_err(|e| Failure::assert("ft-fs-mir-reconf", e))?;
    no_err("ft-fs-mir-sync", env.pump_app_obs(&mut app, &mut obs))?;

    // Mirrored output ignored.
    h.set_fullscreen(Some(&mir_wl));
    no_err("ft-fs-mir", env.pump_app_obs(&mut app, &mut obs))?;
    check(
        !env.state.core.window(win_id).unwrap().fullscreen,
        "ft-fs-mir-ignored",
        "mirrored fs",
    )?;

    // Stashed window ignores set_fullscreen.
    env.state.dispatch(Action::StashWindow(win_id));
    no_err("ft-fs-stash", env.pump_app_obs(&mut app, &mut obs))?;
    h.set_fullscreen(Some(&out2_wl));
    no_err("ft-fs-stashed", env.pump_app_obs(&mut app, &mut obs))?;
    check(
        !env.state.core.window(win_id).unwrap().fullscreen,
        "ft-fs-stash-ignored",
        "stashed window must ignore set_fullscreen",
    )?;
    h.activate(&obs.data.seats[0]);
    no_err("ft-fs-unstash", env.pump_app_obs(&mut app, &mut obs))?;

    // Valid second output moves & fullscreens in one step, then None/unset.
    h.set_fullscreen(Some(&out2_wl));
    no_err("ft-fs-out2", env.pump_app_obs(&mut app, &mut obs))?;
    check(
        env.state.core.output_for_window(win_id) == Some(out2_id)
            && env.state.core.window(win_id).unwrap().fullscreen,
        "ft-fs-out2-ok",
        "set_fullscreen(out2) must move and fullscreen",
    )?;
    h.unset_fullscreen();
    no_err("ft-fs-unset", env.pump_app_obs(&mut app, &mut obs))?;
    check(
        !env.state.core.window(win_id).unwrap().fullscreen,
        "ft-fs-unset-ok",
        "unset failed",
    )?;
    h.set_fullscreen(None);
    no_err("ft-fs-none", env.pump_app_obs(&mut app, &mut obs))?;
    check(
        env.state.core.window(win_id).unwrap().fullscreen,
        "ft-fs-none-ok",
        "fs(None) failed",
    )?;
    h.unset_fullscreen();
    env.state.remove_output(out2_id);
    no_err("ft-fs-rem", env.pump_app_obs(&mut app, &mut obs))?;
    h.set_fullscreen(Some(&out2_wl));
    no_err("ft-fs-removed-out", env.pump_app_obs(&mut app, &mut obs))?;
    check(
        !env.state.core.window(win_id).unwrap().fullscreen,
        "ft-fs-removed-ignored",
        "removed output must be ignored",
    )?;

    // Valid rect (negative x/y allowed) + 0x0 clear.
    let surf = obs
        .data
        .compositor
        .clone()
        .unwrap()
        .create_surface(&obs.qh, ());
    h.set_rectangle(&surf, -10, -5, 80, 32);
    h.set_rectangle(&surf, 0, 0, 0, 0);
    no_err("ft-rect-valid", env.pump_app_obs(&mut app, &mut obs))?;

    // Negative width posts invalid_rectangle (0) on live handle.
    let mut bad_w = ConnectedObserver::connect_pair(&mut env.display, true, false, Some(3))?;
    no_err("ft-badw-init", env.pump_app_obs(&mut app, &mut bad_w))?;
    let bad_h_w = bad_w
        .data
        .ft
        .by_title("FsRect")
        .unwrap()
        .handle
        .clone()
        .unwrap();
    let bad_surf_w = bad_w
        .data
        .compositor
        .clone()
        .unwrap()
        .create_surface(&bad_w.qh, ());
    bad_h_w.set_rectangle(&bad_surf_w, 0, 0, -5, 10);
    let _ = env.pump_obs(&mut bad_w);
    let err_w = bad_w.conn.protocol_error().ok_or_else(|| {
        Failure::assert("ft-rect-neg-w", "expected invalid_rectangle for width=-5")
    })?;
    check(
        err_w.code == HandleError::InvalidRectangle as u32,
        "ft-rect-neg-w-code",
        format!("expected InvalidRectangle code, got {}", err_w.code),
    )?;

    // Negative height posts invalid_rectangle (0) on live handle.
    let mut bad_ht = ConnectedObserver::connect_pair(&mut env.display, true, false, Some(3))?;
    no_err("ft-badh-init", env.pump_app_obs(&mut app, &mut bad_ht))?;
    let bad_h_ht = bad_ht
        .data
        .ft
        .by_title("FsRect")
        .unwrap()
        .handle
        .clone()
        .unwrap();
    let bad_surf_ht = bad_ht
        .data
        .compositor
        .clone()
        .unwrap()
        .create_surface(&bad_ht.qh, ());
    bad_h_ht.set_rectangle(&bad_surf_ht, 0, 0, 10, -1);
    let _ = env.pump_obs(&mut bad_ht);
    let err_ht = bad_ht.conn.protocol_error().ok_or_else(|| {
        Failure::assert("ft-rect-neg-h", "expected invalid_rectangle for height=-1")
    })?;
    check(
        err_ht.code == HandleError::InvalidRectangle as u32,
        "ft-rect-neg-h-code",
        format!("expected InvalidRectangle code, got {}", err_ht.code),
    )?;

    // Closed handle is completely inert (including negative set_rectangle).
    w1.destroy();
    no_err("ft-rect-close", env.pump_app_obs(&mut app, &mut obs))?;
    check(
        obs.data.ft.handles[&h.id()].closed,
        "ft-closed-flag",
        "expected closed event",
    )?;
    let seat = obs.data.seats[0].clone();
    h.activate(&seat);
    h.close();
    h.set_maximized();
    h.set_minimized();
    h.set_fullscreen(None);
    h.set_rectangle(&surf, 0, 0, -9, -9);
    no_err("ft-closed-inert", env.pump_app_obs(&mut app, &mut obs))?;

    surf.destroy();
    obs.release_resources();
    Ok(())
}

fn probe_ft_lockscreen_and_stop() -> Result<(), Failure> {
    let mut env = MiniEnv::new("probe-lock")?;
    let mut app = ConnectedApp::connect(&mut env.display)?;
    let mut obs = ConnectedObserver::connect_pair(&mut env.display, true, true, Some(3))?;
    let mut locker = ConnectedLocker::connect(&mut env.display)?;
    no_err(
        "lock-init",
        env.pump_app_obs_locker(&mut app, &mut obs, &mut locker),
    )?;

    let w1 = app.create_window("LockWin", "org.tear.Lock", None, true)?;
    no_err(
        "lock-map",
        env.pump_app_obs_locker(&mut app, &mut obs, &mut locker),
    )?;
    let win_id = *env.state.windows.keys().next().unwrap();
    let h = obs
        .data
        .ft
        .by_title("LockWin")
        .unwrap()
        .handle
        .clone()
        .unwrap();
    let seat = obs.data.seats[0].clone();
    let ws2 = ws_handle_by_name(&obs, 0, 0, "2")?;
    let ws_mgr = obs.data.primary_ws().unwrap().handle.clone().unwrap();

    // Queue workspace activation BEFORE lock, then lock via real ext-session-lock-v1.
    ws2.activate();
    locker.lock()?;
    no_err(
        "lock-fire",
        env.pump_app_obs_locker(&mut app, &mut obs, &mut locker),
    )?;
    let _ = env.state.mark_all_outputs_locked_frame_presented();
    no_err(
        "lock-present",
        env.pump_app_obs_locker(&mut app, &mut obs, &mut locker),
    )?;
    check(
        locker.data.locked,
        "lock-confirmed",
        "expected ext_session_lock_v1.locked",
    )?;
    check(
        !obs.data
            .ft
            .by_title("LockWin")
            .unwrap()
            .states
            .contains(&ToplevelState::Activated),
        "lock-clears-active",
        "lockscreen must clear Activated state",
    )?;

    // Commit queued workspace activate under lock -> blocked and queue cleared!
    ws_mgr.commit();
    h.set_maximized();
    h.set_minimized();
    h.set_fullscreen(None);
    h.activate(&seat);
    h.close();
    let surf = obs
        .data
        .compositor
        .clone()
        .unwrap()
        .create_surface(&obs.qh, ());
    h.set_rectangle(&surf, 1, 2, 30, 40);
    no_err(
        "lock-blocked",
        env.pump_app_obs_locker(&mut app, &mut obs, &mut locker),
    )?;
    let lw = env.state.core.window(win_id).unwrap();
    check(
        !lw.maximized && !lw.stashed && !lw.minimized && !lw.fullscreen,
        "lock-no-mut",
        "locked window must not mutate",
    )?;
    check(
        app.data.total_close_count == 0,
        "lock-no-close",
        "locked close must be blocked",
    )?;
    check(
        env.state.core.active_workspace() == 1,
        "lock-no-ws",
        "locked ws activate must be blocked",
    )?;

    // Unlock -> Activated returns, and previously dropped ws2 activate must NOT replay.
    locker.unlock();
    no_err(
        "unlock",
        env.pump_app_obs_locker(&mut app, &mut obs, &mut locker),
    )?;
    check(
        env.state.core.active_workspace() == 1,
        "unlock-no-replay",
        "must not replay dropped ws op",
    )?;
    check(
        obs.data
            .ft
            .by_title("LockWin")
            .unwrap()
            .states
            .contains(&ToplevelState::Activated),
        "unlock-restores-active",
        "unlock must restore Activated state",
    )?;

    // Stop emits finished and cleans up manager.
    let ft_mgr = obs.data.ft.handle.clone().unwrap();
    ft_mgr.stop();
    no_err(
        "ft-stop",
        env.pump_app_obs_locker(&mut app, &mut obs, &mut locker),
    )?;
    check(obs.data.ft.finished, "ft-stop-fin", "expected finished")?;
    check(
        env.state.wlr_foreign_toplevel.bound_manager_count() == 0,
        "ft-stop-cnt",
        "expected 0 bound ft managers",
    )?;

    surf.destroy();
    w1.destroy();
    obs.release_resources();
    Ok(())
}

fn probe_all_outputs_removed_and_restored() -> Result<(), Failure> {
    let mut env = MiniEnv::new("probe-zero-out")?;
    let mut app = ConnectedApp::connect(&mut env.display)?;
    let mut obs = ConnectedObserver::connect_pair(&mut env.display, true, true, Some(3))?;
    no_err("zero-init", env.pump_app_obs(&mut app, &mut obs))?;
    let _w1 = app.create_window("ZeroWin", "org.tear.Zero", None, true)?;
    no_err("zero-win", env.pump_app_obs(&mut app, &mut obs))?;

    let first_id = env.state.outputs.iter().next().unwrap().id;
    obs.data.primary_ws_mut().unwrap().reset_event_log();
    env.state.remove_output(first_id);
    no_err("zero-remove", env.pump_app_obs(&mut app, &mut obs))?;
    assert_ws_leave_and_removed_before_group_removed(&obs.data.primary_ws().unwrap().event_log, 5)?;
    check(
        obs.data.primary_ws().unwrap().live_groups().is_empty(),
        "zero-no-groups",
        "expected 0 live groups with 0 outputs",
    )?;
    check(
        obs.data.ft.by_title("ZeroWin").unwrap().outputs.is_empty(),
        "zero-win-no-out",
        "window must leave removed last output",
    )?;

    // Fresh observer binding with 0 outputs still gets done.
    let mut zero_obs = ConnectedObserver::connect_pair(&mut env.display, true, true, Some(3))?;
    no_err("zero-late", env.pump_obs(&mut zero_obs))?;
    check(
        zero_obs.data.primary_ws().unwrap().done_count == 1,
        "zero-late-done",
        "manager bound with 0 outputs must still emit done",
    )?;

    // Restoring an output recovers both protocols cleanly.
    let _restored = env.add_output("DP-1", 0, None);
    no_err("zero-restore", env.pump_app_obs(&mut app, &mut obs))?;
    no_err("zero-restore2", env.pump_obs(&mut zero_obs))?;
    check(
        obs.data.primary_ws().unwrap().live_groups().len() == 1
            && zero_obs.data.primary_ws().unwrap().live_groups().len() == 1,
        "zero-restored-groups",
        "both observers must observe restored group",
    )?;

    obs.release_resources();
    zero_obs.release_resources();
    Ok(())
}

fn probe_ws_output_leave_and_stop_after_destroy() -> Result<(), Failure> {
    let mut env = MiniEnv::new("probe-ws-destroy")?;
    let mut obs = ConnectedObserver::connect_pair(&mut env.display, true, true, None)?;
    no_err("wsd-init", env.pump_obs(&mut obs))?;

    let g1_id = obs.data.primary_ws().unwrap().live_groups()[0].0.clone();
    let g1 = obs.data.primary_ws().unwrap().groups[&g1_id]
        .handle
        .clone()
        .unwrap();
    env.state.dispatch(Action::SetWorkspaceCount(6));
    no_err("wsd-grow", env.pump_obs(&mut obs))?;
    let ws6 = ws_handle_by_name(&obs, 0, 0, "6")?;
    let ws6_id = ws6.id();

    // Destroy group handle, then shrink workspace count -> live ws6 still gets removed().
    g1.destroy();
    obs.data
        .primary_ws_mut()
        .unwrap()
        .groups
        .get_mut(&g1_id)
        .unwrap()
        .destroyed_by_client = true;
    no_err("wsd-gdestroy", env.pump_obs(&mut obs))?;
    env.state.dispatch(Action::SetWorkspaceCount(5));
    no_err("wsd-shrink", env.pump_obs(&mut obs))?;
    check(
        obs.data.primary_ws().unwrap().workspaces[&ws6_id].removed,
        "wsd-ws6-removed",
        "ws6 must receive removed even after group handle destroyed",
    )?;

    // Release wl_output, then add output and bind -> no panic, no duplicate enter.
    obs.release_all_outputs();
    let out2 = env.add_output("DP-2", 1280, None);
    no_err("wsd-add2", env.pump_obs(&mut obs))?;
    let mgr = obs.data.primary_ws().unwrap().handle.clone().unwrap();
    mgr.stop();
    no_err("wsd-stop", env.pump_obs(&mut obs))?;
    let _ = obs.bind_unbound_outputs();
    no_err("wsd-post-stop-bind", env.pump_obs(&mut obs))?;
    check(
        !obs.data.primary_ws().unwrap().events_after_finished,
        "wsd-no-events-after-stop",
        "no events allowed after stop even when binding wl_output",
    )?;
    env.state.remove_output(out2);
    obs.release_resources();
    Ok(())
}

fn probe_fs_unfocused_output_focus_invariant() -> Result<(), Failure> {
    let mut env = MiniEnv::new("probe-fs-focus-inv")?;
    let mut app = ConnectedApp::connect(&mut env.display)?;
    let mut obs = ConnectedObserver::connect_pair(&mut env.display, true, true, Some(3))?;
    no_err("fsf-init", env.pump_app_obs(&mut app, &mut obs))?;

    let out_a = env.state.outputs.iter().next().unwrap().id;
    let out_b = env.add_output("DP-2", 1280, None);
    let _wa = app.create_window("WinA", "org.tear.WinA", None, true)?;
    no_err("fsf-wa", env.pump_app_obs(&mut app, &mut obs))?;
    let win_a = *env.state.windows.keys().next().unwrap();

    let _wb = app.create_window("WinB", "org.tear.WinB", None, true)?;
    no_err("fsf-wb", env.pump_app_obs(&mut app, &mut obs))?;
    let win_b = *env.state.windows.keys().find(|&&id| id != win_a).unwrap();
    env.state.dispatch(Action::MoveWindowToOutput {
        window: win_b,
        output: out_b,
    });
    env.state.dispatch(Action::FocusOutput { id: out_a });
    env.state.dispatch(Action::FocusWindow { id: win_a });
    no_err("fsf-setup", env.pump_app_obs(&mut app, &mut obs))?;

    // Direct SetFullscreen on unfocused output B must not split focused_output (A) from focused (WB on B).
    env.state.dispatch(Action::SetFullscreen {
        id: win_b,
        fullscreen: true,
    });
    no_err("fsf-direct", env.pump_app_obs(&mut app, &mut obs))?;
    check(
        env.state.core.focused_output() == out_a
            && env.state.core.focused_window() == Some(win_a)
            && env.state.core.window(win_b).is_some_and(|w| w.fullscreen),
        "fsf-direct-invariant",
        format!(
            "direct fullscreen on unfocused output B split focus: out={:?} win={:?}",
            env.state.core.focused_output(),
            env.state.core.focused_window()
        ),
    )?;
    env.state.dispatch(Action::SetFullscreen {
        id: win_b,
        fullscreen: false,
    });

    // Wire set_fullscreen(out_b) on WinA while unlocked moves WinA, focuses out_b, and stays coherent.
    let h_a = obs
        .data
        .ft
        .by_title("WinA")
        .unwrap()
        .handle
        .clone()
        .unwrap();
    let wl_b = obs.data.bound_output_by_name("DP-2").unwrap();
    h_a.set_fullscreen(Some(&wl_b));
    no_err("fsf-wire", env.pump_app_obs(&mut app, &mut obs))?;
    check(
        env.state.core.output_for_window(win_a) == Some(out_b)
            && env.state.core.focused_output() == out_b
            && env.state.core.focused_window() == Some(win_a)
            && env.state.core.window(win_a).is_some_and(|w| w.fullscreen),
        "fsf-wire-coherent",
        format!(
            "wire set_fullscreen(out_b) left incoherent focus: out={:?} win={:?}",
            env.state.core.focused_output(),
            env.state.core.focused_window()
        ),
    )?;
    h_a.unset_fullscreen();
    env.state.dispatch(Action::MoveWindowToOutput {
        window: win_a,
        output: out_a,
    });
    env.state.dispatch(Action::FocusOutput { id: out_a });
    env.state.dispatch(Action::FocusWindow { id: win_a });
    no_err("fsf-reset", env.pump_app_obs(&mut app, &mut obs))?;

    // Under overview, set_fullscreen(out_b) must not steal focused_output.
    env.state.dispatch(Action::OpenOverview);
    h_a.set_fullscreen(Some(&wl_b));
    no_err("fsf-ov", env.pump_app_obs(&mut app, &mut obs))?;
    check(
        env.state.core.focused_output() == out_a,
        "fsf-ov-no-steal",
        format!(
            "set_fullscreen during overview stole focused_output: {:?}",
            env.state.core.focused_output()
        ),
    )?;
    env.state.dispatch(Action::CloseOverview {
        mode: kylver_core::CloseOverviewMode::Cancel,
    });

    obs.release_resources();
    Ok(())
}

fn probe_unchanged_metadata_commit_skips_done() -> Result<(), Failure> {
    let mut env = MiniEnv::new("probe-meta-skip")?;
    let mut app = ConnectedApp::connect(&mut env.display)?;
    let mut obs = ConnectedObserver::connect_pair(&mut env.display, true, false, Some(3))?;
    no_err("ms-init", env.pump_app_obs(&mut app, &mut obs))?;

    let w = app.create_window("Same", "org.tear.Same", None, true)?;
    no_err("ms-map", env.pump_app_obs(&mut app, &mut obs))?;
    let done_before = obs.data.ft.by_title("Same").unwrap().done_count;

    for _ in 0..5 {
        w.toplevel.set_title("Same".to_owned());
        w.toplevel.set_app_id("org.tear.Same".to_owned());
        w.surface.commit();
        no_err("ms-noop", env.pump_app_obs(&mut app, &mut obs))?;
    }
    check(
        obs.data.ft.by_title("Same").unwrap().done_count == done_before,
        "ms-unchanged-no-done",
        format!(
            "unchanged metadata commits emitted extra done: {done_before} -> {}",
            obs.data.ft.by_title("Same").unwrap().done_count
        ),
    )?;

    w.toplevel.set_title("Changed".to_owned());
    w.surface.commit();
    no_err("ms-changed", env.pump_app_obs(&mut app, &mut obs))?;
    let done_after_change = obs.data.ft.by_title("Changed").unwrap().done_count;
    check(
        done_after_change == done_before + 1,
        "ms-changed-one-done",
        format!("expected 1 done after title change: {done_before} -> {done_after_change}"),
    )?;

    w.surface.commit();
    no_err("ms-plain-commit", env.pump_app_obs(&mut app, &mut obs))?;
    check(
        obs.data.ft.by_title("Changed").unwrap().done_count == done_after_change,
        "ms-plain-commit-no-done",
        "plain wl_surface.commit emitted spurious done",
    )?;

    w.destroy();
    obs.release_resources();
    Ok(())
}

fn probe_unsupported_ws_ops_do_not_starve_activate() -> Result<(), Failure> {
    let mut env = MiniEnv::new("probe-ws-starve")?;
    let mut obs = ConnectedObserver::connect_pair(&mut env.display, true, true, None)?;
    no_err("st-init", env.pump_obs(&mut obs))?;

    let mgr = obs.data.ws_managers[&0].handle.clone().unwrap();
    let g1_id = obs.data.ws_managers[&0].live_groups()[0].0.clone();
    let g1 = obs.data.ws_managers[&0].groups[&g1_id]
        .handle
        .clone()
        .unwrap();
    let ws1 = ws_handle_by_name(&obs, 0, 0, "1")?;
    let ws3 = ws_handle_by_name(&obs, 0, 0, "3")?;

    // Exceed MAX_PENDING_WORKSPACE_OPS (1024) with unsupported ops before a real Activate.
    for _ in 0..275 {
        ws1.deactivate();
        ws1.assign(&g1);
        g1.create_workspace("ignored".to_owned());
        ws1.remove();
    }
    ws3.activate();
    mgr.commit();
    no_err("st-commit", env.pump_obs(&mut obs))?;
    check(
        env.state.core.active_workspace() == 3,
        "st-activate-not-starved",
        format!(
            "unsupported ext_workspace ops starved Activate(3); active={}",
            env.state.core.active_workspace()
        ),
    )?;
    obs.release_resources();
    Ok(())
}

fn probe_batched_ws_commit_syncs_once() -> Result<(), Failure> {
    let mut env = MiniEnv::new("probe-ws-batch-sync")?;
    let mut app = ConnectedApp::connect(&mut env.display)?;
    let mut obs = ConnectedObserver::connect_pair(&mut env.display, true, true, Some(3))?;
    no_err("bs-init", env.pump_app_obs(&mut app, &mut obs))?;

    let _wa = app.create_window("BatchA", "org.tear.BatchA", None, true)?;
    no_err("bs-wa", env.pump_app_obs(&mut app, &mut obs))?;

    let mgr = obs.data.primary_ws().unwrap().handle.clone().unwrap();
    let ws1 = ws_handle_by_name(&obs, 0, 0, "1")?;
    let ws2 = ws_handle_by_name(&obs, 0, 0, "2")?;
    let ws3 = ws_handle_by_name(&obs, 0, 0, "3")?;
    let ws4 = ws_handle_by_name(&obs, 0, 0, "4")?;
    let ws5 = ws_handle_by_name(&obs, 0, 0, "5")?;

    let ws_done_before = obs.data.primary_ws().unwrap().done_count;
    let ft_done_before = obs.data.ft.by_title("BatchA").unwrap().done_count;
    for _ in 0..4 {
        ws2.activate();
        ws3.activate();
        ws4.activate();
        ws5.activate();
    }
    ws2.activate();
    mgr.commit();
    no_err("bs-commit", env.pump_app_obs(&mut app, &mut obs))?;
    let ws_delta = obs.data.primary_ws().unwrap().done_count - ws_done_before;
    let ft_delta = obs.data.ft.by_title("BatchA").unwrap().done_count - ft_done_before;
    check(
        env.state.core.active_workspace() == 2 && ws_delta == 1 && ft_delta <= 1,
        "bs-single-sync",
        format!("expected ws_delta=1 ft_delta<=1, got ws_delta={ws_delta} ft_delta={ft_delta}"),
    )?;

    // Net no-op batch must emit 0 done events on both protocols.
    let ws_done_noop = obs.data.primary_ws().unwrap().done_count;
    let ft_done_noop = obs.data.ft.by_title("BatchA").unwrap().done_count;
    ws4.activate();
    ws1.activate();
    ws3.activate();
    ws2.activate();
    mgr.commit();
    no_err("bs-noop", env.pump_app_obs(&mut app, &mut obs))?;
    check(
        obs.data.primary_ws().unwrap().done_count == ws_done_noop
            && obs.data.ft.by_title("BatchA").unwrap().done_count == ft_done_noop,
        "bs-noop-zero-done",
        format!(
            "net-noop batch emitted done: ws={} ft={}",
            obs.data.primary_ws().unwrap().done_count - ws_done_noop,
            obs.data.ft.by_title("BatchA").unwrap().done_count - ft_done_noop
        ),
    )?;
    obs.release_resources();
    Ok(())
}

fn probe_zero_output_limbo_blocks_restore_stashed_fallback() -> Result<(), Failure> {
    let mut env = MiniEnv::new("probe-zero-stash")?;
    let mut app = ConnectedApp::connect(&mut env.display)?;
    let mut obs = ConnectedObserver::connect_pair(&mut env.display, true, true, Some(3))?;
    no_err("zs-init", env.pump_app_obs(&mut app, &mut obs))?;

    let out1 = env.state.outputs.iter().next().unwrap().id;
    let out2 = env.add_output("DP-2", 1280, None);
    let _w = app.create_window("StashLimbo", "org.tear.StashLimbo", None, true)?;
    no_err("zs-map", env.pump_app_obs(&mut app, &mut obs))?;
    let wid = *env.state.windows.keys().next().unwrap();
    env.state.dispatch(Action::MoveWindowToOutput {
        window: wid,
        output: out2,
    });
    env.state.dispatch(Action::StashWindow(wid));
    env.state.remove_output(out2);
    env.state.remove_output(out1);
    no_err("zs-limbo", env.pump_app_obs(&mut app, &mut obs))?;
    check(
        env.state.outputs.iter().all(|o| !o.is_independent()),
        "zs-is-limbo",
        "expected zero independent outputs",
    )?;

    let h = obs
        .data
        .ft
        .by_title("StashLimbo")
        .unwrap()
        .handle
        .clone()
        .unwrap();
    let seat = obs.data.seats[0].clone();
    h.unset_minimized();
    h.activate(&seat);
    no_err("zs-blocked", env.pump_app_obs(&mut app, &mut obs))?;
    check(
        env.state.core.window(wid).is_some_and(|w| w.stashed),
        "zs-stayed-stashed",
        "restore_stashed_window unstashed into stale focused_output during zero-output limbo",
    )?;

    let restored = env.add_output("DP-RESTORED", 0, None);
    no_err("zs-restore-out", env.pump_app_obs(&mut app, &mut obs))?;
    h.activate(&seat);
    no_err("zs-unstash", env.pump_app_obs(&mut app, &mut obs))?;
    check(
        env.state
            .core
            .window(wid)
            .is_some_and(|w| !w.stashed && w.output == restored),
        "zs-unstashed-on-restored",
        format!(
            "expected unstashed on restored output {restored:?}, got {:?}",
            env.state.core.window(wid).map(|w| (w.stashed, w.output))
        ),
    )?;
    obs.release_resources();
    Ok(())
}

pub fn run_probe(_app: &mut WorkspaceToplevelMgmtApp, kind: ProbeKind) -> Result<(), Failure> {
    match kind {
        ProbeKind::SandboxGatingEndToEnd => probe_sandbox_gating(),
        ProbeKind::ExtWorkspaceInitialSnapshotAndLateBind => probe_ext_ws_init_and_late_bind(),
        ProbeKind::ExtWorkspaceOutputTopologyAndRename => probe_ext_ws_topology_and_rename(),
        ProbeKind::ExtWorkspaceAtomicCommitQueueCapAndIsolation => {
            probe_ext_ws_commit_cap_and_isolation()
        }
        ProbeKind::ExtWorkspaceUrgencyAndStop => probe_ext_ws_urgency_and_stop(),
        ProbeKind::MinimizeAndRestore => minimize::probe_minimize(),
        ProbeKind::ForeignToplevelVersionGating => probe_ft_version_gating(),
        ProbeKind::ForeignToplevelParentLifecycle => probe_ft_parent_lifecycle(),
        ProbeKind::ForeignToplevelActivateEdgeCases => probe_ft_activate_edge_cases(),
        ProbeKind::ForeignToplevelFullscreenAndRectErrors => probe_ft_fullscreen_and_rect_errors(),
        ProbeKind::ForeignToplevelLockscreenAndStop => probe_ft_lockscreen_and_stop(),
        ProbeKind::AllOutputsRemovedAndRestored => probe_all_outputs_removed_and_restored(),
        ProbeKind::ExtWorkspaceOutputLeaveAndStopAfterDestroy => {
            probe_ws_output_leave_and_stop_after_destroy()
        }
        ProbeKind::FullscreenUnfocusedOutputFocusInvariant => {
            probe_fs_unfocused_output_focus_invariant()
        }
        ProbeKind::UnchangedMetadataCommitSkipsDone => probe_unchanged_metadata_commit_skips_done(),
        ProbeKind::UnsupportedExtWorkspaceOpsDoNotStarveActivate => {
            probe_unsupported_ws_ops_do_not_starve_activate()
        }
        ProbeKind::BatchedExtWorkspaceCommitSyncsOnce => probe_batched_ws_commit_syncs_once(),
        ProbeKind::ZeroOutputLimboBlocksRestoreStashedFallback => {
            probe_zero_output_limbo_blocks_restore_stashed_fallback()
        }
    }
}
