// SPDX-License-Identifier: MIT

use std::fs;
use std::path::Path;

use kylver_compositor::ShellOwnershipMode;
use kylver_core::{Action, OutputId, Size};
use kylver_protocol::ipc::OutputSummary;
use kylver_protocol::wayland::client::kylver_shell_manager_v1::{
    Edge, KeyboardInteractivity, PanelLayer, PanelRole,
};
use smithay::backend::input::ButtonState;
use tear_host::Failure;
use wayland_client::Proxy;
use wayland_client::backend::protocol::{Argument, Message};
use wayland_client::protocol::wl_output::WlOutput;
use wayland_protocols::xdg::shell::client::xdg_positioner;
use wayland_protocols_wlr::layer_shell::v1::client::{
    zwlr_layer_shell_v1::Layer,
    zwlr_layer_surface_v1::{Anchor, KeyboardInteractivity as WlrKbd},
};

use super::client::{ConnectedLayerClient, LayerAppWindow, TrackedLayerSurface, TrackedPopup};
use super::{
    AnchorPreset, ExclusiveEdgeChoice, KbdModeChoice, LayerLevelChoice, LayerShellAction,
    LayerShellApp, MarginsChoice, OutputTarget, ProbeErrorKind,
};
use crate::shell_protocol::client::ConnectedShellClient;
use kylver_tear_support::wayland::{
    create_shm_buffer, pump_client_once, pump_server_only, record_first_error,
};

const BTN_LEFT: u32 = 0x110;

pub fn execute_action(app: &mut LayerShellApp, action: LayerShellAction) -> Result<(), Failure> {
    match action {
        LayerShellAction::ConnectPrimaryClient => connect_client(app, false),
        LayerShellAction::DisconnectPrimaryClient => disconnect_client(app, false),
        LayerShellAction::ConnectSecondaryClient => connect_client(app, true),
        LayerShellAction::DisconnectSecondaryClient => disconnect_client(app, true),
        LayerShellAction::CreateLayerSurface {
            secondary,
            layer,
            anchor,
            desired_w,
            desired_h,
            exclusive_zone,
            exclusive_edge,
            margin,
            keyboard_mode,
            output_target,
        } => create_layer_surface(
            app,
            CreateParams {
                secondary,
                layer,
                anchor,
                desired_w,
                desired_h,
                exclusive_zone,
                exclusive_edge,
                margin,
                keyboard_mode,
                output_target,
            },
        ),
        LayerShellAction::InitialCommit { secondary, idx } => initial_commit(app, secondary, idx),
        LayerShellAction::AckAndAttachBuffer { secondary, idx } => {
            ack_and_attach_buffer(app, secondary, idx)
        }
        LayerShellAction::UnmapLayerSurface { secondary, idx } => {
            unmap_layer_surface(app, secondary, idx)
        }
        LayerShellAction::MutateLayerSurface {
            secondary,
            idx,
            layer,
            anchor,
            desired_w,
            desired_h,
            exclusive_zone,
            exclusive_edge,
            margin,
            keyboard_mode,
        } => mutate_layer_surface(
            app,
            secondary,
            idx,
            SurfaceParams {
                layer,
                anchor,
                desired_w,
                desired_h,
                exclusive_zone,
                exclusive_edge,
                margin,
                keyboard_mode,
            },
        ),
        LayerShellAction::CreateLayerPopup { secondary, idx } => {
            create_layer_popup(app, secondary, idx)
        }
        LayerShellAction::DestroyLayerPopup { secondary, idx } => {
            destroy_layer_popup(app, secondary, idx)
        }
        LayerShellAction::DestroyLayerSurface {
            secondary,
            idx,
            wl_surface_first,
        } => destroy_layer_surface(app, secondary, idx, wl_surface_first),
        LayerShellAction::ToggleShellClient => toggle_shell_client(app),
        LayerShellAction::CreateShellPanel {
            protected,
            exclusive_kbd,
            top_exclusive,
        } => create_shell_panel(app, protected, exclusive_kbd, top_exclusive),
        LayerShellAction::ToggleShellPanelVisible { idx } => toggle_shell_panel_visible(app, idx),
        LayerShellAction::DestroyShellPanel { idx } => destroy_shell_panel(app, idx),
        LayerShellAction::MapAppWindow => map_app_window(app),
        LayerShellAction::ToggleAppFullscreen => toggle_app_fullscreen(app),
        LayerShellAction::DestroyAppWindow => destroy_app_window(app),
        LayerShellAction::ToggleSecondOutput => toggle_second_output(app),
        LayerShellAction::ResizePrimaryOutput { width, height } => {
            resize_primary_output(app, width, height)
        }
        LayerShellAction::ClickMappedLayer { secondary, idx } => {
            click_mapped_layer(app, secondary, idx)
        }
        LayerShellAction::ClickEmptySpace => click_empty_space(app),
        LayerShellAction::ToggleOverview => toggle_overview(app),
        LayerShellAction::ReloadShellConfig {
            shell_toml_enabled,
            kylver_toml_enabled,
        } => reload_shell_config(app, shell_toml_enabled, kylver_toml_enabled),
        LayerShellAction::ProbeProtocolError { kind } => probe_protocol_error(app, kind),
    }
}

struct CreateParams {
    secondary: bool,
    layer: LayerLevelChoice,
    anchor: AnchorPreset,
    desired_w: u32,
    desired_h: u32,
    exclusive_zone: i32,
    exclusive_edge: ExclusiveEdgeChoice,
    margin: MarginsChoice,
    keyboard_mode: KbdModeChoice,
    output_target: OutputTarget,
}

struct SurfaceParams {
    layer: LayerLevelChoice,
    anchor: AnchorPreset,
    desired_w: u32,
    desired_h: u32,
    exclusive_zone: i32,
    exclusive_edge: ExclusiveEdgeChoice,
    margin: MarginsChoice,
    keyboard_mode: KbdModeChoice,
}

fn client_mut(app: &mut LayerShellApp, secondary: bool) -> Option<&mut ConnectedLayerClient> {
    if secondary {
        app.secondary.as_mut()
    } else {
        app.primary.as_mut()
    }
}

fn connect_client(app: &mut LayerShellApp, secondary: bool) -> Result<(), Failure> {
    if secondary {
        if app.secondary.is_some() {
            return Ok(());
        }
        app.secondary = Some(ConnectedLayerClient::connect(&mut app.display, 4)?);
    } else {
        if app.primary.is_some() {
            return Ok(());
        }
        app.primary = Some(ConnectedLayerClient::connect(&mut app.display, 5)?);
    }
    app.pump_all();
    Ok(())
}

fn disconnect_client(app: &mut LayerShellApp, secondary: bool) -> Result<(), Failure> {
    let taken = if secondary {
        app.secondary.take()
    } else {
        app.primary.take()
    };
    if let Some(cli) = taken {
        drop(cli);
        app.pump_all();
    }
    Ok(())
}

fn map_layer(layer: LayerLevelChoice) -> Layer {
    match layer {
        LayerLevelChoice::Background => Layer::Background,
        LayerLevelChoice::Bottom => Layer::Bottom,
        LayerLevelChoice::Top => Layer::Top,
        LayerLevelChoice::Overlay => Layer::Overlay,
    }
}

fn map_anchor(preset: AnchorPreset) -> Anchor {
    match preset {
        AnchorPreset::None => Anchor::empty(),
        AnchorPreset::Top => Anchor::Top,
        AnchorPreset::Bottom => Anchor::Bottom,
        AnchorPreset::Left => Anchor::Left,
        AnchorPreset::Right => Anchor::Right,
        AnchorPreset::TopStrip => Anchor::Top | Anchor::Left | Anchor::Right,
        AnchorPreset::BottomStrip => Anchor::Bottom | Anchor::Left | Anchor::Right,
        AnchorPreset::LeftStrip => Anchor::Left | Anchor::Top | Anchor::Bottom,
        AnchorPreset::StretchH => Anchor::Left | Anchor::Right,
        AnchorPreset::StretchV => Anchor::Top | Anchor::Bottom,
        AnchorPreset::TopLeft => Anchor::Top | Anchor::Left,
        AnchorPreset::All => Anchor::Top | Anchor::Bottom | Anchor::Left | Anchor::Right,
    }
}

fn map_exclusive_edge(edge: ExclusiveEdgeChoice, anchor: Anchor) -> Anchor {
    let candidate = match edge {
        ExclusiveEdgeChoice::Unset => return Anchor::empty(),
        ExclusiveEdgeChoice::Top => Anchor::Top,
        ExclusiveEdgeChoice::Bottom => Anchor::Bottom,
        ExclusiveEdgeChoice::Left => Anchor::Left,
        ExclusiveEdgeChoice::Right => Anchor::Right,
    };
    if anchor.contains(candidate) {
        candidate
    } else {
        Anchor::empty()
    }
}

fn map_margins(margin: MarginsChoice) -> (i32, i32, i32, i32) {
    match margin {
        MarginsChoice::Zero => (0, 0, 0, 0),
        MarginsChoice::Uniform8 => (8, 8, 8, 8),
        MarginsChoice::Asymmetric => (12, 20, 4, 16),
        MarginsChoice::NegativeTop => (-8, 0, 0, 0),
    }
}

fn map_kbd(mode: KbdModeChoice, bound_version: u32) -> WlrKbd {
    match mode {
        KbdModeChoice::None => WlrKbd::None,
        KbdModeChoice::Exclusive => WlrKbd::Exclusive,
        KbdModeChoice::OnDemand if bound_version >= 4 => WlrKbd::OnDemand,
        KbdModeChoice::OnDemand => WlrKbd::None,
    }
}

fn sanitize_size(anchor: Anchor, desired_w: u32, desired_h: u32) -> (u32, u32) {
    let w = if anchor.contains(Anchor::Left | Anchor::Right) {
        desired_w
    } else {
        desired_w.max(120)
    };
    let h = if anchor.contains(Anchor::Top | Anchor::Bottom) {
        desired_h
    } else {
        desired_h.max(36)
    };
    (w, h)
}

fn apply_surface_params(
    ls: &wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::ZwlrLayerSurfaceV1,
    params: &SurfaceParams,
    bound_version: u32,
    set_layer: bool,
) {
    let anchor = map_anchor(params.anchor);
    let (w, h) = sanitize_size(anchor, params.desired_w, params.desired_h);
    let (mt, mr, mb, ml) = map_margins(params.margin);
    if set_layer && bound_version >= 2 {
        ls.set_layer(map_layer(params.layer));
    }
    if set_layer && bound_version >= 5 {
        ls.set_exclusive_edge(map_exclusive_edge(params.exclusive_edge, anchor));
    }
    ls.set_anchor(anchor);
    ls.set_size(w, h);
    ls.set_exclusive_zone(params.exclusive_zone);
    if !set_layer && bound_version >= 5 {
        ls.set_exclusive_edge(map_exclusive_edge(params.exclusive_edge, anchor));
    }
    ls.set_margin(mt, mr, mb, ml);
    ls.set_keyboard_interactivity(map_kbd(params.keyboard_mode, bound_version));
}

fn resolve_client_output(
    outputs: &[(u32, WlOutput, Option<String>)],
    primary_name: Option<&str>,
    secondary_name: Option<&str>,
    target: OutputTarget,
) -> (Option<WlOutput>, Option<String>) {
    match target {
        OutputTarget::Focused => (None, None),
        OutputTarget::Primary => {
            if let Some(name) = primary_name
                && let Some((_, out, _)) =
                    outputs.iter().find(|(_, _, n)| n.as_deref() == Some(name))
            {
                return (Some(out.clone()), Some(name.to_owned()));
            }
            (None, None)
        }
        OutputTarget::Secondary => {
            if let Some(name) = secondary_name
                && let Some((_, out, _)) =
                    outputs.iter().find(|(_, _, n)| n.as_deref() == Some(name))
            {
                return (Some(out.clone()), Some(name.to_owned()));
            }
            (None, None)
        }
    }
}

fn create_layer_surface(app: &mut LayerShellApp, params: CreateParams) -> Result<(), Failure> {
    let primary_id = app.state.primary_output().map(|o| o.id);
    let primary_name = primary_id
        .and_then(|id| app.state.outputs.get(id))
        .map(|o| o.info.name.clone());
    let secondary_id = app.second_output;
    let secondary_name = secondary_id
        .and_then(|id| app.state.outputs.get(id))
        .map(|o| o.info.name.clone());
    let focused_id = app.state.core.focused_output();
    let tag = app.alloc_namespace_tag();

    let Some(cli) = client_mut(app, params.secondary) else {
        return Ok(());
    };
    if cli.surfaces.len() >= 4 {
        return Ok(());
    }
    let (Some(comp), Some(shell)) = (
        cli.base.data.compositor.clone(),
        cli.base.data.layer_shell.clone(),
    ) else {
        return Ok(());
    };
    let (wl_out, resolved_name) = resolve_client_output(
        &cli.base.data.outputs,
        primary_name.as_deref(),
        secondary_name.as_deref(),
        params.output_target,
    );
    let expected_output_id = match resolved_name.as_deref() {
        Some(name) if primary_name.as_deref() == Some(name) => primary_id,
        Some(name) if secondary_name.as_deref() == Some(name) => secondary_id,
        _ => Some(focused_id),
    };
    let namespace = format!("tear-layer-{tag}");
    let wl_surface = comp.create_surface(&cli.base.qh, ());
    let layer_surface = shell.get_layer_surface(
        &wl_surface,
        wl_out.as_ref(),
        map_layer(params.layer),
        namespace.clone(),
        &cli.base.qh,
        tag,
    );
    cli.base.data.layer_surfaces.insert(tag, Default::default());
    let surf_params = SurfaceParams {
        layer: params.layer,
        anchor: params.anchor,
        desired_w: params.desired_w,
        desired_h: params.desired_h,
        exclusive_zone: params.exclusive_zone,
        exclusive_edge: params.exclusive_edge,
        margin: params.margin,
        keyboard_mode: params.keyboard_mode,
    };
    apply_surface_params(&layer_surface, &surf_params, cli.bound_version, false);
    cli.surfaces.push(TrackedLayerSurface {
        tag,
        namespace,
        wl_surface,
        layer_surface,
        expected_output_id,
        output_was_removed: false,
        initial_commit_sent: false,
        acked_serial: None,
        mapped: false,
        buffer: None,
        popup: None,
        bound_version: cli.bound_version,
    });
    app.pump_all();
    Ok(())
}

fn initial_commit(app: &mut LayerShellApp, secondary: bool, idx: usize) -> Result<(), Failure> {
    let Some(cli) = client_mut(app, secondary) else {
        return Ok(());
    };
    if cli.surfaces.is_empty() {
        return Ok(());
    }
    let slot = idx % cli.surfaces.len();
    let tag = cli.surfaces[slot].tag;
    if cli.is_surface_closed(tag) || cli.surfaces[slot].initial_commit_sent {
        return Ok(());
    }
    cli.surfaces[slot].wl_surface.commit();
    cli.surfaces[slot].initial_commit_sent = true;
    app.pump_all();
    Ok(())
}

fn ack_and_attach_buffer(
    app: &mut LayerShellApp,
    secondary: bool,
    idx: usize,
) -> Result<(), Failure> {
    let Some(cli) = client_mut(app, secondary) else {
        return Ok(());
    };
    if cli.surfaces.is_empty() {
        return Ok(());
    }
    let Some(shm) = cli.base.data.shm.clone() else {
        return Ok(());
    };
    let slot = idx % cli.surfaces.len();
    let tag = cli.surfaces[slot].tag;
    if cli.is_surface_closed(tag) || !cli.surfaces[slot].initial_commit_sent {
        return Ok(());
    }
    let Some((serial, w, h)) = cli.latest_configure(tag) else {
        return Ok(());
    };
    let buf_w = i32::try_from(w.clamp(1, 1920)).unwrap_or(120);
    let buf_h = i32::try_from(h.clamp(1, 1080)).unwrap_or(40);
    let buf = create_shm_buffer(&shm, &cli.base.qh, buf_w, buf_h)?;
    let surf = &mut cli.surfaces[slot];
    if surf.acked_serial != Some(serial) {
        surf.layer_surface.ack_configure(serial);
        surf.acked_serial = Some(serial);
    }
    surf.wl_surface.attach(Some(&buf.buffer), 0, 0);
    surf.wl_surface.commit();
    if let Some(old) = surf.buffer.replace(buf) {
        old.destroy();
    }
    surf.mapped = true;
    app.pump_all();
    Ok(())
}

fn unmap_layer_surface(
    app: &mut LayerShellApp,
    secondary: bool,
    idx: usize,
) -> Result<(), Failure> {
    let Some(cli) = client_mut(app, secondary) else {
        return Ok(());
    };
    if cli.surfaces.is_empty() {
        return Ok(());
    }
    let slot = idx % cli.surfaces.len();
    let tag = cli.surfaces[slot].tag;
    if cli.is_surface_closed(tag) || !cli.surfaces[slot].mapped {
        return Ok(());
    }
    let surf = &mut cli.surfaces[slot];
    if let Some(popup) = surf.popup.take() {
        cli.base.data.popup_configures.remove(&popup.tag);
        cli.base.data.popup_done.remove(&popup.tag);
        popup.destroy();
    }
    surf.wl_surface.attach(None, 0, 0);
    surf.wl_surface.commit();
    if let Some(old) = surf.buffer.take() {
        old.destroy();
    }
    surf.mapped = false;
    surf.initial_commit_sent = false;
    surf.acked_serial = None;
    if let Some(ev) = cli.base.data.layer_surfaces.get_mut(&tag) {
        ev.configures.clear();
    }
    app.pump_all();
    Ok(())
}

fn mutate_layer_surface(
    app: &mut LayerShellApp,
    secondary: bool,
    idx: usize,
    params: SurfaceParams,
) -> Result<(), Failure> {
    let Some(cli) = client_mut(app, secondary) else {
        return Ok(());
    };
    if cli.surfaces.is_empty() {
        return Ok(());
    }
    let slot = idx % cli.surfaces.len();
    let tag = cli.surfaces[slot].tag;
    if cli.is_surface_closed(tag) {
        return Ok(());
    }
    let surf = &mut cli.surfaces[slot];
    apply_surface_params(&surf.layer_surface, &params, surf.bound_version, true);
    surf.wl_surface.commit();
    if !surf.initial_commit_sent {
        surf.initial_commit_sent = true;
    }
    app.pump_all();
    Ok(())
}

fn create_layer_popup(app: &mut LayerShellApp, secondary: bool, idx: usize) -> Result<(), Failure> {
    let Some(cli) = client_mut(app, secondary) else {
        return Ok(());
    };
    if cli.surfaces.is_empty() {
        return Ok(());
    }
    let slot = idx % cli.surfaces.len();
    let tag = cli.surfaces[slot].tag;
    if cli.is_surface_closed(tag)
        || !cli.surfaces[slot].mapped
        || cli.surfaces[slot].popup.is_some()
    {
        return Ok(());
    }
    let (Some(comp), Some(wm)) = (
        cli.base.data.compositor.clone(),
        cli.base.data.wm_base.clone(),
    ) else {
        return Ok(());
    };
    let popup_tag = cli.base.alloc_tag();
    let positioner = wm.create_positioner(&cli.base.qh, ());
    positioner.set_size(120, 80);
    positioner.set_anchor_rect(0, 0, 40, 24);
    positioner.set_anchor(xdg_positioner::Anchor::BottomLeft);
    positioner.set_gravity(xdg_positioner::Gravity::BottomRight);
    let wl_surface = comp.create_surface(&cli.base.qh, ());
    let xdg_surface = wm.get_xdg_surface(&wl_surface, &cli.base.qh, popup_tag);
    let xdg_popup = xdg_surface.get_popup(None, &positioner, &cli.base.qh, popup_tag);
    cli.surfaces[slot].layer_surface.get_popup(&xdg_popup);
    wl_surface.commit();
    cli.surfaces[slot].popup = Some(TrackedPopup {
        tag: popup_tag,
        wl_surface,
        xdg_surface,
        xdg_popup,
        positioner,
        buffer: None,
    });
    app.pump_all();

    let Some(cli) = client_mut(app, secondary) else {
        return Ok(());
    };
    let Some(shm) = cli.base.data.shm.clone() else {
        return Ok(());
    };
    let Some(surf) = cli.surfaces.get_mut(slot) else {
        return Ok(());
    };
    let Some(popup) = surf.popup.as_mut() else {
        return Ok(());
    };
    if let Some(serial) = cli.base.data.popup_configures.remove(&popup.tag) {
        let buf = create_shm_buffer(&shm, &cli.base.qh, 120, 80)?;
        popup.xdg_surface.ack_configure(serial);
        popup.wl_surface.attach(Some(&buf.buffer), 0, 0);
        popup.wl_surface.commit();
        popup.buffer = Some(buf);
        app.pump_all();
    }
    Ok(())
}

fn destroy_layer_popup(
    app: &mut LayerShellApp,
    secondary: bool,
    idx: usize,
) -> Result<(), Failure> {
    let Some(cli) = client_mut(app, secondary) else {
        return Ok(());
    };
    if cli.surfaces.is_empty() {
        return Ok(());
    }
    let slot = idx % cli.surfaces.len();
    if let Some(popup) = cli.surfaces[slot].popup.take() {
        cli.base.data.popup_configures.remove(&popup.tag);
        cli.base.data.popup_done.remove(&popup.tag);
        popup.destroy();
        app.pump_all();
    }
    Ok(())
}

fn destroy_layer_surface(
    app: &mut LayerShellApp,
    secondary: bool,
    idx: usize,
    wl_surface_first: bool,
) -> Result<(), Failure> {
    let Some(cli) = client_mut(app, secondary) else {
        return Ok(());
    };
    if cli.surfaces.is_empty() {
        return Ok(());
    }
    let surf = cli.surfaces.remove(idx % cli.surfaces.len());
    cli.base.data.layer_surfaces.remove(&surf.tag);
    if let Some(ref popup) = surf.popup {
        cli.base.data.popup_configures.remove(&popup.tag);
        cli.base.data.popup_done.remove(&popup.tag);
    }
    surf.destroy(wl_surface_first);
    app.pump_all();
    Ok(())
}

fn toggle_shell_client(app: &mut LayerShellApp) -> Result<(), Failure> {
    if let Some(shell) = app.shell.take() {
        drop(shell);
        app.pump_all();
        return Ok(());
    }
    if app.state.shell_ownership_mode == ShellOwnershipMode::Disabled {
        return Ok(());
    }
    app.shell = Some(ConnectedShellClient::connect(&mut app.display)?);
    app.pump_all();
    Ok(())
}

fn create_shell_panel(
    app: &mut LayerShellApp,
    protected: bool,
    exclusive_kbd: bool,
    top_exclusive: bool,
) -> Result<(), Failure> {
    let Some(shell) = app.shell.as_mut() else {
        return Ok(());
    };
    if shell.panels.len() >= 3 {
        return Ok(());
    }
    let (Some(comp), Some(mgr)) = (
        shell.base.data.compositor.clone(),
        shell.base.data.shell_mgr.clone(),
    ) else {
        return Ok(());
    };
    let tag = shell.base.alloc_tag();
    let surface = comp.create_surface(&shell.base.qh, ());
    let (role, layer) = if top_exclusive {
        (PanelRole::Bar, PanelLayer::Bar)
    } else if exclusive_kbd || protected {
        (PanelRole::Modal, PanelLayer::Overlay)
    } else {
        (PanelRole::Panel, PanelLayer::Top)
    };
    let panel = mgr.create_panel(
        &surface,
        None,
        role,
        layer,
        format!("tear-shell-panel-{tag}"),
        &shell.base.qh,
        tag,
    );
    if top_exclusive {
        panel.set_geometry(0, 0, 1280, 32);
        panel.set_exclusive_zone(Edge::Top, 32);
    } else {
        panel.set_geometry(100, 100, 360, 220);
        panel.set_exclusive_zone(Edge::None, 0);
    }
    panel.set_protected(u32::from(protected));
    panel.set_keyboard_interactivity(if exclusive_kbd {
        KeyboardInteractivity::Exclusive
    } else {
        KeyboardInteractivity::OnDemand
    });
    panel.set_visible(1);
    shell.base.data.panels.insert(tag, Default::default());
    shell
        .panels
        .push(crate::shell_protocol::client::TrackedPanel {
            tag,
            surface,
            panel,
            ring: None,
            next_frame_seq: 1,
            expected_frame_dones: 0,
        });
    app.pump_all();
    Ok(())
}

fn toggle_shell_panel_visible(app: &mut LayerShellApp, idx: usize) -> Result<(), Failure> {
    let Some(shell) = app.shell.as_ref() else {
        return Ok(());
    };
    if shell.panels.is_empty() {
        return Ok(());
    }
    let panel = &shell.panels[idx % shell.panels.len()];
    let key = format!("tear-shell-panel-{}", panel.tag);
    let currently_visible = app
        .state
        .shell
        .panels()
        .find(|p| p.panel_key == key)
        .is_some_and(|p| p.visible);
    panel.panel.set_visible(u32::from(!currently_visible));
    app.pump_all();
    Ok(())
}

fn destroy_shell_panel(app: &mut LayerShellApp, idx: usize) -> Result<(), Failure> {
    let Some(shell) = app.shell.as_mut() else {
        return Ok(());
    };
    if shell.panels.is_empty() {
        return Ok(());
    }
    let panel = shell.panels.remove(idx % shell.panels.len());
    shell.base.data.panels.remove(&panel.tag);
    panel.destroy();
    app.pump_all();
    Ok(())
}

fn map_app_window(app: &mut LayerShellApp) -> Result<(), Failure> {
    let Some(cli) = app.primary.as_mut() else {
        return Ok(());
    };
    if cli.app_window.is_some() {
        return Ok(());
    }
    let (Some(comp), Some(wm)) = (
        cli.base.data.compositor.clone(),
        cli.base.data.wm_base.clone(),
    ) else {
        return Ok(());
    };
    let wl_surface = comp.create_surface(&cli.base.qh, ());
    let xdg_surface = wm.get_xdg_surface(&wl_surface, &cli.base.qh, 0);
    let toplevel = xdg_surface.get_toplevel(&cli.base.qh, ());
    toplevel.set_title("tear-layer-app".to_owned());
    wl_surface.commit();
    cli.app_window = Some(LayerAppWindow {
        wl_surface,
        xdg_surface,
        toplevel,
        buffer: None,
    });
    app.pump_all();

    let Some(cli) = app.primary.as_mut() else {
        return Ok(());
    };
    let Some(shm) = cli.base.data.shm.clone() else {
        return Ok(());
    };
    let Some(serial) = cli.base.data.app_pending_serial.take() else {
        return Ok(());
    };
    let Some(win) = cli.app_window.as_mut() else {
        return Ok(());
    };
    let buf = create_shm_buffer(&shm, &cli.base.qh, 640, 480)?;
    win.xdg_surface.ack_configure(serial);
    win.wl_surface.attach(Some(&buf.buffer), 0, 0);
    win.wl_surface.commit();
    win.buffer = Some(buf);
    app.pump_all();
    Ok(())
}

fn toggle_app_fullscreen(app: &mut LayerShellApp) -> Result<(), Failure> {
    if app.state.core.focused_window().is_none() {
        return Ok(());
    }
    app.state.dispatch(Action::ToggleFullscreen);
    app.pump_all();
    Ok(())
}

fn destroy_app_window(app: &mut LayerShellApp) -> Result<(), Failure> {
    if let Some(cli) = app.primary.as_mut()
        && let Some(win) = cli.app_window.take()
    {
        win.destroy();
        app.pump_all();
    }
    Ok(())
}

fn mark_output_removed(client: Option<&mut ConnectedLayerClient>, removed_id: OutputId) {
    let Some(cli) = client else {
        return;
    };
    for surf in &mut cli.surfaces {
        if surf.expected_output_id == Some(removed_id) {
            surf.output_was_removed = true;
            surf.mapped = false;
        }
    }
}

fn toggle_second_output(app: &mut LayerShellApp) -> Result<(), Failure> {
    if let Some(oid) = app.second_output.take() {
        mark_output_removed(app.primary.as_mut(), oid);
        mark_output_removed(app.secondary.as_mut(), oid);
        app.removed_outputs.push(oid);
        let _ = app.state.remove_output(oid);
    } else {
        let oid = app.state.add_output(OutputSummary {
            name: "DP-2".to_owned(),
            x: 1280,
            y: 0,
            width: 1280,
            height: 720,
            refresh_mhz: 60_000,
            scale_120: 120,
            enabled: true,
            active_workspace: 2,
            make: "Tear".to_owned(),
            model: "Secondary".to_owned(),
            serial: "2".to_owned(),
            ..OutputSummary::default()
        });
        app.second_output = Some(oid);
    }
    app.pump_all();
    Ok(())
}

fn resize_primary_output(app: &mut LayerShellApp, width: i32, height: i32) -> Result<(), Failure> {
    app.state.resize_output(Size::new(width, height));
    app.pump_all();
    Ok(())
}

fn click_mapped_layer(app: &mut LayerShellApp, secondary: bool, idx: usize) -> Result<(), Failure> {
    let ns = {
        let Some(cli) = client_mut(app, secondary) else {
            return Ok(());
        };
        if cli.surfaces.is_empty() {
            return Ok(());
        }
        let surf = &cli.surfaces[idx % cli.surfaces.len()];
        if !surf.mapped || surf.output_was_removed {
            return Ok(());
        }
        surf.namespace.clone()
    };
    let Some((oid, geom)) = app
        .state
        .layer_shell
        .all_mapped_records()
        .find(|r| r.namespace == ns)
        .map(|r| (r.output_id, r.geometry))
    else {
        return Ok(());
    };
    let (ox, oy) = app.state.core.output(oid).map_or((0.0_f64, 0.0_f64), |o| {
        (f64::from(o.logical_rect.x), f64::from(o.logical_rect.y))
    });
    let px = ox + f64::from(geom.x) + f64::from(geom.width) * 0.5;
    let py = oy + f64::from(geom.y) + f64::from(geom.height) * 0.5;
    let t = app.next_time_ms();
    app.state.apply_pointer_motion((px, py).into(), t);
    app.state
        .apply_pointer_button(BTN_LEFT, ButtonState::Pressed, t + 1);
    app.state
        .apply_pointer_button(BTN_LEFT, ButtonState::Released, t + 2);
    app.pump_all();
    Ok(())
}

fn click_empty_space(app: &mut LayerShellApp) -> Result<(), Failure> {
    let Some(out_id) = app.state.primary_output().map(|o| o.id) else {
        return Ok(());
    };
    let rect =
        app.state
            .core
            .output(out_id)
            .map_or((0.0_f64, 0.0_f64, 1280.0_f64, 720.0_f64), |o| {
                (
                    f64::from(o.logical_rect.x),
                    f64::from(o.logical_rect.y),
                    f64::from(o.logical_rect.width),
                    f64::from(o.logical_rect.height),
                )
            });
    let px = rect.0 + rect.2 * 0.5;
    let py = rect.1 + rect.3 * 0.5;
    let t = app.next_time_ms();
    app.state.apply_pointer_motion((px, py).into(), t);
    app.state
        .apply_pointer_button(BTN_LEFT, ButtonState::Pressed, t + 1);
    app.state
        .apply_pointer_button(BTN_LEFT, ButtonState::Released, t + 2);
    app.pump_all();
    Ok(())
}

fn toggle_overview(app: &mut LayerShellApp) -> Result<(), Failure> {
    app.state.dispatch(Action::ToggleOverview);
    app.pump_all();
    Ok(())
}

fn write_enabled_toml(path: &Path, enabled: Option<bool>) -> Result<(), Failure> {
    match enabled {
        Some(flag) => fs::write(path, format!("[shell]\nenabled = {flag}\n"))
            .map_err(|e| Failure::assert("write-shell-config", format!("{e}"))),
        None => {
            if path.exists() {
                fs::remove_file(path)
                    .map_err(|e| Failure::assert("remove-shell-config", format!("{e}")))?;
            }
            Ok(())
        }
    }
}

fn reload_shell_config(
    app: &mut LayerShellApp,
    shell_toml_enabled: Option<bool>,
    kylver_toml_enabled: Option<bool>,
) -> Result<(), Failure> {
    let shell_toml = app.config_dir.path().join("shell.toml");
    let kylver_toml = app.config_dir.path().join("kylver.toml");
    write_enabled_toml(&shell_toml, shell_toml_enabled)?;
    write_enabled_toml(&kylver_toml, kylver_toml_enabled)?;
    app.shell_toml_enabled = shell_toml_enabled;
    app.kylver_toml_enabled = kylver_toml_enabled;
    app.state
        .reload_shell_toml_from_paths(&[shell_toml, kylver_toml]);
    if let Some(next_mode) = app.state.take_pending_shell_ownership_mode() {
        app.state.shell_ownership_mode = next_mode;
        if next_mode == ShellOwnershipMode::Disabled
            && let Some(shell) = app.shell.take()
        {
            drop(shell);
        }
        app.state.sync_output_exclusive_insets();
        app.state.sync_overlay_keyboard_focus();
    }
    app.pump_all();
    Ok(())
}

fn probe_protocol_error(app: &mut LayerShellApp, kind: ProbeErrorKind) -> Result<(), Failure> {
    let target_ver = match kind {
        ProbeErrorKind::V3OnDemandKeyboard => 3,
        _ => 5,
    };
    let mut probe = ConnectedLayerClient::connect(&mut app.display, target_ver)?;
    for _ in 0..4 {
        pump_server_only(&mut app.display, &mut app.state);
        let b = &mut probe.base;
        let _ = pump_client_once(&b.conn, &mut b.queue, &mut b.data);
    }
    let (Some(comp), Some(shell)) = (
        probe.base.data.compositor.clone(),
        probe.base.data.layer_shell.clone(),
    ) else {
        return Ok(());
    };
    let wl_surf = comp.create_surface(&probe.base.qh, ());
    let ls = shell.get_layer_surface(
        &wl_surf,
        None,
        Layer::Top,
        "probe".to_owned(),
        &probe.base.qh,
        1,
    );
    match kind {
        ProbeErrorKind::ZeroWidthWithoutOppositeAnchors => {
            ls.set_anchor(Anchor::Top);
            ls.set_size(0, 24);
            wl_surf.commit();
        }
        ProbeErrorKind::InvalidAnchorBitmask => {
            ls.set_anchor(Anchor::from_bits_retain(0x10));
        }
        ProbeErrorKind::InvalidExclusiveEdgeNotInAnchor => {
            ls.set_anchor(Anchor::Top);
            ls.set_size(120, 24);
            ls.set_exclusive_edge(Anchor::Bottom);
            wl_surf.commit();
        }
        ProbeErrorKind::BufferBeforeInitialConfigure => {
            if let Some(shm) = probe.base.data.shm.clone() {
                let buf = create_shm_buffer(&shm, &probe.base.qh, 20, 20)?;
                ls.set_size(20, 20);
                wl_surf.attach(Some(&buf.buffer), 0, 0);
                wl_surf.commit();
                let _ = buf;
            }
        }
        ProbeErrorKind::V3OnDemandKeyboard => {
            ls.set_keyboard_interactivity(WlrKbd::OnDemand);
        }
        ProbeErrorKind::InvalidLayerOnSetLayer => {
            let _ = probe.base.conn.backend().send_request(
                Message {
                    sender_id: ls.id(),
                    opcode: 8,
                    args: vec![Argument::Uint(99)].into(),
                },
                None,
                None,
            );
        }
        ProbeErrorKind::DuplicateRole => {
            let _dup = shell.get_layer_surface(
                &wl_surf,
                None,
                Layer::Bottom,
                "probe-dup".to_owned(),
                &probe.base.qh,
                2,
            );
        }
        ProbeErrorKind::UnknownAckConfigureSerial => {
            ls.ack_configure(999_999);
        }
    }

    let mut err = None;
    for _ in 0..6 {
        let _ = probe.base.conn.flush();
        pump_server_only(&mut app.display, &mut app.state);
        let b = &mut probe.base;
        let e = pump_client_once(&b.conn, &mut b.queue, &mut b.data);
        record_first_error(&mut err, e);
    }
    if err.is_none() {
        app.recorded_failure = Some(Failure::assert(
            "layer-shell-probe-posts-error",
            format!("expected protocol error for probe {kind:?}, got none"),
        ));
    }
    drop(probe);
    app.pump_all();
    Ok(())
}
