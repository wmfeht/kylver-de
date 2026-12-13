# Component 02: Screen Lock (`ext-session-lock-v1` + PAM), Idle Automation & DPMS

> **Component Priority:** P0 — Login Blocker ([Full Login Shell Roadmap](./README.md))
>
> **Scope:** Deliver a cryptographically hygienic, crash-resilient Wayland session lock stack (`ext-session-lock-v1` server in `kylver-compositor` + GPU-free native Linux-PAM Rune locker in `kylver-services` / `kylver-shell-core` / `kylver-shell-ui`), `systemd-logind` `Lock`/`Unlock`/`PrepareForSleep` pre-suspend lock-readiness inhibition, live compositor-to-shell idle automation (`ext-idle-notify-v1` + `zwp_idle_inhibit_manager_v1` + `org.freedesktop.ScreenSaver`), and bare-metal DRM/KMS DPMS power control with lid-switch and hardware power/sleep key handling.
>
> **Style & Security Reference:** [`wmfeht/runeshell`](https://github.com/wmfeht/runeshell) — specifically `runeshell-services/src/pam.rs`, `runeshell-core/src/session_lock.rs`, `startmenu-style/src/look.rs`, and `runeshell-components/src/panel_ui.rs`.

This plan preserves every `kylver-de` workspace invariant: the strict 5-layer `deny.toml` crate DAG, pure Elm transitions in `kylver-core`, Stage B single-pass Vulkan/`wgpu` compositing and Direct Scanout in `kylver-compositor`/`kylver-gpu`, **0 MiB GPU memory** in `kylver-shell` (including the built-in lock screen via `kylver_rune_surface_v1` `memfd` rings), and workspace-wide `unsafe_code = "deny"` with strictly quarantined FFI.

---

## Current State vs. Target State

| Capability | Current State in `kylver-de` | Target State (Component 02 Complete) |
| --- | --- | --- |
| **Compositor Session Lock (`ext-session-lock-v1`)** | Not implemented; no `SessionLockManagerState`, no `FocusTarget::LockSurface`, no scene censoring | Full `ext-session-lock-v1` server (`SessionLockManagerState` + `SessionLockHandler`) + pure `kylver_core::SessionLockPhase`; immediate surface censoring to solid black on lock; exclusive lock-surface input routing; crash-resilient dead-man switch (`LockedCrashed`) that never unlocks without `unlock_and_destroy` |
| **Native Built-in PAM Locker** | No PAM code anywhere in workspace; no locker UI or `--locker` mode | `kylver-services::pam` (`SecretBuffer` zeroized via `zeroize` on backspace/clear/realloc/drop, `PamAuthenticator` + `SystemPamAuthenticator` + `MockPamAuthenticator`, dedicated worker thread); `LockStateMachine` in `kylver-shell-core`; Rune lock screen in `kylver-shell-ui` over `ext-session-lock-v1` + `kylver_rune_surface_v1` (0 MiB GPU in locker) with `wl_shm` fallback |
| **`systemd-logind` Integration** | `DbusBridge` (`crates/kylver-compositor/src/dbus.rs`) connects only to session bus (`org.kylver.Compositor` + `org.freedesktop.portal.Settings`); `loginctl lock-session` and lid/suspend are ignored | System-bus `LogindBridge` subscribing to `org.freedesktop.login1.Session` (`Lock`/`Unlock`) and `org.freedesktop.login1.Manager` (`PrepareForSleep`); holds `delay` sleep inhibitor FD released **only** after `LockedSecure` (compositor `Locked` + first frame committed on every output) or bounded safety deadline; holds `block` lid/power-key inhibitors when configured |
| **Idle Detection & Inhibition** | `IdleStateMachine` and `ScreenSaverInhibitRegistry` in `crates/kylver-services/src/idle.rs` are pure & unit-tested only; no compositor `ext-idle-notify-v1` or `zwp_idle_inhibit_manager_v1`; Settings timeouts do nothing | Compositor implements `ext_idle_notifier_v1` (v2, including `get_input_idle_notification`) and Smithay `IdleInhibitManagerState` with surface-visibility gating; `kylver-shell-core` wires `ext-idle-notify-v1` + `org.freedesktop.ScreenSaver` D-Bus service into `IdleStateMachine` driving dim → DPMS off → lock → optional suspend |
| **DRM DPMS Output Power & Switches** | `backend/drm.rs` has zero DPMS off/on control; `InputEvent::SwitchToggle` is unhandled; `XF86PowerOff`/`XF86Sleep`/`XF86ScreenSaver` unbound; VT return does not reset stuck modifiers | Atomic KMS `ACTIVE=0` (`DrmSurface::clear()`) + legacy connector `"DPMS"` off/on with 0% GPU/CPU wakeups while off and instant 1-frame wake-on-input; exposed over `kylver_shell_v1` v2, `ControlRequest::Dpms`, and `kylverctl dpms`; lid-switch clamshell/suspend policy; VT-switch modifier release & optional `lock_on_vt_return` |
| **IPC, Capture & Keybind Lockdown** | `ipc.rs` and `zwlr_screencopy_manager_v1` (`capture.rs`) accept all requests unconditionally; all workflow keybinds stay live | While locked: workflow keybinds suppressed (allowing only VT switch & opted-in media/brightness keys); `zwlr_screencopy_v1` fails immediately and active recordings stop/blackout; `kylverctl` blocks window/layout/shell/capture mutations with `"session is locked"` |
| **Luau Capability & Settings UI** | `ExtensionCapability` lacks `Lock`; `kylver-settings/src/pages/system.rs` only edits `screensaver_secs` and `lock_secs` | `ExtensionCapability::Lock` + `ServiceDomain::Lock` (`shell.lock.{status,is_locked,lock}`); `shell.toml` `[idle]` + `[lock]` extended with `dpms_secs`, `suspend_secs`, `dim_percent`, `lock_on_sleep`, `lock_on_vt_return`, `allow_media_keys`, `lid_close_action`, `power_button_action` wired into Settings |

---

## Locked Architectural Decisions

1. **Compositor Is the Sole Security Enforcement Boundary (`ext-session-lock-v1`):**
   - Lock security **never** depends on the locker client behaving cleanly. The moment `SessionLockHandler::lock` confirms a lock (or `Action::LockSession` transitions `kylver_core::SessionLockPhase` into `Locking`/`Locked`), `kylver-compositor` enforces all six security invariants in-process:
     1. **Immediate Visual Censoring:** `StageBSceneHost` suppresses wallpaper, all Wayland/X11 client windows, popups, override-redirect windows, Luau SSD/overview chrome, and all `kylver-shell` panels (`Bar`, `Launcher`, `Panel`, `Modal`, `Hud`, `Notification`). Outputs without a committed lock surface render solid black (`[0.0, 0.0, 0.0, 1.0]`). Fullscreen Direct Scanout (`evaluate_direct_scanout`) is forced to `Composite` whenever locked so a pre-lock client framebuffer can never remain scanned out.
     2. **Exclusive Input Routing:** `FocusTarget::LockSurface(WlSurface)` supersedes all windows, popups, and `kylver_shell_v1` `Exclusive` panels. On lock entry, active `ActiveGrab`s, `PopupManager` grabs, DnD sessions (`cancel_dnd`), pointer constraints (`deactivate_pointer_constraint`), overview mode, and `wl_data_device` / primary selection focus are immediately cleared.
     3. **Keybind Suppression:** `KylverState::handle_key_event` skips `overview_key_outcome` and `workflow_registry.dispatch_key` while locked. Only `Ctrl+Alt+F1..F12` VT switching (when `allow_vt_switch_while_locked` is enabled), DPMS wake, and explicitly opted-in `XF86Audio*`/`XF86MonBrightness*` hardware keys execute while locked.
     4. **IPC & Capture Lockdown:** `ipc.rs` rejects all mutating/introspecting `ControlRequest`s except `Ping`, redacted `Status`, `Lock { Status | Lock }`, and `Dpms { Status | On | Off | Toggle }`. `capture.rs` fails all `zwlr_screencopy_v1` requests immediately with `zwlr_screencopy_frame_v1::failed` and stops/blocks screenshots and recordings.
     5. **Crash-Resilient Dead-Man Switch:** If the active `ExtSessionLockV1` client disconnects without issuing `unlock_and_destroy`, `KylverState` transitions to `SessionLockPhase::LockedCrashed` — **never** `Unlocked`. All outputs revert to solid black, input remains blocked, and `LockerSupervisor` automatically respawns the built-in locker (`kylver-shell --locker`) with bounded backoff (`200 ms → 500 ms → 1 s → 2 s`, then `3 s` steady retry). Only `ext_session_lock_v1::unlock_and_destroy` (or an explicit privileged `org.freedesktop.login1.Session::Unlock` signal from `loginctl unlock-session`) transitions back to `Unlocked`.
     6. **VT-Switch Hygiene:** `SessionEvent::PauseSession` / `ActivateSession` clears all depressed keys and resets `KylverState::modifiers` + XKB modifier state so `Ctrl+Alt` never leaks or sticks on VT return; optional `lock_on_vt_return` locks immediately upon `ActivateSession`.

2. **Isolated Dedicated Wayland Connection & GPU-Free Rune Rendering for the Built-in Locker:**
   - The built-in PAM locker runs as a dedicated process mode (`kylver-shell --locker`) spawned either by `kylver` (`LockerSupervisor` on `LockSession`, `logind::Lock`, `PrepareForSleep`, or `LockedCrashed` recovery) or invoked directly by `kylver-shell`'s idle daemon / `kylverctl lock`.
   - Each lock session opens a **fresh, isolated `wayland_client::Connection`** (matching RuneShell's `NativeSessionLocker` isolation). This avoids Smithay 0.7's `SessionLockManagerState::locked_outputs` per-`WlOutput` resource collision when re-locking after a crash (a fresh client receives fresh `WlOutput` resources with distinct `ClientId`s), and ensures a crash in the desktop bar/extensions process cannot unlock or destabilize the lock screen.
   - **Zero GPU memory in the locker:** Every `ext_session_lock_surface_v1` attaches an unprivileged `kylver_rune_surface_v1` double-buffered `memfd` Rune ring (`FontSmoothing::Off`, `kylver-kit` + `kylver-shell-ui::LockScreenView`) to its `wl_surface`, committing `kylver_rune_surface_v1.commit_frame(...)` at the exact `(width, height)` received from `ext_session_lock_surface_v1::configure`, followed by `ack_configure(serial)` + `wl_surface.commit()`. (Smithay 0.7's `SessionLockState` pre-commit hook only validates `wl_buffer` dimensions when `SurfaceAttributes::buffer` is `Some`; omitting a `wl_buffer` when a valid `kylver_rune_surface_v1` ring is attached lets `StageBSceneHost` render the lock UI directly through `MemfdPanelHost` `InternalTexture` on the compositor's shared `VkDevice`!)
   - **Standard ecosystem interoperability:** Third-party `ext-session-lock-v1` lockers (`swaylock`, `waylock`, `gtklock`, `hyprlock`) using `wl_shm` or DMA-BUF buffers work identically on the same `SessionLockManagerState` and `StageBSceneHost` lock-surface pass, and `kylver-shell --locker` retains a `wl_shm` fallback if `kylver_rune_surface_manager_v1` is absent.

3. **Backend-Agnostic `ext-idle-notify-v1` (v2) + Smithay `IdleInhibitManagerState`:**
   - In Smithay 0.7.0, `smithay::wayland::idle_notify::IdleNotifierState<D>` requires a `calloop::LoopHandle<'static, D>` matching the outer event loop data type (`DrmRuntime` in `drm.rs`, none in `winit`-driven `nested.rs`, none in `headless.rs`).
   - Rather than coupling `KylverState` to a single backend's event loop, `crates/kylver-compositor/src/idle.rs` implements `ext_idle_notifier_v1` (v2, including `get_input_idle_notification` which ignores inhibitors per protocol spec) directly against `wayland_protocols::ext::idle_notify::v1::server` using monotonic `Instant` deadlines driven by `KylverState::poll_idle_notifications(now)` and `KylverState::next_idle_deadline()`, paired with Smithay's `IdleInhibitManagerState` + `IdleInhibitHandler` + `delegate_idle_inhibit!(KylverState)`.
   - This guarantees identical behavior across DRM, Nested, and Headless backends and 100% deterministic virtual-clock unit testing without real sleeps.

4. **Pre-Suspend Lock Guarantee (`PrepareForSleep` Delay Inhibitor + `LockedSecure` Gate):**
   - `LogindBridge` acquires `org.freedesktop.login1.Manager.Inhibit("sleep", "kylver", "Lock screen before system suspend", "delay")` on startup and re-acquires it immediately on every `PrepareForSleep(false)` wake.
   - When `PrepareForSleep(true)` arrives (and `lock_on_sleep == true`): the compositor triggers lock, waits until **every connected output** has both `ext_session_lock_v1::Locked` confirmed AND at least one lock-surface frame committed and queued to scanout (`LockReadinessGate::is_secure()`), and **only then** drops the inhibitor `OwnedFd`.
   - A hard `4.0 s` safety timeout (strictly below systemd-logind's default `InhibitDelayMaxSec=5s`) guarantees the system never stalls suspend if a broken locker fails to commit, while the compositor still remains censored solid black (`Locked`/`LockedCrashed`).

5. **Safe Zeroization & Quarantined `unsafe` (`deny.toml` + Workspace Lints):**
   - `SecretBuffer` uses `zeroize::Zeroize` (`zeroize 1.9.2`, already in `Cargo.lock`, MIT/Apache-2.0) for volatile zeroing with compiler barrier on `pop_char`, `clear`, manual reallocation growth, and `Drop` — requiring **zero `unsafe`** for secret memory erasure.
   - All Linux-PAM C FFI (`pam_start`, `pam_authenticate`, `pam_acct_mgmt`, `pam_end`, `pam_strerror`, `libc::malloc`/`calloc`/`free` inside `pam_conv_callback`) and POSIX `getpwuid_r` are strictly quarantined inside `crates/kylver-services/src/pam.rs` with `#[expect(unsafe_code, reason = "...")]`, single-op `unsafe` blocks (`multiple_unsafe_ops_per_block = "deny"`), and `// SAFETY:` comments.
   - `kylver-compositor`, `kylver-core`, `kylver-shell-core`, `kylver-shell-ui`, and `kylverctl` add **zero** new `unsafe` blocks across the entire component.

6. **Additive Protocol Versioning & Multi-Monitor Readiness (Component 03 Contract):**
   - `kylver_shell_v1` bumps cleanly from `version="1"` to `version="2"` with strictly additive requests (`set_dpms`, `request_lock`) and events (`dpms_changed`, `lock_state_changed`) so existing v1 clients continue binding without breakage.
   - All per-output lock surface tracking (`HashMap<OutputKey, LockSurfaceRecord>`), DPMS power states (`BTreeMap<String, OutputDpmsState>`), and `LockStateMachine::outputs` (`BTreeMap<u32, LockOutputRecord>`) are keyed per output from day one so [Component 03 (Multi-Monitor DRM/KMS)](./03-multi-monitor-scaling-and-color.md) drops in cleanly without refactoring lock or DPMS state.

---

## Parallel Execution Schedule & Dependency DAG

Work packages within the same **Wave** own disjoint crates/modules (or strictly non-overlapping sections of `state.rs`) so they can execute concurrently across git worktrees or agents without merge conflicts.

```mermaid
flowchart TD
    WP0["Wave 02-0: WP-02-0 Core Lock/DPMS Model, Protocol v2, Config Schema & Luau Lock Cap"]

    subgraph Wave1["Wave 02-1 — Services, Compositor Protocols & DRM DPMS (4 Parallel)"]
        WP1["WP-02-1: Native Linux-PAM Service & Zeroizing SecretBuffer"]
        WP2["WP-02-2: ext-session-lock-v1 Server, Censoring, Input & IPC/Capture Lockdown"]
        WP3["WP-02-3: ext-idle-notify-v1, zwp_idle_inhibit_manager_v1 & Shell v2"]
        WP4["WP-02-4: DRM DPMS Power Control, VT Modifier Hygiene & Lid/Power Switches"]
    end

    subgraph Wave2["Wave 02-2 — Logind Inhibitor, Native Locker UI & Live Idle Daemon (3 Parallel)"]
        WP5["WP-02-5: systemd-logind Bridge & PrepareForSleep Lock Readiness Gate"]
        WP6["WP-02-6: Built-in PAM Locker Client (LockStateMachine) & Rune Lock Screen UI"]
        WP7["WP-02-7: Live Idle Pipeline (ext-idle-notify Client, ScreenSaver D-Bus & Dim)"]
    end

    WP8["Wave 02-3: WP-02-8 kylverctl CLI, Settings UI, Crash-Respawn Supervisor & E2E Security Suite"]

    WP0 --> WP1
    WP0 --> WP2
    WP0 --> WP3
    WP0 --> WP4

    WP2 --> WP5
    WP4 --> WP5

    WP1 --> WP6
    WP2 --> WP6

    WP3 --> WP7
    WP4 --> WP7

    WP5 --> WP8
    WP6 --> WP8
    WP7 --> WP8
```

### Workstream Summary

| Workstream | Focus Area | Work Packages |
| --- | --- | --- |
| **WS-Core & Schema** | Pure `kylver-core` lock/DPMS reducer, `kylver_shell_v1` v2, IPC schema, `shell.toml` `[idle]`/`[lock]`, Luau `Lock` cap | `WP-02-0` |
| **WS-PAM & Locker UI** | Zeroizing `SecretBuffer`, Linux-PAM FFI worker, `LockStateMachine`, `kylver-shell --locker`, Rune lock screen UI | `WP-02-1` → `WP-02-6` |
| **WS-Compositor Security** | `ext-session-lock-v1` server, scene censoring, exclusive input focus, IPC & screencopy lockdown, crash-respawn supervisor | `WP-02-2` → `WP-02-5` → `WP-02-8` |
| **WS-Idle Automation** | `ext-idle-notify-v1` + `zwp_idle_inhibit_manager_v1`, `org.freedesktop.ScreenSaver` D-Bus service, dim → DPMS → lock → suspend | `WP-02-3` → `WP-02-7` → `WP-02-8` |
| **WS-DRM DPMS & Hardware** | Atomic `ACTIVE=0` / legacy DPMS off/on, instant wake-on-input, VT modifier reset, lid-switch clamshell/suspend, `XF86*` power keys | `WP-02-4` → `WP-02-5` → `WP-02-8` |

---

## Work Packages (Waves 02-0 – 02-3)

### Wave 02-0 — Protocol, Core Lock Model & Config Foundation (Sequential Gate)

#### `WP-02-0`: Pure Core Lock/DPMS Model, Protocol v2, `shell.toml` Schema & `kylver-luau` `Lock` Capability
- **Owns:**
  - `Cargo.toml` (add `libc` & `zeroize` to `[workspace.dependencies]`)
  - `crates/kylver-shell-core/Cargo.toml` (add `wayland-protocols.workspace = true`)
  - `crates/kylver-core/src/session_lock.rs` (new), `crates/kylver-core/src/lib.rs`
  - `protocols/kylver-shell-v1.xml`, `crates/kylver-protocol/src/{wayland.rs,ipc.rs}`
  - `crates/kylver-services/src/config.rs`
  - `crates/kylver-luau/src/{ext_manifest.rs,host_bridge.rs,ext_api.rs}`, `types/kylver-shell.d.luau`
- **Depends on:** None
- **Reference sources:**
  - `crates/kylver-core/src/lib.rs` (`CompositorState`, `Action`, `Effect`, `reduce_with_layout`)
  - `protocols/kylver-shell-v1.xml` & `crates/kylver-protocol/src/ipc.rs` (`ControlRequest`, `CompositorSnapshot`)
  - `crates/kylver-services/src/config.rs` (`IdleConfig`, `ShellConfig`)
  - `crates/kylver-luau/src/{ext_manifest.rs,host_bridge.rs,ext_api.rs}` (`ExtensionCapability`, `ServiceDomain`)
- **Tasks:**
  1. **Workspace dependency wiring (`Cargo.toml`, `crates/kylver-shell-core/Cargo.toml`):**
     - Expose `libc = "0.2"` and `zeroize = "1.9"` in root `[workspace.dependencies]` (both already resolved in `Cargo.lock` with MIT/Apache-2.0 licenses).
     - Add `wayland-protocols.workspace = true` to `crates/kylver-shell-core/Cargo.toml` so `kylver-shell-core` can bind `ext-session-lock-v1` and `ext-idle-notify-v1` client protocols.
  2. **Pure lock & DPMS model in `kylver-core` (`crates/kylver-core/src/session_lock.rs`, `lib.rs`):**
     - Define `SessionLockPhase`:
       ```rust
       #[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
       pub enum SessionLockPhase {
           #[default]
           Unlocked,
           /// Lock requested (built-in locker spawning or external client locking); scene is already censored.
           Locking,
           /// Compositor has confirmed `ext_session_lock_v1::Locked` and active locker owns lock surfaces.
           Locked,
           /// Owning locker died without `unlock_and_destroy`; scene stays censored black while supervisor respawns.
           LockedCrashed,
       }
       ```
     - Define `DpmsMode { On, Off, Toggle }` and `LidCloseAction { LockAndSuspend, DisableInternalPanel, LockOnly, Ignore }` and `PowerButtonAction { ShowPowerMenu, Suspend, Lock, Shutdown, Ignore }`.
     - Add `session_lock: SessionLockPhase` and `dpms_on: bool` (default `true`) to `CompositorState` with pure accessors `is_locked(&self) -> bool` (`!matches!(self.session_lock, SessionLockPhase::Unlocked)`), `session_lock_phase(&self) -> SessionLockPhase`, and `is_dpms_on(&self) -> bool`.
     - Add `Action` variants:
       - `Action::LockSession` (transitions `Unlocked -> Locking`, closes active overview, clears `active_grab`, emits `Effect::LockSession` + `Effect::SetKeyboardFocus { id: None }`)
       - `Action::SessionLockConfirmed` (`Locking | LockedCrashed -> Locked`)
       - `Action::SessionLockCrashed` (`Locking | Locked -> LockedCrashed`, emits `Effect::RespawnBuiltInLocker`)
       - `Action::SessionUnlocked` (`Locking | Locked | LockedCrashed -> Unlocked`, restores `SetKeyboardFocus` to previously focused window on active workspace)
       - `Action::SetDpms(DpmsMode)` (updates `dpms_on`, emits `Effect::ApplyDpms { powered: bool }`)
     - Enforce reducer invariant: while `state.is_locked()`, mutating workspace/window-focus/grab/overview actions (`SwitchWorkspace`, `ToggleOverview`, `BeginMoveGrab`, `BeginResizeGrab`, `ToggleLauncher`, `OpenSettings`, `OpenWallpaperPicker`, `OpenCaptureOverlay`, `ToggleScreenRecording`) are no-ops emitting zero effects.
  3. **Extend `kylver_shell_v1` to version `2` (`protocols/kylver-shell-v1.xml`, `crates/kylver-protocol/src/wayland.rs`):**
     - Bump `<interface name="kylver_shell_manager_v1" version="2">`.
     - Add enum `dpms_mode` (`off = 0`, `on = 1`, `toggle = 2`).
     - Add requests on `kylver_shell_manager_v1` (`since="2"`):
       - `set_dpms(mode: uint [enum="dpms_mode"], output_name: string)` (empty `output_name` targets all outputs).
       - `request_lock()` (requests compositor-supervised session lock).
     - Add events on `kylver_shell_manager_v1` (`since="2"`):
       - `dpms_changed(output_name: string, powered: uint)`
       - `lock_state_changed(locked: uint, secure: uint)`
     - Keep `kylver_shell_panel_v1` unchanged at version `1` and ensure `GlobalDispatch` advertises `version = 2` so v1 clients remain 100% compatible.
  4. **Extend IPC schema (`crates/kylver-protocol/src/ipc.rs`):**
     - Add `LockAction { Lock, Status, Wake }` and `DpmsAction { On, Off, Toggle, Status }`.
     - Add `ControlRequest::Lock { action: LockAction }` and `ControlRequest::Dpms { action: DpmsAction, output: Option<String> }`.
     - Add `#[serde(default)] pub locked: bool` and `#[serde(default = "default_true")] pub dpms_on: bool` fields to `CompositorSnapshot` (backward-compatible with existing snapshots).
  5. **Extend `shell.toml` `[idle]` & add `[lock]` config (`crates/kylver-services/src/config.rs`):**
     - Extend `IdleConfig` with backward-compatible defaults:
       - `screensaver_secs: u64` (alias `dim_secs`, default `150`, `0` = disabled)
       - `dim_percent: u32` (default `20`, clamped `1..=100`)
       - `dpms_secs: u64` (default `300`, `0` = disabled)
       - `lock_secs: u64` (default `300`, `0` = disabled)
       - `suspend_secs: u64` (default `0` disabled, `0..=86400`)
       - `suspend_on_battery_only: bool` (default `true`)
     - Add `LockConfig` (`[lock]` table in `ShellConfig`):
       - `pam_service: Option<String>` (default `None` → auto-resolve `kylver-lock` → `login`)
       - `lock_on_sleep: bool` (default `true`)
       - `lock_on_vt_return: bool` (default `false`)
       - `allow_media_keys: bool` (default `true`)
       - `allow_vt_switch_while_locked: bool` (default `true`)
       - `show_media_widget: bool` (default `true`)
       - `show_power_pills: bool` (default `true`)
       - `lid_close_action: LidCloseAction` (default `LockAndSuspend`, switches to `DisableInternalPanel` when docked with external monitor unless overridden)
       - `power_button_action: PowerButtonAction` (default `ShowPowerMenu`)
  6. **Add `Lock` capability to `kylver-luau` (`ext_manifest.rs`, `host_bridge.rs`, `ext_api.rs`, `types/kylver-shell.d.luau`):**
     - Add `ExtensionCapability::Lock` (`#[serde(rename = "lock", alias = "Lock")]`, `as_str() => "lock"`) and `ServiceDomain::Lock`.
     - Bind `shell.lock.status()`, `shell.lock.is_locked()`, and `shell.lock.lock()` in `ext_api.rs` gated by `require_cap(ExtensionCapability::Lock, ...)`, and declare strict Luau types in `types/kylver-shell.d.luau`. Never expose password or PAM surfaces to Luau.
- **Done criteria:** `cargo check --workspace --all-targets --all-features`, `cargo deny check`, and `mise run luau-check` pass; unit tests cover `SessionLockPhase` transitions (including crash-stays-locked invariant and blocked actions while locked), `IdleConfig`/`LockConfig` TOML round-trip & clamping, `ControlRequest::{Lock,Dpms}` JSON round-trip, and `ExtensionCapability::Lock` manifest validation.

---

### Wave 02-1 — Services, Compositor Protocols & DRM DPMS (4 Parallel Workstreams)

#### `WP-02-1`: Native Linux-PAM Service & Zeroizing `SecretBuffer` (`kylver-services::pam`)
- **Owns:**
  - `crates/kylver-services/src/pam.rs` (new)
  - `crates/kylver-services/Cargo.toml`
  - `crates/kylver-services/src/lib.rs` (export `pam` module + `LockSnapshot` / `ServiceSlice::Lock` if needed)
  - `data/pam/kylver-lock` (new distro PAM policy template)
- **Depends on:** `WP-02-0`
- **Reference sources:**
  - RuneShell `crates/runeshell-services/src/pam.rs` (entire architecture: `SecretBuffer`, `PamAuthResult`, `PamAuthenticator`, `SystemPamAuthenticator`, `MockPamAuthenticator`, `map_pam_status`, `linux_pam`)
- **Tasks:**
  1. **Add `libc.workspace = true` and `zeroize.workspace = true` to `crates/kylver-services/Cargo.toml`.**
  2. **Implement `SecretBuffer` (100% safe Rust using `zeroize::Zeroize`):**
     - Pre-allocate `INITIAL_SECRET_CAPACITY = 64` bytes to avoid early heap reallocations.
     - `push_char(&mut self, ch: char)`: encode UTF-8 into `[0u8; 4]`; if growth is required, manually allocate `2x` capacity, copy bytes, `self.bytes.zeroize()` before dropping the old backing buffer, and `encoded.zeroize()` immediately.
     - `pop_char(&mut self) -> bool`: walk backward over UTF-8 continuation bytes (`0b10xxxxxx`), `self.bytes[idx..].zeroize()`, then `truncate(idx)`.
     - `clear(&mut self)` & `Drop`: `self.bytes.zeroize(); self.bytes.clear();`.
     - `take_secret(&mut self) -> Self`: `std::mem::take(&mut self.bytes)` (moves ownership without copying plaintext).
     - `Debug`: always prints `"SecretBuffer([REDACTED])"` — never leaks length or bytes into logs.
  3. **Implement PAM service & username resolution:**
     - `DEFAULT_PAM_SERVICE = "kylver-lock"`, `FALLBACK_PAM_SERVICE = "login"`, `DEFAULT_PAM_DIR = "/etc/pam.d"`.
     - `resolve_pam_service_in(pam_dir: &Path, override_name: Option<&str>) -> String`: prefers explicit configured override (if valid filename with no `/`, `\`, `\0`, `.`, `..` and present in `pam_dir`), then `kylver-lock`, then `login`.
     - `current_username() -> Option<String>`: thread-safe `libc::getpwuid_r(libc::geteuid(), ...)` (with `ERANGE` retry up to 64 KiB, quarantined `#[expect(unsafe_code, reason = "...")]` with single-op `unsafe` blocks), falling back to `$USER` and `$LOGNAME`; plus `current_display_name()` (GECOS full name field before first `,`) and `discover_user_avatar(username)` checking `~/.face`, `~/.face.icon`, and `/var/lib/AccountsService/icons/<username>`.
  4. **Implement `PamAuthenticator`, `SystemPamAuthenticator`, `MockPamAuthenticator`, and `PamAuthWorker`:**
     - Port `PamAuthResult` (`Authenticated`, `Denied { message }`, `LockedOut { message }`, `Error(String)`), `map_pam_status` (detecting `PAM_MAXTRIES` and `pam_faillock` banners from `PAM_ERROR_MSG` / `PAM_TEXT_INFO`), and `linux_pam` FFI (`#[link(name = "pam")]` on `target_os = "linux"`).
     - Inside `linux_pam::authenticate`: wrap `pam_conv_callback` in `std::panic::catch_unwind`, allocate response strings with `libc::malloc` (per Linux-PAM ownership contract), zeroize and free partial response arrays on any conversation failure, immediately `conv_data.password.clear()` right after `pam_authenticate` returns (before `pam_acct_mgmt`), and guarantee `pam_end` via RAII `PamHandleGuard`.
     - Implement `PamAuthWorker`: spawns a single dedicated OS thread (`"kylver-pam-worker"`) accepting `(request_id: u64, username: String, password: SecretBuffer)` over a bounded channel and returning `(request_id, PamAuthResult)` (rejecting concurrent in-flight requests so `pam_faildelay` cannot queue pile-ups). Explicitly drops & zeroizes `SecretBuffer` inside the worker immediately after `authenticate()` completes.
     - Author `data/pam/kylver-lock` (`#%PAM-1.0` including `system-local-login` / `system-auth` with documentation comment for Arch/Fedora/Debian packagers).
- **Done criteria:** Zero compiler/clippy warnings (including `multiple_unsafe_ops_per_block = "deny"` and `undocumented_unsafe_blocks = "deny"`); unit tests verify `SecretBuffer` UTF-8 editing/reallocation/redacted `Debug`/clear, PAM service resolution & path-traversal rejection, `map_pam_status` (`PAM_SUCCESS`, `PAM_AUTH_ERR`, `pam_faillock`, `PAM_MAXTRIES`, `PAM_ACCT_EXPIRED`), `MockPamAuthenticator` lockout counting, and `PamAuthWorker` async round-trip with `MockPamAuthenticator`.

#### `WP-02-2`: Compositor `ext-session-lock-v1` Server, Scene Censoring, Input Isolation & IPC/Capture Lockdown
- **Owns:**
  - `crates/kylver-compositor/src/session_lock.rs` (new)
  - `crates/kylver-compositor/src/focus.rs`
  - `crates/kylver-compositor/src/backend/scene.rs` (lock censoring & lock-surface rendering pass)
  - `crates/kylver-compositor/src/capture.rs` (screencopy & capture lock gating)
  - `crates/kylver-compositor/src/ipc.rs` (lock gating & `ControlRequest::{Lock,Dpms}` handlers)
  - `crates/kylver-compositor/src/state.rs` (session-lock state, `SessionLockHandler`, input gating, VT modifier reset sections)
- **Depends on:** `WP-02-0`
- **Reference sources:**
  - `crates/kylver-compositor/src/state.rs` (`sync_shell_keyboard_focus`, `handle_key_event`, `apply_pointer_motion`, `apply_pointer_button`, `surface_under_pointer`)
  - `crates/kylver-compositor/src/focus.rs` (`FocusTarget`)
  - `crates/kylver-compositor/src/backend/scene.rs` (`StageBSceneHost::render_frame_into_view_with_cmds`, `evaluate_direct_scanout`)
  - `crates/kylver-compositor/src/capture.rs` (`ZwlrScreencopyManagerV1` dispatch)
  - `crates/kylver-compositor/src/ipc.rs` (`handle_request`)
- **Tasks:**
  1. **Add `FocusTarget::LockSurface(WlSurface)` (`crates/kylver-compositor/src/focus.rs`):**
     - Implement `IsAlive`, `WaylandFocus`, `KeyboardTarget<KylverState>`, `PointerTarget<KylverState>`, and `TouchTarget<KylverState>` forwarding directly to the underlying `WlSurface`.
  2. **Implement `SessionLockRuntime` & Smithay `SessionLockHandler` (`crates/kylver-compositor/src/session_lock.rs`):**
     - Initialize `SessionLockManagerState::new::<Self, _>(&display_handle, |_client| true)` (or optional policy filter when security-context sandboxes land in Component 05) and wire `delegate_session_lock!(KylverState)`.
     - Track active lock session:
       ```rust
       pub struct ActiveLockSession {
           pub lock_resource: ExtSessionLockV1,
           pub client_id: ClientId,
           pub confirmed: bool,
           /// Per-output lock surface keyed by output name (ready for Component 03 multi-monitor).
           pub surfaces: HashMap<String, LockSurfaceEntry>,
       }

       pub struct LockSurfaceEntry {
           pub lock_surface: LockSurface,
           pub output_name: String,
           pub configured_size: (u32, u32),
           pub committed_frame: bool,
       }
       ```
     - Implement `SessionLockHandler`:
       - `lock(&mut self, confirmation: SessionLocker)`:
         - If `SessionLockPhase::Locked` already has a live owning client (`active.lock_resource.is_alive()`), **reject** the competing lock by dropping `confirmation` (Smithay automatically sends `ext_session_lock_v1::finished`).
         - Otherwise (from `Unlocked`, `Locking`, or `LockedCrashed` recovery): cancel active grabs/popups/DnD/pointer constraints/overview, clear `wl_data_device` & primary selection focus, store `ActiveLockSession`, call `confirmation.lock()` (which sends `ext_session_lock_v1::locked`), dispatch `Action::SessionLockConfirmed`, notify `LockReadinessGate`, and mark `needs_redraw = true`.
       - `new_surface(&mut self, surface: LockSurface, output: WlOutput)`:
         - Resolve output logical size, send `surface.with_pending_state(|s| s.size = Some((w, h).into())); surface.send_configure();`, insert `LockSurfaceEntry { committed_frame: false, .. }`, and immediately focus `FocusTarget::LockSurface(surface.wl_surface().clone())` if no lock surface currently holds keyboard focus.
       - `unlock(&mut self)`:
         - Clear `ActiveLockSession`, dispatch `Action::SessionUnlocked`, restore seat focus (`sync_shell_keyboard_focus` + `refresh_pointer_focus`), emit `kylver_shell_manager_v1::lock_state_changed(0, 0)`, and mark `needs_redraw = true`.
     - **Commit readiness detection:** On `CompositorHandler::commit` AND `kylver_rune_surface_v1::CommitFrame`, if `surface` matches a `LockSurfaceEntry` AND either (a) a valid `wl_buffer` is attached or (b) a `kylver_rune_surface_v1` frame with matching `(logical_width, logical_height) == configured_size` was committed, set `entry.committed_frame = true` and check `is_secure()` (`confirmed && !connected_outputs.is_empty() && all outputs have committed_frame`).
     - **Dead-man crash detection:** In `KylverState::poll_session_lock()` (invoked every loop turn and on `ClientData::disconnected`), if `SessionLockPhase::Locked` and `!active.lock_resource.is_alive()`: clear dead `ActiveLockSession`, dispatch `Action::SessionLockCrashed`, emit `lock_state_changed(1, 0)`, force `keyboard.set_focus(self, None, serial)` and `pointer.motion` off any surface, and set `needs_redraw = true`. **Never** transition to `Unlocked`.
  3. **Strict Scene Censoring (`crates/kylver-compositor/src/backend/scene.rs`):**
     - In `StageBSceneHost::evaluate_direct_scanout` (and multi-plane scanout in `drm.rs`): if `state.core.is_locked()`, return `DirectScanoutDecision::Composite { reason: DirectScanoutFallbackReason::SessionLocked }` immediately.
     - In `StageBSceneHost::render_frame_into_view_with_cmds`:
       - When `state.core.is_locked()`:
         - Always clear target to opaque black (`[0.0, 0.0, 0.0, 1.0]`).
         - Skip wallpaper upload, client windows, Luau decorations, popups, X11 override-redirect windows, overview HUD, and **all** `kylver_shell_v1` panels.
         - Sync ONLY lock surfaces: if the output's `LockSurfaceEntry` has `committed_frame == true`, render it either via `MemfdPanelHost` (`InternalTexture` when backed by `kylver_rune_surface_v1`) OR via `DmabufImportCache`/`ShmTextureCache` (for standard `wl_shm`/DMA-BUF third-party lockers), plus the cursor if `options.include_cursor`.
         - If no lock surface has committed on this output yet (or `SessionLockPhase::LockedCrashed`), emit only the solid black clear + optional cursor.
  4. **Exclusive Input Routing & Keybind Suppression (`crates/kylver-compositor/src/state.rs`):**
     - `surface_under_pointer`: when `self.core.is_locked()`, return ONLY `Some((FocusTarget::LockSurface(surf), (0.0, 0.0)))` for the active output's committed lock surface (or `None`). Never hit-test windows, SSD, popups, or shell panels.
     - `sync_shell_keyboard_focus`: when `self.core.is_locked()`, enforce keyboard focus exclusively on the active `FocusTarget::LockSurface` (or `None` if none committed/crashed).
     - `handle_key_event`: when `self.core.is_locked()`:
       - Still allow `vt_switch_target` (`Ctrl+Alt+F1..F12`) if `lock_policy.allow_vt_switch_while_locked`.
       - If `lock_policy.allow_media_keys` and keysym is in `{XF86AudioRaiseVolume, XF86AudioLowerVolume, XF86AudioMute, XF86AudioMicMute, XF86AudioPlay, XF86AudioPause, XF86AudioNext, XF86AudioPrev, XF86MonBrightnessUp, XF86MonBrightnessDown}`, dispatch the media/brightness hook without forwarding to background clients.
       - Skip `overview_key_outcome`, `dnd_active`, and `workflow_registry.dispatch_key` completely; return `FilterResult::Forward` so all typing goes strictly to the focused `FocusTarget::LockSurface`.
     - Add `KylverState::reset_keyboard_modifiers(&mut self)` to release all tracked pressed keys and zero `self.modifiers` + XKB depressed modifiers on VT pause/resume.
  5. **IPC & Capture Lockdown (`crates/kylver-compositor/src/ipc.rs`, `capture.rs`):**
     - In `ipc.rs::handle_request`: when `state.core.is_locked()`, immediately reject `SwitchWorkspace`, `Layout*`, `Overview`, `Window*`, `Theme`, `Decoration`, `Wallpaper`, `Monitor`, `Launcher`, `Bar`, `Shell*`, `Settings`, `WorkflowReload`, and `Capture` with `ControlResponse::err("session is locked")`. Allow `Ping`, `Status` (with `window_summaries` redacted to empty and `locked: true`), `Lock { Lock | Status | Wake }`, and `Dpms { Status | On | Off | Toggle }`.
     - Implement `ControlRequest::Lock` and `ControlRequest::Dpms` handlers in `ipc.rs`.
     - In `capture.rs`: on `ZwlrScreencopyManagerV1::{CaptureOutput, CaptureOutputRegion}` while `state.core.is_locked()`, immediately emit `frame.failed()` without enqueuing pixels. On lock entry, immediately abort any pending `screencopy_frames` (emitting `failed()`) and stop any active screen recording (`RecordStop`) so locked credentials can never be recorded.
- **Done criteria:** Headless Wayland & `llvmpipe` pixel integration tests verify: (a) locking immediately turns output pixels solid black (0% client pixels visible) even before any lock surface commits, (b) committing a `wl_shm` OR `kylver_rune_surface_v1` lock surface renders exclusively that surface, (c) keyboard/pointer events never reach underlying windows or shell panels while locked, (d) competing second lock client receives `Finished`, (e) killing the lock client keeps output solid black (`LockedCrashed`) and rejects `ipc.rs` window/capture requests + fails `zwlr_screencopy`, and (f) `unlock_and_destroy` cleanly restores desktop rendering and focus.

#### `WP-02-3`: Compositor `ext-idle-notify-v1` (v2), `zwp_idle_inhibit_manager_v1` & `kylver_shell_v1` v2 Wiring
- **Owns:**
  - `crates/kylver-compositor/src/idle.rs` (new)
  - `crates/kylver-compositor/src/shell_protocol.rs` (v2 `set_dpms`, `request_lock`, `dpms_changed`, `lock_state_changed`)
  - `crates/kylver-compositor/src/state.rs` (idle notifier/inhibitor state, visibility recomputation, input activity hooks)
- **Depends on:** `WP-02-0`
- **Reference sources:**
  - Smithay 0.7.0 `smithay::wayland::idle_inhibit::{IdleInhibitManagerState, IdleInhibitHandler}` & `delegate_idle_inhibit!`
  - `crates/kylver-compositor/src/state.rs` (`handle_input_event`)
  - `crates/kylver-compositor/src/shell_protocol.rs` (`GlobalDispatch<KylverShellManagerV1, ()>`, `Dispatch<KylverShellManagerV1, ()>`)
- **Tasks:**
  1. **Implement `IdleTracker` + `ext_idle_notifier_v1` (v2) (`crates/kylver-compositor/src/idle.rs`):**
     - Expose `ExtIdleNotifierV1` global at `version = 2` (`GlobalDispatch` + `Dispatch` on `KylverState`, mirroring `capture.rs`'s direct `zwlr_screencopy_manager_v1` pattern so it works identically on DRM, Nested, and Headless backends).
     - Handle both `Request::GetIdleNotification { id, timeout, seat }` (`respect_inhibitors = true`) and `Request::GetInputIdleNotification { id, timeout, seat }` (`respect_inhibitors = false`, v2 spec).
     - Per notification, track `{ resource: ExtIdleNotificationV1, timeout: Duration, respect_inhibitors: bool, last_activity: Instant, is_idle: bool }`:
       - `notify_activity(&mut self, now: Instant)`: resets `last_activity = now` for all notifications; for every notification currently `is_idle == true`, sets `is_idle = false` and emits `notification.resumed()`.
       - `set_inhibited(&mut self, inhibited: bool, now: Instant)`: when transitioning `false -> true`, wakes any idled `respect_inhibitors == true` notification (`resumed()`); when transitioning `true -> false`, resets `last_activity = now` so timers measure a full idle period after inhibition ends (avoiding sudden instant lock the moment a video ends!).
       - `poll(&mut self, now: Instant) -> Option<Duration>`: fires `notification.idled()` for any live non-idled notification whose deadline (`last_activity + timeout`) has passed (unless `inhibited && respect_inhibitors`), prunes dead resources, and returns the shortest remaining `Duration` until the next deadline so `drm.rs` and `nested.rs` sleep cleanly with zero busy-polling!
  2. **Implement `zwp_idle_inhibit_manager_v1` (`crates/kylver-compositor/src/idle.rs`, `state.rs`):**
     - Register `IdleInhibitManagerState::new::<Self>(&display_handle)` and `delegate_idle_inhibit!(KylverState)`.
     - Implement `IdleInhibitHandler` tracking `inhibiting_surfaces: HashMap<ObjectId, (WlSurface, usize)>` (reference-counted because one surface can hold multiple `zwp_idle_inhibitor_v1` objects).
     - Implement `KylverState::recompute_idle_inhibition(&mut self, now: Instant)`:
       - Prune dead `WlSurface`s (`!surface.is_alive()`).
       - Evaluate **surface visibility**: a surface actively inhibits idle iff its owning window is on `self.core.active_workspace()` and not `hidden` (e.g., not an inactive tab), OR it is a visible `kylver-shell` panel, OR it is a visible popup/subsurface whose root is visible.
       - Call `self.idle_tracker.set_inhibited(any_visible, now)` whenever the effective boolean changes.
  3. **Wire activity notifications on all input paths (`crates/kylver-compositor/src/state.rs`):**
     - Call `self.notify_user_activity(Instant::now())` at the top of `handle_input_event` for `Keyboard`, `PointerMotion`, `PointerMotionAbsolute`, `PointerButton`, `PointerAxis`, `GestureSwipe*`, `GesturePinch*`, `GestureHold*`, `TouchDown`/`Motion`/`Up`, `TabletTool*`, and `SwitchToggle` (when `Switch::Lid` + `SwitchState::Off`, i.e., lid opened — explicitly NOT on lid close!).
     - Also expose `KylverState::next_idle_deadline(&self, now: Instant) -> Option<Duration>` and `poll_idle_notifications(&mut self, now: Instant)`.
  4. **Wire `kylver_shell_v1` v2 requests/events (`crates/kylver-compositor/src/shell_protocol.rs`):**
     - Advertise `KylverShellManagerV1` at version `2` in `state.rs`.
     - Handle `Request::SetDpms { mode, output_name }` → dispatch `Action::SetDpms(...)` and mark backend DPMS pending.
     - Handle `Request::RequestLock` → dispatch `Action::LockSession`.
     - Add `ShellProtocolState::broadcast_dpms_changed(&mut self, output_name: &str, powered: bool)` and `broadcast_lock_state_changed(&mut self, locked: bool, secure: bool)` (skipping version-2-only events for any manager bound at `version() < 2`).
- **Done criteria:** Pure virtual-clock unit tests verify `IdleTracker` timeout firing, activity reset, inhibitor pause/resume reset (no instant lock after video stop), and `GetInputIdleNotification` ignoring inhibitors; headless Wayland integration test binds `ext_idle_notifier_v1` + `zwp_idle_inhibit_manager_v1` and verifies that moving an inhibiting window to an inactive workspace un-inhibits idle while switching back re-inhibits it.

#### `WP-02-4`: DRM DPMS Output Power Control, VT-Switch Modifier Hygiene & Lid/Power Switches
- **Owns:**
  - `crates/kylver-compositor/src/dpms.rs` (new)
  - `crates/kylver-compositor/src/backend/drm.rs`
  - `crates/kylver-compositor/src/backend/nested.rs`
  - `workflows/keybinds/keybinds.luau`
- **Depends on:** `WP-02-0`
- **Reference sources:**
  - `crates/kylver-compositor/src/backend/drm.rs` (`DrmRuntime`, `SessionEvent::PauseSession`, `SessionEvent::ActivateSession`, `handle_drm_input`, `render_drm_frame`, `queue_composited_planes`)
  - `crates/kylver-compositor/src/ctm.rs` (pattern for safe DRM property lookup via `smithay::reexports::drm::control::Device`)
  - `workflows/keybinds/keybinds.luau`
- **Tasks:**
  1. **Pure DPMS state machine & DRM property helper (`crates/kylver-compositor/src/dpms.rs`):**
     - Define `OutputPowerState { On, Off }` and `DpmsController`:
       - Tracks per-connector `OutputPowerState`, `pending_change: Option<OutputPowerState>`, and last transition timestamp.
       - Pure `apply_mode(mode: DpmsMode) -> bool` returning whether a KMS commit is required.
       - Pure `should_wake_on_input(event_kind) -> bool`: returns `true` for keyboard/pointer/touch/tablet/lid-open and `false` for lid-close or power-off key.
       - Safe DRM connector `"DPMS"` property lookup & setter (`DRM_MODE_DPMS_ON = 0`, `DRM_MODE_DPMS_OFF = 3`) using `ControlDevice::get_properties` / `set_property` (100% safe Rust, mirroring `ctm.rs`).
  2. **Integrate DPMS into `crates/kylver-compositor/src/backend/drm.rs`:**
     - **Powering off (`On -> Off`):**
       - Release hardware cursor plane (`rt.hw_cursor.release()`), clear pending/current frames, and issue:
         - **Atomic KMS:** `rt.drm_surface.clear()` (sets CRTC `ACTIVE=0`, detaches planes & connectors via `AtomicCommitFlags::ALLOW_MODESET`) AND best-effort connector `"DPMS"` = `3` for panels whose backlight tracks the DPMS property.
         - **Legacy KMS:** `rt.drm_surface.clear()` + connector `"DPMS"` = `3`.
       - Set `rt.dpms_off = true`, `rt.vblank_pending = false`, broadcast `dpms_changed(output_name, false)`, and flush `frame_done` for `kylver-shell` / `kylver_rune_surface_v1` so clients never deadlock while displays sleep.
     - **Idle while powered off:** Skip `render_drm_frame` completely while `rt.dpms_off` (zero GPU submissions, zero VBlank wakes), still servicing `calloop` timers (`next_idle_deadline()`), IPC, D-Bus, and `libinput`.
     - **Instant wake-on-input (`Off -> On`):**
       - In `handle_drm_input`: if `rt.dpms_off` and `should_wake_on_input(&event)`, immediately set `rt.dpms_off = false`, set connector `"DPMS"` = `0` if legacy, call `rt.drm_surface.reset_state()`, reinitialize `rt.hw_cursor`, set `rt.first_frame = true`, `rt.needs_redraw = true`, broadcast `dpms_changed(output_name, true)`, and schedule immediate frame commit.
       - When waking while locked, consume the very first wake keystroke (so pressing a random key to turn the screen back on does not type a stray character into the password box!) unless the user explicitly pressed a printable character after `dpms_wake_grace` (150 ms) — configurable & well-tested.
     - **VT-switch modifier hygiene (`SessionEvent::PauseSession` & `ActivateSession`):**
       - Call `rt.state.reset_keyboard_modifiers()` on both `PauseSession` and `ActivateSession` so `Ctrl+Alt` never sticks when returning from TTY.
       - If `rt.lock_on_vt_return` is enabled and `!rt.state.core.is_locked()`, dispatch `Action::LockSession` on `ActivateSession` before presenting the first unlocked frame!
     - **Poll idle deadlines in DRM `calloop` wait timeout:** Incorporate `rt.state.next_idle_deadline(Instant::now())` into `wait_timeout` and call `rt.state.poll_idle_notifications(Instant::now())` each iteration.
  3. **Handle `InputEvent::SwitchToggle` & Hardware Power/Sleep/Lock Keys (`drm.rs`, `state.rs`, `workflows/keybinds/keybinds.luau`):**
     - In `handle_drm_input` / `KylverState::handle_input_event`: handle `InputEvent::SwitchToggle { event }`:
       - `Switch::Lid` + `SwitchState::On` (lid closed): evaluate `LidClosePolicy` (`internal_panel_only` vs `external_display_connected` via `is_internal_connector`):
         - Single internal panel + `LockAndSuspend`: emit `LockSession` + request `logind` `Suspend(true)` (which waits on `PrepareForSleep` `LockedSecure` gate before suspending!).
         - External display connected + `DisableInternalPanel` (clamshell mode): power off internal connector via DPMS (`Off`) without suspending.
         - `LockOnly`: emit `LockSession` + DPMS off internal panel.
       - `Switch::Lid` + `SwitchState::Off` (lid opened): wake DPMS (`On`), trigger `notify_user_activity`, and send lock-wake repaint if locked.
     - Bind `XF86ScreenSaver` and `Mod+Escape` (default overridable in `keybinds.toml`) to `kylver.action.lock_session()` in `workflows/keybinds/keybinds.luau`; route `XF86Sleep` / `XF86Suspend` and `XF86PowerOff` through `KylverState` hardware power policy.
  4. **Nested backend parity (`crates/kylver-compositor/src/backend/nested.rs`):**
     - Simulate DPMS off by rendering solid black and pausing scene redraws until wake-on-input; poll `state.poll_idle_notifications(Instant::now())` and wake `winit` via `ControlFlow::WaitUntil(next_idle_deadline)` so full idle → DPMS → lock flows are testable in `mise run dev`.
- **Done criteria:** Zero `unsafe` in `dpms.rs` / `drm.rs`; unit tests verify `DpmsController` state transitions, `should_wake_on_input` (lid-close never wakes; key/pointer wakes; first wake keystroke swallowed cleanly when locked), clamshell vs single-panel lid-close decision logic, and VT-switch modifier reset.

---

### Wave 02-2 — Logind Inhibitor, Native Locker UI & Live Idle Daemon (3 Parallel Workstreams)

#### `WP-02-5`: `systemd-logind` Bridge (`Lock`/`Unlock`, `PrepareForSleep` Delay Inhibitor & Lid/Power Inhibitors)
- **Owns:**
  - `crates/kylver-compositor/src/logind.rs` (new)
  - `crates/kylver-compositor/src/dbus.rs` (expose `DbusCommand::{LockSession, UnlockSession, PrepareForSleep, SystemResume}` and shared wake hook)
  - `crates/kylver-compositor/src/lib.rs` (module export)
- **Depends on:** `WP-02-2`, `WP-02-4`
- **Reference sources:**
  - `crates/kylver-compositor/src/dbus.rs` (non-blocking background `tokio` runtime pattern, graceful offline degradation when D-Bus is unavailable)
- **Tasks:**
  1. **Define pure `SleepInhibitCoordinator` (`crates/kylver-compositor/src/logind.rs`):**
     - Encapsulates the pre-suspend lock state machine independently of `zbus` so every edge case is unit-tested offline:
       ```rust
       pub enum SleepInhibitState {
           /// Holding a valid `delay` sleep inhibitor FD; ready for next suspend.
           Armed,
           /// `PrepareForSleep(true)` received; waiting for `LockedSecure` before releasing FD.
           WaitingForLock { deadline: Instant },
           /// Inhibitor FD released; kernel suspend in progress until `PrepareForSleep(false)`.
           Suspended,
           /// System D-Bus / `org.freedesktop.login1` unavailable (CI / container).
           Offline,
       }
       ```
     - Pure transitions:
       - `on_prepare_for_sleep(before_sleep: true, already_secure: bool, lock_on_sleep: bool, now: Instant) -> SleepInhibitAction`:
         - If `!lock_on_sleep` or `already_secure`: return `ReleaseInhibitorNow`.
         - Otherwise: enter `WaitingForLock { deadline: now + Duration::from_secs(4) }` and return `TriggerLockAndWait`.
       - `on_lock_secure_changed(secure: bool)` → if `WaitingForLock` and `secure`: return `ReleaseInhibitorNow` (transition to `Suspended`).
       - `on_deadline_tick(now: Instant)` → if `WaitingForLock { deadline }` and `now >= deadline`: log warning (`"pre-suspend lock readiness timed out; releasing sleep inhibitor while keeping screen censored"`) and return `ReleaseInhibitorNow`.
       - `on_prepare_for_sleep(before_sleep: false)` → transition `Suspended -> Armed`, return `ReacquireInhibitorAndWake`.
  2. **Implement async `LogindBridge` over `zbus::Connection::system()`:**
     - Runs on a lightweight 1-thread background `tokio` task (or shares `DbusBridge`'s `"kylver-dbus"` runtime) with `2 s` connect timeout and silent offline degradation when `/run/dbus/system_bus_socket` is absent.
     - **Session path discovery:**
       1. `org.freedesktop.login1.Manager.GetSessionByPID(std::process::id())`
       2. Fallback: `$XDG_SESSION_ID` → `GetSession(id)`
       3. Fallback: `/org/freedesktop/login1/session/auto`
     - **Subscriptions:**
       - `org.freedesktop.login1.Session` signals `Lock` → send `LogindEvent::Lock` (triggers `Action::LockSession` + wakes main loop) and `Unlock` → send `LogindEvent::Unlock` (admin `loginctl unlock-session` recovery: terminates active `ExtSessionLockV1` with `finished()`, transitions to `SessionLockPhase::Unlocked`).
       - `org.freedesktop.login1.Manager` signal `PrepareForSleep(bool)` → drive `SleepInhibitCoordinator`.
     - **Inhibitor FD lifecycle:**
       - Sleep delay inhibitor: `Inhibit("sleep", "kylver", "Lock screen before system suspend", "delay")` returns `zbus::zvariant::OwnedFd`. Stored in `Option<OwnedFd>` on the async task; dropped **only** upon receiving `ReleaseSleepInhibitor` from the compositor main loop once `KylverState::is_lock_secure()` is `true` (and at least one locked DRM frame has been submitted!) or the 4 s safety deadline fires.
       - Hardware switch block inhibitor (when `lid_close_action != Ignore` or `power_button_action != Ignore`): `Inhibit("handle-lid-switch:handle-power-key", "kylver", "Compositor manages lid switch and power button", "block")` prevents `systemd-logind` from racing Kylver's clamshell/power-menu behavior.
     - **System power action RPCs:** Expose non-blocking `LogindBridge::suspend()`, `reboot()`, `power_off()` invoking `org.freedesktop.login1.Manager.{Suspend,Reboot,PowerOff}(true)` (used by hardware keys and lid-close policy).
- **Done criteria:** Unit tests verify every `SleepInhibitCoordinator` transition (already-locked fast release, unlocked → wait for `LockedSecure` → release, 4 s safety timeout release, wake → re-arm + DPMS wake, duplicate `PrepareForSleep(true)` idempotency) and graceful offline startup when system D-Bus is absent.

#### `WP-02-6`: Native Built-in PAM Locker Client (`LockStateMachine`) & Rune Lock Screen UI
- **Owns:**
  - `crates/kylver-shell-core/src/session_lock.rs` (new)
  - `crates/kylver-shell-ui/src/lock_screen.rs` (new)
  - `crates/kylver-shell-ui/src/lib.rs` (export `lock_screen`)
  - `crates/kylver-shell/src/main.rs` (`--locker` CLI mode & in-process integration)
- **Depends on:** `WP-02-1`, `WP-02-2`
- **Reference sources:**
  - RuneShell `crates/runeshell-core/src/session_lock.rs` (`LockPhase`, `LockOutputRecord`, `LockStatusSnapshot`, `LockStateMachine`, `WallpaperBackdrop` bounded decode/blur, `MAX_PASSWORD_CHARS = 256`, `MAX_DISPLAYED_PASSWORD_DOTS = 32`)
  - RuneShell `crates/startmenu-style/src/look.rs` & `crates/runeshell-components/src/panel_ui.rs`
  - `crates/kylver-kit/src/{look.rs,panel_ui.rs,icons.rs}` (`KylverLook`, `panel_card_frame_with_effects`, `readable_accent_ink`, `SurfaceEffects`, `IconName`)
  - `crates/kylver-shell-core/src/panel_runtime.rs` (`CpuPanelRuntime`, `FontSmoothing::Off`, `memfd` ring streaming)
- **Tasks:**
  1. **Port `LockStateMachine` (`crates/kylver-shell-core/src/session_lock.rs`):**
     - Port RuneShell's pure, headless-testable state machine:
       - `LockPhase`: `Unlocked`, `Requesting`, `LockedPendingSurfaces`, `LockedSecure`, `Verifying`, `Failed { message: String, retry_count: u32 }`, `Error(String)`.
       - `LockOutputRecord { output_id: u32, name: String, width: u32, height: u32, committed: bool, focused: bool }`.
       - `LockStatusSnapshot` (JSON-serializable status for `kylverctl lock status` and `shell.lock.status()`).
       - `LockStateMachine` enforcing the exact `is_secure()` invariant (`compositor_locked && !outputs.is_empty() && outputs.values().all(|o| o.committed)`), `on_char` (capped at `MAX_PASSWORD_CHARS = 256`, ignores NUL/control chars, clears prior `Failed` banner on next keystroke), `on_backspace` (zeroizing `SecretBuffer::pop_char`), `on_clear` (`Escape`/`Ctrl+U`), `on_submit` (moves `SecretBuffer` via `take_secret()` into `LockPhase::Verifying`, ignores empty/duplicate submits), `on_pam_result`, `on_output_added`/`removed`/`focused`, and `on_wake`.
  2. **Implement GPU-free `NativeSessionLocker` Wayland client (`crates/kylver-shell-core/src/session_lock.rs`):**
     - Runs a self-contained `calloop` + `WaylandSource` loop on an isolated `wayland_client::Connection` (0 MiB GPU memory!).
     - Binds `wl_compositor`, `wl_seat` (`wl_keyboard` with `xkbcommon` keymap + Caps Lock modifier state + key repeat for Backspace, `wl_pointer` for hover/click on power pills & moving primary auth card between monitors), `wl_output` (handling live monitor hotplug during lock!), `ext_session_lock_manager_v1`, and `kylver_rune_surface_manager_v1` (with `wl_shm` fallback when `kylver_rune_surface_manager_v1` is unavailable).
     - Per connected `wl_output`:
       1. Create `wl_surface` + attach `kylver_rune_surface_v1` with a double-buffered `CpuPanelRuntime` `memfd` ring.
       2. Call `ext_session_lock_v1.get_lock_surface(wl_surface, wl_output)`.
       3. On `ext_session_lock_surface_v1::Event::Configure { serial, width, height }`: call `ack_configure(serial)`, resize `CpuPanelRuntime` to `(width, height)`, render the Rune lock screen frame, commit via `kylver_rune_surface_v1.commit_frame(...)` + `wl_surface.commit()`, and mark `LockStateMachine::on_surface_committed(output_id)`.
     - On `Enter` / `on_submit`: dispatch moved `SecretBuffer` to `PamAuthWorker` (off the Wayland thread).
     - On `PamAuthResult::Authenticated`: call `ext_session_lock_v1.unlock_and_destroy()`, roundtrip/flush, destroy surfaces cleanly, and exit `--locker` with status `0`.
     - On `Denied` / `LockedOut` / `Error`: stay locked, trigger horizontal shake animation (`320 ms` damped sinusoid via `wants_next_frame = true`), display error/faillock banner, and keep password buffer empty & zeroized.
     - Tick wall-clock timer aligned to minute boundary (or second boundary if configured) so the lock screen clock stays accurate with minimal wakeups (`1/min` idle).
  3. **Author Rune Lock Screen UI (`crates/kylver-shell-ui/src/lock_screen.rs`):**
     - Built strictly with `rune::El` + `kylver_kit::KylverLook` + `kylver_kit::panel_ui` (matching RuneShell's Strata visual language: WCAG `>= 3.0:1` contrast via `readable_accent_ink`, parametric concentric roundness `0–200%`, `SurfaceEffects` glow/shadow, `JetBrainsMono` / configured interface font):
       - **Backdrop layer:** Pre-blurred & dimmed active wallpaper (ported bounded loader from RuneShell: `MAX_WALLPAPER_FILE_BYTES = 64 MiB`, `MAX_WALLPAPER_DIM = 16384`, `MAX_WALLPAPER_DECODE_ALLOC = 256 MiB`, video extension guard, LRU cache) composited with theme-polarity scrim, or subtle vertical theme gradient (`bg_deep` → accent-tinted `bg_deep`) when wallpaper is unset or video.
       - **Top status strip (subtle, translucent pill):** Active XKB layout / Fcitx5 badge, battery percentage + charging icon (`IconName` from `kylver-kit`, hidden on desktops with `!battery.is_present`), and optional compact media track indicator (`show_media_widget`) when MPRIS is playing.
       - **Hero Clock & Date:** Large crisp tabular clock (`72 px`, weight `600`, `text_strong`) + date subtitle (`16 px`, `text_muted`) centered above the auth card.
       - **Primary Output Auth Card (`420 px` wide, `panel_card_frame_with_effects`):**
         - User identity row: circular avatar (`56 × 56 px`, `~/.face` / AccountsService icon or accent-tinted initials badge) + display name & `username@hostname` subtitle.
         - Masked password input field (`44 px` tall, `layer_01` fill, accent focus border or `danger` border on failure, capped `MAX_DISPLAYED_PASSWORD_DOTS = 32` crisp dots + animated caret, placeholder `"Enter password"`, inline submit arrow icon button + verifying indicator when `LockPhase::Verifying`).
         - **Caps Lock warning badge:** Pill with `warning` / `warning_bg` / `warning_border` shown immediately whenever `caps_lock == true`.
         - **Error / Lockout feedback banner:** Shown on `LockPhase::Failed` with damped horizontal shake offset on card/input (`error` / `error_bg` / `error_border`, retry counter, full `pam_faillock` message).
       - **Bottom Quick Power Action Pills (`show_power_pills`):** Compact themed pills for **Suspend**, **Reboot**, and **Shutdown** (invoking `org.freedesktop.login1.Manager` via `zbus`; Reboot and Shutdown require a second confirmation tap within `4 s` — inline `"Click again to reboot"` pill state — so accidental clicks never reboot the machine).
       - **Secondary outputs:** Blurred/dimmed wallpaper backdrop + centered Hero Clock & Date (no auth card; moving the pointer onto a secondary output shifts `primary_output_id` and relocates the auth card seamlessly).
  4. **Add `--locker` CLI mode to `crates/kylver-shell/src/main.rs`:**
     - `kylver-shell --locker [--pam-service <name>] [--no-watchers]`: skips mounting desktop bars/launcher/Luau extensions, loads only active theme tokens + optional live read-only battery/clock/media snapshot, and runs `NativeSessionLocker::run()` directly so memory footprint stays minimal (`< 25 MiB` RSS, `0 MiB` GPU).
- **Done criteria:** Unit tests verify `LockStateMachine` (every phase transition, `is_secure()` gate across multi-output add/remove/commit, `Finished`-before-`Locked` error handling, empty/concurrent submit rejection, `on_wake`), `LockScreenView` Rune layout & contrast invariants across dark and light `KylverLook` themes, shake animation completion, and double-tap confirmation on Reboot/Shutdown pills; headless socketpair test runs `NativeSessionLocker` + `MockPamAuthenticator` against `kylver-compositor` from `Lock` → `LockedSecure` → wrong password (`Failed`) → right password (`unlock_and_destroy`).

#### `WP-02-7`: Live Idle Automation Pipeline (`ext-idle-notify-v1` Client, `org.freedesktop.ScreenSaver` D-Bus Server & Backlight Dimming)
- **Owns:**
  - `crates/kylver-services/src/idle.rs` (extend `IdleMonitorConfig` / `IdleStateMachine` to 4 stages + live `org.freedesktop.ScreenSaver` `zbus` object server)
  - `crates/kylver-shell-core/src/idle_daemon.rs` (new)
  - `crates/kylver-shell-core/src/{host.rs,wayland.rs,luau_host.rs,surface.rs,lib.rs}`
- **Depends on:** `WP-02-3`, `WP-02-4`
- **Reference sources:**
  - `crates/kylver-services/src/idle.rs` (existing `IdleStateMachine`, `ScreenSaverInhibitRegistry`, `IdleService`)
  - `crates/kylver-services/src/monitor.rs` (`read_backlight_status`, `set_backlight_percent`)
  - `crates/kylver-shell-core/src/{host.rs,wayland.rs,luau_host.rs}`
- **Tasks:**
  1. **Extend `IdleStateMachine` & `IdleMonitorConfig` (`crates/kylver-services/src/idle.rs`):**
     - Add 4 ordered idle stages to `IdleNotificationKind`: `Dim` (alias `Screensaver`), `Dpms`, `Lock`, `Suspend`.
     - Add `IdleAction` variants: `DimBacklight { target_percent: u32 }`, `RestoreBacklight`, `DpmsOff`, `DpmsOn`, `Lock`, `Suspend`.
     - Preserve backward compatibility with all existing `IdleStateMachine` unit tests and `IdleMonitorStatus` JSON fields while adding `dpms_secs`, `suspend_secs`, `dpms_off`, and `dimmed` status fields.
     - Handle overlapping/equal timeouts deterministically (e.g., `dpms_secs == lock_secs == 300`: emit `Lock` then `DpmsOff`; `suspend_secs > 0` respects `suspend_on_battery_only` against live `PowerSnapshot::battery.state`).
  2. **Serve `org.freedesktop.ScreenSaver` on session D-Bus (`crates/kylver-services/src/idle.rs`):**
     - Export `ScreenSaverDbusInterface` backed by `Arc<Mutex<ScreenSaverInhibitRegistry>>` at both `/org/freedesktop/ScreenSaver` and `/ScreenSaver` on well-known bus name `org.freedesktop.ScreenSaver` (`RequestNameFlags::DoNotQueue`):
       - `Inhibit(app: String, reason: String) -> u32` (uses caller's D-Bus unique sender name as `owner`).
       - `UnInhibit(cookie: u32)` (verifies `owner` isolation).
       - `GetActive() -> bool` (returns `state_machine.is_screensaver_or_lock_active()`).
       - `SimulateUserActivity()` (emits wake/resume).
     - Subscribe to `org.freedesktop.DBus.NameOwnerChanged` so whenever an inhibiting app crashes or disconnects, `registry.remove_owner(&old_owner)` immediately purges its stale cookies and updates `IdleStateMachine::set_app_inhibitors(...)`!
     - Prevent `IdleService::sync_dbus_inhibit` self-deadlock when `kylver-shell` itself owns `org.freedesktop.ScreenSaver` (manage stay-awake directly in-process via `IdleStateMachine::set_inhibit_state` rather than calling back onto its own bus name).
  3. **Wire `ext-idle-notify-v1` client & `IdleDaemon` in `kylver-shell-core` (`wayland.rs`, `idle_daemon.rs`, `host.rs`):**
     - Bind `ExtIdleNotifierV1` in `WaylandShellClient` (`wayland.rs`), exposing `register_idle_timeout(kind: IdleNotificationKind, timeout_ms: u32) -> ExtIdleNotificationV1` and emitting `WaylandEvent::IdleChanged { kind, idled: bool }`.
     - Bind `kylver_shell_manager_v1` v2 events (`DpmsChanged`, `LockStateChanged`) and requests (`set_dpms`, `request_lock`) in `WaylandShellState` and `HostTransport`.
     - Implement `IdleDaemon` (`crates/kylver-shell-core/src/idle_daemon.rs`):
       - Subscribes to `ShellConfig.idle` hot-reloads (re-arming `ExtIdleNotificationV1` objects whenever the user changes timeouts in Settings!), `IdleSnapshot` (`stay_awake`), `PowerSnapshot` (AC vs battery for `suspend_on_battery_only`), and `WaylandEvent::LockStateChanged`.
       - Executes `IdleAction`s cleanly:
         - `DimBacklight { target_percent }`: reads current brightness via `kylver_services::monitor::read_backlight_status()`, saves `pre_dim_percent`, and dims smoothly (`min(current, target_percent)`) on a background task (no-op if `!backlight.available`).
         - `RestoreBacklight`: restores saved `pre_dim_percent` on user activity/resume (only if the user hasn't manually changed brightness higher in the meantime).
         - `DpmsOff` / `DpmsOn`: sends `kylver_shell_manager_v1.set_dpms(...)`.
         - `Lock`: sends `kylver_shell_manager_v1.request_lock()`.
         - `Suspend`: calls `org.freedesktop.login1.Manager.Suspend(true)` (which triggers compositor `PrepareForSleep` pre-suspend lock).
  4. **Wire `ServiceDomain::Lock` & live `ServiceDomain::Idle` in `RealHostBridge` (`crates/kylver-shell-core/src/luau_host.rs`):**
     - Implement `ServiceDomain::Lock` methods: `"status"` (JSON `LockStatusSnapshot`), `"is_locked"` (bool), `"lock"` (dispatches `ShellAction::RequestLock`).
     - Ensure `ServiceDomain::Idle` exposes live `IdleMonitorStatus` (including active `app_inhibitors` list and `stay_awake` toggle) so bar indicator extensions (`kylver.indicators`, `kylver.power` in Component 08) reflect live inhibition state.
- **Done criteria:** Unit tests verify 4-stage `IdleStateMachine` transitions (`Dim -> DpmsOff -> Lock -> Suspend`, `suspend_on_battery_only` AC suppression, backlight save/restore logic, config hot-reload re-arming), `ScreenSaverInhibitRegistry` D-Bus owner-disconnect cleanup, and `RealHostBridge` `ServiceDomain::Lock` capability enforcement.

---

### Wave 02-3 — CLI, Settings UI, Crash-Respawn Supervision & E2E Verification (Sequential Gate)

#### `WP-02-8`: `kylverctl lock`/`dpms`, Settings System Page Wiring, Locker Crash-Respawn Supervisor & E2E Security Suite
- **Owns:**
  - `crates/kylverctl/src/{cli.rs,format.rs,main.rs}`
  - `crates/kylver-settings/src/pages/system.rs`, `crates/kylver-settings/src/state.rs` (new idle/lock setters)
  - `crates/kylver-compositor/src/locker_supervisor.rs` (new), `crates/kylver-compositor/src/backend/{drm.rs,nested.rs}` (supervisor poll wiring)
  - `crates/kylver-compositor/tests/session_lock_e2e.rs` (new)
  - `crates/kylver-compositor/tests/idle_and_dpms_e2e.rs` (new)
- **Depends on:** `WP-02-5`, `WP-02-6`, `WP-02-7`
- **Reference sources:**
  - `crates/kylverctl/src/{cli.rs,format.rs,main.rs}` (existing `monitor`, `capture`, `shell` subcommands)
  - `crates/kylver-settings/src/pages/system.rs` (`idle_power_section`)
  - `crates/kylver-compositor/src/shell_protocol.rs` (`resolve_shell_binary`, `spawn_trusted_shell_with_args`)
  - `crates/kylver-compositor/tests/` (existing `headless_wayland.rs`, `two_process_e2e.rs`, `capture_integration.rs`)
- **Tasks:**
  1. **Implement `LockerSupervisor` (`crates/kylver-compositor/src/locker_supervisor.rs`):**
     - Spawns `kylver-shell --locker` (resolved via `resolve_shell_binary(None)` / `KYLVER_SHELL_BIN`) whenever `Effect::LockSession` or `Effect::RespawnBuiltInLocker` fires and no live `ExtSessionLockV1` client is active.
     - Tracks child `Child` handle, reaps non-blockingly via `try_wait()`, and implements bounded exponential backoff (`200 ms`, `500 ms`, `1 s`, `2 s`, capped at `3 s`) whenever the locker exits non-zero or dies while `SessionLockPhase::{Locking, LockedCrashed}`.
     - Pure backoff & respawn decision policy unit-tested without spawning real processes.
     - Wire `LockerSupervisor::poll(&mut state, Instant::now())` into `drm.rs` and `nested.rs` main loops.
  2. **Add `kylverctl lock` & `kylverctl dpms` (`crates/kylverctl/src/{cli.rs,format.rs,main.rs}`):**
     - `kylverctl lock` (default: lock session), `kylverctl lock status [--json]`, `kylverctl lock wake`.
     - `kylverctl dpms on|off|toggle|status [--output <name>] [--json]`.
     - Display `locked` and `dpms_on` status cleanly in `kylverctl status` output.
  3. **Wire Settings System & Power/Lock page (`crates/kylver-settings/src/pages/system.rs`, `state.rs`):**
     - Add controls in `idle_power_section` (and search keywords) backed by atomic `shell.toml` saves:
       - Existing: `Stay awake`, `Screensaver / dim timeout` (`screensaver_secs`), `Screen lock timeout` (`lock_secs`).
       - New: `Display off (DPMS) timeout` (`dpms_secs`), `Auto-suspend timeout` (`suspend_secs`), `Suspend only on battery` (`suspend_on_battery_only`), `Dim brightness level` (`dim_percent`, 5%–80%), `Lock before suspend` (`lock_on_sleep`), `Lock on VT return` (`lock_on_vt_return`), `Allow media & brightness keys on lock screen` (`allow_media_keys`), `Laptop lid close action` (`lid_close_action` segmented/enum), `Power button action` (`power_button_action`).
  4. **End-to-end automated integration & security test suites (`crates/kylver-compositor/tests/`):**
     - **`session_lock_e2e.rs`:**
       1. Full lock lifecycle: client window visible → lock via `ext_session_lock_manager_v1` → assert `llvmpipe` framebuffer is 100% solid black before lock surface commit → commit `kylver_rune_surface_v1` lock surface → assert lock surface pixels appear and background client pixels remain 0% visible → `unlock_and_destroy` → assert client pixels return.
       2. Exclusive input isolation: send keyboard & pointer clicks while locked → assert background Wayland client and `kylver-shell` bar receive **zero** events while lock surface receives all of them.
       3. Keybind, IPC & screencopy lockdown: while locked, verify `Mod+Space` / `Mod+W` do nothing, `ControlRequest::WindowList` / `Launcher` / `Capture` return `"session is locked"`, and `zwlr_screencopy_manager_v1::capture_output` receives `failed`.
       4. Crash-resilience dead-man switch: forcibly drop the lock client's Wayland socket without `unlock_and_destroy` → assert `SessionLockPhase::LockedCrashed`, output pixels immediately revert to solid black, IPC remains blocked, and a replacement locker connecting on a fresh socket successfully acquires `ext_session_lock_v1::locked` and unlocks cleanly with `unlock_and_destroy`.
       5. Native built-in locker E2E: run `NativeSessionLocker` with `MockPamAuthenticator::accepting("hunter2")` against headless compositor → assert `is_secure() == true` after surface commit → submit `"wrong"` (stays locked, `failed_attempts == 1`) → submit `"hunter2"` (unlocks cleanly).
     - **`idle_and_dpms_e2e.rs`:**
       1. `ext-idle-notify-v1` fires `idled` after timeout and `resumed` on keyboard/pointer input.
       2. `zwp_idle_inhibit_manager_v1` on an active-workspace surface suppresses `get_idle_notification` while `get_input_idle_notification` still fires; switching to another workspace un-inhibits idle immediately.
       3. `ControlRequest::Dpms { Off }` transitions compositor to `dpms_on == false`, pauses redraws, and incoming pointer/key input restores `dpms_on == true`.
       4. `SleepInhibitCoordinator` + `LockReadinessGate`: `PrepareForSleep(true)` holds the sleep inhibitor until `ext_session_lock_v1::locked` + first lock surface commit (`LockedSecure`), then releases it cleanly.
- **Done criteria:** Full `mise run check` (`fmt`, `compile`, `clippy`, `doc`, `test`, `deny`, `typos`, `luau-check`) passes with zero warnings; both new E2E suites pass in headless CI (`llvmpipe`); `kylverctl` remains tiny with zero new heavyweight deps.

---

## Security Invariants & Verification Matrix

### Non-Negotiable Security Invariants

| Invariant | Enforcement Point | Automated Test Coverage |
| --- | --- | --- |
| **No pre-lock pixel leakage** | `StageBSceneHost::render_frame_into_view_with_cmds` + `evaluate_direct_scanout` force solid black & disable Direct Scanout while `core.is_locked()` | `session_lock_e2e.rs` (`llvmpipe` pixel readback before and after lock surface commit) |
| **No crash-unlock bypass** | `KylverState::poll_session_lock` transitions dead lock owner to `LockedCrashed`, never `Unlocked`; `LockerSupervisor` respawns | `session_lock_e2e.rs` (drop lock socket without `unlock_and_destroy`) |
| **No input or clipboard leakage** | `FocusTarget::LockSurface` exclusive routing; clears grabs, popups, DnD, pointer constraints, and data-device focus on lock | `session_lock_e2e.rs` (background client receives zero key/pointer/selection events) |
| **No IPC or screencopy bypass** | `ipc.rs` allowlist while locked; `capture.rs` emits `zwlr_screencopy_frame_v1::failed` and stops recordings on lock | `session_lock_e2e.rs` (`ControlRequest` denials + screencopy `failed` event) |
| **No plaintext secret persistence** | `SecretBuffer` zeroizes via `zeroize::Zeroize` on `pop_char`, `clear`, realloc, and `Drop`; redacted `Debug`; PAM `ConvData` cleared immediately after `pam_authenticate` | `kylver-services::pam::tests` (`SecretBuffer` + `MockPamAuthenticator` + `PamAuthWorker`) |
| **No unlocked frame before suspend** | `LogindBridge` holds `"delay"` sleep inhibitor FD until `LockedSecure` (compositor `Locked` + all outputs committed) or 4 s safety ceiling | `idle_and_dpms_e2e.rs` (`SleepInhibitCoordinator` + `LockReadinessGate`) |
| **0 MiB GPU memory in built-in locker** | `kylver-shell --locker` uses `CpuPanelRuntime` (`FontSmoothing::Off`) over `kylver_rune_surface_v1` `memfd` rings (no `wgpu`/`ash`/`vulkan` deps in `kylver-shell`) | `mise run deny` (`deny.toml` crate bans) + headless locker E2E |

### Environment Validation Matrix

- **Headless CI / `llvmpipe` (`mise run test`):** All pure unit tests (`kylver-core::session_lock`, `kylver-services::pam`, `kylver-services::idle`, `kylver-compositor::{dpms,idle,logind,locker_supervisor}`, `kylver-shell-core::{session_lock,idle_daemon}`, `kylver-shell-ui::lock_screen`), plus `session_lock_e2e.rs` and `idle_and_dpms_e2e.rs`.
- **Nested Dev (`mise run dev`):** Live `Mod+Escape` / `kylverctl lock` launching `kylver-shell --locker` with Rune lock UI, Caps Lock warning, failed-auth shake, `kylverctl dpms off` + wake-on-input, and Settings System page timeout hot-reload.
- **Bare-Metal TTY (`mise run vt:release`):**
  - **DRM DPMS:** `kylverctl dpms off` powers monitor backlight/signal off (`ACTIVE=0`), 0% GPU/CPU wakeups observed, keypress wakes display in 1 frame without typing into password field when locked.
  - **`systemd-logind` Suspend:** `systemctl suspend` and laptop lid close lock screen and present committed lock frame **before** kernel suspend begins; waking from suspend shows live lock screen immediately and re-arms inhibitor.
  - **Admin Recovery & VT Switch:** `loginctl lock-session` locks, `loginctl unlock-session` unlocks cleanly, `kill -9 <locker-pid>` keeps screen black and auto-respawns locker within 200 ms, and `Ctrl+Alt+F3` → `Ctrl+Alt+F2` leaves zero stuck modifiers.
  - **Third-Party Locker Interop:** Running `swaylock` or `waylock` against `kylver` locks, renders, accepts input, and unlocks cleanly over standard `ext-session-lock-v1`.

---

## Key Technical Risks & Mitigations

| Risk | Impact | Mitigation |
| --- | --- | --- |
| **Smithay 0.7 `SessionLockManagerState::locked_outputs` not cleared on abnormal client disconnect** | Re-locking from the same Wayland client after a crash could trigger `Error::DuplicateOutput` | Built-in locker runs on an isolated fresh Wayland `Connection` per lock session (`kylver-shell --locker`), giving each replacement locker fresh `WlOutput` resources with a new `ClientId`; additionally test crash-and-reacquire explicitly in `session_lock_e2e.rs`. |
| **PAM blocking or `pam_faillock` 2–3 s `pam_faildelay` stalling lock UI** | Frozen clock/spinner or unresponsive Wayland socket causing compositor disconnect | Execute all `PamAuthenticator::authenticate` calls strictly on dedicated `PamAuthWorker` thread; drop concurrent submits while `LockPhase::Verifying`. |
| **Missing `/etc/pam.d/kylver-lock` on fresh distro installs** | Users unable to unlock if PAM service file was not installed | Auto-fallback from `/etc/pam.d/kylver-lock` → `/etc/pam.d/login` (`resolve_pam_service_in`), verify `is_configured()` before locking, and ship `data/pam/kylver-lock` with packaging (`Component 01`). |
| **Atomic KMS `DrmSurface::clear()` (`ACTIVE=0`) driver quirks on NVIDIA / legacy KMS** | Black screen on wake or failed atomic commit after DPMS off | Always call `drm_surface.reset_state()` + `first_frame = true` (forcing `ALLOW_MODESET` atomic commit) on wake, clear `scanout_swapchain`/`client_fb_cache` if needed, and pair with connector `"DPMS"` property fallback on legacy KMS. |
| **`systemd-logind` racing Kylver on laptop lid close or power button** | Double-suspend or immediate shutdown when closing lid on docked external display | Acquire `"handle-lid-switch:handle-power-key"` `"block"` inhibitor via `LogindBridge` whenever Kylver manages lid/power actions; release automatically on compositor exit (kernel closes FD). |
| **D-Bus `org.freedesktop.ScreenSaver` self-call deadlock or leaked app cookies** | `kylver-shell` hanging or display never sleeping after a video player crashes | Track `stay_awake` in-process without self-calling D-Bus, and watch `org.freedesktop.DBus.NameOwnerChanged` to immediately purge all cookies owned by disconnected unique bus names. |
| **Unconfigured or broken `kylver-shell --locker` hanging `PrepareForSleep`** | Laptop takes 5+ seconds to suspend or fails to enter sleep | Enforce a strict `4.0 s` deadline in `SleepInhibitCoordinator` (below logind's 5 s default) so the inhibitor FD always releases on time while `kylver-compositor` keeps all outputs censored solid black. |

---

## Global Definition of Done (Every Work Package)

Every work package (`WP-02-0` through `WP-02-8`) MUST satisfy:
1. `mise run fmt` (`cargo fmt --all --check`) passes with zero diffs.
2. `mise run clippy` (`cargo clippy --workspace --all-targets --all-features -- -D warnings`) passes with zero warnings.
3. `mise run doc` (`RUSTDOCFLAGS='-D warnings'`) passes with zero warnings.
4. `mise run test` passes across all workspace unit and headless integration tests, including new tests for every state machine, protocol handler, and security invariant.
5. `mise run deny` (`cargo deny check`) passes with strict 5-layer DAG isolation preserved (`kylver-shell` remains 0 MiB GPU; `kylverctl` remains dependency-light).
6. `mise run typos` and `mise run luau-check` pass with zero errors.
7. Zero new `unsafe` outside the explicitly documented Linux-PAM / `getpwuid_r` FFI boundary in `crates/kylver-services/src/pam.rs`, with `#[expect(unsafe_code, reason = "...")]` and single-op `// SAFETY:` comments.
