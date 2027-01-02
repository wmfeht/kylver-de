// SPDX-License-Identifier: MIT

use kylver_core::OutputId;
use kylver_gpu::PanelId;
use kylver_protocol::{
    shm_ring::PanelGlassSpec,
    wayland::server::{
        kylver_shell_manager_v1::{Edge, KeyboardInteractivity, PanelLayer, PanelRole},
        kylver_shell_panel_v1::KylverShellPanelV1,
    },
};
use smithay::{
    output::Output,
    reexports::wayland_server::{
        Client,
        protocol::{wl_output::WlOutput, wl_surface::WlSurface},
    },
};
use tracing::info;

use super::{PanelGeometry, ShellPanelRecord, panel_layer_name, panel_role_name};
use crate::state::KylverState;

pub(super) struct NewPanel {
    pub legacy_modal: bool,
    pub numeric_id: PanelId,
    pub panel_resource: KylverShellPanelV1,
    pub surface: WlSurface,
    pub output: Option<WlOutput>,
    pub role: PanelRole,
    pub layer: PanelLayer,
    pub panel_id: String,
}

struct Placement {
    pinned_output_id: Option<OutputId>,
    out_w: u32,
    out_h: u32,
    scale_120: u32,
    output_name: String,
}

fn place(state: &KylverState, surface: &WlSurface, output: Option<&WlOutput>) -> Option<Placement> {
    let requested_output = match output {
        Some(res) => Some(
            state
                .outputs
                .output_by_resource(res)
                .filter(|out| out.is_independent())?,
        ),
        None => None,
    };
    let pinned_output_id = requested_output.map(|out| out.id);
    let target_output = requested_output
        .or_else(|| state.focused_output())
        .or_else(|| state.primary_output());

    let (out_w, out_h, scale_120, output_name) = if let Some(target) = target_output {
        target.wl_output.enter(surface);
        let logical = target.logical_size();
        (
            u32::try_from(logical.width.max(1)).unwrap_or(1),
            u32::try_from(logical.height.max(1)).unwrap_or(1),
            target.info.scale_120.max(60),
            target.info.name.clone(),
        )
    } else {
        let out_size = state.core.output_size();
        let fallback_name = output
            .and_then(Output::from_resource)
            .map(|out| out.name())
            .unwrap_or_else(|| "kylver-0".to_owned());
        (
            u32::try_from(out_size.width.max(1)).unwrap_or(1),
            u32::try_from(out_size.height.max(1)).unwrap_or(1),
            120,
            fallback_name,
        )
    };

    Some(Placement {
        pinned_output_id,
        out_w,
        out_h,
        scale_120,
        output_name,
    })
}

const fn effective_panel_layer(role: PanelRole, layer: PanelLayer) -> PanelLayer {
    match role {
        PanelRole::Desktop => PanelLayer::Bottom,
        _ => layer,
    }
}

pub(super) fn create_panel(state: &mut KylverState, client: &Client, panel: NewPanel) {
    let NewPanel {
        legacy_modal,
        numeric_id,
        panel_resource,
        surface,
        output,
        role,
        layer,
        panel_id,
    } = panel;
    let Some(Placement {
        pinned_output_id,
        out_w,
        out_h,
        scale_120,
        output_name,
    }) = place(state, &surface, output.as_ref())
    else {
        panel_resource.closed();
        return;
    };
    if super::manager::is_runtime(client) {
        let dock = role == PanelRole::Panel
            && layer == PanelLayer::Top
            && panel_id == format!("dock:{output_name}");
        if !dock || !state.shell.runtime.owns(&client.id()) {
            panel_resource.closed();
            return;
        }
    }
    let effective_layer = effective_panel_layer(role, layer);
    let record = build_panel_record(
        PanelRecordInit {
            id: numeric_id,
            panel_key: panel_id.clone(),
            surface,
            resource: panel_resource.clone(),
            client_id: client.id(),
            role,
            layer: effective_layer,
            legacy_modal,
        },
        Placement {
            pinned_output_id,
            out_w,
            out_h,
            scale_120,
            output_name: output_name.clone(),
        },
    );
    state.shell.insert_panel(record);
    state.bump_structure();

    info!(
        panel = %numeric_id,
        panel_key = %panel_id,
        role = panel_role_name(role),
        layer = panel_layer_name(effective_layer),
        output = %output_name,
        output_id = ?pinned_output_id,
        scale_120,
        "created kylver_shell_panel_v1"
    );

    panel_resource.configure(out_w, out_h, scale_120, output_name);
    state.sync_shell_exclusive_zone();
    state.push_shell_state_snapshot();
    state.needs_redraw = true;
}

struct PanelRecordInit {
    id: PanelId,
    panel_key: String,
    surface: WlSurface,
    resource: KylverShellPanelV1,
    client_id: smithay::reexports::wayland_server::backend::ClientId,
    role: PanelRole,
    layer: PanelLayer,
    legacy_modal: bool,
}

fn build_panel_record(init: PanelRecordInit, placement: Placement) -> ShellPanelRecord {
    ShellPanelRecord {
        id: init.id,
        panel_key: init.panel_key,
        surface: init.surface,
        resource: init.resource,
        client_id: init.client_id,
        role: init.role,
        layer: init.layer,
        output_id: placement.pinned_output_id,
        pinned_output_override: None,
        pinned_open_deadline: None,
        custom_blur_rect: None,
        output_name: Some(placement.output_name),
        geometry: PanelGeometry::default(),
        scale_120: placement.scale_120,
        exclusive_edge: Edge::None,
        exclusive_size: 0,
        keyboard_interactivity: KeyboardInteractivity::None,
        visible: false,
        freshness: super::panels::CommitFreshness::Fresh,
        #[cfg(debug_assertions)]
        inspection_epoch: 0,
        protection: super::panels::Protection::initial(init.legacy_modal),
        ring_layout: None,
        ring_fd: None,
        pending_ring: None,
        pending_commit: None,
        superseded_atlas_commits: Vec::new(),
        last_glass: PanelGlassSpec::default(),
        wants_next_frame: false,
        last_frame_seq: None,
        desktop: (init.role == PanelRole::Desktop).then(super::desktop::DesktopPanelState::default),
    }
}
