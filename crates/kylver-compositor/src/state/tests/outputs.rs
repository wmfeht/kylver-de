// SPDX-License-Identifier: MIT

use super::*;
use crate::monitors::VrrMode;

mod rotation;

struct Monitor {
    display: Display<KylverState>,
    state: KylverState,
    _dir: tempfile::TempDir,
    path: PathBuf,
    initial: OutputSummary,
}

#[derive(Default)]
struct Update {
    width: Option<u32>,
    height: Option<u32>,
    refresh: Option<u32>,
    scale: Option<u32>,
    position: Option<(i32, i32)>,
    mirror: Option<String>,
    vrr: Option<VrrMode>,
    tearing: Option<TearingPolicy>,
}

impl Monitor {
    fn new(name: &str, size: Size) -> Self {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("monitors.toml");
        let (display, mut state) = test_state(name, size);
        state.monitor_store = MonitorConfigStore::load_from_path(&path);
        let initial = state.primary_output_info().expect("primary").clone();
        Self {
            display,
            state,
            _dir: dir,
            path,
            initial,
        }
    }

    fn apply(&mut self, change: Update) -> Result<OutputSummary, String> {
        let (x, y) = change.position.unzip();
        self.state.apply_monitor_set(
            &self.initial.name,
            change.width,
            change.height,
            change.refresh,
            change.scale,
            None,
            x,
            y,
            change.mirror,
            None,
            change.vrr,
            change.tearing,
        )
    }

    fn assert_rejected(&mut self, change: Update, reason: &str) {
        let err = self.apply(change).expect_err("invalid monitor update");
        assert!(
            err.contains(reason),
            "expected error mentioning `{reason}`, got `{err}`"
        );
        assert_eq!(self.state.primary_output_info(), Some(&self.initial));
        assert!(self.state.take_pending_output_change().is_none());
        assert!(
            !self.path.exists(),
            "rejected update must not persist monitors.toml"
        );
    }

    fn mode(&self) -> smithay::output::Mode {
        self.state
            .primary_output()
            .expect("primary")
            .wl_output
            .current_mode()
            .expect("output mode")
    }

    fn check_mirror(&mut self, target: &str, expected: Option<&str>) {
        let updated = self
            .apply(Update {
                mirror: Some(target.to_owned()),
                ..Update::default()
            })
            .expect("mirror update");
        assert_eq!(updated.mirror_of.as_deref(), expected);
        let output = self
            .state
            .outputs
            .output_by_name(&self.initial.name)
            .expect("target output");
        assert_eq!(output.info.mirror_of.as_deref(), expected);
    }

    fn set_vrr(&mut self, mode: VrrMode) -> OutputSummary {
        let updated = self
            .apply(Update {
                vrr: Some(mode),
                ..Update::default()
            })
            .expect("VRR update");
        assert_eq!(updated.vrr, mode);
        let pending = self
            .state
            .take_pending_output_change()
            .expect("pending VRR change");
        assert_eq!(pending.name, self.initial.name);
        assert_eq!(pending.vrr, mode);
        let saved = MonitorConfigStore::load_from_path(&self.path);
        assert_eq!(
            saved
                .get(&self.initial.name)
                .expect("persisted monitor")
                .vrr,
            mode
        );
        updated
    }

    fn check_tearing(&mut self, change: Update, expected: TearingPolicy) {
        let updated = self.apply(change).expect("tearing update");
        assert_eq!(updated.tearing, expected);
        assert!(updated.async_flip_capable);
        let pending = self
            .state
            .take_pending_output_change()
            .expect("pending tearing change");
        assert_eq!(pending.tearing, expected);
        let saved = MonitorConfigStore::load_from_path(&self.path);
        assert_eq!(
            saved
                .get(&self.initial.name)
                .expect("persisted monitor")
                .tearing,
            expected
        );
    }
}

#[test]
fn apply_monitor_set_rejects_dimensions_and_refresh_overflowing_wayland_i32() {
    let mut monitor = Monitor::new("kylver-monitor-bounds-test", Size::new(1920, 1080));
    let initial_mode = monitor.mode();
    let initial_core_size = monitor.state.core.output_size();
    let initial_refresh = monitor.state.last_output_refresh_mhz;
    let overflow_min = u32::try_from(i32::MAX).expect("i32::MAX fits u32") + 1;

    for (width, height, refresh, expected_field) in [
        (Some(0), None, None, "width"),
        (Some(overflow_min), None, None, "width"),
        (Some(u32::MAX), None, None, "width"),
        (None, Some(0), None, "height"),
        (None, Some(overflow_min), None, "height"),
        (None, Some(u32::MAX), None, "height"),
        (None, None, Some(999), "refresh_mhz"),
        (None, None, Some(overflow_min), "refresh_mhz"),
        (None, None, Some(u32::MAX), "refresh_mhz"),
    ] {
        monitor.assert_rejected(
            Update {
                width,
                height,
                refresh,
                ..Update::default()
            },
            expected_field,
        );
        assert_eq!(monitor.mode(), initial_mode);
        assert_eq!(monitor.state.core.output_size(), initial_core_size);
        assert_eq!(monitor.state.last_output_refresh_mhz, initial_refresh);
    }

    let updated = monitor
        .apply(Update {
            width: Some(2560),
            height: Some(1440),
            refresh: Some(120_000),
            ..Update::default()
        })
        .expect("valid monitor mode");
    assert_eq!(updated.width, 2560);
    assert_eq!(updated.height, 1440);
    assert_eq!(updated.refresh_mhz, 120_000);
    let current_mode = monitor.mode();
    assert_eq!(current_mode.size, (2560, 1440).into());
    assert_eq!(current_mode.refresh, 120_000);
    assert!(monitor.path.exists());
}

#[test]
fn apply_monitor_set_rejects_self_mirroring_and_allows_other_connector() {
    let mut monitor = Monitor::new("kylver-monitor-mirror-test", Size::new(1920, 1080));
    let name = monitor.initial.name.clone();
    for self_target in [
        name.clone(),
        format!("  {name}  "),
        name.to_ascii_lowercase(),
    ] {
        monitor.assert_rejected(
            Update {
                mirror: Some(self_target),
                ..Update::default()
            },
            "cannot mirror itself",
        );
    }

    // Register a second connected monitor so mirroring a different connector is valid.
    monitor.state.outputs.register_output(
        &monitor.display.handle(),
        OutputSummary {
            name: "HDMI-A-1".to_owned(),
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            scale_120: 120,
            x: 1920,
            y: 0,
            ..OutputSummary::default()
        },
    );

    monitor.check_mirror("  HDMI-A-1  ", Some("HDMI-A-1"));
    monitor.check_mirror("   ", None);
}

#[test]
fn apply_monitor_set_persists_vrr_queues_pending_change_and_syncs_vrr_status() {
    let mut monitor = Monitor::new("kylver-monitor-vrr-test", Size::new(2560, 1440));
    let state = &mut monitor.state;
    let primary_id = state.primary_output().expect("primary").id;

    // Mark output hardware VRR-capable and inactive initially.
    assert!(state.set_output_vrr_state(primary_id, true, false));
    assert!(!state.set_output_vrr_state(primary_id, true, false));
    let info = &state.outputs.get(primary_id).expect("primary").info;
    assert!(info.vrr_capable);
    assert!(!info.vrr_active);
    assert_eq!(info.vrr, VrrMode::Off);

    let updated = monitor.set_vrr(VrrMode::FullscreenOnly);
    assert!(updated.vrr_capable);
    assert!(monitor.state.set_output_vrr_state(primary_id, true, true));
    assert!(
        monitor
            .state
            .outputs
            .get(primary_id)
            .expect("primary")
            .info
            .vrr_active
    );
    let disabled = monitor.set_vrr(VrrMode::Off);
    assert!(!disabled.vrr_active);
}

#[test]
fn apply_monitor_set_persists_and_preserves_tearing_policy_and_capability() {
    let mut monitor = Monitor::new("kylver-monitor-tearing-test", Size::new(2560, 1440));
    let state = &mut monitor.state;
    let primary_id = state.primary_output().expect("primary").id;
    state
        .outputs
        .get_mut(primary_id)
        .expect("primary mut")
        .info
        .async_flip_capable = true;

    monitor.check_tearing(
        Update {
            tearing: Some(TearingPolicy::Fullscreen),
            ..Update::default()
        },
        TearingPolicy::Fullscreen,
    );
    // A geometry-only update must preserve both policy and hardware capability.
    monitor.check_tearing(
        Update {
            width: Some(1920),
            height: Some(1080),
            refresh: Some(144_000),
            scale: Some(150),
            position: Some((100, 50)),
            ..Update::default()
        },
        TearingPolicy::Fullscreen,
    );
    monitor.check_tearing(
        Update {
            tearing: Some(TearingPolicy::Off),
            ..Update::default()
        },
        TearingPolicy::Off,
    );
}

fn output_origin(state: &KylverState, name: &str) -> (i32, i32) {
    let out = state.outputs.output_by_name(name).expect("output");
    (out.info.x, out.info.y)
}

#[test]
fn apply_monitor_set_scale_keeps_right_neighbour_flush_and_persists_its_position() {
    let mut mon = Monitor::new("eDP-1", Size::new(2560, 1600));
    mon.state.add_output(OutputSummary {
        name: "HDMI-A-1".to_owned(),
        width: 3840,
        height: 2160,
        x: 2560,
        y: 0,
        enabled: true,
        scale_120: 120,
        refresh_mhz: 60_000,
        ..OutputSummary::default()
    });

    // eDP-1 at 1.25x is 2048 logical wide: HDMI-A-1 must follow its right edge.
    mon.apply(Update {
        scale: Some(150),
        ..Update::default()
    })
    .expect("scale 1.25x");
    assert_eq!(output_origin(&mon.state, "HDMI-A-1"), (2048, 0));
    let saved = MonitorConfigStore::load_from_path(&mon.path);
    assert_eq!(
        saved.get("HDMI-A-1").expect("persisted neighbour").x,
        Some(2048)
    );

    // And back to 1.0x restores the original arrangement.
    mon.apply(Update {
        scale: Some(120),
        ..Update::default()
    })
    .expect("scale 1.0x");
    assert_eq!(output_origin(&mon.state, "HDMI-A-1"), (2560, 0));
    let primary = mon.initial.name.clone();
    assert_eq!(output_origin(&mon.state, &primary), (0, 0));
}

#[test]
fn apply_monitor_set_with_explicit_position_does_not_reflow_neighbours() {
    let mut mon = Monitor::new("eDP-1", Size::new(2560, 1600));
    mon.state.add_output(OutputSummary {
        name: "HDMI-A-1".to_owned(),
        width: 3840,
        height: 2160,
        x: 2560,
        y: 0,
        enabled: true,
        scale_120: 120,
        refresh_mhz: 60_000,
        ..OutputSummary::default()
    });
    mon.apply(Update {
        scale: Some(150),
        position: Some((0, 0)),
        ..Update::default()
    })
    .expect("scale with explicit position");
    assert_eq!(output_origin(&mon.state, "HDMI-A-1"), (2560, 0));
}

#[test]
fn reflow_does_not_persist_unconfirmed_hdr_on_neighbour() {
    let mut mon = Monitor::new("eDP-1", Size::new(2560, 1600));
    mon.state.add_output(OutputSummary {
        name: "HDMI-A-1".to_owned(),
        width: 3840,
        height: 2160,
        x: 2560,
        y: 0,
        enabled: true,
        hdr_capable: true,
        scale_120: 120,
        refresh_mhz: 60_000,
        ..OutputSummary::default()
    });
    // Arm HDR on HDMI-A-1 without confirming it.
    mon.state
        .set_output_hdr_enabled("HDMI-A-1", true)
        .expect("arm hdr");
    // Rescaling eDP-1 reflows HDMI-A-1 inside the staged transaction; disk keeps committed state.
    mon.apply(Update {
        scale: Some(150),
        ..Update::default()
    })
    .expect("scale eDP-1");
    assert_eq!(output_origin(&mon.state, "HDMI-A-1"), (2048, 0));
    let saved = MonitorConfigStore::load_from_path(&mon.path);
    let hdmi = saved.get("HDMI-A-1").expect("persisted neighbour");
    assert_eq!(hdmi.x, Some(2560));
    assert!(!hdmi.hdr, "unconfirmed HDR must not be persisted by reflow");

    let _ = mon.state.confirm_output_hdr("HDMI-A-1").expect("confirm");
    let saved = MonitorConfigStore::load_from_path(&mon.path);
    let hdmi = saved.get("HDMI-A-1").expect("persisted neighbour");
    assert_eq!(hdmi.x, Some(2048));
    assert!(hdmi.hdr);
}
