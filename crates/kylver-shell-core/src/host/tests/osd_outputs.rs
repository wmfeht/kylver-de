// SPDX-License-Identifier: MIT

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use kylver_services::ServiceSlice;
use rune::{Cx, El, el};
use serde_json::json;

use crate::cutout::DisplayCutouts;
use crate::panel_runtime::ComponentPanelDriver;
use crate::surface::{
    ComponentHost, KeyboardMode, OSD_HUD_SURFACE_ID, OutputChangeEvent, OutputInfo, ShellComponent,
    ShellDispatcher, SurfaceContext, SurfaceSpec,
};

use super::{CommandRoute, LogicalRect, TestHost, WaylandEvent, new_test_host};

#[derive(Default)]
struct OsdDriverState {
    visible: bool,
    output: Option<String>,
    deadline: Option<Instant>,
    emit_volume_on_context: bool,
}

struct MockOsdComponent {
    state: Arc<Mutex<OsdDriverState>>,
    output_cache: Option<String>,
}

impl ShellComponent for MockOsdComponent {
    fn spec(&self) -> SurfaceSpec {
        SurfaceSpec::osd_hud()
    }

    fn interested_slices(&self) -> &'static [ServiceSlice] {
        &ServiceSlice::ALL
    }

    fn view(&self, _ctx: &SurfaceContext, _cx: &mut Cx<ComponentHost>) -> El {
        el().w_full().h_full()
    }

    fn on_context(&mut self, _ctx: &SurfaceContext) {
        let mut s = self.state.lock().expect("lock");
        if s.emit_volume_on_context {
            s.emit_volume_on_context = false;
            s.output = None;
            s.visible = true;
            s.deadline = Some(Instant::now() + Duration::from_millis(50));
        }
        self.output_cache = s.visible.then(|| s.output.clone()).flatten();
    }

    fn has_custom_input_region(&self) -> bool {
        true
    }

    fn input_region(
        &self,
        _ctx: &SurfaceContext,
        _elements: &[rune::ElementInfo],
    ) -> Option<Vec<LogicalRect>> {
        Some(Vec::new())
    }

    fn on_command(
        &mut self,
        action: &str,
        args: &[String],
        _dispatcher: &ShellDispatcher,
    ) -> Result<serde_json::Value, String> {
        let mut s = self.state.lock().expect("lock");
        let res = match action {
            "identify" => {
                let val: serde_json::Value =
                    serde_json::from_str(args.first().map_or("{}", String::as_str))
                        .map_err(|e| e.to_string())?;
                let output = val["output"]
                    .as_str()
                    .ok_or_else(|| "missing output".to_owned())?
                    .to_owned();
                s.output = Some(output);
                s.visible = true;
                s.deadline = Some(Instant::now() + Duration::from_millis(50));
                Ok(json!({ "ok": true, "visible": true }))
            }
            "volume" => {
                s.output = None;
                s.visible = true;
                s.deadline = Some(Instant::now() + Duration::from_millis(50));
                Ok(json!({ "ok": true, "visible": true }))
            }
            "identify-clear" | "hide" => {
                s.output = None;
                s.visible = false;
                s.deadline = None;
                Ok(json!({ "ok": true, "visible": false }))
            }
            other => Err(format!("unknown action {other}")),
        };
        self.output_cache = s.visible.then(|| s.output.clone()).flatten();
        res
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.state.lock().expect("lock").deadline
    }

    fn on_timer(&mut self, now: Instant, _dispatcher: &ShellDispatcher) -> bool {
        let mut s = self.state.lock().expect("lock");
        if s.deadline.is_some_and(|d| now >= d) {
            s.visible = false;
            s.output = None;
            s.deadline = None;
            self.output_cache = None;
            return true;
        }
        false
    }

    fn preferred_visibility(&self) -> Option<bool> {
        Some(self.state.lock().expect("lock").visible)
    }

    fn preferred_output_name(&self) -> Option<&str> {
        self.output_cache.as_deref()
    }
}

fn setup_dual_output_osd() -> (TestHost, super::Records, Arc<Mutex<OsdDriverState>>) {
    let (mut runtime, records) = new_test_host(DisplayCutouts::empty());
    let dp1 = OutputInfo::new(7, "DP-1", 1920.0, 1080.0, 1.0, 60_000);
    let dp2 = OutputInfo::new(9, "DP-2", 2560.0, 1440.0, 1.5, 144_000);
    runtime
        .wayland
        .push_event(WaylandEvent::OutputChanged(OutputChangeEvent::Added(dp1)));
    runtime
        .wayland
        .push_event(WaylandEvent::OutputChanged(OutputChangeEvent::Added(dp2)));
    runtime.process_wayland_events();

    let state = Arc::new(Mutex::new(OsdDriverState::default()));
    let ctx = SurfaceContext::new(
        OSD_HUD_SURFACE_ID,
        Arc::clone(&runtime.latest_snapshot),
        None,
        (1920.0, 1080.0),
        1.0,
        false,
    );
    let driver = ComponentPanelDriver::new(
        Box::new(MockOsdComponent {
            state: Arc::clone(&state),
            output_cache: None,
        }),
        ctx,
        ShellDispatcher::noop(),
    )
    .expect("mount ComponentPanelDriver for osd-hud");
    runtime
        .mount_panel(Box::new(driver), None)
        .expect("mount osd-hud");
    (runtime, records, state)
}

fn send_osd(runtime: &mut TestHost, seq: u32, action: &str, args: serde_json::Value) {
    runtime.handle_shell_command(
        CommandRoute {
            seq,
            target: "osd",
            action,
        },
        &args.to_string(),
    );
}

#[test]
fn osd_identify_rebinds_to_target_output_switches_and_unpins_on_clear() {
    let (mut runtime, records, _state) = setup_dual_output_osd();
    assert_eq!(runtime.panels[OSD_HUD_SURFACE_ID].output_global_name, None);

    send_osd(
        &mut runtime,
        1,
        "identify",
        json!([json!({ "output": "DP-2", "number": 2, "label": "Dell" }).to_string()]),
    );
    let panel = &runtime.panels[OSD_HUD_SURFACE_ID];
    assert_eq!(panel.output_global_name, Some(9));
    assert_eq!(panel.logical_size, (2560.0, 1440.0));
    assert_eq!(panel.scale, 1.5);
    assert!(panel.driver.is_visible());
    let rec = records.lock().expect("records");
    assert_eq!(
        rec.input_regions
            .iter()
            .rev()
            .find(|(id, _)| id == OSD_HUD_SURFACE_ID)
            .map(|(_, r)| r.clone()),
        Some(Some(Vec::new())),
        "rebound osd-hud must re-send empty input region"
    );
    assert_eq!(
        rec.keyboard_modes
            .iter()
            .rev()
            .find(|(id, _)| id == OSD_HUD_SURFACE_ID)
            .map(|(_, m)| *m),
        Some(KeyboardMode::None)
    );
    drop(rec);

    send_osd(
        &mut runtime,
        2,
        "identify",
        json!([json!({ "output": "DP-1", "number": 1, "label": "Built-in" }).to_string()]),
    );
    assert_eq!(
        runtime.panels[OSD_HUD_SURFACE_ID].output_global_name,
        Some(7)
    );
    assert_eq!(
        runtime.panels[OSD_HUD_SURFACE_ID].logical_size,
        (1920.0, 1080.0)
    );

    send_osd(&mut runtime, 3, "identify-clear", json!([]));
    assert!(!runtime.panels[OSD_HUD_SURFACE_ID].driver.is_visible());
    assert_eq!(runtime.panels[OSD_HUD_SURFACE_ID].output_global_name, None);
}

#[test]
fn osd_identify_rejects_unknown_output_and_rebind_failure_without_wrong_display() {
    let (mut runtime, records, _state) = setup_dual_output_osd();
    send_osd(
        &mut runtime,
        10,
        "identify",
        json!([json!({ "output": "DP-99", "number": 3, "label": "Ghost" }).to_string()]),
    );
    assert!(!runtime.panels[OSD_HUD_SURFACE_ID].driver.is_visible());
    assert_eq!(runtime.panels[OSD_HUD_SURFACE_ID].output_global_name, None);
    let reply = records
        .lock()
        .expect("records")
        .shell_replies
        .iter()
        .find(|(seq, _, _)| *seq == 10)
        .cloned()
        .expect("reply for unknown output");
    assert!(!reply.1);
    assert!(reply.2.contains("unknown output"));

    // Simulate create_panel failing when rebinding to DP-2: must fail cleanly
    // without mutating output metadata or showing Identify on the wrong display.
    let prior_output = runtime.panels[OSD_HUD_SURFACE_ID].output.clone();
    records.lock().expect("records").fail_next_create_panel = true;
    send_osd(
        &mut runtime,
        11,
        "identify",
        json!([json!({ "output": "DP-2", "number": 2, "label": "Dell" }).to_string()]),
    );
    assert!(!runtime.panels[OSD_HUD_SURFACE_ID].driver.is_visible());
    assert_eq!(runtime.panels[OSD_HUD_SURFACE_ID].output_global_name, None);
    assert_eq!(runtime.panels[OSD_HUD_SURFACE_ID].output, prior_output);
    let reply = records
        .lock()
        .expect("records")
        .shell_replies
        .iter()
        .find(|(seq, _, _)| *seq == 11)
        .cloned()
        .expect("reply for rebind failure");
    assert!(!reply.1);
    assert!(reply.2.contains("failed to bind panel to output"));
}

#[test]
fn osd_hud_survives_target_output_hot_unplug_and_unpins() {
    let (mut runtime, _records, state) = setup_dual_output_osd();
    send_osd(
        &mut runtime,
        1,
        "identify",
        json!([json!({ "output": "DP-2", "number": 2, "label": "Dell" }).to_string()]),
    );
    assert_eq!(
        runtime.panels[OSD_HUD_SURFACE_ID].output_global_name,
        Some(9)
    );

    runtime
        .wayland
        .push_event(WaylandEvent::OutputChanged(OutputChangeEvent::Removed {
            global_name: 9,
            connector_name: "DP-2".to_owned(),
        }));
    runtime.process_wayland_events();

    assert!(runtime.panels.contains_key(OSD_HUD_SURFACE_ID));
    assert!(!runtime.panels[OSD_HUD_SURFACE_ID].driver.is_visible());
    assert_eq!(runtime.panels[OSD_HUD_SURFACE_ID].output_global_name, None);
    assert_eq!(state.lock().expect("lock").output, None);
}

#[test]
fn osd_identify_unpins_on_timer_expiry_on_normal_osd_and_on_service_snapshot() {
    let (mut runtime, records, state) = setup_dual_output_osd();
    send_osd(
        &mut runtime,
        1,
        "identify",
        json!([json!({ "output": "DP-2", "number": 2, "label": "Dell" }).to_string()]),
    );
    assert_eq!(
        runtime.panels[OSD_HUD_SURFACE_ID].output_global_name,
        Some(9)
    );

    // Snapshot-driven OSD replacing active Identify while visible must unpin
    // AND re-sync visible=true, empty input_region, and KeyboardMode::None.
    state.lock().expect("lock").emit_volume_on_context = true;
    records.lock().expect("records").visibilities.clear();
    records.lock().expect("records").input_regions.clear();
    let mut snap = (*runtime.latest_snapshot).clone();
    snap.revision += 1;
    snap.slices.pipewire += 1;
    runtime.apply_service_snapshot(Arc::new(snap));
    assert!(runtime.panels[OSD_HUD_SURFACE_ID].driver.is_visible());
    assert_eq!(runtime.panels[OSD_HUD_SURFACE_ID].output_global_name, None);
    let rec = records.lock().expect("records");
    assert_eq!(
        rec.visibilities
            .iter()
            .rev()
            .find(|(id, _)| id == OSD_HUD_SURFACE_ID)
            .map(|(_, v)| *v),
        Some(true),
        "unpinned snapshot OSD must re-sync set_visible(true) on fresh surface"
    );
    assert_eq!(
        rec.input_regions
            .iter()
            .rev()
            .find(|(id, _)| id == OSD_HUD_SURFACE_ID)
            .map(|(_, r)| r.clone()),
        Some(Some(Vec::new()))
    );
    drop(rec);

    // Direct IPC normal OSD also replaces identify and unpins back to None.
    send_osd(
        &mut runtime,
        2,
        "identify",
        json!([json!({ "output": "DP-2", "number": 2, "label": "Dell" }).to_string()]),
    );
    assert_eq!(
        runtime.panels[OSD_HUD_SURFACE_ID].output_global_name,
        Some(9)
    );
    send_osd(&mut runtime, 3, "volume", json!([]));
    assert!(runtime.panels[OSD_HUD_SURFACE_ID].driver.is_visible());
    assert_eq!(runtime.panels[OSD_HUD_SURFACE_ID].output_global_name, None);

    // Server-side timer expiry hides and unpins.
    send_osd(
        &mut runtime,
        4,
        "identify",
        json!([json!({ "output": "DP-2", "number": 2, "label": "Dell" }).to_string()]),
    );
    assert_eq!(
        runtime.panels[OSD_HUD_SURFACE_ID].output_global_name,
        Some(9)
    );
    let due = state.lock().expect("lock").deadline.expect("deadline");
    runtime.tick_timers(due + Duration::from_millis(5));
    assert!(!runtime.panels[OSD_HUD_SURFACE_ID].driver.is_visible());
    assert_eq!(runtime.panels[OSD_HUD_SURFACE_ID].output_global_name, None);
}
