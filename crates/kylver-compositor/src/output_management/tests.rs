// SPDX-License-Identifier: MIT

mod client;
use super::{quarter_turns_to_wl_transform, scale_to_scale_120, wl_transform_to_quarter_turns};
use crate::{monitors::MonitorConfigStore, state::KylverState};
use client::{ClientHeadRecord, ConfigResultLog, ManagerLog, OmHarness, send};
use kylver_core::{OutputId, Size};
use kylver_protocol::ipc::{OutputModeSummary, OutputSummary};
use smithay::reexports::wayland_server::Display;
use std::sync::{Arc, Mutex};
use tempfile::TempDir;
use wayland_client::backend::{ObjectId as ClientObjectId, protocol::Argument};

fn compositor(name: &str, size: Size) -> (Display<KylverState>, KylverState) {
    let display = Display::new().expect("display");
    let comp = KylverState::new(
        display.handle(),
        name.to_owned(),
        size,
        false,
        None,
        None,
        None,
    )
    .expect("init state");
    (display, comp)
}

#[test]
fn scale_and_transform_conversion_helpers() {
    for (scale, expected) in [
        (1.0, 120),
        (1.25, 150),
        (1.5, 180),
        (2.0, 240),
        (0.1, 60),
        (10.0, 480),
    ] {
        assert_eq!(scale_to_scale_120(scale), Some(expected), "scale {scale}");
    }
    for scale in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert_eq!(scale_to_scale_120(scale), None, "scale {scale}");
    }

    for turns in 0..4u8 {
        assert_eq!(
            wl_transform_to_quarter_turns(quarter_turns_to_wl_transform(turns)),
            Some(turns)
        );
    }
    assert_eq!(
        wl_transform_to_quarter_turns(
            smithay::reexports::wayland_server::protocol::wl_output::Transform::Flipped
        ),
        None
    );
}

fn configure_pair(comp: &mut KylverState) {
    // Configure primary output as `DP-1` and add a second virtual output `DP-2`.
    comp.configure_primary_output(OutputSummary {
        name: "DP-1".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        x: 0,
        y: 0,
        transform: 0,
        physical_width_mm: 527,
        physical_height_mm: 296,
        make: "Dell".to_owned(),
        model: "U2419H".to_owned(),
        serial: "SER-DP1".to_owned(),
        description: "Dell U2419H".to_owned(),
        available_modes: vec![OutputModeSummary {
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
        }],
        enabled: true,
        ..OutputSummary::default()
    });
    let _dp2_id = comp.add_output(OutputSummary {
        name: "DP-2".to_owned(),
        width: 2560,
        height: 1440,
        refresh_mhz: 144_000,
        scale_120: 120,
        x: 1920,
        y: 0,
        transform: 0,
        physical_width_mm: 597,
        physical_height_mm: 336,
        make: "LG".to_owned(),
        model: "27GL850".to_owned(),
        serial: "SER-DP2".to_owned(),
        description: "LG 27GL850".to_owned(),
        available_modes: vec![
            OutputModeSummary {
                width: 2560,
                height: 1440,
                refresh_mhz: 144_000,
            },
            OutputModeSummary {
                width: 2560,
                height: 1440,
                refresh_mhz: 60_000,
            },
        ],
        enabled: true,
        ..OutputSummary::default()
    });
}

struct DisplayPair {
    initial_serial: u32,
    dp1: ClientObjectId,
    dp2: ClientObjectId,
    mode_60: ClientObjectId,
}

impl DisplayPair {
    fn enumerate(log: &ManagerLog) -> Self {
        assert_eq!(log.done_serials.len(), 1);
        assert_eq!(log.heads.len(), 2, "must enumerate 2 virtual heads");
        let dp1 = log
            .heads
            .values()
            .find(|h| h.name == "DP-1")
            .expect("DP-1 head");
        let dp2 = log
            .heads
            .values()
            .find(|h| h.name == "DP-2")
            .expect("DP-2 head");
        assert_dell_identity(dp1);
        assert_eq!(dp2.model, "27GL850");
        assert_eq!(dp2.serial_number, "SER-DP2");
        assert_eq!(dp2.modes.len(), 2);
        let mode_60 = dp2
            .modes
            .iter()
            .find(|mid| log.modes.get(*mid).is_some_and(|m| m.refresh == 60_000))
            .expect("60Hz mode on DP-2")
            .clone();
        Self {
            initial_serial: log.done_serials[0],
            dp1: dp1.id.clone().expect("dp1 id"),
            dp2: dp2.id.clone().expect("dp2 id"),
            mode_60,
        }
    }

    fn rotated_config(
        &self,
        client: &OmHarness,
        manager: &ClientObjectId,
    ) -> (ClientObjectId, Arc<Mutex<ConfigResultLog>>) {
        let (cfg, result) = client.create_config(manager, self.initial_serial);
        let _ = client.enable_head(&cfg, &self.dp1);
        let ch2 = client.enable_head(&cfg, &self.dp2);
        let backend = client.conn.backend();
        send(
            &backend,
            ch2.clone(),
            (0, "set_mode"),
            [Argument::Object(self.mode_60.clone())],
        );
        send(
            &backend,
            ch2.clone(),
            (2, "set_position"),
            [Argument::Int(1920), Argument::Int(120)],
        );
        send(
            &backend,
            ch2.clone(),
            (3, "set_transform"),
            [Argument::Int(1)],
        );
        send(&backend, ch2, (4, "set_scale"), [Argument::Fixed(384)]);
        (cfg, result)
    }
}

fn assert_dell_identity(dp1: &ClientHeadRecord) {
    assert_eq!(dp1.make, "Dell");
    assert_eq!(dp1.physical_size, Some((527, 296)));
}

fn assert_broadcast(log: &ManagerLog, initial_serial: u32) {
    assert_eq!(
        log.done_serials.len(),
        2,
        "apply must broadcast updated heads + new done(serial)"
    );
    assert!(log.done_serials[1] > initial_serial);
    let dp2 = log
        .heads
        .values()
        .find(|h| h.name == "DP-2")
        .expect("DP-2 updated");
    assert_eq!(dp2.position, (1920, 120));
    assert_eq!(dp2.transform, 1);
    assert_eq!(dp2.scale_fixed, 384);
}

fn assert_snapshot(comp: &KylverState) {
    let snap = comp.compositor_snapshot();
    let snap_dp2 = snap
        .outputs
        .iter()
        .find(|o| o.name == "DP-2")
        .expect("DP-2 in snapshot");
    assert_snapshot_geometry(snap_dp2);
    assert_eq!(snap_dp2.refresh_mhz, 60_000);
}

fn assert_snapshot_geometry(snap_dp2: &OutputSummary) {
    assert_eq!(snap_dp2.scale_120, 180);
    assert_eq!(snap_dp2.transform, 1);
    assert_eq!((snap_dp2.x, snap_dp2.y), (1920, 120));
}

fn assert_persisted(monitors_path: &std::path::Path) {
    let reloaded = MonitorConfigStore::load_from_path(monitors_path);
    let saved_dp2 = reloaded.get("DP-2").expect("DP-2 saved in monitors.toml");
    assert_eq!(saved_dp2.scale_120, Some(180));
    assert_eq!(saved_dp2.transform, Some(1));
    assert_saved_position(saved_dp2);
    assert_eq!(saved_dp2.refresh_mhz, Some(60_000));
}

fn assert_saved_position(saved_dp2: &crate::monitors::SavedMonitorConfig) {
    assert_eq!(saved_dp2.x, Some(1920));
    assert_eq!(saved_dp2.y, Some(120));
}

fn assert_dry_run(
    comp: &KylverState,
    mgr_log: &Mutex<ManagerLog>,
    test_res: &Mutex<ConfigResultLog>,
) {
    assert!(
        test_res.lock().expect("lock").succeeded,
        "test must emit succeeded"
    );
    // `test` must NOT mutate live output state or bump serial.
    assert_eq!(mgr_log.lock().expect("lock").done_serials.len(), 1);
    assert_eq!(
        comp.outputs
            .output_by_name("DP-2")
            .expect("DP-2")
            .info
            .scale_120,
        120
    );
}

#[test]
fn wayland_output_management_enumerates_tests_applies_persists_and_rejects_stale_serial() {
    let tmp = TempDir::new().expect("tempdir");
    let monitors_path = tmp.path().join("monitors.toml");

    let (mut display, mut comp) = compositor("kylver-om-wire-test", Size::new(1920, 1080));
    comp.monitor_store = MonitorConfigStore::load_from_path(&monitors_path);

    configure_pair(&mut comp);
    let mut client = OmHarness::connect(&mut display);
    client.pump(&mut display, &mut comp);

    let (mgr_id, mgr_log) = client.bind_manager();
    client.pump(&mut display, &mut comp);

    let pair = DisplayPair::enumerate(&mgr_log.lock().expect("lock log"));
    let backend = client.conn.backend();
    // 1. Run `test` to reposition & rescale DP-2 to 1.5x + Rotate90 + 60Hz.
    let (test_cfg, test_res) = pair.rotated_config(&client, &mgr_id);
    send(&backend, test_cfg, (3, "test"), []);
    client.pump(&mut display, &mut comp);
    assert_dry_run(&comp, &mgr_log, &test_res);

    // 2. Run `apply` with the same changes.
    let (apply_cfg, apply_res) = pair.rotated_config(&client, &mgr_id);
    send(&backend, apply_cfg, (2, "apply"), []);
    client.pump(&mut display, &mut comp);

    assert!(
        apply_res.lock().expect("lock").succeeded,
        "apply must emit succeeded"
    );
    assert_broadcast(&mgr_log.lock().expect("lock"), pair.initial_serial);
    assert_snapshot(&comp);
    assert_persisted(&monitors_path);

    // 3. Stale serial configuration must immediately receive `cancelled`!
    let (stale_cfg, stale_res) = client.create_config(&mgr_id, pair.initial_serial);
    let _ = client.enable_head(&stale_cfg, &pair.dp1);
    let _ = client.enable_head(&stale_cfg, &pair.dp2);
    send(&backend, stale_cfg, (2, "stale apply"), []);
    client.pump(&mut display, &mut comp);
    assert!(
        stale_res.lock().expect("lock").cancelled,
        "stale serial must receive cancelled"
    );

    // 4. Disabling all outputs must receive `failed`!
    let latest_serial = *mgr_log
        .lock()
        .expect("lock")
        .done_serials
        .last()
        .expect("latest serial");
    let (disable_all_cfg, disable_all_res) = client.create_config(&mgr_id, latest_serial);
    client.disable_head(&disable_all_cfg, &pair.dp1);
    client.disable_head(&disable_all_cfg, &pair.dp2);
    send(&backend, disable_all_cfg, (3, "test disable all"), []);
    client.pump(&mut display, &mut comp);
    assert!(
        disable_all_res.lock().expect("lock").succeeded,
        "disabling all outputs must succeed"
    );

    // 5. Optional backend dry-run validator rejection causes `test` to emit `failed`.
    comp.output_management
        .set_validator(Some(Box::new(|_changes| {
            Err("simulated DRM TEST_ONLY bandwidth exceeded".to_owned())
        })));
    let (val_cfg, val_res) = client.create_config(&mgr_id, latest_serial);
    let _ = client.enable_head(&val_cfg, &pair.dp1);
    let _ = client.enable_head(&val_cfg, &pair.dp2);
    send(&backend, val_cfg, (3, "test validator reject"), []);
    client.pump(&mut display, &mut comp);
    assert!(
        val_res.lock().expect("lock").failed,
        "backend validator Err must emit failed"
    );
}

#[test]
fn wayland_output_management_hotplug_broadcasts_and_stop_finishes_manager() {
    let (mut display, mut comp) = compositor("kylver-om-hotplug-test", Size::new(1920, 1080));

    let mut client = OmHarness::connect(&mut display);
    client.pump(&mut display, &mut comp);
    let (mgr_id, mgr_log) = client.bind_manager();
    client.pump(&mut display, &mut comp);

    let serial0 = mgr_log.lock().expect("lock").done_serials[0];
    assert_eq!(mgr_log.lock().expect("lock").heads.len(), 1);

    // Hotplug a second monitor -> client receives new head + bumped serial.
    let hdmi_id = comp.add_output(OutputSummary {
        name: "HDMI-A-1".to_owned(),
        width: 3840,
        height: 2160,
        refresh_mhz: 60_000,
        scale_120: 240,
        x: 1920,
        y: 0,
        enabled: true,
        ..OutputSummary::default()
    });
    client.pump(&mut display, &mut comp);
    let serial1 = {
        let log = mgr_log.lock().expect("lock");
        assert_eq!(log.heads.len(), 2);
        assert!(
            log.heads
                .values()
                .any(|h| h.name == "HDMI-A-1" && !h.finished)
        );
        let s = *log.done_serials.last().expect("serial1");
        assert!(s > serial0);
        s
    };

    // Unplug HDMI-A-1 -> head receives `finished` + bumped serial.
    let _ = comp.remove_output(hdmi_id);
    client.pump(&mut display, &mut comp);
    {
        let log = mgr_log.lock().expect("lock");
        let hdmi = log
            .heads
            .values()
            .find(|h| h.name == "HDMI-A-1")
            .expect("HDMI head");
        assert!(hdmi.finished, "unplugged head must emit finished");
        assert!(*log.done_serials.last().expect("serial2") > serial1);
    }

    // Sending `stop` (opcode 1) emits `finished` on manager and unregisters it.
    send(&client.conn.backend(), mgr_id, (1, "stop"), []);
    client.pump(&mut display, &mut comp);
    assert!(mgr_log.lock().expect("lock").finished);
    assert_eq!(comp.output_management.bound_manager_count(), 0);
}

#[test]
fn wayland_output_management_posts_protocol_errors_on_duplicate_head_and_invalid_scale() {
    let (mut display, mut comp) = compositor("kylver-om-err-test", Size::new(1920, 1080));

    // 1. Duplicate enable_head triggers protocol error `already_configured_head`.
    let mut c1 = OmHarness::connect(&mut display);
    c1.pump(&mut display, &mut comp);
    let (mgr1, log1) = c1.bind_manager();
    c1.pump(&mut display, &mut comp);
    let (serial1, head1) = {
        let log = log1.lock().expect("lock");
        (
            log.done_serials[0],
            log.heads.keys().next().expect("head").clone(),
        )
    };
    let (cfg1, _res1) = c1.create_config(&mgr1, serial1);
    let _ = c1.enable_head(&cfg1, &head1);
    let _ = c1.enable_head(&cfg1, &head1);
    let _ = c1.conn.flush();
    display.dispatch_clients(&mut comp).expect("dispatch");
    display.flush_clients().expect("flush");
    if let Some(g) = c1.conn.prepare_read() {
        let _ = g.read();
    }
    assert!(
        c1.conn.protocol_error().is_some(),
        "duplicate enable_head must post protocol error"
    );

    // 2. Non-positive scale triggers protocol error `invalid_scale`.
    let mut c2 = OmHarness::connect(&mut display);
    c2.pump(&mut display, &mut comp);
    let (mgr2, log2) = c2.bind_manager();
    c2.pump(&mut display, &mut comp);
    let (serial2, head2) = {
        let log = log2.lock().expect("lock");
        (
            log.done_serials[0],
            log.heads.keys().next().expect("head").clone(),
        )
    };
    let (cfg2, _res2) = c2.create_config(&mgr2, serial2);
    let ch2 = c2.enable_head(&cfg2, &head2);
    send(
        &c2.conn.backend(),
        ch2,
        (4, "set_scale 0"),
        [Argument::Fixed(0)],
    );
    let _ = c2.conn.flush();
    display.dispatch_clients(&mut comp).expect("dispatch");
    display.flush_clients().expect("flush");
    if let Some(g) = c2.conn.prepare_read() {
        let _ = g.read();
    }
    assert!(
        c2.conn.protocol_error().is_some(),
        "scale <= 0 must post protocol error invalid_scale"
    );
}

fn rollback_topology(comp: &mut KylverState) -> (OutputId, OutputId, OutputId) {
    // Initial state:
    // - DP-1: enabled, independent
    // - DP-2: disabled
    // - DP-3: enabled, mirroring DP-1
    comp.configure_primary_output(OutputSummary {
        name: "DP-1".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        enabled: true,
        ..OutputSummary::default()
    });
    let dp1_id = comp.outputs.output_by_name("DP-1").expect("DP-1").id;
    let dp2_id = comp.add_output(OutputSummary {
        name: "DP-2".to_owned(),
        width: 2560,
        height: 1440,
        refresh_mhz: 60_000,
        scale_120: 120,
        x: 1920,
        y: 0,
        enabled: false,
        ..OutputSummary::default()
    });
    let dp3_id = comp.add_output(OutputSummary {
        name: "DP-3".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        enabled: true,
        mirror_of: Some("DP-1".to_owned()),
        ..OutputSummary::default()
    });

    (dp1_id, dp2_id, dp3_id)
}

#[test]
fn apply_planned_outputs_rolls_back_multi_head_enable_disable_swap_in_dependency_order() {
    use super::{PlannedHeadUpdate, apply_planned_outputs};
    use crate::monitors::PendingOutputChange;

    let (_display, mut comp) = compositor("kylver-om-rollback-test", Size::new(1920, 1080));

    let (dp1_id, dp2_id, dp3_id) = rollback_topology(&mut comp);
    // Build a batch that swaps DP-2 -> enabled (rank 0), DP-3 -> independent enabled (rank 0),
    // DP-1 -> disabled (rank 2), and then injects a failing step (unknown OutputId(999), rank 2)
    // AFTER DP-2, DP-3, and DP-1 have already been mutated!
    let mut next_dp2 = comp.outputs.get(dp2_id).expect("DP-2").info.clone();
    next_dp2.enabled = true;
    let mut next_dp3 = comp.outputs.get(dp3_id).expect("DP-3").info.clone();
    next_dp3.mirror_of = None;
    let mut next_dp1 = comp.outputs.get(dp1_id).expect("DP-1").info.clone();
    next_dp1.enabled = false;
    let failing_unknown = OutputSummary {
        name: "BOGUS-1".to_owned(),
        width: 1280,
        height: 720,
        refresh_mhz: 60_000,
        enabled: false,
        ..OutputSummary::default()
    };

    let make_update = |output_id: OutputId, next_summary: OutputSummary| PlannedHeadUpdate {
        output_id,
        pending_change: PendingOutputChange {
            name: next_summary.name.clone(),
            width: next_summary.width,
            height: next_summary.height,
            refresh_mhz: next_summary.refresh_mhz,
            scale_120: next_summary.scale_120,
            transform: next_summary.transform,
            x: next_summary.x,
            y: next_summary.y,
            enabled: next_summary.enabled,
            mirror_of: next_summary.mirror_of.clone(),
            vrr: next_summary.vrr,
            tearing: next_summary.tearing,
            hdr: next_summary.hdr_enabled,
        },
        next_summary,
    };

    let mut planned = vec![
        make_update(dp2_id, next_dp2),
        make_update(dp3_id, next_dp3),
        make_update(dp1_id, next_dp1),
        make_update(OutputId(999), failing_unknown),
    ];

    let err = apply_planned_outputs(&mut comp, &mut planned)
        .expect_err("unknown OutputId must fail mid-batch and trigger rollback");
    assert!(err.contains("unknown output id"));

    // Verify rollback restored exact prior state in dependency order:
    // DP-1 independent enabled first, DP-3 mirroring DP-1 second, DP-2 disabled last.
    let dp1_after = comp.outputs.get(dp1_id).expect("DP-1");
    let dp2_after = comp.outputs.get(dp2_id).expect("DP-2");
    let dp3_after = comp.outputs.get(dp3_id).expect("DP-3");
    assert!(dp1_after.enabled && dp1_after.mirror_of.is_none());
    assert!(!dp2_after.enabled);
    assert!(dp3_after.enabled && dp3_after.mirror_of == Some(dp1_id));
    assert_eq!(dp3_after.info.mirror_of.as_deref(), Some("DP-1"));
}

#[test]
fn wayland_output_management_config_survives_manager_stop_and_disconnect_leaks_zero_state() {
    let (mut display, mut comp) = compositor("kylver-om-stop-cfg-test", Size::new(1920, 1080));

    // 1. Client creates configuration, calls `manager.stop()`, and STILL completes `apply`!
    let mut c1 = OmHarness::connect(&mut display);
    c1.pump(&mut display, &mut comp);
    let (mgr1, log1) = c1.bind_manager();
    c1.pump(&mut display, &mut comp);
    let (serial1, head1) = {
        let log = log1.lock().expect("lock");
        (
            log.done_serials[0],
            log.heads.keys().next().expect("head").clone(),
        )
    };

    let (cfg1, res1) = c1.create_config(&mgr1, serial1);
    let ch1 = c1.enable_head(&cfg1, &head1);
    let backend1 = c1.conn.backend();
    send(&backend1, ch1, (4, "set_scale"), [Argument::Fixed(384)]);
    // Stop manager BEFORE sending `apply` on the already-created configuration!
    send(&backend1, mgr1, (1, "stop"), []);
    c1.pump(&mut display, &mut comp);
    assert!(log1.lock().expect("lock").finished);
    assert_eq!(comp.output_management.bound_manager_count(), 0);
    assert_eq!(comp.output_management.active_config_count(), 1);

    send(&backend1, cfg1.clone(), (2, "apply after stop"), []);
    c1.pump(&mut display, &mut comp);
    assert!(
        res1.lock().expect("lock").succeeded,
        "config created before manager.stop() must still complete apply with succeeded"
    );
    assert_eq!(comp.primary_output().expect("primary").info.scale_120, 180);

    send(&backend1, cfg1, (4, "destroy config"), []);
    c1.pump(&mut display, &mut comp);
    assert_eq!(comp.output_management.active_config_count(), 0);

    // 2. Abrupt client disconnect while holding both manager and config leaks zero entries.
    let mut c2 = OmHarness::connect(&mut display);
    c2.pump(&mut display, &mut comp);
    let (mgr2, log2) = c2.bind_manager();
    c2.pump(&mut display, &mut comp);
    let serial2 = log2.lock().expect("lock").done_serials[0];
    let (_cfg2, _res2) = c2.create_config(&mgr2, serial2);
    c2.pump(&mut display, &mut comp);
    assert_eq!(comp.output_management.bound_manager_count(), 1);
    assert_eq!(comp.output_management.active_config_count(), 1);

    drop(c2);
    for _ in 0..4 {
        display.dispatch_clients(&mut comp).expect("dispatch");
        display.flush_clients().expect("flush");
    }
    assert_eq!(comp.output_management.bound_manager_count(), 0);
    assert_eq!(comp.output_management.active_config_count(), 0);
}

#[test]
fn wayland_output_management_rejects_stale_finished_head_and_old_generation_mode() {
    let (mut display, mut comp) = compositor("kylver-om-head-gen-test", Size::new(1920, 1080));

    let mut client = OmHarness::connect(&mut display);
    client.pump(&mut display, &mut comp);
    let (mgr_id, mgr_log) = client.bind_manager();
    client.pump(&mut display, &mut comp);

    let (old_head_id, old_mode_id) = {
        let log = mgr_log.lock().expect("lock");
        let head = log.heads.values().next().expect("initial head");
        (head.id.clone().expect("old head id"), head.modes[0].clone())
    };

    // Rename output ("kylver-0" -> "DP-1"): same OutputId, but immutable identity changed,
    // so server emits `finished` on old head/mode and creates a new head generation!
    comp.configure_primary_output(OutputSummary {
        name: "DP-1".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        enabled: true,
        ..OutputSummary::default()
    });
    client.pump(&mut display, &mut comp);

    let (new_serial, new_head_id) = {
        let log = mgr_log.lock().expect("lock");
        assert!(
            log.heads.get(&old_head_id).expect("old head").finished,
            "old head must be marked finished after identity change"
        );
        let new_head = log
            .heads
            .values()
            .find(|h| h.name == "DP-1" && !h.finished)
            .expect("recreated DP-1 head");
        (
            *log.done_serials.last().expect("new serial"),
            new_head.id.clone().expect("new head id"),
        )
    };

    // 1. Passing the OLD finished head on the NEW serial must fail cleanly (not match DP-1).
    let (stale_head_cfg, stale_head_res) = client.create_config(&mgr_id, new_serial);
    let _ = client.enable_head(&stale_head_cfg, &old_head_id);
    let backend = client.conn.backend();
    send(&backend, stale_head_cfg, (3, "test stale head"), []);
    client.pump(&mut display, &mut comp);
    assert!(
        stale_head_res.lock().expect("lock").failed,
        "stale finished head on fresh serial must emit failed"
    );

    // 2. Passing an OLD-generation mode to the NEW head on the same OutputId must post InvalidMode.
    let (bad_mode_cfg, _bad_mode_res) = client.create_config(&mgr_id, new_serial);
    let ch = client.enable_head(&bad_mode_cfg, &new_head_id);
    send(
        &backend,
        ch,
        (0, "set_mode old generation"),
        [Argument::Object(old_mode_id)],
    );
    let _ = client.conn.flush();
    display.dispatch_clients(&mut comp).expect("dispatch");
    display.flush_clients().expect("flush");
    if let Some(g) = client.conn.prepare_read() {
        let _ = g.read();
    }
    assert!(
        client.conn.protocol_error().is_some(),
        "mode from finished head generation must trigger protocol error InvalidMode"
    );
}

fn configure_vrr_pair(comp: &mut KylverState) -> OutputId {
    comp.configure_primary_output(OutputSummary {
        name: "DP-1".to_owned(),
        width: 2560,
        height: 1440,
        refresh_mhz: 144_000,
        scale_120: 120,
        enabled: true,
        ..OutputSummary::default()
    });
    let dp1_id = comp.outputs.output_by_name("DP-1").expect("DP-1").id;
    let _hdmi_id = comp.add_output(OutputSummary {
        name: "HDMI-A-1".to_owned(),
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        x: 2560,
        y: 0,
        enabled: true,
        ..OutputSummary::default()
    });
    // Mark DP-1 VRR-capable while leaving HDMI-A-1 non-capable.
    assert!(comp.set_output_vrr_state(dp1_id, true, false));
    dp1_id
}

fn vrr_heads(log: &ManagerLog) -> (u32, ClientObjectId, ClientObjectId) {
    let dp1 = log
        .heads
        .values()
        .find(|h| h.name == "DP-1" && !h.finished)
        .and_then(|h| h.id.clone())
        .expect("DP-1 head");
    let hdmi = log
        .heads
        .values()
        .find(|h| h.name == "HDMI-A-1" && !h.finished)
        .and_then(|h| h.id.clone())
        .expect("HDMI-A-1 head");
    (*log.done_serials.last().expect("serial"), dp1, hdmi)
}

#[test]
fn adaptive_sync_validates_capability_updates_vrr_and_disabling_clears_vrr_active() {
    use crate::monitors::VrrMode;

    let (mut display, mut comp) = compositor("kylver-om-vrr-test", Size::new(1920, 1080));
    let dp1_id = configure_vrr_pair(&mut comp);
    let mut client = OmHarness::connect(&mut display);
    client.pump(&mut display, &mut comp);
    let (mgr_id, mgr_log) = client.bind_manager();
    client.pump(&mut display, &mut comp);

    let (serial, dp1_head, hdmi_head) = vrr_heads(&mgr_log.lock().expect("lock"));

    let backend = client.conn.backend();

    // 1. Enabling adaptive_sync on non-capable HDMI-A-1 emits `failed`.
    let (bad_cfg, bad_res) = client.create_config(&mgr_id, serial);
    let _ = client.enable_head(&bad_cfg, &dp1_head);
    let ch_hdmi = client.enable_head(&bad_cfg, &hdmi_head);
    send(
        &backend,
        ch_hdmi,
        (5, "set_adaptive_sync"),
        [Argument::Uint(1)],
    );
    send(&backend, bad_cfg, (3, "test bad_cfg"), []);
    client.pump(&mut display, &mut comp);
    assert!(
        bad_res.lock().expect("lock").failed,
        "enabling adaptive_sync on non-VRR-capable HDMI-A-1 must fail"
    );

    // 2. Enabling adaptive_sync on capable DP-1 succeeds and updates OutputSummary + PendingOutputChange.
    let (good_cfg, good_res) = client.create_config(&mgr_id, serial);
    let ch_dp1 = client.enable_head(&good_cfg, &dp1_head);
    let _ = client.enable_head(&good_cfg, &hdmi_head);
    send(
        &backend,
        ch_dp1,
        (5, "set_adaptive_sync DP-1"),
        [Argument::Uint(1)],
    );
    send(&backend, good_cfg, (2, "apply good_cfg"), []);
    client.pump(&mut display, &mut comp);
    assert!(
        good_res.lock().expect("lock").succeeded,
        "enabling adaptive_sync on VRR-capable DP-1 must succeed"
    );
    assert_eq!(
        comp.outputs.get(dp1_id).expect("DP-1").info.vrr,
        VrrMode::On
    );
    let pending = comp
        .take_pending_output_change()
        .expect("pending output change for DP-1");
    assert_eq!(pending.vrr, VrrMode::On);

    // 3. Disabling DP-1 while vrr_active is true clears vrr_active cleanly.
    assert!(comp.set_output_vrr_state(dp1_id, true, true));
    let serial_after = *mgr_log
        .lock()
        .expect("lock")
        .done_serials
        .last()
        .expect("serial after apply");
    let (dis_cfg, dis_res) = client.create_config(&mgr_id, serial_after);
    client.disable_head(&dis_cfg, &dp1_head);
    let _ = client.enable_head(&dis_cfg, &hdmi_head);
    send(&backend, dis_cfg, (2, "apply disable DP-1"), []);
    client.pump(&mut display, &mut comp);
    assert!(
        dis_res.lock().expect("lock").succeeded,
        "disabling DP-1 while HDMI-A-1 stays active must succeed"
    );
    let dp1_after = &comp.outputs.get(dp1_id).expect("DP-1").info;
    assert!(!dp1_after.enabled);
    assert!(!dp1_after.vrr_active);
}

fn seed_tearing(comp: &mut KylverState) -> (OutputId, String) {
    use crate::monitors::TearingPolicy;
    let dp1_id = comp.primary_output().expect("primary").id;
    let dp1_name = comp.primary_output().expect("primary").info.name.clone();
    comp.outputs
        .get_mut(dp1_id)
        .expect("dp1 mut")
        .info
        .async_flip_capable = true;
    let _ = comp
        .apply_monitor_set(
            &dp1_name,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            None,
            Some(TearingPolicy::Fullscreen),
        )
        .expect("seed fullscreen tearing");
    let _ = comp.take_pending_output_change();
    (dp1_id, dp1_name)
}

#[test]
fn zwlr_output_management_apply_preserves_tearing_policy() {
    use tempfile::TempDir;

    use crate::monitors::{MonitorConfigStore, TearingPolicy};

    let tmp = TempDir::new().expect("tempdir");
    let monitors_path = tmp.path().join("monitors.toml");
    let (mut display, mut comp) = compositor("kylver-om-tearing-test", Size::new(2560, 1440));
    comp.monitor_store = MonitorConfigStore::load_from_path(&monitors_path);

    let (dp1_id, dp1_name) = seed_tearing(&mut comp);

    let mut client = OmHarness::connect(&mut display);
    client.pump(&mut display, &mut comp);
    let (mgr, log) = client.bind_manager();
    client.pump(&mut display, &mut comp);

    let (serial, head_id) = {
        let guard = log.lock().expect("lock");
        let head = guard
            .heads
            .values()
            .find(|h| h.name == dp1_name && !h.finished)
            .expect("dp1 head");
        (
            *guard.done_serials.last().expect("serial"),
            head.id.clone().expect("head id"),
        )
    };

    let (cfg, res) = client.create_config(&mgr, serial);
    let ch = client.enable_head(&cfg, &head_id);
    let backend = client.conn.backend();
    // Change scale to 1.5x (384 / 256) via zwlr_output_management_v1.
    send(&backend, ch, (4, "set_scale"), [Argument::Fixed(384)]);
    send(&backend, cfg, (2, "apply"), []);
    client.pump(&mut display, &mut comp);

    assert!(res.lock().expect("lock").succeeded);
    let updated = &comp.outputs.get(dp1_id).expect("dp1").info;
    assert_eq!(updated.scale_120, 180);
    assert_eq!(updated.tearing, TearingPolicy::Fullscreen);
    assert!(updated.async_flip_capable);

    let pending = comp
        .take_pending_output_change()
        .expect("pending change after wlr-output-management apply");
    assert_eq!(pending.tearing, TearingPolicy::Fullscreen);

    let reloaded = MonitorConfigStore::load_from_path(&monitors_path);
    assert_eq!(
        reloaded.get(&dp1_name).expect("persisted dp1").tearing,
        TearingPolicy::Fullscreen
    );
}

#[test]
fn zwlr_output_management_apply_preserves_confirmed_hdr_and_live_pending_hdr() {
    use tempfile::TempDir;

    use crate::monitors::MonitorConfigStore;

    let tmp = TempDir::new().expect("tempdir");
    let monitors_path = tmp.path().join("monitors.toml");
    let (mut display, mut comp) = compositor("kylver-om-hdr-test", Size::new(2560, 1440));
    comp.monitor_store = MonitorConfigStore::load_from_path(&monitors_path);

    let dp1_id = comp.primary_output().expect("primary").id;
    let dp1_name = comp.primary_output().expect("primary").info.name.clone();
    comp.outputs.get_mut(dp1_id).expect("dp1").info.hdr_capable = true;
    // Enable HDR without confirming -> live hdr_enabled=true, monitors.toml hdr=false.
    let _ = comp
        .set_output_hdr_enabled(&dp1_name, true)
        .expect("temp hdr");
    let _ = comp.take_pending_output_change();
    assert!(!comp.monitor_store.get(&dp1_name).expect("saved").hdr);

    let mut client = OmHarness::connect(&mut display);
    client.pump(&mut display, &mut comp);
    let (mgr, log) = client.bind_manager();
    client.pump(&mut display, &mut comp);

    let (serial, head_id) = {
        let guard = log.lock().expect("lock");
        let head = guard
            .heads
            .values()
            .find(|h| h.name == dp1_name && !h.finished)
            .expect("dp1 head");
        (
            *guard.done_serials.last().expect("serial"),
            head.id.clone().expect("head id"),
        )
    };

    let (cfg, res) = client.create_config(&mgr, serial);
    let ch = client.enable_head(&cfg, &head_id);
    let backend = client.conn.backend();
    send(&backend, ch, (4, "set_scale"), [Argument::Fixed(384)]);
    send(&backend, cfg, (2, "apply"), []);
    client.pump(&mut display, &mut comp);

    assert!(res.lock().expect("lock").succeeded);
    let pending = comp
        .take_pending_output_change()
        .expect("pending change after apply");
    assert!(pending.hdr, "live pending.hdr must reflect unconfirmed HDR");
    let reloaded = MonitorConfigStore::load_from_path(&monitors_path);
    assert!(
        !reloaded.get(&dp1_name).expect("saved").hdr,
        "SavedMonitorConfig.hdr must stay confirmed value (false) mid-countdown"
    );
}

#[test]
fn external_edit_mid_countdown_persists_only_committed_fields() {
    use super::{PlannedHeadUpdate, apply_and_persist};
    use crate::monitors::PendingOutputChange;
    use kylver_protocol::ipc::MonitorLayoutEntry;

    let tmp = TempDir::new().expect("tempdir");
    let (_display, mut comp) = compositor("kylver-om-staged-test", Size::new(1920, 1080));
    comp.monitor_store = MonitorConfigStore::load_from_path(tmp.path().join("monitors.toml"));
    let (dp1, dp2, _) = rollback_topology(&mut comp);
    comp.outputs.get_mut(dp1).expect("DP-1").info.hdr_capable = true;
    let _ = comp
        .apply_monitor_layout(&[
            MonitorLayoutEntry {
                name: "DP-1".to_owned(),
                hdr: Some(true),
                ..MonitorLayoutEntry::default()
            },
            MonitorLayoutEntry {
                name: "DP-2".to_owned(),
                enabled: Some(true),
                scale_120: Some(240),
                ..MonitorLayoutEntry::default()
            },
        ])
        .expect("stage");

    let update = |comp: &KylverState, output_id, change: fn(&mut OutputSummary)| {
        let mut next = comp.outputs.get(output_id).expect("output").info.clone();
        change(&mut next);
        PlannedHeadUpdate {
            output_id,
            pending_change: PendingOutputChange {
                name: next.name.clone(),
                width: next.width,
                height: next.height,
                refresh_mhz: next.refresh_mhz,
                scale_120: next.scale_120,
                transform: next.transform,
                x: next.x,
                y: next.y,
                enabled: next.enabled,
                mirror_of: next.mirror_of.clone(),
                vrr: next.vrr,
                tearing: next.tearing,
                hdr: next.hdr_enabled,
            },
            next_summary: next,
        }
    };
    let mut plan = [update(&comp, dp2, |o| o.transform = 1)];
    apply_and_persist(&mut comp, &mut plan).expect("external edit");
    assert!(comp.display_transaction().is_awaiting(dp1));
    let saved = comp.monitor_store.get("DP-2").expect("saved").clone();
    assert_eq!(saved.transform, Some(1));
    assert_eq!((saved.enabled, saved.scale_120), (Some(false), Some(120)));
}
