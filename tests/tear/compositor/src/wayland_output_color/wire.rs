// SPDX-License-Identifier: MIT

use kylver_compositor::state::{ClientState, KylverState};
use kylver_core::{OutputId, Size};
use kylver_protocol::ipc::{OutputModeSummary, OutputSummary};
pub(super) use kylver_tear_support::wayland::{HandleEvent, TestDispatch, memfd_with_bytes};
use kylver_tear_support::wayland::{connect_pair, create_isolated_display, pump_rounds};
use smithay::reexports::wayland_server::Display;
use wayland_client::{Connection, EventQueue};

pub(super) const GAMMA_LUT_SIZE: u32 = 256;

#[derive(Clone, Copy)]
pub(super) struct OutputRef {
    pub id: OutputId,
    pub name: &'static str,
}

pub(super) struct WireServer<'a> {
    pub display: &'a mut Display<KylverState>,
    pub state: &'a mut KylverState,
}

impl WireServer<'_> {
    pub(super) fn connect_client(&mut self) -> Result<Connection, String> {
        connect_pair(self.display, ClientState::default())
    }

    pub(super) fn dispatch(&mut self) {
        let _ = self.display.dispatch_clients(self.state);
        self.state.color_management.flush_pending_info_done();
        let _ = self.display.flush_clients();
    }

    pub(super) fn pump<D>(&mut self, conn: &Connection, queue: &mut EventQueue<D>, data: &mut D) {
        pump_rounds(6, (conn, queue, data), || self.dispatch());
    }
}

struct OutputSpec {
    name: &'static str,
    model: &'static str,
    serial: &'static str,
    pos_x: i32,
    size_mm: (u32, u32),
    focused: bool,
    vrr_capable: bool,
    workspace: u32,
    modes: &'static [(u32, u32, u32)],
}

fn build_output_summary(spec: OutputSpec) -> OutputSummary {
    let available_modes: Vec<OutputModeSummary> = spec
        .modes
        .iter()
        .map(|&(width, height, refresh_mhz)| OutputModeSummary {
            width,
            height,
            refresh_mhz,
        })
        .collect();
    let first = &available_modes[0];
    OutputSummary {
        name: spec.name.to_owned(),
        make: "Kylver".to_owned(),
        model: spec.model.to_owned(),
        serial: spec.serial.to_owned(),
        description: format!("Kylver {} ({})", spec.model, spec.name),
        width: first.width,
        height: first.height,
        refresh_mhz: first.refresh_mhz,
        scale_120: 120,
        x: spec.pos_x,
        y: 0,
        physical_width_mm: spec.size_mm.0,
        physical_height_mm: spec.size_mm.1,
        enabled: true,
        focused: spec.focused,
        vrr_capable: spec.vrr_capable,
        active_workspace: spec.workspace,
        available_modes,
        ..OutputSummary::default()
    }
}

const DP1_SPEC: OutputSpec = OutputSpec {
    name: "DP-1",
    model: "Studio-27",
    serial: "DP1-0001",
    pos_x: 0,
    size_mm: (600, 340),
    focused: true,
    vrr_capable: true,
    workspace: 1,
    modes: &[(2560, 1440, 144_000), (1920, 1080, 60_000)],
};

const HDMI1_SPEC: OutputSpec = OutputSpec {
    name: "HDMI-A-1",
    model: "Side-24",
    serial: "HDMI1-0002",
    pos_x: 2560,
    size_mm: (530, 300),
    focused: false,
    vrr_capable: false,
    workspace: 2,
    modes: &[(1920, 1080, 60_000), (1280, 720, 60_000)],
};

const DP2_SPEC: OutputSpec = OutputSpec {
    name: "DP-2",
    model: "Aux-22",
    serial: "DP2-0003",
    pos_x: 4480,
    size_mm: (480, 270),
    focused: false,
    vrr_capable: false,
    workspace: 3,
    modes: &[(1920, 1080, 60_000)],
};

pub(super) fn dp2_hotplug_summary() -> OutputSummary {
    build_output_summary(DP2_SPEC)
}

pub(super) fn create_compositor()
-> Result<(Display<KylverState>, KylverState, OutputId, OutputId), String> {
    let (display, mut state) =
        create_isolated_display("kylver-tear-output-color", Size::new(2560, 1440))?;
    state.configure_primary_output(build_output_summary(DP1_SPEC));
    let dp1_id = state
        .primary_output()
        .ok_or_else(|| "missing primary output DP-1".to_owned())?
        .id;
    let hdmi_id = state.add_output(build_output_summary(HDMI1_SPEC));
    state.set_output_gamma_size(dp1_id, GAMMA_LUT_SIZE);
    state.set_output_gamma_size(hdmi_id, GAMMA_LUT_SIZE);
    Ok((display, state, dp1_id, hdmi_id))
}
