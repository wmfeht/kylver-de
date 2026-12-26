// SPDX-License-Identifier: MIT

//! Server-side `kylver_shell_v1` Wayland protocol implementation for privileged out-of-process
//! `kylver-shell` panels, compositor control actions, and state/theme broadcasts.

mod create;
mod events;
mod frames;
mod hdr;
mod manager;
mod outputs;
mod panel;
mod panels;
mod payloads;
mod peer;
mod session;
mod spawn;

use std::{collections::BTreeMap, path::Path, process::Child, time::Instant};

use kylver_core::OutputId;
use kylver_gpu::PanelId;
use kylver_protocol::{
    ipc::PanelSummary,
    wayland::server::{
        kylver_shell_manager_v1::{self, KylverShellManagerV1},
        kylver_shell_panel_v1::{self, KylverShellPanelV1},
    },
};
use rustix::process::Uid;
use smithay::{
    output::Output,
    reexports::wayland_server::{
        Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, backend::ClientId,
    },
};

use crate::state::KylverState;
use outputs::PanelOutput;

#[cfg(test)]
pub(crate) use panels::CommitFreshness;
pub(crate) use panels::physical_panel_size;
pub use panels::{
    HDR_POPOVER_PANEL_KEY, LUAU_PANEL_KEY, PanelBlurRect, PanelGeometry, ShellPanelRecord,
    panel_layer_name, panel_layer_rank, panel_role_name,
};
pub use peer::{
    ExternalShellTrustConfig, TrustDecision, TrustRejectionReason, classify_accepted_client,
    verify_external_shell_peer,
};
pub use spawn::{resolve_shell_binary, spawn_trusted_shell, spawn_trusted_shell_for_state};

pub enum LaunchDesktopAppDispatch {
    Tracked(ClientId),
    Legacy,
    Disconnected,
}

/// Relayed shell command reply received via `kylver_shell_manager_v1.shell_reply`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShellCommandReply {
    /// Correlation sequence number from the originating `shell_command`.
    pub seq: u32,
    /// Whether the shell command succeeded.
    pub ok: bool,
    /// JSON-encoded response payload or human-readable error message.
    pub json_payload: String,
}

/// Compositor-side state for the privileged `kylver_shell_v1` protocol.
pub struct ShellProtocolState {
    next_panel_id: u64,
    next_command_seq: u32,
    managers: Vec<(ClientId, KylverShellManagerV1)>,
    manager_connect_seq: u64,
    panels: BTreeMap<PanelId, ShellPanelRecord>,
    removed_panel_ids: Vec<PanelId>,
    pub(crate) pending_frame_dones: Vec<(PanelId, u32, u32)>,
    completed_replies: Vec<ShellCommandReply>,
    last_snapshot_json: Option<String>,
    last_keybinds_json: Option<String>,
    last_keybinds_layout: Option<String>,
    last_app_catalog_json: Option<String>,
    atlas_resync_needed: bool,
}

impl Default for ShellProtocolState {
    fn default() -> Self {
        Self::new()
    }
}

impl ShellProtocolState {
    /// Creates an empty `kylver_shell_v1` state tracker.
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_panel_id: 1,
            next_command_seq: 1,
            managers: Vec::new(),
            manager_connect_seq: 0,
            panels: BTreeMap::new(),
            removed_panel_ids: Vec::new(),
            pending_frame_dones: Vec::new(),
            completed_replies: Vec::new(),
            last_snapshot_json: None,
            last_keybinds_json: None,
            last_keybinds_layout: None,
            last_app_catalog_json: None,
            atlas_resync_needed: false,
        }
    }

    /// Returns the most recently synced Start Menu application catalog JSON payload received via
    /// `kylver_shell_manager_v1.sync_app_catalog_fd` (protocol v6), if any.
    #[must_use]
    pub fn app_catalog_json(&self) -> Option<&str> {
        self.last_app_catalog_json.as_deref()
    }

    fn set_app_catalog_json(&mut self, json: String) {
        self.last_app_catalog_json = Some(json);
    }

    /// Returns `true` when at least one trusted `kylver-shell` manager is bound and alive.
    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.managers.iter().any(|(_, mgr)| mgr.is_alive())
    }

    fn sole_live_manager(&self) -> Option<&(ClientId, KylverShellManagerV1)> {
        let mut live = self
            .managers
            .iter()
            .filter(|(_, manager)| manager.is_alive());
        let manager = live.next()?;
        live.next().is_none().then_some(manager)
    }

    pub(crate) fn supports_protection(&self) -> bool {
        self.sole_live_manager()
            .is_some_and(|(_, manager)| manager.version() >= 10)
    }

    #[must_use]
    pub const fn manager_connect_seq(&self) -> u64 {
        self.manager_connect_seq
    }

    #[must_use]
    pub fn is_shell_client(&self, client: &smithay::reexports::wayland_server::Client) -> bool {
        let id = client.id();
        self.managers
            .iter()
            .any(|(cid, mgr)| *cid == id && mgr.is_alive())
    }

    /// Returns `true` when a connected `kylver-shell` client has mounted at least one panel.
    #[must_use]
    pub fn has_mounted_panels(&self) -> bool {
        self.is_connected() && !self.panels.is_empty()
    }

    /// Allocates the next monotonic [`PanelId`].
    pub fn allocate_panel_id(&mut self) -> PanelId {
        let id = PanelId(self.next_panel_id);
        self.next_panel_id = self.next_panel_id.saturating_add(1);
        id
    }

    /// Allocates the next monotonic non-zero `shell_command` sequence number.
    pub fn next_command_seq(&mut self) -> u32 {
        let seq = self.next_command_seq;
        self.next_command_seq = self.next_command_seq.wrapping_add(1).max(1);
        seq
    }

    /// Returns an iterator over all registered shell panels.
    pub fn panels(&self) -> impl Iterator<Item = &ShellPanelRecord> {
        self.panels.values()
    }

    /// Returns a mutable iterator over all registered shell panels.
    pub fn panels_mut(&mut self) -> impl Iterator<Item = &mut ShellPanelRecord> {
        self.panels.values_mut()
    }

    /// Looks up a shell panel by numeric [`PanelId`].
    #[must_use]
    pub fn panel(&self, id: PanelId) -> Option<&ShellPanelRecord> {
        self.panels.get(&id)
    }

    /// Looks up a mutable shell panel by numeric [`PanelId`].
    #[must_use]
    pub fn panel_mut(&mut self, id: PanelId) -> Option<&mut ShellPanelRecord> {
        self.panels.get_mut(&id)
    }

    pub(crate) fn protected_visible(&self) -> bool {
        self.panels
            .values()
            .any(|panel| panel.visible && panel.protection.blocked())
    }

    /// Returns summaries of public panels in deterministic ID order.
    #[must_use]
    pub fn panel_summaries(&self) -> Vec<PanelSummary> {
        self.panels
            .values()
            .filter(|panel| !panel.protection.blocked())
            .map(ShellPanelRecord::to_summary)
            .collect()
    }

    /// Drains panel IDs that were destroyed or pruned since the previous GPU host sync.
    pub fn take_removed_panel_ids(&mut self) -> Vec<PanelId> {
        std::mem::take(&mut self.removed_panel_ids)
    }

    /// Drains completed `shell_reply` payloads received from `kylver-shell`.
    pub fn take_shell_replies(&mut self) -> Vec<ShellCommandReply> {
        std::mem::take(&mut self.completed_replies)
    }

    fn register_manager(&mut self, client_id: ClientId, manager: KylverShellManagerV1) {
        self.managers.retain(|(_, mgr)| mgr.is_alive());
        self.managers.push((client_id, manager));
        self.manager_connect_seq = self.manager_connect_seq.wrapping_add(1);
        self.last_snapshot_json = None;
        self.last_keybinds_json = None;
        self.last_keybinds_layout = None;
    }

    fn remove_manager(&mut self, manager: &KylverShellManagerV1) {
        self.managers
            .retain(|(_, existing)| existing != manager && existing.is_alive());
        if self.managers.is_empty() {
            self.last_snapshot_json = None;
            self.last_keybinds_json = None;
            self.last_keybinds_layout = None;
        }
    }

    #[must_use]
    pub fn last_keybinds_layout(&self) -> Option<&str> {
        self.last_keybinds_layout.as_deref()
    }

    fn remove_panels_for_client(&mut self, client_id: &ClientId) -> Vec<ShellPanelRecord> {
        let stale: Vec<PanelId> = self
            .panels
            .iter()
            .filter_map(|(&id, panel)| (&panel.client_id == client_id).then_some(id))
            .collect();
        let mut removed = Vec::with_capacity(stale.len());
        for id in stale {
            if let Some(record) = self.panels.remove(&id) {
                self.removed_panel_ids.push(id);
                removed.push(record);
            }
        }
        removed
    }

    fn insert_panel(&mut self, record: ShellPanelRecord) {
        self.panels.insert(record.id, record);
    }

    pub(crate) fn remove_panel(&mut self, id: PanelId) -> Option<ShellPanelRecord> {
        let removed = self.panels.remove(&id)?;
        self.removed_panel_ids.push(id);
        Some(removed)
    }

    fn record_shell_reply(&mut self, seq: u32, ok: bool, json_payload: String) {
        if seq == 0 {
            return;
        }
        self.completed_replies.push(ShellCommandReply {
            seq,
            ok,
            json_payload,
        });
    }
}

// Keep the public calling convention at the protocol boundary. Internally,
// pass the command, output configuration or identity as a single value.
impl ShellProtocolState {
    /// Sends `shell_command(seq, target, action, args_json)` to all live shell managers.
    pub fn send_shell_command(
        &mut self,
        seq: u32,
        target: &str,
        action: &str,
        args_json: &str,
    ) -> Result<(), &'static str> {
        self.broadcast_command(events::ShellCommand {
            seq,
            target,
            action,
            args_json,
        })
    }

    /// Sends a fire-and-forget hardware or shell-modal command (`seq = 0`) to all live shell
    /// managers over `kylver_shell_manager_v1.shell_command`.
    ///
    /// Using `seq = 0` instructs `kylver-shell` to execute the action natively without emitting a
    /// `shell_reply` round-trip.
    pub fn send_hardware_command(&mut self, target: &str, action: &str, args_json: &str) {
        if let Err(error) = self.send_shell_command(0, target, action, args_json) {
            tracing::debug!(error, "shell hardware command not sent");
        }
    }

    /// Sends updated `configure(width, height, scale_120, output_name)` events to all panels
    /// pinned to `output_id` (and optionally to unpinned `output_id == None` panels when
    /// `include_unpinned` is `true`, e.g. when the focused output is resized or re-scaled).
    pub fn configure_panels_for_output(
        &mut self,
        output_id: OutputId,
        width: u32,
        height: u32,
        scale_120: u32,
        output_name: &str,
        include_unpinned: bool,
    ) {
        let output = PanelOutput::new(width, height, scale_120, output_name);
        for panel in self.panels_mut() {
            let matches = panel
                .effective_output_id()
                .map_or(include_unpinned, |id| id == output_id);
            if matches {
                output.configure(panel);
            }
        }
    }

    /// Re-anchors all unpinned (`output_id == None`, unless actively pinned via
    /// `pinned_output_override` with an unexpired deadline or while visible) panels onto
    /// `target_output`, updating `wl_surface` enter/leave membership and emitting a fresh
    /// `configure` event with `target_output`'s logical dimensions and `scale_120`.
    pub fn reanchor_unpinned_panels(
        &mut self,
        target_output: &Output,
        width: u32,
        height: u32,
        scale_120: u32,
        output_name: &str,
        all_outputs: &[&Output],
    ) {
        self.reanchor_unpinned_panels_at(
            target_output,
            width,
            height,
            scale_120,
            output_name,
            all_outputs,
            Instant::now(),
        );
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors reanchor_unpinned_panels with an explicit Instant for deterministic tests"
    )]
    pub(crate) fn reanchor_unpinned_panels_at(
        &mut self,
        target_output: &Output,
        width: u32,
        height: u32,
        scale_120: u32,
        output_name: &str,
        all_outputs: &[&Output],
        now: Instant,
    ) {
        self.reanchor_panels(
            target_output,
            PanelOutput::new(width, height, scale_120, output_name),
            all_outputs,
            now,
        );
    }
}

/// Pure identity verification helper comparing a peer's `SO_PEERCRED` UID and `/proc/<pid>/exe`
/// symlink target against the canonical expected `kylver-shell` binary path.
///
/// Rejects UID mismatches, unlinked/upgraded binaries whose `/proc/<pid>/exe` target ends with
/// `" (deleted)"`, unreadable/dangling paths, and any executable whose canonical path differs from
/// `expected_exe_canon`.
#[must_use]
pub fn verify_peer_identity(
    pid: i32,
    uid: Uid,
    expected_uid: Uid,
    peer_exe_link: &Path,
    expected_exe_canon: &Path,
) -> TrustDecision {
    peer::verify(
        peer::PeerIdentity {
            pid,
            uid,
            peer_exe_link,
        },
        expected_uid,
        expected_exe_canon,
    )
}

/// Spawns the trusted out-of-process `kylver-shell` binary with explicit CLI arguments and
/// additional session environment variables, connected via a pre-authenticated
/// `UnixStream::pair()` (`WAYLAND_SOCKET`) with `ClientState::is_trusted_shell = true`.
///
/// Entries in `extra_env` (such as `KYLVER_SOCKET`, `XDG_CURRENT_DESKTOP`, `XDG_SESSION_DESKTOP`,
/// `XCURSOR_THEME`, `XCURSOR_SIZE`, or keyring variables) are passed directly to `Command::env`
/// without mutating process-wide environment state. `WAYLAND_SOCKET` is always pinned to the newly
/// created socket-pair descriptor and cannot be overridden by `extra_env`.
///
/// # Errors
/// Returns an error if creating the socket pair, clearing `FD_CLOEXEC`, spawning `kylver-shell`,
/// or inserting the trusted client into `display_handle` fails.
pub fn spawn_trusted_shell_with_args(
    display_handle: &DisplayHandle,
    binary_hint: Option<&Path>,
    args: &[&str],
    socket_name: &str,
    extra_env: &[(String, String)],
) -> anyhow::Result<(Client, Child)> {
    spawn::launch(
        display_handle,
        spawn::ShellLaunch {
            binary_hint,
            args,
            socket_name,
            extra_env,
        },
    )
}

// Wayland fixes these callback signatures. Pass only the relevant context
// to the manager and panel handlers.
impl GlobalDispatch<KylverShellManagerV1, ()> for KylverState {
    fn bind(
        state: &mut Self,
        _handle: &DisplayHandle,
        client: &Client,
        resource: New<KylverShellManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        let manager = data_init.init(resource, ());
        manager::bound(state, client, manager);
    }

    fn can_view(client: Client, _global_data: &()) -> bool {
        crate::security_context::can_view_trusted_shell(&client)
    }
}

impl Dispatch<KylverShellManagerV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        client: &Client,
        resource: &KylverShellManagerV1,
        request: kylver_shell_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            kylver_shell_manager_v1::Request::Destroy => {
                manager::disconnect(state, &client.id(), resource);
            }
            command => manager::request(state, client, resource, command, data_init),
        }
    }

    fn destroyed(
        state: &mut Self,
        client_id: ClientId,
        resource: &KylverShellManagerV1,
        _data: &(),
    ) {
        manager::destroyed(state, client_id, resource);
    }
}

impl Dispatch<KylverShellPanelV1, PanelId> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        resource: &KylverShellPanelV1,
        request: kylver_shell_panel_v1::Request,
        panel_id: &PanelId,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        panel::request(state, resource, request, *panel_id);
    }

    fn destroyed(
        state: &mut Self,
        _client_id: ClientId,
        _resource: &KylverShellPanelV1,
        panel_id: &PanelId,
    ) {
        state.remove_shell_panel(*panel_id);
    }
}

// The IPC and protocol fixtures use the same client-side Wayland boundary.
// None of them need the connection to handle events.
#[cfg(test)]
pub(crate) mod test_client {
    use wayland_client::{Connection, Dispatch, Proxy, QueueHandle};
    use wayland_protocols::xdg::shell::client::{
        xdg_surface::{self, XdgSurface},
        xdg_wm_base::{self, XdgWmBase},
    };

    pub struct TestDispatch;

    pub trait HandleEvent<I: Proxy, Data = ()>: Sized {
        fn handle(&mut self, event: I::Event, data: &Data, source: (&I, &QueueHandle<Self>));
    }

    impl<I: Proxy, Data, C> Dispatch<I, Data, C> for TestDispatch
    where
        C: Dispatch<I, Data> + HandleEvent<I, Data>,
    {
        fn event(
            client: &mut C,
            proxy: &I,
            event: I::Event,
            data: &Data,
            _: &Connection,
            qh: &QueueHandle<C>,
        ) {
            client.handle(event, data, (proxy, qh));
        }
    }

    /// Test clients that answer XDG pings and acknowledge surface configurations.
    pub trait XdgTestClient {
        /// Called after acknowledging each configure event.
        fn configured(&mut self) {}
    }

    impl<C: XdgTestClient> HandleEvent<XdgWmBase> for C {
        fn handle(
            &mut self,
            ev: xdg_wm_base::Event,
            (): &(),
            (wm, _): (&XdgWmBase, &QueueHandle<Self>),
        ) {
            if let xdg_wm_base::Event::Ping { serial } = ev {
                wm.pong(serial);
            }
        }
    }

    impl<C: XdgTestClient> HandleEvent<XdgSurface> for C {
        fn handle(
            &mut self,
            ev: xdg_surface::Event,
            (): &(),
            (xdg, _): (&XdgSurface, &QueueHandle<Self>),
        ) {
            let xdg_surface::Event::Configure { serial } = ev else {
                return;
            };
            xdg.ack_configure(serial);
            self.configured();
        }
    }
}

#[cfg(test)]
mod tests;
