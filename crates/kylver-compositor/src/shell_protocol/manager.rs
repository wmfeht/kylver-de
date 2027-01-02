// SPDX-License-Identifier: MIT

use std::time::Instant;

use kylver_core::{Action, WindowId};
use kylver_protocol::wayland::{
    server::kylver_shell_manager_v1::{self, KylverShellManagerV1, PanelLayer, PanelRole},
    unpack_u64,
};

use smithay::reexports::wayland_server::{Client, DataInit, Resource, backend::ClientId};
use tracing::{info, warn};

use super::{
    HDR_POPOVER_PANEL_KEY,
    create::{NewPanel, create_panel},
    hdr,
    payloads::{self, send_theme_changed},
    session,
};
use crate::state::KylverState;

pub(super) fn is_runtime(client: &Client) -> bool {
    client
        .get_data::<crate::state::ClientState>()
        .is_some_and(|data| data.is_layout_runtime)
}

pub(super) fn bound(state: &mut KylverState, client: &Client, manager: KylverShellManagerV1) {
    let client_id = client.id();
    info!(
        ?client_id,
        "trusted kylver-shell bound kylver_shell_manager_v1"
    );
    if is_runtime(client) {
        if !state.shell.runtime.bind(&client_id, &manager) {
            return;
        }
    } else {
        state.shell.register_manager(client_id, manager.clone());
    }
    state.shell.invalidate_snapshot();
    state.push_shell_state_snapshot();
    let theme_toml = state.theme_toml_payload();
    if !theme_toml.is_empty() {
        send_theme_changed(&manager, &theme_toml);
    }
    if manager.version() >= 4 && state.core.is_locked() {
        manager.lock_state_changed(1, u32::from(state.is_session_lock_secure()));
    }
    super::desktop::emit_capabilities(&manager);
}

pub(super) fn request(
    state: &mut KylverState,
    client: &Client,
    manager: &KylverShellManagerV1,
    request: kylver_shell_manager_v1::Request,
    data_init: &mut DataInit<'_, KylverState>,
) {
    use kylver_shell_manager_v1::Request::*;
    match request {
        CreatePanel {
            id,
            surface,
            output,
            role,
            layer,
            panel_id,
        } => {
            let role = role.into_result().unwrap_or(PanelRole::Panel);
            let layer = layer.into_result().unwrap_or(PanelLayer::Top);
            let numeric_id = state.shell.allocate_panel_id();
            let panel_resource = data_init.init(id, numeric_id);

            create_panel(
                state,
                client,
                NewPanel {
                    legacy_modal: manager.version() < 10
                        && role == PanelRole::Modal
                        && panel_id != crate::capture::CAPTURE_OVERLAY_PANEL_KEY,
                    numeric_id,
                    panel_resource,
                    surface,
                    output,
                    role,
                    layer,
                    panel_id,
                },
            );
        }
        command if is_runtime(client) => {
            if state.core.is_locked() || !state.shell.runtime.owns(&client.id()) {
                return;
            }
            if matches!(command, FocusWindow { .. } | CloseWindow { .. }) {
                handle_window_command(state, command);
            }
        }
        command => handle_command(state, client, command),
    }
}

pub(super) fn destroyed(
    state: &mut KylverState,
    client_id: ClientId,
    resource: &KylverShellManagerV1,
) {
    disconnect(state, &client_id, resource);
    let pruned = state.shell.remove_panels_for_client(&client_id);
    if !pruned.is_empty() {
        let removed_hdr_popover = pruned.iter().any(|p| p.panel_key == HDR_POPOVER_PANEL_KEY);
        for panel in &pruned {
            state.prune_touch_points_for_surface(&panel.surface.id());
        }
        if removed_hdr_popover {
            state.clear_hdr_ab_compare_and_notify();
            state.clear_active_hdr_popover_target();
        }
        info!(
            ?client_id,
            pruned_panels = pruned.len(),
            "pruned shell panels after kylver_shell_manager_v1 disconnect"
        );
    }
    state.sync_shell_exclusive_zone();
    state.sync_shell_keyboard_focus();
    state.refresh_pointer_focus(state.elapsed_ms());
    state.refresh_overview_hover_from_pointer();
    state.recompute_idle_inhibition(Instant::now());
    state.needs_redraw = true;
}

pub(super) fn disconnect(
    state: &mut KylverState,
    client_id: &ClientId,
    resource: &KylverShellManagerV1,
) {
    state.shell.remove_manager(resource);
    state.on_shell_launch_client_disconnected(client_id);
    if !state.shell.is_connected() {
        state.shell.runtime.stop();
        state.on_shell_activity_disconnected();
    }
}

fn set_layout(state: &mut KylverState, layout_id: &str) {
    if let Err(err) = state.set_layout(layout_id) {
        warn!(layout_id = %layout_id, error = %err, "shell requested unknown layout");
    }
}

fn toggle_float(state: &mut KylverState, id: WindowId) {
    if state.core.window(id).is_some() {
        state.dispatch(Action::ToggleFloating { id });
    }
}

fn handle_hdr_or_launch_command(
    state: &mut KylverState,
    client: &Client,
    request: kylver_shell_manager_v1::Request,
) {
    use kylver_shell_manager_v1::Request::*;
    match request {
        SetWindowHdr {
            window_id_lo,
            window_id_hi,
            patch_json,
        } => hdr::set_window_hdr(state, (window_id_lo, window_id_hi), &patch_json),
        SaveWindowHdr {
            window_id_lo,
            window_id_hi,
            scope,
            label,
            output_scoped,
        } => hdr::save_window_hdr(
            state,
            (window_id_lo, window_id_hi),
            &scope,
            &label,
            output_scoped != 0,
        ),
        ResetWindowHdr {
            window_id_lo,
            window_id_hi,
            delete_saved,
        } => hdr::reset_window_hdr(state, (window_id_lo, window_id_hi), delete_saved != 0),
        SetOutputHdr {
            output_name,
            patch_json,
        } => hdr::set_output_hdr(state, &output_name, &patch_json),
        SetOutputHdrFd {
            output_name,
            memfd,
            byte_size,
        } => hdr::set_output_hdr_fd(state, &output_name, memfd, byte_size),
        SetOutputHdrEnabled {
            output_name,
            enabled,
        } => hdr::set_output_hdr_enabled(state, &output_name, enabled != 0),
        ConfirmOutputHdr { output_name, keep } => {
            hdr::confirm_output_hdr(state, &output_name, keep != 0)
        }
        SetHdrAbCompare {
            window_id_lo,
            window_id_hi,
            bypass,
        } => hdr::set_hdr_ab_compare(state, (window_id_lo, window_id_hi), bypass != 0),
        LaunchDesktopAppResult {
            request_id_lo,
            request_id_hi,
            ok,
            error_message,
        } => state.on_shell_launch_desktop_app_result(
            &client.id(),
            crate::state::ShellLaunchResult {
                request_id: unpack_u64(request_id_lo, request_id_hi),
                ok: ok != 0,
                error_message: &error_message,
            },
        ),
        _ => {}
    }
}

fn handle_command(
    state: &mut KylverState,
    client: &Client,
    request: kylver_shell_manager_v1::Request,
) {
    use kylver_shell_manager_v1::Request::*;
    match request {
        SwitchWorkspace { .. }
        | SwitchWorkspaceOnOutput { .. }
        | CycleLayout
        | CycleLayoutOnOutput { .. }
        | SetLayout { .. }
        | SetLayoutOnOutput { .. } => handle_workspace_layout_command(state, request),
        FocusWindow { .. }
        | RetryResumeWindow { .. }
        | PasteWindow { .. }
        | CloseWindow { .. }
        | ToggleFloat { .. } => handle_window_command(state, request),
        ReloadTheme => {
            let _ = state.reload_theme();
        }
        ShellReply {
            seq,
            ok,
            json_payload,
        } => state.shell.record_shell_reply(seq, ok != 0, json_payload),
        ShellReplyFd {
            seq,
            ok,
            memfd,
            byte_size,
        } => {
            let payload = payloads::read_reply(seq, memfd, byte_size);
            payloads::shell_reply(&mut state.shell, seq, ok, payload);
        }
        CaptureRequest { action, args_json } => {
            state.execute_capture_wire_request(&action, &args_json);
        }
        QuitSession
        | SetNightLight { .. }
        | SetDpms { .. }
        | RequestLock
        | SwitchKeyboardLayout { .. }
        | SetKeyboardLayoutIndex { .. } => handle_session_command(state, client, request),
        SyncAppCatalogFd { memfd, byte_size } => {
            payloads::sync_catalog(state, client, memfd, byte_size)
        }
        SyncActivitySnapshot { json_payload } => {
            payloads::sync_activity(state, client, &json_payload)
        }
        other => handle_hdr_or_launch_command(state, client, other),
    }
}

fn handle_window_command(state: &mut KylverState, request: kylver_shell_manager_v1::Request) {
    use kylver_shell_manager_v1::Request::*;
    match request {
        FocusWindow {
            window_id_lo,
            window_id_hi,
        } => {
            let _ = state.focus_window(WindowId(unpack_u64(window_id_lo, window_id_hi)));
        }
        RetryResumeWindow {
            window_id_lo,
            window_id_hi,
        } => {
            let _ = state.retry_stash_resume(WindowId(unpack_u64(window_id_lo, window_id_hi)));
        }
        PasteWindow {
            window_id_lo,
            window_id_hi,
        } => {
            let _ = state.paste_window(WindowId(unpack_u64(window_id_lo, window_id_hi)));
        }
        CloseWindow {
            window_id_lo,
            window_id_hi,
        } => {
            let _ = state.close_window(WindowId(unpack_u64(window_id_lo, window_id_hi)));
        }
        ToggleFloat {
            window_id_lo,
            window_id_hi,
        } => toggle_float(state, WindowId(unpack_u64(window_id_lo, window_id_hi))),
        _ => {}
    }
}

fn handle_session_command(
    state: &mut KylverState,
    client: &Client,
    request: kylver_shell_manager_v1::Request,
) {
    use kylver_shell_manager_v1::Request::*;
    match request {
        QuitSession => session::quit(state, client),
        SetNightLight {
            enabled,
            temperature_k,
            mode,
        } => session::night_light(state, client, (enabled, temperature_k), &mode),
        SetDpms { mode, output_name } => session::dpms(state, client, mode, &output_name),
        RequestLock => session::lock(state, client),
        SwitchKeyboardLayout { delta } => session::cycle_layout(state, client, delta),
        SetKeyboardLayoutIndex { index } => session::set_layout_index(state, client, index),
        _ => {}
    }
}

fn handle_workspace_layout_command(
    state: &mut KylverState,
    request: kylver_shell_manager_v1::Request,
) {
    use kylver_shell_manager_v1::Request::*;
    match request {
        SwitchWorkspace { workspace_id } => {
            state.dispatch(Action::SwitchWorkspace(workspace_id.max(1)))
        }
        SwitchWorkspaceOnOutput {
            output_name,
            workspace_id,
        } => {
            if let Some(out) = state
                .outputs
                .output_by_name(&output_name)
                .filter(|o| o.is_independent())
            {
                let id = out.id;
                state.dispatch(Action::SwitchWorkspaceOnOutput {
                    output: id,
                    workspace: workspace_id.max(1),
                });
            }
        }
        CycleLayout => state.dispatch(Action::CycleWorkspaceLayout),
        CycleLayoutOnOutput { output_name } => {
            if let Some(out) = state
                .outputs
                .output_by_name(&output_name)
                .filter(|o| o.is_independent())
            {
                let id = out.id;
                state.dispatch(Action::CycleWorkspaceLayoutOnOutput { output: id });
            }
        }
        SetLayout { layout_id } => set_layout(state, &layout_id),
        SetLayoutOnOutput {
            output_name,
            layout_id,
        } => {
            if let Some(out) = state
                .outputs
                .output_by_name(&output_name)
                .filter(|o| o.is_independent())
            {
                let id = out.id;
                if let Err(err) = state.set_layout_on_output(id, &layout_id) {
                    warn!(output = %output_name, layout_id = %layout_id, error = %err, "shell requested unknown layout");
                }
            }
        }
        _ => {}
    }
}
