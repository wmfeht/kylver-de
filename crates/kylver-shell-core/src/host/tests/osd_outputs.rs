// SPDX-License-Identifier: MIT

use std::os::fd::BorrowedFd;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::panel_runtime::PanelRuntimeError;
use crate::surface::{
    KeyboardMode, OSD_HUD_SURFACE_ID, OutputChangeEvent, OutputInfo, PanelDriver, ShellDispatcher,
    SurfaceContext, SurfaceSpec,
};
use kylver_protocol::shm_ring::FrameCommitMeta;
use rune::{KeyEvent, KeyModifierState, Mods, PointerButton, WheelEvent};
use serde_json::json;

use super::{CommandRoute, LogicalRect, PanelBlurRect, TestHost, WaylandEvent, new_test_host};
use crate::cutout::DisplayCutouts;

#[derive(Default)]
struct OsdDriverState {
    visible: bool,
    output: Option<String>,
    deadline: Option<Instant>,
    reattach: bool,
    commands: Vec<String>,
}

struct MockOsdDriver {
    spec: SurfaceSpec,
    ring_file: std::fs::File,
    state: Arc<Mutex<OsdDriverState>>,
}

impl MockOsdDriver {
    fn new(state: Arc<Mutex<OsdDriverState>>) -> Self {
        let ring_file = tempfile::tempfile().expect("ring tempfile");
        ring_file.set_len(4096).expect("size ring tempfile");
        Self {
            spec: SurfaceSpec::osd_hud(),
            ring_file,
            state,
        }
    }
}

impl PanelDriver for MockOsdDriver {
    fn spec(&self) -> &SurfaceSpec {
        &self.spec
    }
    fn ring_fd(&self) -> BorrowedFd<'_> {
        use std::os::fd::AsFd;
        self.ring_file.as_fd()
    }
    fn ring_byte_size(&self) -> u32 {
        4096
    }
    fn take_ring_reattach(&mut self) -> bool {
        let mut s = self.state.lock().expect("lock");
        std::mem::take(&mut s.reattach)
    }
    fn set_viewport(&mut self, _logical_size: (f32, f32), _scale: f32) {}
    fn set_visible(&mut self, visible: bool) {
        self.state.lock().expect("lock").visible = visible;
    }
    fn is_visible(&self) -> bool {
        self.state.lock().expect("lock").visible
    }
    fn on_context(&mut self, _ctx: &SurfaceContext) {}
    fn on_pointer_move(&mut self, _x: f32, _y: f32) {}
    fn on_pointer_button(&mut self, _x: f32, _y: f32, _button: PointerButton, _pressed: bool) {}
    fn on_pointer_scroll(&mut self, _x: f32, _y: f32, _dx: f32, _dy: f32) {}
    fn on_pointer_leave(&mut self) {}
    fn on_keyboard_enter(&mut self) {}
    fn on_keyboard_leave(&mut self) {}
    fn on_key(
        &mut self,
        _event: KeyEvent,
        _pressed: bool,
        _repeat: bool,
        _dispatcher: &ShellDispatcher,
    ) -> bool {
        false
    }
    fn on_modifiers(&mut self, _mods: Mods, _mod_state: KeyModifierState) {}
    fn on_pointer_wheel(&mut self, _event: WheelEvent) {}
    fn on_command(
        &mut self,
        action: &str,
        args: &[String],
        _dispatcher: &ShellDispatcher,
    ) -> Result<serde_json::Value, String> {
        let mut s = self.state.lock().expect("lock");
        s.commands.push(action.to_owned());
        match action {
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
        }
    }
    fn on_gpu_reset(&mut self) {}
    fn on_frame_done(&mut self, _slot_idx: u32, _frame_seq: u32) {}
    fn needs_frame(&self) -> bool {
        false
    }
    fn require_next_commit(&mut self) {}
    fn step_frame(
        &mut self,
        _dt: f64,
        _dispatcher: &ShellDispatcher,
    ) -> Result<Option<FrameCommitMeta>, PanelRuntimeError> {
        Ok(None)
    }
    fn input_region(&self) -> Option<Vec<LogicalRect>> {
        Some(Vec::new())
    }
    fn blur_rect(&self) -> Option<PanelBlurRect> {
        None
    }
    fn next_deadline(&self) -> Option<Instant> {
        self.state.lock().expect("lock").deadline
    }
    fn on_timer(&mut self, now: Instant, _dispatcher: &ShellDispatcher) {
        let mut s = self.state.lock().expect("lock");
        if s.deadline.is_some_and(|d| now >= d) {
            s.visible = false;
            s.output = None;
            s.deadline = None;
        }
    }
    fn preferred_visibility(&self) -> Option<bool> {
        Some(self.state.lock().expect("lock").visible)
    }
    fn preferred_output_name(&self) -> Option<String> {
        let s = self.state.lock().expect("lock");
        s.visible.then(|| s.output.clone()).flatten()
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
    runtime
        .mount_panel(Box::new(MockOsdDriver::new(Arc::clone(&state))), None)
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

    // Pin to DP-2 (global_name = 9).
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

    // Switch directly to DP-1 (global_name = 7).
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

    // Clear hides and unpins back to follow-focus.
    send_osd(&mut runtime, 3, "identify-clear", json!([]));
    assert!(!runtime.panels[OSD_HUD_SURFACE_ID].driver.is_visible());
    assert_eq!(runtime.panels[OSD_HUD_SURFACE_ID].output_global_name, None);
}

#[test]
fn osd_identify_rejects_unknown_output_without_showing_on_wrong_display() {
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
fn osd_identify_unpins_on_timer_expiry_and_on_normal_osd() {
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

    // Normal volume OSD replaces identify and unpins back to None.
    send_osd(&mut runtime, 2, "volume", json!([]));
    assert!(runtime.panels[OSD_HUD_SURFACE_ID].driver.is_visible());
    assert_eq!(runtime.panels[OSD_HUD_SURFACE_ID].output_global_name, None);

    // Re-identify then let server-side timer expire.
    send_osd(
        &mut runtime,
        3,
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
