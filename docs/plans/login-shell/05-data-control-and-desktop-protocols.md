# Component 05: Data Control, Clipboard Persistence & Core Desktop/Security Protocols

> **Component ID:** `05` (P1 — Daily-Driver Core)
> **Primary Crates:** `kylver-core`, `kylver-protocol`, `kylver-gpu`, `kylver-ssd`, `kylver-compositor`, `kylver-services`
> **Roadmap Parent:** [Full Login Shell Roadmap & Gap Analysis](./README.md)
> **Downstream Consumers:** [Component 06 — Portals, ScreenCast & Polkit](./06-portals-screencast-and-polkit.md) (`ext-image-copy-capture-v1`, `ext-foreign-toplevel-list-v1`, `wp_security_context_v1`), [Component 08 — Shell Extensions & RuneShell Parity](./08-shell-extensions-and-runeshell-parity.md) (`kylver.clipboard` backed by `ext-data-control-v1` / `zwlr_data_control_v1`)

This plan specifies **Component 05** of `kylver-de`'s Login Shell roadmap: closing the compositor's clipboard/data-control, sandbox-isolation, IPC/activation security, core window/gaming protocol, and modern zero-copy screen-capture gaps.

Every work package honors `kylver-de`'s strict 5-layer crate DAG (`deny.toml`), `unsafe_code = "deny"` workspace lints (using safe `rustix` syscalls and Smithay `0.7.0` delegates wherever possible, quarantining any Vulkan DMA-BUF import/blit `unsafe` strictly inside `kylver-gpu`), pure Elm state transitions in `kylver-core`, and zero regressions to Stage B Direct Scanout or the GPU-free `kylver-shell` boundary.

---

## 1. Current State vs. Target State

| Capability Area | Current State in `kylver-de` | Target State (End of Component 05) |
| --- | --- | --- |
| **Data Control Protocols** | Only `wl_data_device_manager` and `zwp_primary_selection_device_manager_v1` are advertised (`state.rs:698-699`); neither `ext-data-control-v1` nor `zwlr_data_control_v1` exists, breaking `wl-paste --watch`, `wl-copy`, `cliphist`, and `kylver-services::clipboard_history` | Both Smithay `ext_data_control::DataControlState` (`ext_data_control_manager_v1`) and `wlr_data_control::DataControlState` (`zwlr_data_control_manager_v1`) advertised with primary-selection support, gated to unsandboxed clients |
| **Clipboard Persistence & Secret Hygiene** | Clipboard selection vanishes the instant the owning client closes; `SelectionHandler::SelectionUserData = Option<XwmId>` (`state.rs:4999`) only models XWayland ownership | Compositor-side bounded in-memory clipboard persistence (`ClipboardPersistenceStore`, capped at 16 MiB total / 8 MiB per MIME) preserving copied payloads after client exit, while strictly inspecting `x-kde-passwordManagerHint` to **never** read, cache, or persist secrets |
| **Screenshot-to-Clipboard** | `copy_png_to_wayland_clipboard` (`capture.rs:1177-1201`) shells out to `wl-copy`, discards `child.wait()` exit status, and unconditionally reports `copied_to_clipboard: true` | Direct compositor selection publication (`publish_compositor_selection` with `image/png`) eliminating the `wl-copy` subprocess spawn, notifying `ext-data-control-v1`/`zwlr_data_control_v1` watchers immediately, and reporting honest success/failure |
| **Sandbox Isolation (`wp_security_context_v1`)** | No `wp_security_context_v1`; `ClientState` (`state.rs:325-331`) only tracks `is_trusted_shell`; `zwlr_screencopy_manager_v1` (`capture.rs:1530-1541`) has no `can_view` filter and is exposed to every client | Smithay `SecurityContextState` (`wp_security_context_manager_v1`) tagging sandboxed Flatpak/container sockets on `ClientState::security_context`; `can_view` / global filter closures block sandboxed clients from all 7 privileged/sensitive globals |
| **`xdg_activation_v1` Focus Protection** | `XdgActivationHandler::request_activation` (`state.rs:4980-4995`) ignores `_token` and `_token_data` and unconditionally switches workspaces and steals focus | Full token validation (`token_created` + `request_activation`: age `<= 10 s`, seat/serial recency or trusted-shell/compositor external token, single-use consumption + periodic pruning); rejected activations never steal focus and instead mark the window/workspace `urgent` |
| **Control IPC Socket Hardening** | `kylver-protocol::ipc::socket_path_for_display` (`ipc.rs:912-928`) falls back to world-writable `/tmp`; `bind_listener` (`ipc.rs:952-977`) sets no `0600` mode; `IpcServer::poll` (`ipc.rs:202-234`) accepts any UID without `SO_PEERCRED`; `settings_socket_path` (`state.rs:258`) also falls back to `/tmp` | Private `0700` fallback dir (`$TMPDIR/kylver-runtime-<uid>`), strict `0600` socket permissions, and safe `rustix::net::sockopt::socket_peercred` UID verification (`cred.uid == getuid()`) on every accepted control connection |
| **`xdg_toplevel` Maximize State** | `maximize_request` / `unmaximize_request` (`state.rs:4868-4874`) are no-ops calling `surface.send_configure()`; XWayland (`xwayland.rs:402-410`) skips `kylver-core`; `SsdHitZone::ButtonMaximize` (`ssd_input.rs:498-514`) dispatches `Action::SetFullscreen` | Pure `kylver-core` maximize state (`WindowState.maximized`, `pre_maximize_floating_rect`, `Action::SetMaximized`/`ToggleMaximize`, `Effect::ConfigureWindow.maximized`) sending `xdg_toplevel::State::Maximized` and `X11Surface::set_maximized`, wired to Wayland, XWayland, and `kylver-ssd` |
| **Modal Dialogs, Bell & Toplevel List** | No `xdg_dialog_v1`, no `xdg_system_bell_v1`, no `ext_foreign_toplevel_list_v1` | Smithay `XdgDialogState` (auto-floated modal parenting + focus/dimming), `XdgSystemBellState` (rate-limited urgency/visual/shell bell routing), and `ForeignToplevelListState` (read-only Wayland + X11 window registry backing screen-share pickers and accessibility) |
| **Presentation, Tearing & Content Type** | `DrmEvent::VBlank` (`drm.rs:1303`) discards `_meta: Option<EventMetadata>`; no `wp_presentation_time`, `wp_tearing_control_v1`, or `wp_content_type_v1` | Smithay `PresentationState` delivering real DRM `EventMetadata` VBlank timestamps & `Kind::ZERO_COPY`/`VSYNC` flags; direct `wp_tearing_control_v1` wired to `DRM_MODE_PAGE_FLIP_ASYNC` on fullscreen Direct Scanout (aligned with `drm-latency-and-performance-roadmap.md`); Smithay `ContentTypeState` driving DRM connector `"content type"` property & gaming/video hints |
| **Modern Zero-Copy Screen Capture** | `zwlr_screencopy_manager_v1` (`capture.rs:1558-1577`) ignores `output: _`, only advertises `wl_shm::Format::Argb8888`, and copies through CPU readback; no `ext-image-capture-source-v1` or `ext-image-copy-capture-v1` | `ext-image-capture-source-v1` (output + foreign toplevel) and `ext-image-copy-capture-v1` (zero-copy `kylver-gpu` DMA-BUF blit + SHM fallback + cursor session + single-window isolation), plus upgraded `zwlr_screencopy_v1` honoring `wl_output` and advertising `linux_dmabuf` |

---

## 2. Locked Architectural Decisions & Security Invariants

1. **Exact Smithay `0.7.0` & `wayland-protocols 0.32.13` Dispatch Split:**
   - Use **built-in Smithay `0.7.0` delegates** for every protocol Smithay ships natively:
     - `smithay::wayland::selection::ext_data_control::{DataControlState, DataControlHandler}` (`delegate_ext_data_control!`)
     - `smithay::wayland::selection::wlr_data_control::{DataControlState, DataControlHandler}` (`delegate_data_control!`)
     - `smithay::wayland::security_context::{SecurityContextState, SecurityContextHandler, SecurityContext, SecurityContextListenerSource}` (`delegate_security_context!`)
     - `smithay::wayland::shell::xdg::dialog::{XdgDialogState, XdgDialogHandler}` (`delegate_xdg_dialog!`)
     - `smithay::wayland::xdg_system_bell::{XdgSystemBellState, XdgSystemBellHandler}` (`delegate_xdg_system_bell!`)
     - `smithay::wayland::foreign_toplevel_list::{ForeignToplevelListState, ForeignToplevelListHandler, ForeignToplevelHandle}` (`delegate_foreign_toplevel_list!`)
     - `smithay::wayland::presentation::{PresentationState, PresentationFeedbackCallback, PresentationFeedbackCachedState, Refresh}` (`delegate_presentation!`)
     - `smithay::wayland::content_type::{ContentTypeState, ContentTypeSurfaceCachedState}` (`delegate_content_type!`)
   - Use **direct `GlobalDispatch` / `Dispatch`** against `smithay::reexports::wayland_protocols` (`0.32.13`) for the three staging protocols not yet wrapped in Smithay `0.7.0`:
     - `wayland_protocols::wp::tearing_control::v1::server` (`wp_tearing_control_manager_v1`, `wp_tearing_control_v1`)
     - `wayland_protocols::ext::image_capture_source::v1::server` (`ext_output_image_capture_source_manager_v1`, `ext_foreign_toplevel_image_capture_source_manager_v1`, `ext_image_capture_source_v1`)
     - `wayland_protocols::ext::image_copy_capture::v1::server` (`ext_image_copy_capture_manager_v1`, `ext_image_copy_capture_session_v1`, `ext_image_copy_capture_frame_v1`, `ext_image_copy_capture_cursor_session_v1`)
2. **Strict Zero-Secret-Persistence Invariant (`x-kde-passwordManagerHint`):**
   - Both `kylver-compositor`'s in-memory `ClipboardPersistenceStore` and `kylver-services::clipboard_history` (`PASSWORD_MANAGER_HINT_MIME = "x-kde-passwordManagerHint"`) MUST share the exact same case-insensitive sensitivity predicate (`offers_sensitive_mime`).
   - Whenever a selection source offers `x-kde-passwordManagerHint`:
     1. The compositor **MUST NOT** call `SelectionSource::send(...)` to snapshot any MIME payload from that source.
     2. The compositor **MUST NOT** persist that selection after the password manager exits (when the source dies, the selection clears immediately).
     3. Any previously cached compositor snapshot in `ClipboardPersistenceStore` is dropped and zeroed (`buf.fill(0)`) on sensitive takeover so stale secrets or mixed state cannot linger in memory.
   - This aligns 1:1 with `kylver-services/src/clipboard_history.rs` (lines 28, 154–168, 1001–1069) and RuneShell's `runeshell-services/src/clipboard_history.rs` + `extensions/runeshell.clipboard/init.luau`.
3. **Eager Bounded Snapshot for Race-Free Wayland Clipboard Persistence:**
   - In Wayland, once a client disconnects its Unix socket, the compositor can no longer read bytes from its `wl_data_source` / `ext_data_control_source_v1`. Therefore, compositor clipboard persistence MUST eagerly snapshot a bounded, prioritized set of MIME payloads while the source is still alive (triggered asynchronously from `SelectionHandler::new_selection` on a non-blocking `calloop`/worker pipe with a strict `250 ms` per-MIME timeout, `MAX_PER_MIME_BYTES = 8 MiB`, `MAX_PERSISTED_CLIPBOARD_BYTES = 16 MiB`).
   - While the owning client remains alive, pastes are served directly by the client (`OfferReplySource::Client`) with zero compositor interference. Only if the owning client disconnects while still owning the active selection does the compositor seamlessly promote its cached snapshot via `set_data_device_selection(..., SelectionOrigin::CompositorPersisted(gen))`.
4. **Unified Sandbox Global Gate (`wp_security_context_v1`):**
   - Every Wayland client accepted via a `SecurityContextListenerSource` gets `ClientState { security_context: Some(ctx), is_trusted_shell: false, .. }`.
   - A single helper `client_is_sandboxed(client: &Client) -> bool` (returning `true` if `ClientState::security_context.is_some()` or if `ClientState` is missing on non-XWayland sockets — fail-closed!) gates all privileged/sensitive globals:
     - `kylver_shell_manager_v1`: `is_trusted_shell && !is_sandboxed`
     - `wp_security_context_manager_v1`: `!is_sandboxed` (spec §`wp_security_context_manager_v1`: sandboxed clients MUST NOT see this global)
     - `ext_data_control_manager_v1` & `zwlr_data_control_manager_v1`: `!is_sandboxed`
     - `zwlr_screencopy_manager_v1`: `!is_sandboxed`
     - `ext_foreign_toplevel_list_v1`: `!is_sandboxed`
     - `ext_output_image_capture_source_manager_v1`, `ext_foreign_toplevel_image_capture_source_manager_v1`, `ext_image_copy_capture_manager_v1`: `!is_sandboxed`
   - Note: `Xwayland` uses `XWaylandClientData` (not `ClientState`) and never binds these privileged Wayland globals; `client_is_sandboxed` explicitly returns `true` (blocked) when `ClientState` is absent so `Xwayland` cannot accidentally bind data-control or screencopy either.
5. **Zero New `unsafe` in `kylver-protocol`, `kylver-core`, `kylver-services`, and `kylver-compositor`:**
   - IPC peer-credential enforcement uses `rustix::net::sockopt::socket_peercred` + `rustix::process::getuid` (safe Rust, already in `Cargo.lock` as `rustix 1.1.6`).
   - All new Vulkan DMA-BUF capture import/blit `unsafe` is strictly quarantined inside `crates/kylver-gpu/src/` with `#[expect(unsafe_code, reason = "...")]` and per-block `// SAFETY:` comments.
   - Existing `write_rgba_to_shm_argb8888` (`capture.rs:1449-1524`) remains the sole SHM pixel-copy helper and is shared by `zwlr_screencopy_v1` and `ext-image-copy-capture-v1` SHM fallback (no duplicated `unsafe` SHM mmaps).
6. **Pure Elm Core for Window State & Urgency (`kylver-core`):**
   - `maximized` and `urgent` live in `kylver-core::WindowState` and transition exclusively through `reduce_with_layout` (`Action::SetMaximized`, `Action::ToggleMaximize`, `Action::SetUrgent`), keeping layout, SSD (`kylver-ssd`), snapshots (`CompositorSnapshot`), and protocol configure state (`Effect::ConfigureWindow`) deterministically synchronized.
7. **Direct Scanout + Async Tearing + Content-Type Coherence:**
   - `wp_tearing_control_v1` (`PresentationHint::Async`) is evaluated inside pure `kylver-gpu::direct_scanout::evaluate_direct_scanout` (and `evaluate_multi_plane_scanout`), honored strictly when user config enables tearing (`monitors.toml` `tearing = "fullscreen" | "always"`, default `"off"` per `docs/architecture/drm-latency-and-performance-roadmap.md` §1) and KMS advertises `DriverCapability::AtomicASyncPageFlip` / `DriverCapability::ASyncPageFlip`.
   - Any KMS async-flip rejection (`EINVAL`/`EBUSY`) falls back transparently to synchronized VBlank flip on the same frame without dropping frames or disabling Direct Scanout.
8. **Zero-Copy Capture Foundation for Component 06 (PipeWire ScreenCast):**
   - `ext-image-capture-source-v1` + `ext-image-copy-capture-v1` expose both output and single-window (`ext_foreign_toplevel_handle_v1`) sources with Vulkan DMA-BUF blit + SHM fallback and accurate VBlank `presentation_time`, allowing Component 06's out-of-process PipeWire portal backend (`kylver-portal`) to stream 60–144 Hz screen/window video off the compositor render thread without duplicating capture protocols.

---

## 3. Parallel Execution Schedule & Dependency DAG

Work packages within the same **Wave** own disjoint files/modules so they can execute concurrently in separate worktrees or agents without merge conflicts.

```mermaid
flowchart TD
    WP050["Wave 0: WP-05-0 Core State, Protocol IPC Hardening & ClientState Plumbing"]

    subgraph Wave1["Wave 1 — Core Protocols & Security (4 Parallel)"]
        WP051["WP-05-1: ext/wlr Data Control, Bounded Clipboard Persistence & Native PNG Copy"]
        WP052["WP-05-2: wp_security_context_v1, Global Gating, Hardened Activation & IPC Peercred"]
        WP053["WP-05-3: Real Maximize, xdg_dialog_v1, xdg_system_bell_v1 & ext_foreign_toplevel_list_v1"]
        WP054["WP-05-4: wp_presentation_time, wp_tearing_control_v1 & wp_content_type_v1"]
    end

    subgraph Wave2["Wave 2 — Zero-Copy Capture Stack (2 Sequential/Staged)"]
        WP055["WP-05-5: kylver-gpu DMA-BUF Capture Blit & Multi-Output/DMA-BUF zwlr_screencopy_v1"]
        WP056["WP-05-6: ext-image-capture-source-v1 & ext-image-copy-capture-v1 (Portal Ready)"]
    end

    WP057["Wave 3: WP-05-7 Integration Suites, Security Matrix & Cross-Component Verification"]

    WP050 --> WP051
    WP050 --> WP052
    WP050 --> WP053
    WP050 --> WP054

    WP051 --> WP055
    WP052 --> WP055
    WP053 --> WP056
    WP054 --> WP056
    WP055 --> WP056

    WP051 --> WP057
    WP052 --> WP057
    WP053 --> WP057
    WP054 --> WP057
    WP055 --> WP057
    WP056 --> WP057
```

### Workstream Summary

| Workstream | Focus Area | Work Packages |
| --- | --- | --- |
| **WS-Foundation** | `kylver-core` maximize/urgent state, `kylver-protocol` IPC socket security, `ClientState` & `SelectionOrigin` types | `WP-05-0` |
| **WS-Clipboard** | `ext-data-control-v1`, `zwlr_data_control_v1`, bounded clipboard persistence, `x-kde-passwordManagerHint` zero-leak guarantee, native screenshot PNG publish | `WP-05-1` |
| **WS-Security** | `wp_security_context_v1`, `can_view` global gating, hardened `xdg_activation_v1`, `SO_PEERCRED` + `0600`/`0700` IPC enforcement | `WP-05-2` |
| **WS-Desktop** | Real `xdg_toplevel` maximize, `xdg_dialog_v1` modals, `xdg_system_bell_v1`, `ext_foreign_toplevel_list_v1` | `WP-05-3` |
| **WS-Presentation & Gaming** | DRM VBlank `wp_presentation_time`, `wp_tearing_control_v1` async flips, `wp_content_type_v1` DRM connector property | `WP-05-4` |
| **WS-Capture** | Zero-copy `kylver-gpu` DMA-BUF capture blit, upgraded `zwlr_screencopy_v1`, `ext-image-capture-source-v1` + `ext-image-copy-capture-v1` | `WP-05-5` → `WP-05-6` |
| **WS-Verification** | Automated Wayland protocol, security-boundary, DMA-BUF capture, and `mise run check` verification | `WP-05-7` |

---

## 4. Detailed Work Packages

### Wave 0 — Workspace, Pure Core & Protocol Foundation (Sequential Gate)

#### `WP-05-0`: Pure Core Window/Urgency State, IPC Socket Primitives & `ClientState`/`SelectionOrigin` Plumbing
- **Owns:** `Cargo.toml` (`rustix` features), `crates/kylver-core/src/lib.rs`, `crates/kylver-protocol/Cargo.toml`, `crates/kylver-protocol/src/ipc.rs`, `crates/kylver-compositor/src/state.rs` (struct fields & `ClientState` / `SelectionOrigin` scaffolding only)
- **Depends on:** None
- **Reference sources:** `crates/kylver-core/src/lib.rs:602-633,1158-1295`, `crates/kylver-protocol/src/ipc.rs:705-750,912-977`, `crates/kylver-compositor/src/state.rs:323-366,4998-5034`
- **Tasks:**
  1. **Extend `kylver-core` (`crates/kylver-core/src/lib.rs`):**
     - Add fields to `WindowState`:
       - `pub maximized: bool` (default `false`)
       - `pub configured_maximized: bool` (default `false`)
       - `pub pre_maximize_floating_rect: Option<Rect>` (restored when unmaximizing a floating window)
       - `pub urgent: bool` (default `false`)
     - Add `Action` variants:
       - `Action::SetMaximized { id: WindowId, maximized: bool }`
       - `Action::ToggleMaximize` (operates on `state.focused`)
       - `Action::SetUrgent { id: WindowId, urgent: bool }`
     - Extend `Effect::ConfigureWindow` with `maximized: bool`.
     - Implement pure reducer rules in `reduce_with_layout`:
       - `SetMaximized { id, maximized: true }`: clears `fullscreen` if active; if floating (or in `kylver.floating` layout), saves current `floating_rect` into `pre_maximize_floating_rect` and sets pose to the full usable workspace area (`x = 0, y = top_inset, w = output.width, h = output.height - top_inset`); if tiled, sets `maximized = true` so the window occupies the full usable workspace area above other tiled slots (`z_index` elevated within the tiled band, below floating/fullscreen) without disturbing tiled layout order on unmaximize.
       - `SetMaximized { id, maximized: false }`: clears `maximized`, restores `pre_maximize_floating_rect` when floating, and triggers relayout so tiled windows return cleanly to their layout slot.
       - `SetFullscreen { id, fullscreen: true }` leaves `maximized` preserved (or clears/restores cleanly on unfullscreen, matching standard XDG shell semantics where `fullscreen` takes visual precedence).
       - `SetUrgent { id, urgent: true }`: ignored if `state.focused == Some(id)` and `win.workspace == state.active_workspace` (an already-focused visible window is never urgent).
       - Focusing window `id` (`FocusWindow`, `SwitchWorkspace` focusing `id`, etc.) automatically clears `win.urgent = false`.
     - Add `CompositorState::workspace_has_urgent(&self, ws: u32) -> bool` helper and wire `WorkspaceSnapshot.urgent` (`state.rs:1251`) and `WindowDecorationContext.urgent` (`state.rs:2017`) to live `kylver-core` urgency state.
  2. **Harden `kylver-protocol` IPC socket primitives (`crates/kylver-protocol/src/ipc.rs`):**
     - Enable `rustix` features `"net"` and `"process"` in `Cargo.toml` / `crates/kylver-protocol/Cargo.toml` (keeping `kylverctl` tiny — zero tokio/zbus/Smithay).
     - Add `#[serde(default)] pub maximized: bool` and `#[serde(default)] pub urgent: bool` to `WindowSummary`.
     - Harden `socket_path_for_display(runtime_dir, wayland_display)`:
       - When `runtime_dir` is `Some(non_empty)`, use it as before (`$XDG_RUNTIME_DIR/kylver-<display>.sock`).
       - When `runtime_dir` is `None` or empty, **never** place sockets directly in world-writable `/tmp`: resolve to `private_fallback_runtime_dir()` = `std::env::temp_dir().join(format!("kylver-runtime-{}", rustix::process::getuid().as_raw()))` (and add a deterministic `_with_uid` helper for unit tests).
     - Harden `bind_listener(path: &Path)`:
       - Ensure parent directory exists; if parent is our fallback runtime dir (or created newly), set mode `0o700` and verify via `symlink_metadata` that parent is a directory (not a symlink) owned by current UID (`meta.uid() == getuid().as_raw()`).
       - Before removing a stale socket, verify via `symlink_metadata` that `path` is a Unix socket (`FileTypeExt::is_socket()`) and not a symlink or regular file.
       - Bind into a temporary private sibling socket or immediately apply `fs::set_permissions(path, Permissions::from_mode(0o600))` inside a `0o700` directory (eliminating the race window where another UID could connect before `chmod`).
     - Add safe `pub fn verify_peer_uid(stream: &UnixStream) -> Result<u32, IpcError>` using `rustix::net::sockopt::socket_peercred(stream)` and comparing `cred.uid == rustix::process::getuid()` (returning a structured `IpcError::UnauthorizedPeer { peer_uid, expected_uid }` on mismatch).
  3. **Extend `ClientState` and `SelectionOrigin` in `crates/kylver-compositor/src/state.rs`:**
     - Extend `ClientState`:
       ```rust
       #[derive(Default)]
       pub struct ClientState {
           pub compositor_state: CompositorClientState,
           pub is_trusted_shell: bool,
           pub security_context: Option<SecurityContext>,
       }
       ```
       Add `ClientState::sandboxed(context: SecurityContext) -> Self`, `ClientState::is_sandboxed(&self) -> bool`, and free helper `pub(crate) fn client_is_sandboxed(client: &Client) -> bool` (fail-closed: `client.get_data::<ClientState>().map_or(true, ClientState::is_sandboxed)`).
     - Replace `type SelectionUserData = Option<XwmId>;` with:
       ```rust
       #[derive(Debug, Clone, PartialEq, Eq)]
       pub enum SelectionOrigin {
           XWayland(XwmId),
           CompositorPersisted(u64),
       }
       ```
       Update `xwayland.rs:512-540` and `state.rs:4998-5034` to match on `SelectionOrigin::XWayland(xwm)`.
- **Done criteria:** `cargo test -p kylver-core -p kylver-protocol` passes with new unit tests for `SetMaximized`/`ToggleMaximize`/`SetUrgent`, `pre_maximize_floating_rect` restore, `0700`/`0600` socket creation, symlink refusal, and `verify_peer_uid` acceptance on same-UID socket pairs; `cargo check --workspace --all-targets --all-features` and `cargo deny check` pass with zero `unsafe`.

---

### Wave 1 — Core Protocols & Security Hardening (4 Parallel Workstreams)

#### `WP-05-1`: Data Control Protocols (`ext-data-control-v1` + `zwlr_data_control_v1`), Bounded Clipboard Persistence & Native PNG Publish
- **Owns:** `crates/kylver-compositor/src/data_control.rs` (new), `crates/kylver-compositor/src/state.rs` (data-control & `SelectionHandler` sections), `crates/kylver-services/src/clipboard_history.rs` (verification & minor alignment if needed)
- **Depends on:** `WP-05-0`
- **Reference sources:** `crates/kylver-services/src/clipboard_history.rs:28,154-168,927-1152`, `crates/kylver-compositor/src/capture.rs:1163-1201`, `crates/kylver-compositor/src/xwayland.rs:475-540`, RuneShell `crates/runeshell-services/src/clipboard_history.rs` & `extensions/runeshell.clipboard/init.luau`
- **Tasks:**
  1. **Register Both Data Control Globals (`crates/kylver-compositor/src/data_control.rs`):**
     - Initialize both Smithay `0.7.0` states on `KylverState` during startup, passing `Some(&primary_selection_state)` and `!client_is_sandboxed(client)` as the global visibility filter:
       - `ext_data_control_state: smithay::wayland::selection::ext_data_control::DataControlState`
       - `wlr_data_control_state: smithay::wayland::selection::wlr_data_control::DataControlState`
     - Implement both `ext_data_control::DataControlHandler` and `wlr_data_control::DataControlHandler` for `KylverState`, and invoke `delegate_ext_data_control!(KylverState);` + `delegate_data_control!(KylverState);`.
     - Verify Smithay's `SeatData::send_selection` automatically fans out `wl_data_device`, `zwp_primary_selection`, `ext_data_control_device_v1`, and `zwlr_data_control_device_v1` offers whenever any client, XWayland, or compositor-persisted selection changes.
  2. **Implement Bounded Compositor-Side Clipboard Persistence (`ClipboardPersistenceStore` in `data_control.rs`):**
     - Constants:
       - `PASSWORD_MANAGER_HINT_MIME = "x-kde-passwordManagerHint"`
       - `MAX_PERSISTED_CLIPBOARD_BYTES: usize = 16 * 1024 * 1024` (16 MiB total cache budget)
       - `MAX_PERSISTED_MIME_BYTES: usize = 8 * 1024 * 1024` (8 MiB single-MIME cap)
       - `MAX_PERSISTED_MIMES: usize = 8` (cap number of concurrently snapshotted MIME variants per copy)
       - `CLIPBOARD_SNAPSHOT_TIMEOUT: Duration = Duration::from_millis(250)` (prevents hung clients from stalling snapshot threads)
     - **Prioritized MIME selection** (aligned with `kylver-services` & RuneShell):
       - Text: `text/plain;charset=utf-8`, `text/plain`, `UTF8_STRING`, `STRING`, `text/html`, `text/uri-list`
       - Images: `image/png`, `image/jpeg`, `image/webp`, `image/gif`, `image/bmp`, `image/tiff`
       - Any additional non-internal MIME up to `MAX_PERSISTED_MIMES` while total bytes stay under `MAX_PERSISTED_CLIPBOARD_BYTES`.
     - **Strict Secret Protection Rule:**
       - `offers_sensitive_mime(&mime_types)` checks case-insensitive equality with `x-kde-passwordManagerHint` (and also honors `x-kde-passwordManagerHint` value `"secret"` if ever read, though mere presence of the MIME type is sufficient to suppress all caching per KDE/KeepassXC/Bitwarden/1Password convention).
       - If `offers_sensitive_mime(&mime_types)` is `true`:
         - Increment `generation`, cancel any in-flight snapshot job, **zero (`v.fill(0)`) and clear** all cached bytes in `ClipboardPersistenceStore`, and mark `active_source_sensitive = true`.
         - **NEVER** request a pipe read from the source and **NEVER** re-publish on source disconnect.
     - **Race-Free Eager Async Snapshot & Disconnect Promotion:**
       - On `SelectionHandler::new_selection(SelectionTarget::Clipboard, Some(source), seat)`:
         - If `source` is a `CompositorSelectionProvider` (`SelectionOrigin::CompositorPersisted(_)`), do not re-snapshot our own cache.
         - If sensitive, wipe cache and return.
         - Otherwise, allocate a new `generation: u64`, store the source's owning `ClientId` (or weak liveness check) and spawn a bounded non-blocking pipe reader (via `rustix::pipe::pipe_with(PipeFlags::CLOEXEC)` + bounded worker thread or `calloop` source) that calls `source.send(mime, write_fd)` for the prioritized MIME list and streams up to `MAX_PERSISTED_MIME_BYTES` per MIME within `CLIPBOARD_SNAPSHOT_TIMEOUT`, posting completed `(generation, HashMap<String, Vec<u8>>)` over an `mpsc` channel polled on the compositor loop.
       - On client disconnect (`ClientState::disconnected` / `KylverState::poll_clipboard_persistence()` checking active selection liveness):
         - If the active clipboard selection belonged to a disconnected client (i.e. selection cleared because the source died, NOT because a live client explicitly called `set_selection(None)` or replaced it, and `active_source_sensitive == false`) and `ClipboardPersistenceStore` holds a matching non-empty snapshot for `generation`:
           - Promote the snapshot via `set_data_device_selection(&self.display_handle, &self.seat, cached_mimes, SelectionOrigin::CompositorPersisted(generation))`.
           - Also bridge to `X11Wm::new_selection(SelectionTarget::Clipboard, Some(cached_mimes))` if XWayland is active.
       - On `SelectionHandler::send_selection(ty, mime_type, fd, _seat, user_data)`:
         - If `matches!(user_data, SelectionOrigin::CompositorPersisted(gen))`: look up `(gen, &mime_type)` in `ClipboardPersistenceStore` and hand `(bytes: Arc<[u8]>, fd)` to a bounded non-blocking writer thread (preventing a slow/stalled paste consumer from blocking the compositor render loop!).
  3. **Direct Compositor Selection Publication API (`publish_compositor_selection`):**
     - Expose `KylverState::publish_compositor_clipboard(&mut self, payloads: Vec<(String, Vec<u8>)>) -> bool`:
       - Validates total size `<= MAX_PERSISTED_CLIPBOARD_BYTES` and non-empty payloads.
       - Stores payloads in `ClipboardPersistenceStore` under a fresh `generation` (`active_source_sensitive = false`), invokes `set_data_device_selection(&self.display_handle, &self.seat, mimes, SelectionOrigin::CompositorPersisted(gen))`, notifies `X11Wm` if connected, and returns `true`.
     - Used directly by `WP-05-5` to replace `capture.rs:1177-1201`'s `wl-copy` spawn for screenshot-to-clipboard!
  4. **Verify `kylver-services::clipboard_history` & RuneShell Alignment:**
     - Verify `wl-paste --type text --watch echo changed` and `wl-paste --type image/png --watch echo changed` (`crates/kylver-services/src/clipboard_history.rs:938-944`) and `wl-copy` (`lines 1125-1152`) work cleanly against `ext-data-control-v1` / `zwlr_data_control_v1`.
     - Document/ensure `ClipboardHistoryService::capture_current_selection` continues its double-check (`query_offered_types` before and after `wl-paste`) so even if a password manager swaps the clipboard mid-read, `x-kde-passwordManagerHint` redacts it cleanly.
- **Done criteria:** Unit tests cover `offers_sensitive_mime` (case-insensitive), bounded memory eviction (`> 16 MiB` / `> 8 MiB` per MIME), zeroing of cached bytes when a sensitive selection arrives, non-blocking writer pipe handoff, and `publish_compositor_clipboard` state transitions; Wayland wire tests verify both `ext_data_control_manager_v1` and `zwlr_data_control_manager_v1` receive selection offers and paste persisted bytes after the copying client disconnects.

#### `WP-05-2`: Sandbox Isolation (`wp_security_context_v1`), Global Gating, Hardened `xdg_activation_v1` & IPC Peer-Credential Enforcement
- **Owns:** `crates/kylver-compositor/src/security_context.rs` (new), `crates/kylver-compositor/src/ipc.rs`, `crates/kylver-compositor/src/state.rs` (`XdgActivationHandler`, `settings_socket_path`), `crates/kylver-compositor/src/shell_protocol.rs` (`can_view` update), `crates/kylver-compositor/src/backend/{drm.rs,nested.rs,headless.rs}` (security-context listener registration hooks)
- **Depends on:** `WP-05-0`
- **Reference sources:** `crates/kylver-compositor/src/state.rs:246-260,325-366,4975-4996`, `crates/kylver-compositor/src/shell_protocol.rs:753-757`, `crates/kylver-compositor/src/ipc.rs:84-235`
- **Tasks:**
  1. **Implement `wp_security_context_v1` (`crates/kylver-compositor/src/security_context.rs`):**
     - Initialize `security_context_state: SecurityContextState::new::<Self, _>(&display_handle, |client| !client_is_sandboxed(client))` on `KylverState` (ensuring sandboxed clients cannot create nested security contexts per spec).
     - Implement `SecurityContextHandler for KylverState`:
       - `context_created(&mut self, source: SecurityContextListenerSource, context: SecurityContext)` queues `(source, context)` into `self.pending_security_contexts: Vec<(SecurityContextListenerSource, SecurityContext)>` (mirroring the existing `pending_syncobj_sources` pattern in `state.rs:451` so `KylverState` stays backend-agnostic across `drm`, `nested`, and `headless`).
       - Invoke `delegate_security_context!(KylverState);`.
     - Add `KylverState::take_pending_security_contexts(&mut self)` and drain it on every backend loop (`drm.rs`, `nested.rs`, `headless.rs`):
       - Register each `SecurityContextListenerSource` into the backend's `calloop::LoopHandle` (or poll its listener fd in `nested.rs`/`headless.rs` via a lightweight internal `calloop::EventLoop`, mirroring `XWaylandHost`).
       - Whenever `SecurityContextListenerSource` yields an accepted `UnixStream`, insert it into `display_handle.insert_client(stream, Arc::new(ClientState::sandboxed(context.clone())))` and log `(sandbox_engine, app_id, instance_id)` at `debug!` level.
  2. **Audit & Enforce Global Visibility Gates (`can_view` / filter closures):**
     - Centralize policy predicates in `security_context.rs`:
       - `pub fn can_view_trusted_shell(client: &Client) -> bool`: `client.get_data::<ClientState>().is_some_and(|d| d.is_trusted_shell && !d.is_sandboxed())`
       - `pub fn can_view_privileged_desktop(client: &Client) -> bool`: `!client_is_sandboxed(client)`
     - Apply across all sensitive globals:
       - `KylverShellManagerV1` (`shell_protocol.rs:753`): use `can_view_trusted_shell`.
       - `WpSecurityContextManagerV1` (`security_context.rs`): use `can_view_privileged_desktop`.
       - `ExtDataControlManagerV1` & `ZwlrDataControlManagerV1` (`WP-05-1`): use `can_view_privileged_desktop`.
       - `ExtForeignToplevelListV1` (`WP-05-3`): use `can_view_privileged_desktop`.
       - `ZwlrScreencopyManagerV1` (`WP-05-5`) & `ExtImageCopyCaptureManagerV1` / `Ext*ImageCaptureSourceManagerV1` (`WP-05-6`): use `can_view_privileged_desktop`.
     - Leave unprivileged standard globals (`wl_compositor`, `xdg_wm_base`, `wl_data_device_manager`, `kylver_rune_surface_manager_v1`, `wp_presentation`, `wp_tearing_control_manager_v1`, `wp_content_type_manager_v1`, `xdg_wm_dialog_v1`, `xdg_system_bell_v1`, `xdg_activation_v1`) visible to sandboxed clients.
  3. **Harden `xdg_activation_v1` (`state.rs:4975-4996`):**
     - Track recent seat input serials in a small bounded ring buffer on `KylverState` (`recent_input_serials: VecDeque<(Serial, Instant)>`, capacity 32, updated on pointer button, keyboard key press, and touch down events).
     - Define `MAX_ACTIVATION_TOKEN_AGE: Duration = Duration::from_secs(10)` and `MAX_ACTIVATION_TOKENS: usize = 128`.
     - Implement `XdgActivationHandler::token_created(&mut self, _token: XdgActivationToken, data: XdgActivationTokenData) -> bool`:
       - Periodically prune expired tokens via `self.xdg_activation_state.retain_tokens(|_, d| d.timestamp.elapsed() <= MAX_ACTIVATION_TOKEN_AGE)`.
       - If the token was requested by a trusted shell client (`is_trusted_shell`), mark it validated in `data.user_data`.
       - If requested by a regular/sandboxed client, validate at creation time whether: (a) `data.serial` matches a recent seat input serial in `recent_input_serials` on `&self.seat`, AND (b) `data.surface` (if provided) belongs to the currently focused client/window (or if `data.surface` is `None`, the requesting `client_id` currently owns keyboard or pointer focus). Store `ActivationTokenVerdict { trusted: bool }` in `data.user_data` (always returning `true` so `request_activation` can still mark the target window `urgent` rather than silently losing the notification).
     - Update `XdgActivationHandler::request_activation(&mut self, token, token_data, surface)`:
       - Consume single-use token (`self.xdg_activation_state.remove_token(&token)`).
       - Look up `id` via `self.surface_to_window.get(&surface.id())`.
       - Permit activation (switch workspace if needed + `Action::FocusWindow { id }`) **only if**:
         - `token_data.timestamp.elapsed() <= MAX_ACTIVATION_TOKEN_AGE`, AND
         - either `token_data.client_id.is_none()` (compositor-created external token via `create_external_token` for launched apps) OR `ActivationTokenVerdict.trusted == true`.
       - Otherwise (**rejected activation**): log at `debug!` (reason: stale / missing-serial / unfocused-requester), **do not** switch workspace or steal keyboard focus, and dispatch `Action::SetUrgent { id, urgent: true }`!
     - Bonus wiring: when `Effect::SpawnProcess` launches an app (from launcher/keybind), mint an `XDG_ACTIVATION_TOKEN` via `xdg_activation_state.create_external_token(...)` and pass it in the child env so legitimate user-triggered launches focus cleanly!
  4. **Enforce IPC Peer Credentials & Secure Socket Paths (`ipc.rs`, `state.rs:246-260`):**
     - In `IpcServer::poll` (`ipc.rs:204`), immediately after `self.listener.accept()` succeeds:
       - Call `kylver_protocol::ipc::verify_peer_uid(&stream)`.
       - If `Err(err)`, log `warn!(error = %err, "rejecting control IPC connection from unauthorized peer UID")` and drop `stream` immediately (never enqueue a `PendingReader`).
     - Update `settings_socket_path_with` (`state.rs:255-260`) to use the same private `0700` per-UID fallback directory (`kylver-runtime-<uid>/kylver-settings.sock`) when `XDG_RUNTIME_DIR` is unset, instead of `/tmp/kylver-settings.sock`.
- **Done criteria:** Unit tests verify `ActivationTokenVerdict` accept/reject/stale/urgent transitions, `can_view_*` predicates for trusted-shell / regular / sandboxed / XWayland clients, `IpcServer` peer-UID check, and `settings_socket_path_with` private fallback path.

#### `WP-05-3`: Core Desktop Protocols — Real Maximize, `xdg_dialog_v1`, `xdg_system_bell_v1` & `ext_foreign_toplevel_list_v1`
- **Owns:** `crates/kylver-compositor/src/foreign_toplevel.rs` (new), `crates/kylver-compositor/src/ssd_input.rs`, `crates/kylver-compositor/src/xwayland.rs` (maximize handlers), `crates/kylver-compositor/src/state.rs` (`XdgShellHandler`, `XdgDialogHandler`, `XdgSystemBellHandler`, `Effect::ConfigureWindow`)
- **Depends on:** `WP-05-0`
- **Reference sources:** `crates/kylver-compositor/src/state.rs:2452-2502,4868-4874`, `crates/kylver-compositor/src/xwayland.rs:402-410`, `crates/kylver-compositor/src/ssd_input.rs:498-514,700-715`, `crates/kylver-ssd/src/hit_test.rs:805`
- **Tasks:**
  1. **Wire Real Maximize / Unmaximize End-to-End:**
     - `state.rs:4868-4874`: in `XdgShellHandler::maximize_request` and `unmaximize_request`, resolve `id` from `self.surface_to_window` and dispatch `Action::SetMaximized { id, maximized: true / false }` (always sending a configure even if state didn't change so XDG shell's `maximize_request` contract is satisfied).
     - `state.rs:2452-2502`: in `Effect::ConfigureWindow { id, size, activated, tiled, fullscreen, maximized }`:
       - For `ManagedWindow::Wayland(toplevel)`: set/unset `xdg_toplevel::State::Maximized` on `pending.states` (note: when `maximized && !fullscreen`, unset `Tiled*` edges if floating or keep them consistent with `kylver-ssd`, and apply `SsdInsets` so the titlebar remains visible above maximized floating windows while border resize handles are suppressed by `kylver-ssd`'s existing `is_maximized` logic!).
       - For `ManagedWindow::X11(x11)`: call `let _ = x11.set_maximized(maximized);` alongside `set_fullscreen` and `set_activated`.
     - `xwayland.rs:402-410`: update `XwmHandler::maximize_request` / `unmaximize_request` to dispatch `Action::SetMaximized { id, maximized: true / false }` instead of only mutating `X11Surface` outside `kylver-core`.
     - `ssd_input.rs:498-514`: update `SsdHitZone::ButtonMaximize` to toggle `Action::SetMaximized { id: window_id, maximized: !currently_maximized }` (instead of `Action::SetFullscreen`), updating the existing `ssd_input.rs` unit test to assert `SetMaximized`.
  2. **Implement `xdg_dialog_v1` (Modal Dialogs):**
     - Add `xdg_dialog_state: XdgDialogState::new::<Self>(&display_handle)` on `KylverState`, implement `XdgDialogHandler`, and call `delegate_xdg_dialog!(KylverState);`.
     - Track `modal_windows: HashSet<WindowId>` and resolve parent window via `toplevel.parent().and_then(|p| self.surface_to_window.get(&p.id()).copied())`.
     - On `XdgDialogHandler::modal_changed(&mut self, toplevel, is_modal)`:
       - When `is_modal == true`: record `id` in `modal_windows`, auto-float `id` centered over its parent window's visual rect (clamped to output usable bounds), focus `id`, and mark `needs_redraw = true` so `backend/scene.rs` raises `id` directly above its parent and draws a subtle modal dim scrim over the parent rect (`opacity: 0.25` when `parent` exists).
       - Focus constraint: in pointer click / `FocusWindow` handling, if a user attempts to focus a parent window `P` that has an active mapped modal child `M` on the same workspace, redirect focus to `M` (and optionally trigger a subtle visual bell pulse on `M`).
       - On `toplevel_destroyed` / `is_modal == false`: remove from `modal_windows`, clear parent dim, and restore focus to the parent window `P` if it is still mapped.
  3. **Implement `xdg_system_bell_v1`:**
     - Add `xdg_system_bell_state: XdgSystemBellState::new::<Self>(&display_handle)` on `KylverState`, implement `XdgSystemBellHandler`, and call `delegate_xdg_system_bell!(KylverState);`.
     - In `ring(&mut self, surface: Option<WlSurface>)`:
       - Rate-limit per client/global (`BELL_MIN_INTERVAL = Duration::from_millis(150)`) to prevent bell storms from misbehaving apps.
       - If `surface` maps to a non-focused managed window `id`, dispatch `Action::SetUrgent { id, urgent: true }`.
       - Emit a visual bell pulse timestamp on `KylverState` (consumed by `kylver-ssd` / scene flash if visual bell is enabled) and relay a `bell` notification event to `kylver-shell` (via `kylver_shell_v1` state/event hook or `DbusBridge` signal) so `kylver-shell` / audio service can trigger a system bell sound when configured.
  4. **Implement `ext_foreign_toplevel_list_v1` (`crates/kylver-compositor/src/foreign_toplevel.rs`):**
     - Initialize `foreign_toplevel_list: ForeignToplevelListState::new_with_filter::<Self>(&display_handle, |client| can_view_privileged_desktop(client))` and invoke `delegate_foreign_toplevel_list!(KylverState);`.
     - Maintain `foreign_toplevel_handles: HashMap<WindowId, ForeignToplevelHandle>` on `KylverState` (or inside a small `ForeignToplevelRegistry` wrapper in `foreign_toplevel.rs`):
       - On every `WindowAdded` (both Wayland `new_toplevel` and XWayland `register_managed_x11_window`): call `foreign_toplevel_list.new_toplevel::<Self>(title, app_id)`, attach `WindowId` into `handle.user_data().insert_if_missing(|| id)`, and store `handle`.
       - On every `WindowMetadataChanged` (`sync_window_metadata`): call `handle.send_title(&title)`, `handle.send_app_id(&app_id)`, and `handle.send_done()`.
       - On every `WindowRemoved` (`toplevel_destroyed`, `remove_x11_window`, XWayland disconnect): remove handle from map and call `foreign_toplevel_list.remove_toplevel(&handle)` (which sends `closed` to all bound clients and drops the handle).
     - Provide `pub fn resolve_foreign_toplevel_window_id(resource: &ExtForeignToplevelHandleV1) -> Option<WindowId>` using `ForeignToplevelHandle::from_resource(resource)?.user_data().get::<WindowId>().copied()` — directly consumed by `WP-05-6` (`ext_foreign_toplevel_image_capture_source_manager_v1`)!
- **Done criteria:** Unit & headless Wayland tests verify: (a) `xdg_toplevel::set_maximized` / `unset_maximized` updates `kylver-core`, sends `xdg_toplevel::State::Maximized`, and restores `pre_maximize_floating_rect`, (b) `SsdHitZone::ButtonMaximize` toggles maximize rather than fullscreen, (c) `xdg_dialog_v1` modal child floats above parent and intercepts parent focus clicks, (d) `xdg_system_bell_v1` rate-limits and marks background window urgent, and (e) `ext_foreign_toplevel_list_v1` emits `toplevel`/`title`/`app_id`/`done`/`closed` for both Wayland and X11 windows and resolves `WindowId` via `user_data()`.

#### `WP-05-4`: Gaming & Media Presentation Protocols (`wp_presentation_time`, `wp_tearing_control_v1`, `wp_content_type_v1`)
- **Owns:** `crates/kylver-compositor/src/presentation.rs` (new), `crates/kylver-gpu/src/direct_scanout.rs` (async-flip hint/policy fields), `crates/kylver-compositor/src/monitors.rs` (`tearing` config field), `crates/kylver-compositor/src/backend/{drm.rs,nested.rs}` (VBlank feedback, async flip commit, connector content-type property)
- **Depends on:** `WP-05-0`
- **Reference sources:** `docs/architecture/drm-latency-and-performance-roadmap.md` (§1 & §2), `crates/kylver-compositor/src/backend/drm.rs:1303-1320,1903-2185,3047-3102`, `crates/kylver-compositor/src/ctm.rs:244-360`, `crates/kylver-gpu/src/direct_scanout.rs:78-296`, `crates/kylver-compositor/src/monitors.rs:18-45`
- **Tasks:**
  1. **Implement `wp_presentation_time` (`crates/kylver-compositor/src/presentation.rs` + `drm.rs` / `nested.rs`):**
     - Initialize `presentation_state: PresentationState::new::<Self>(&display_handle, clk_id)` where `clk_id` is `libc::CLOCK_MONOTONIC as u32` (or `rustix::time::ClockId::Monotonic` = `1`) when DRM reports `DriverCapability::MonotonicTimestamp != 0` (and in nested/headless mode), falling back to `CLOCK_REALTIME` (`0`) only if a legacy DRM driver lacks monotonic timestamps. Invoke `delegate_presentation!(KylverState);`.
     - Define `PendingPresentationFeedbacks` helper in `presentation.rs`:
       - Before submitting each DRM or nested frame, walk all visible surfaces (`windows`, popups, subsurfaces, shell panels, rune surfaces) and drain `PresentationFeedbackCachedState` callbacks via `with_states(surface, |states| states.cached_state.get::<PresentationFeedbackCachedState>().current().callbacks.drain(..))`.
       - Store the drained callbacks alongside `was_direct_scanout: bool` and `was_async_flip: bool` inside `drm.rs`'s `PresentedFrame` (the frame queued in `rt.pending_frame`).
       - In `drm.rs:1303`: stop discarding `_meta`! Handle `DrmEvent::VBlank(crtc)` with `meta: Option<EventMetadata>`:
         - Convert `meta.time` (`Time::Monotonic(dur)` or `Time::Realtime(sys)`) to `Duration` (falling back to monotonic clock elapsed if `meta` is `None`), extract `seq = u64::from(meta.map_or(0, |m| m.sequence))`, and compute `refresh = Refresh::fixed(rt.drm_frame_interval)` (or `Refresh::variable(min_interval)` when VRR is enabled).
         - Compute `wp_presentation_feedback::Kind`:
           - Set `Kind::HW_CLOCK | Kind::HW_COMPLETION` when `meta.is_some()`.
           - Set `Kind::VSYNC` when `!was_async_flip`.
           - Set `Kind::ZERO_COPY` when `was_direct_scanout`.
         - Call `cb.presented(&rt.state.output, timestamp, refresh, seq, flags)` for every callback in the promoted frame; also retain the latest VBlank `(timestamp, seq)` on `DrmRuntime` for `WP-05-6`'s `ext_image_copy_capture_frame_v1::presentation_time`.
       - Discard callbacks (`cb.discarded()`) cleanly if a frame is dropped, superseded before presentation, or during `SessionEvent::PauseSession` / `GPU_LOST` teardown.
       - In `nested.rs`, deliver collected feedbacks immediately after `surface_texture.present()` with monotonic clock timestamp and `Kind::empty()`.
  2. **Implement `wp_tearing_control_v1` & Async Page-Flip Path (`presentation.rs`, `direct_scanout.rs`, `monitors.rs`, `drm.rs`):**
     - Implement direct `GlobalDispatch<WpTearingControlManagerV1, ()>` and `Dispatch<WpTearingControlV1, Weak<WlSurface>>` using `wayland_protocols::wp::tearing_control::v1::server`:
       - Enforce protocol error `wp_tearing_control_manager_v1::Error::TearingControlExists` if a second `wp_tearing_control_v1` is created for the same `wl_surface` (tracking attachment flag in `SurfaceData` `data_map`, mirroring Smithay's `ContentTypeSurfaceData`).
       - Store `TearingControlCachedState { hint: PresentationHint }` using Smithay's `Cacheable` trait so `set_presentation_hint(Vsync | Async)` is double-buffered and takes effect atomically on `wl_surface::commit`.
       - Provide `pub fn surface_wants_async_flip(surface: &WlSurface) -> bool`.
     - Extend `SavedMonitorConfig` (`monitors.rs`) with `#[serde(default)] pub tearing: TearingPolicy` (`Off` | `Fullscreen` | `Always`, default `Off`, matching `docs/architecture/drm-latency-and-performance-roadmap.md` §1).
     - Extend `kylver-gpu::direct_scanout`:
       - Add `supports_async_flip: bool` and `tearing_policy: TearingPolicy` to `OutputScanoutCaps`.
       - Add `wants_async_flip: bool` to `ScanoutCandidateSurface`.
       - Add `allow_async_flip: bool` to `DirectScanoutDecision::DirectScanout` (and `MultiPlaneScanoutDecision::DirectScanout`): true iff `caps.supports_async_flip` && (`tearing_policy == Always` || (`tearing_policy == Fullscreen` && `candidate.wants_async_flip`)) && no promoted overlay planes conflict with async flip.
     - Wire async flip in `drm.rs`:
       - At DRM startup, probe `drm_device.get_driver_capability(DriverCapability::AtomicASyncPageFlip)` (and legacy `DriverCapability::ASyncPageFlip`).
       - When `allow_async_flip == true` and `!rt.first_frame && !rt.drm_surface.commit_pending()`, submit the primary-plane flip with `AtomicCommitFlags::NONBLOCK | AtomicCommitFlags::PAGE_FLIP_EVENT | AtomicCommitFlags::PAGE_FLIP_ASYNC` (via `drm::control::Device::atomic_commit` on the primary plane `FB_ID`/`IN_FENCE_FD`, or legacy `ControlDevice::page_flip` with `PageFlipFlags::EVENT | PageFlipFlags::ASYNC`).
       - If the kernel returns an error (`EINVAL`/`EBUSY` — e.g., modifier change or driver restriction), transparently retry with standard synchronized `drm_surface.page_flip(planes, true)` on the same frame and record a debug trace!
  3. **Implement `wp_content_type_v1` & DRM Connector Property Controller (`presentation.rs`, `drm.rs`):**
     - Initialize `content_type_state: ContentTypeState::new::<Self>(&display_handle)` on `KylverState` and invoke `delegate_content_type!(KylverState);`.
     - Provide `pub fn surface_content_type(surface: &WlSurface) -> wp_content_type_v1::Type` reading `ContentTypeSurfaceCachedState`.
     - Implement a safe, zero-`unsafe` `DrmContentTypeController` (modeled directly on `ctm.rs::DrmCtmController`):
       - Probes the active DRM connector's `"content type"` enum property and resolves its kernel enum values for `"No Data"`, `"Graphics"`, `"Photo"`, `"Cinema"`, and `"Game"`.
       - Maps the active fullscreen/focused surface's `wp_content_type_v1::Type`: `None -> "Graphics"` (or `"No Data"`), `Photo -> "Photo"`, `Video -> "Cinema"`, `Game -> "Game"`.
       - Deduplicates unchanged values (zero ioctls on steady frames) and degrades gracefully to a no-op when the connector/driver does not expose `"content type"`.
     - Expose the active fullscreen surface's `ContentType` on `KylverState` / `OutputScanoutCaps` so VRR (`fullscreen_only` auto-enable for `Game`/`Video`) and optional low-latency blur hints can query it cleanly.
- **Done criteria:** Unit tests verify `TearingControlCachedState` double-buffering & duplicate-resource protocol error, `evaluate_direct_scanout` `allow_async_flip` matrix across `Off`/`Fullscreen`/`Always` and overlay conflicts, `DrmContentTypeController` enum mapping & deduplication, and `PresentationFeedbackCallback` delivery/discard lifecycle; nested/headless Wayland tests verify `wp_presentation`, `wp_tearing_control_manager_v1`, and `wp_content_type_manager_v1` wire round-trips.

---

### Wave 2 — Zero-Copy GPU Capture & Modern Screen Capture Protocols (Staged)

#### `WP-05-5`: `kylver-gpu` Zero-Copy DMA-BUF Capture Blit & Multi-Output / DMA-BUF `zwlr_screencopy_v1` Upgrade
- **Owns:** `crates/kylver-gpu/src/capture_readback.rs`, `crates/kylver-gpu/src/dmabuf_bridge.rs`, `crates/kylver-compositor/src/capture.rs`, `crates/kylver-compositor/src/backend/scene.rs` (capture blit entrypoints)
- **Depends on:** `WP-05-1`, `WP-05-2`
- **Reference sources:** `crates/kylver-gpu/src/capture_readback.rs:1-220`, `crates/kylver-gpu/src/client_import.rs`, `crates/kylver-gpu/src/scanout_target.rs`, `crates/kylver-compositor/src/capture.rs:718-865,1163-1201,1416-1649`
- **Tasks:**
  1. **Add Zero-Copy GPU-to-DMA-BUF Capture Blit in `kylver-gpu` (`capture_readback.rs` / `dmabuf_bridge.rs`):**
     - Implement `DmabufCaptureBlitter` on `VulkanHostContext` (`#[expect(unsafe_code, reason = "...")]` quarantined to `kylver-gpu`):
       - Accepts a source composited `wgpu::Texture` + `CaptureCropRect` and a client-supplied destination `ScanoutDmabufDesc` (reusing the validated DMA-BUF plane/modifier import plumbing from `scanout_target.rs` / `client_import.rs` with `RENDER_ATTACHMENT | COPY_DST` usage).
       - Handles both direct `copy_texture_to_texture` (when source and destination formats/modifiers match and no swizzle/alpha-force is needed) and a lightweight WGSL blit pass (`shaders/capture_blit.wgsl`) that crops `CaptureCropRect`, handles `RGBA8`/`BGRA8` swizzle, and forces opaque alpha (`1.0`) on `XRGB`/`XBGR` targets in a single GPU pass — **zero CPU staging buffer or `MAP_READ` stall**.
       - Brackets destination access with `VK_QUEUE_FAMILY_FOREIGN_EXT` acquire/release barriers and waits/exports an explicit release fence before signaling the capture frame ready (ensuring client consumers never read partially written frames).
       - Expose `VulkanHostContext::capture_dmabuf_formats()` returning the list of renderable/copyable `(fourcc, modifier)` pairs (e.g., `ARGB8888`, `XRGB8888`, `ABGR8888`, `XBGR8888` with supported modifiers + `DRM_FORMAT_MOD_LINEAR`), returning empty on `llvmpipe` / software Vulkan so callers fall back cleanly to `wl_shm`.
  2. **Upgrade `zwlr_screencopy_manager_v1` (`crates/kylver-compositor/src/capture.rs:1530-1649`):**
     - Implement `GlobalDispatch::can_view` on `ZwlrScreencopyManagerV1` calling `can_view_privileged_desktop(&client)` (blocking all sandboxed clients).
     - Honor the `output: WlOutput` argument in `CaptureOutput` and `CaptureOutputRegion` (currently ignored via `output: _` at `capture.rs:1561,1566`):
       - Resolve `Output::from_resource(&output)` and record `target_output_name: String` + output dimensions on `ScreencopyFrameSpec` (returning `frame_res.failed()` immediately if the `wl_output` is no longer active; naturally forward-compatible with Component 03's multi-output `OutputRegistry`).
     - Advertise DMA-BUF capture on `zwlr_screencopy_frame_v1` v3+:
       - When the active GPU context supports DMA-BUF capture, emit `frame_res.linux_dmabuf(fourcc, width, height)` (for `DRM_FORMAT_ARGB8888` / `XRGB8888`) alongside `frame_res.buffer(wl_shm::Format::Argb8888, width, height, stride)` before `frame_res.buffer_done()`.
       - In `process_wgpu_captures_inner` (`capture.rs:818-864`): inspect `spec.pending_buffer` with `smithay::wayland::dmabuf::get_dmabuf(&buffer)`:
         - If `Ok(dmabuf)`: fulfill via `DmabufCaptureBlitter` (zero CPU readback!), then emit `flags`, optional `damage`, and `ready(tv_sec_hi, tv_sec_lo, tv_nsec)` using the monotonic/presentation clock.
         - If `Err(_)`: fall back to the existing `AsyncCaptureReadback::read_region_sync` + `write_rgba_to_shm_argb8888` SHM path.
  3. **Fix Screenshot-to-Clipboard (`capture.rs:1163-1201`):**
     - Remove the broken `copy_png_to_wayland_clipboard` `wl-copy` subprocess spawn (which discarded `child.wait()` exit status and always returned `true`).
     - Instead, return the encoded `png_bytes: Option<Vec<u8>>` inside `AsyncCaptureCompletion::ScreenshotSaved` back to `KylverState` on the compositor thread, and call `state.publish_compositor_clipboard(vec![("image/png".to_owned(), png_bytes)])` (`WP-05-1`) before broadcasting `CaptureEventPayload::ScreenshotSaved { copied_to_clipboard, .. }` to `kylver-shell`!
     - Result: zero external `wl-copy` dependency, zero race condition, instant visibility to `wl-paste --watch` / `kylver.clipboard`, and 100% honest `copied_to_clipboard` reporting.
- **Done criteria:** Headless `llvmpipe` tests verify `DmabufCaptureBlitter` format/crop validation and SHM fallback; hardware/DMA-BUF loopback test verifies pixel-exact GPU-to-DMA-BUF blit; `zwlr_screencopy_v1` integration test verifies `can_view` blocks sandboxed clients, honors `wl_output`, and fulfills both `wl_shm` and DMA-BUF buffers; screenshot-to-clipboard test verifies `copied_to_clipboard == true` actually serves exact PNG bytes over `wl_data_device` / `ext-data-control-v1` with zero `wl-copy` binary on `$PATH`.

#### `WP-05-6`: Modern Screen Capture (`ext-image-capture-source-v1` + `ext-image-copy-capture-v1`) & Component 06 Portal Contract
- **Owns:** `crates/kylver-compositor/src/image_capture.rs` (new), `crates/kylver-compositor/src/state.rs` (wiring), `crates/kylver-compositor/src/backend/{drm.rs,nested.rs,scene.rs}` (per-frame capture trigger)
- **Depends on:** `WP-05-3`, `WP-05-4`, `WP-05-5`
- **Reference sources:** `wayland-protocols 0.32.13` `ext::image_capture_source::v1::server` & `ext::image_copy_capture::v1::server`, `crates/kylver-compositor/src/foreign_toplevel.rs` (`WP-05-3`), `crates/kylver-compositor/src/presentation.rs` (`WP-05-4`), `crates/kylver-compositor/src/capture.rs` (`WP-05-5`)
- **Tasks:**
  1. **Implement `ext-image-capture-source-v1` (`crates/kylver-compositor/src/image_capture.rs`):**
     - Advertise two globals gated by `can_view_privileged_desktop`:
       - `ExtOutputImageCaptureSourceManagerV1` (v1): `create_source(source, output)` binds an `ExtImageCaptureSourceV1` with user data `CaptureSourceTarget::Output(output_name)`.
       - `ExtForeignToplevelImageCaptureSourceManagerV1` (v1): `create_source(source, toplevel_handle)` resolves `WindowId` via `resolve_foreign_toplevel_window_id(&toplevel_handle)` (`WP-05-3`) and binds an `ExtImageCaptureSourceV1` with `CaptureSourceTarget::Toplevel(window_id)`.
     - Track live source validity: if the referenced output disconnects or the referenced `WindowId` closes, mark any bound `ext_image_copy_capture_session_v1` as stopped (`session.stopped()`).
  2. **Implement `ext-image-copy-capture-v1` (`crates/kylver-compositor/src/image_capture.rs`):**
     - Advertise `ExtImageCopyCaptureManagerV1` (v1) gated by `can_view_privileged_desktop`.
     - Implement `create_session(session, source, options)`:
       - Validate `source` liveness; if dead, immediately emit `session.stopped()`.
       - Otherwise store `ImageCopySession` (`target`, `paint_cursors: options.contains(Options::PaintCursors)`, `current_size: (u32, u32)`, `dirty: bool`, `active_frame: Option<PendingCopyFrame>`, `stopped: bool`) and immediately send buffer constraints:
         1. `session.buffer_size(w, h)`
         2. `session.shm_format(wl_shm::Format::Argb8888)` + `Xrgb8888` + `Abgr8888`
         3. When GPU DMA-BUF capture is available and `render_node_dev_t` is known: `session.dmabuf_device(dev_t.to_ne_bytes().to_vec())` and `session.dmabuf_format(fourcc, modifiers_bytes)` for each entry in `VulkanHostContext::capture_dmabuf_formats()`.
         4. `session.done()`
     - Implement `create_pointer_cursor_session(session, source, pointer)`:
       - Enforce `ext_image_copy_capture_cursor_session_v1::Error::DuplicateSession` if `get_capture_session` is called more than once.
       - Emit `enter`, `leave`, `position(x, y)`, and `hotspot(hx, hy)` whenever the pointer moves over the captured output/window or the cursor image changes, and serve cursor RGBA frames via the inner `ext_image_copy_capture_session_v1`.
     - Implement `ExtImageCopyCaptureFrameV1` state machine:
       - Requests: `attach_buffer(buffer)`, `damage_buffer(x, y, w, h)` (validate non-negative width/height else `Error::InvalidBufferDamage`), `capture` (require attached buffer else `Error::NoBuffer`; reject duplicate `capture` with `Error::AlreadyCaptured`), `destroy`.
       - Damage-paced fulfillment: when `capture` is requested, if the source has damaged since the client's previous frame (or this is the first frame on the session), fulfill on the next render pass; otherwise park the frame until the target output/window commits damage (avoiding 1000 fps busy-loops!).
       - Resize handling: if the output or captured toplevel resized since the last `buffer_size` event, emit fresh `buffer_size(new_w, new_h)` + `done()` on the session and fail the mismatched frame with `FailureReason::BufferConstraints`.
       - Fulfillment (`process_image_copy_captures` invoked from `drm.rs`, `nested.rs`, and `headless.rs`):
         - For `CaptureSourceTarget::Output(_)`: reuse the rendered output texture directly when `exclude_capture_ui` & cursor flags match (zero re-render!), else render via `StageBSceneHost` with `exclude_capture_ui: true`.
         - For `CaptureSourceTarget::Toplevel(win_id)`: render isolated single-window scene via `StageBRenderOptions { only_window: Some(win_id), include_cursor: paint_cursors, exclude_capture_ui: true, target_source_key: None }` so sharing a single window never leaks overlapping windows, notifications, or shell panels!
         - Dispatch buffer fill via `DmabufCaptureBlitter` (`WP-05-5`) if `get_dmabuf(&buffer).is_ok()`, else `AsyncCaptureReadback` + `write_rgba_to_shm_argb8888`.
         - Emit `frame.transform(wl_output::Transform::Normal)`, `frame.damage(0, 0, w, h)`, `frame.presentation_time(tv_sec_hi, tv_sec_lo, tv_nsec)` (using the real DRM VBlank timestamp from `WP-05-4` when available), and `frame.ready()`.
         - Ensure active `ext-image-copy-capture-v1` sessions set `OverlayBlockerKind::CaptureInProgress` (or capture directly from the scanned-out DMA-BUF when Direct Scanout is active, falling back cleanly when compositing is required) so fullscreen games can be shared reliably without black frames!
  3. **Document & Lock Component 06 Portal Integration Contract:**
     - Export clean helper methods on `KylverState` (`has_active_image_copy_captures(&self) -> bool`, `image_copy_session_count(&self) -> usize`) so Component 06's PipeWire ScreenCast portal (`kylver-portal`) can stream both outputs and windows over standard Wayland `ext-image-copy-capture-v1` + `ext-foreign-toplevel-list-v1` with zero private protocol hacks, and `kylver-shell`'s status bar (`kylver.indicators`) can display an active screen-sharing indicator.
- **Done criteria:** Automated Wayland wire tests cover: (a) output capture via `ext-output-image-capture-source-manager-v1` + `ext-image-copy-capture-v1` (`wl_shm` + DMA-BUF when GPU supports it), (b) single-window isolated capture via `ext-foreign-toplevel-image-capture-source-manager-v1` verifying a sibling window and shell panel do NOT bleed into the captured pixels, (c) resize emitting `FailureReason::BufferConstraints` + updated `buffer_size` + `done`, (d) closing the captured window emitting `session.stopped()`, (e) protocol errors (`no_buffer`, `already_captured`, `invalid_buffer_damage`, `duplicate_session`), and (f) sandboxed client denied access via `can_view`.

---

### Wave 3 — End-to-End Integration, Security Audit & Verification Gate

#### `WP-05-7`: Integration Test Suites, Security Regression Matrix & Full Workspace Verification
- **Owns:** `crates/kylver-compositor/tests/data_control_and_clipboard.rs` (new), `crates/kylver-compositor/tests/security_and_isolation.rs` (new), `crates/kylver-compositor/tests/desktop_and_gaming_protocols.rs` (new), `crates/kylver-compositor/tests/image_copy_capture.rs` (new)
- **Depends on:** `WP-05-1`, `WP-05-2`, `WP-05-3`, `WP-05-4`, `WP-05-5`, `WP-05-6`
- **Tasks:**
  1. Author `tests/data_control_and_clipboard.rs`:
     - Verify `ext_data_control_manager_v1` and `zwlr_data_control_manager_v1` receive live offers from a Wayland client and serve bytes over pipes.
     - Verify **client-disconnect persistence**: client A sets `"hello persisted"` -> client A disconnects -> client B pastes `"hello persisted"` from compositor cache.
     - Verify **strict secret non-persistence**: client A sets `"s3cr3t"` with `x-kde-passwordManagerHint` -> client A disconnects -> clipboard is empty, cache holds zero bytes, and data-control watchers receive the hint MIME so `ClipboardHistoryService` skips recording.
     - Verify bounded memory cap (`> 16 MiB` payload is not cached beyond cap and does not OOM or stall the compositor).
     - Verify native screenshot-to-clipboard publishes valid `image/png` bytes directly into the Wayland selection without `wl-copy` installed.
  2. Author `tests/security_and_isolation.rs`:
     - Create a `wp_security_context_v1` sandboxed listener socket (`sandbox_engine = "flatpak"`, `app_id = "org.example.Untrusted"`), connect a Wayland client through it, enumerate `wl_registry`, and assert **zero** of the 7 restricted globals (`kylver_shell_manager_v1`, `wp_security_context_manager_v1`, `ext_data_control_manager_v1`, `zwlr_data_control_manager_v1`, `zwlr_screencopy_manager_v1`, `ext_foreign_toplevel_list_v1`, `ext_image_copy_capture_manager_v1` / `ext_*_image_capture_source_manager_v1`) are advertised, while standard globals (`wl_compositor`, `xdg_wm_base`, `wl_data_device_manager`, `wp_presentation`) remain visible.
     - Test `xdg_activation_v1`: (a) background client without valid recent input serial is rejected, workspace does NOT switch, focus does NOT change, and target window + workspace become `urgent == true`; (b) focusing the window clears `urgent`; (c) valid recent-serial token or compositor external token switches workspace and focuses cleanly; (d) token older than `10 s` is rejected as stale.
     - Test `IpcServer`: verify bound socket mode is strictly `0o600`, private fallback directory mode is `0o700`, symlink at socket path is refused, and same-UID `kylverctl` ping succeeds through `verify_peer_uid`.
  3. Author `tests/desktop_and_gaming_protocols.rs`:
     - `xdg_toplevel` `set_maximized` / `unset_maximized` round-trip (verifying `xdg_toplevel::State::Maximized` configure event, usable-area geometry, and floating geometry restoration).
     - `xdg_dialog_v1` modal child creation, auto-float above parent, focus redirection when parent is clicked, and parent focus restoration on modal destroy.
     - `xdg_system_bell_v1` ring on unfocused window sets `urgent` and rate-limits rapid bursts.
     - `ext_foreign_toplevel_list_v1` tracks create, title/app_id rename, and close events cleanly.
     - `wp_presentation_time`, `wp_tearing_control_v1` (including `tearing_control_exists` protocol error), and `wp_content_type_v1` wire round-trips.
  4. Author `tests/image_copy_capture.rs`:
     - End-to-end `ext-image-capture-source-v1` + `ext-image-copy-capture-v1` on headless/Stage B `llvmpipe` covering output capture, single-window isolated toplevel capture, resize `BufferConstraints` recovery, toplevel close `stopped()`, cursor session events, and upgraded `zwlr_screencopy_v1` `wl_output` resolution.
  5. Run full workspace validation (`mise run check`) and verify zero regressions in existing tests (`headless_wayland.rs`, `stage_b_e2e.rs`, `capture_integration.rs`, `shell_and_ipc.rs`, `two_process_e2e.rs`).
- **Done criteria:** All 4 new integration test binaries + entire workspace test suite pass on headless CI (`llvmpipe`), and `mise run check` is 100% green.

---

## 5. Verification Matrix

### Automated CI & Headless Verification (`mise run check`)

| Verification Target | Automated Test / Command | Pass Criteria |
| --- | --- | --- |
| **Pure Core State Machine** | `cargo test -p kylver-core` | `SetMaximized` / `ToggleMaximize` / `SetUrgent` transitions, floating-rect restoration, focus auto-clearing urgency |
| **IPC Security & Socket Modes** | `cargo test -p kylver-protocol` & `security_and_isolation.rs` | `0o600` socket, `0o700` fallback dir, symlink refusal, `SO_PEERCRED` same-UID check, zero `unsafe` |
| **Data Control & Clipboard Persistence** | `data_control_and_clipboard.rs` & `cargo test -p kylver-services clipboard_history` | Both `ext-data-control-v1` & `zwlr_data_control_v1` work; client-exit persistence works; `x-kde-passwordManagerHint` NEVER cached or persisted; bounded 16 MiB cap enforced; native PNG screenshot clipboard works without `wl-copy` |
| **Sandbox Isolation & Activation** | `security_and_isolation.rs` | Sandboxed client sees 0/7 privileged globals; unvalidated/stale `xdg_activation_v1` tokens never steal focus and set `urgent` |
| **Desktop & Gaming Protocols** | `desktop_and_gaming_protocols.rs` & `cargo test -p kylver-gpu direct_scanout` | Real `Maximized` state, `xdg_dialog_v1` modal stacking/focus, `xdg_system_bell_v1` rate-limit, `ext_foreign_toplevel_list_v1` lifecycle, `wp_presentation_time` feedback, `wp_tearing_control_v1` async-flip gating, `wp_content_type_v1` property mapping |
| **Zero-Copy & Modern Screen Capture** | `image_copy_capture.rs`, `capture_integration.rs`, `stage_b_e2e.rs` | `ext-image-copy-capture-v1` output + isolated window capture, `BufferConstraints` resize recovery, `stopped()` on close, `zwlr_screencopy_v1` output resolution + DMA-BUF path |
| **Workspace Hygiene & Layering** | `mise run check` (`fmt`, `clippy`, `doc`, `test`, `deny`, `typos`, `luau-check`) | Zero warnings, zero `deny.toml` violations, zero `unsafe` outside `kylver-gpu` (and existing `capture.rs` SHM copy) |

### Interactive & Bare-Metal Hardware Validation

- **Nested Dev (`mise run dev`):**
  - Run `wl-paste --watch echo changed` and copy text + images from Firefox/Ghostty/Chromium, then close the source app and verify pasting still works.
  - Copy a password from KeePassXC / Bitwarden (advertising `x-kde-passwordManagerHint`), verify `clipboard-history.json` does **not** record it, close the password manager, and verify the clipboard clears immediately.
  - Run a Flatpak app (via `flatpak run ...` or `xdg-dbus-proxy` / `wp_security_context_v1`) and verify `grim` / `wl-paste` inside the sandbox cannot see `zwlr_screencopy_manager_v1` or `ext_data_control_manager_v1`.
  - Click maximize/unmaximize titlebar buttons and app-requested maximize (GTK4/Firefox/X11) and verify window geometry + `kylver-ssd` state.
- **Bare-Metal TTY (`mise run vt:release`, AMD RADV / Intel ANV / NVIDIA):**
  - Verify `wp_presentation_time` (via `weston-presentation-shm` or `mpv --vo=gpu-next`) reports hardware VBlank timestamps and `ZERO_COPY` during fullscreen Direct Scanout.
  - With `tearing = "fullscreen"` in `monitors.toml`, run an uncapped fullscreen Vulkan game requesting `wp_tearing_control_v1::Async` and verify `DRM_MODE_PAGE_FLIP_ASYNC` engages without stuttering and falls back cleanly when `kylver.osd` opens.
  - Verify `drm_info` / TV HDMI game-mode indicator reflects connector `"content type"` switching to `Game` / `Cinema` on `wp_content_type_v1` clients.
  - Capture an output and a single toplevel window via `ext-image-copy-capture-v1` using DMA-BUF with zero CPU readback overhead.

---

## 6. Key Technical Risks & Mitigations

| Risk | Impact | Mitigation |
| --- | --- | --- |
| **Clipboard persistence snapshot stalls compositor loop or hangs on misbehaving client** | Frame drops or compositor freeze when a client advertises MIME types it never writes to the pipe | Always read snapshot pipes asynchronously off the render thread with `O_NONBLOCK` / `250 ms` hard timeout, `MAX_PERSISTED_MIME_BYTES = 8 MiB`, `MAX_PERSISTED_CLIPBOARD_BYTES = 16 MiB`, and serve persisted pastes via a non-blocking writer thread. |
| **Secret leakage via clipboard persistence race (`x-kde-passwordManagerHint`)** | Password manager secrets retained in RAM after app exit or exposed to clipboard history | Check `offers_sensitive_mime(&mimes)` synchronously inside `SelectionHandler::new_selection` *before* spawning any snapshot reader; zero (`fill(0)`) and drop prior cache entries on any sensitive selection; never snapshot or promote sensitive sources. |
| **Stale `SelectionOrigin` clash between XWayland and compositor persistence** | X11 clipboard clearing compositor cache or infinite Wayland ↔ X11 selection loop | Use explicit `SelectionOrigin::{XWayland(XwmId), CompositorPersisted(u64)}` enum; skip re-snapshotting `CompositorPersisted` selections and only clear X11 selection when `current_data_device_selection_userdata` matches `SelectionOrigin::XWayland(xwm)`. |
| **Kernel rejects `DRM_MODE_PAGE_FLIP_ASYNC` on certain modifiers, drivers, or active overlays** | Frozen or dropped frames in fullscreen games | Probe `DriverCapability::AtomicASyncPageFlip` / `ASyncPageFlip` at startup, require `overlays.is_empty()` for async flips, default `tearing = "off"`, and transparently retry with synchronized VBlank `drm_surface.page_flip` on any `EINVAL`/`EBUSY` error. |
| **DMA-BUF capture blit format/modifier incompatibility (NVIDIA / `llvmpipe`)** | `ext-image-copy-capture-v1` or `zwlr_screencopy_v1` client receives black/corrupted frames | Advertise only driver-verified renderable/copyable `(fourcc, modifier)` pairs from `VulkanHostContext::capture_dmabuf_formats()` (empty on `llvmpipe`), always keep `wl_shm` advertised alongside DMA-BUF, and bracket destination DMA-BUFs with `VK_QUEUE_FAMILY_FOREIGN_EXT` + release fence before emitting `ready()`. |
| **Single-window `ext-image-copy-capture-v1` leaks overlays or triggers Direct Scanout black frames** | Privacy leak (sharing notifications/panels) or black screen-share during fullscreen games | Render toplevel capture sessions with `StageBRenderOptions { only_window: Some(win_id), exclude_capture_ui: true }` and assert `OverlayBlockerKind::CaptureInProgress` while active capture frames are queued (or read directly from the fullscreen client's scanned-out DMA-BUF). |
| **Over-strict `xdg_activation_v1` breaking legitimate launcher/notification focus** | Clicking a notification or launching an app from `kylver-shell` fails to focus the new window | Explicitly trust compositor-minted `create_external_token` tokens (`client_id.is_none()`) and `is_trusted_shell` tokens (`kylver-shell` launcher/notifications), while enforcing recent seat serial + focus checks on untrusted third-party clients and degrading denials gracefully to `urgent`. |
| **Breaking `kylverctl` discovery when `XDG_RUNTIME_DIR` is unset** | `kylverctl` unable to find compositor socket in non-systemd TTY or test environments | Keep both `kylver` (`IpcServer`) and `kylverctl` (`default_socket_path`) sharing the exact same `kylver_protocol::ipc::socket_path_for_display` helper so both sides deterministically resolve `$TMPDIR/kylver-runtime-<uid>/kylver-<display>.sock` when `XDG_RUNTIME_DIR` is absent. |

---

## 7. Global Definition of Done (Every `WP-05-*` Package)

Every work package in this component MUST satisfy:
1. `mise run fmt` (`cargo fmt --all --check`) passes with zero diffs.
2. `mise run clippy` (`cargo clippy --workspace --all-targets --all-features -- -D warnings`) passes with zero warnings.
3. `mise run doc` (`RUSTDOCFLAGS='-D warnings'`) passes with complete rustdoc on all public items.
4. `mise run test` passes all existing and newly added unit + headless Wayland integration tests.
5. `mise run deny` passes with zero layering or advisory violations.
6. `mise run typos` and `mise run luau-check` pass cleanly.
7. Zero new `unsafe` outside strictly quarantined, documented `kylver-gpu` Vulkan DMA-BUF blit code, and zero regressions to Stage B Direct Scanout or the 0 MiB GPU `kylver-shell` invariant.
