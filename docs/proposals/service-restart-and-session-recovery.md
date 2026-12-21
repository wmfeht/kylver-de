# Architecture: Service Restart Resilience & Session Recovery

- **Status:** Proposed (Design Draft)
- **Scope:** `kylver-tokens`, `kylver-core`, `kylver-protocol`, `kylver-compositor`, `kylver-shell-core`, `kylver-services`, `kylver-settings`, `kylver-portal`, `kylverctl`, `xtask`, `systemd/`, `protocols/`
- **Related:** [Workspace Architecture](../architecture/workspace.md), [Session Lifecycle, Security, Portals & Packaging](../architecture/session-and-portals.md), [Shell & Protocols](../architecture/shell-and-protocols.md), [Compositor & Rendering](../architecture/compositor-and-rendering.md), [Multi-Monitor Identity & Topology](./multi-monitor-identity-and-topology.md)

---

## 1. Summary & Motivation

`kylver-de` already isolates its desktop shell (`kylver-shell`), XDG Desktop Portal backend (`kylver-portal`), Settings app (`kylver-settings`), and Luau plugins outside the compositor process, so shell/portal restarts and plugin/theme reloads preserve all open application windows. However, restarting or upgrading **`kylver.service`** itself—or recovering from a compositor crash—currently drops the entire desktop session:

1. **Login supervisor tears down the session on restart:** `SessionSupervisorBootstrap::wait_for_service_exit` (`crates/kylver-compositor/src/session.rs`) exits and calls `teardown_systemd_session()` the moment `kylver.service` reports `deactivating` or `inactive`, aborting both manual `systemctl --user restart kylver.service` and systemd `Restart=on-failure` crash recovery.
2. **Dependent services do not rebound cleanly:** `systemd/kylver-shell.service` declares `BindsTo=kylver.service` (stopping when `kylver` stops) with nothing in `systemd/kylver.service` starting it again. `systemd/xdg-desktop-portal-kylver.service` is not bound to `kylver.service` restarts, leaving it alive with potentially stale `WAYLAND_DISPLAY`/`KYLVER_SOCKET` environment variables and a dead capture worker.
3. **Socket & environment teardown races restarts:** `kylver.service`'s `ExecStopPost` runs `systemctl --user unset-environment WAYLAND_DISPLAY KYLVER_SOCKET ...` on every stop, and `kylver` unlinks its Wayland and control sockets on exit, creating an `ENOENT`/`ECONNREFUSED` gap during restart.
4. **Handover & crash-safety gaps:**
   - `org.kylver.Compositor` (`crates/kylver-compositor/src/dbus.rs`) claims its bus name with only `DoNotQueue` (no replacement flags).
   - A compositor crash/restart while locked resumes unlocked unless lock state is persisted across restarts.
   - `StashSuspendManager` (`crates/kylver-compositor/src/stash/`) thaws frozen `app-*.scope` cgroups in `Drop`, which is skipped on `SIGKILL`/abort.
   - `kylver-settings` exits immediately on Wayland disconnect instead of reconnecting to the restarted compositor.
5. **No compositor state or Wayland session restoration:** Active workspaces, per-workspace layout IDs, and window placement metadata are lost across a compositor restart.

This document specifies a conventional, ecosystem-aligned restart and recovery stack modeled on KDE Plasma 6's socket handover + client reconnect + upstream `xdg-session-management-v1` approach.

### Design Goals

1. **Zero Session Logout on Compositor Restart or Crash:** `systemctl --user restart kylver.service` and `Restart=on-failure` keep `kylver-session.target` alive and bring the compositor, shell, and portal back cleanly without returning the user to the display manager or TTY.
2. **Continuous Listening Sockets (`LISTEN_FDS`):** Keep `WAYLAND_DISPLAY` and `KYLVER_SOCKET` continuously bound in `systemd --user` across compositor restarts so reconnecting clients and `kylverctl` never hit `ENOENT` or socket-name drift.
3. **Fail-Closed Security & Crash Hygiene:** Preserve locked session state across compositor crash/restart (leveraging `LockerSupervisor` so recovery never locks the user out) and thaw any cgroup-frozen Window Stash scopes left behind by an unclean exit.
4. **Seamless First-Party & Qt6 Reconnect:** Reconnect `kylver-shell`, `kylver-portal`, `kylver-settings`, external service watchers in `kylver-services`, and Qt6 apps (`QT_WAYLAND_RECONNECT=1`) automatically.
5. **Deterministic State & Window Restoration:** Persist `kylver-core` workspace/layout/window placement snapshots and implement `xdg-session-management-v1` so relaunched applications return to their prior workspaces, outputs, and geometries.
6. **Zero Regression to Dev & CI Modes:** Nested (`mise run dev`), headless CI (`mise run test`), and standalone `--no-systemd` sessions continue binding their own sockets with zero systemd dependency.

### Non-Goals & Architectural Tradeoffs

- **No wire-level Wayland protocol proxy (`kylver-broker`) for now:** Keeping unmodified non-reconnecting clients (Firefox, Electron, GTK, raw terminals) continuously connected across a `kylver` restart would require an always-on Wayland protocol proxy that shadows double-buffered surface state, `xdg_shell` configure serials, `dup()`'d DMA-BUF/`wl_shm` lifetimes, explicit-sync `drm_syncobj` release signaling, `SO_PEERPIDFD` forwarding (for Window Stash and `SO_PEERCRED` shell auth), and every Wayland extension exposed by Smithay. That doubles the Wayland server maintenance surface and introduces hot-path complexity.
- **No in-place `exec()` state serialization over `libwayland-server`:** `wayland-server` (C `libwayland_1_23`) and Smithay 0.7 do not support serializing/rehydrating live client object tables across `exec()`, and in-place serialization cannot survive crashes or cross-version struct changes.
- **Future revisit note (Elm-friendly boundary):** Because `kylver-core` already isolates window management behind a pure `(State, Action) -> (DesiredState, Vec<Effect>)` reducer and `kylver-shell`/`kylver-portal` are already out-of-process, a future Wayland broker would integrate more cleanly here than in monolithic compositors if toolkit reconnect / `xdg-session-management-v1` adoption proves insufficient. Everything in this proposal remains useful even if a broker is added later.

---

## 2. Systemd Socket Activation & Session Supervision

```mermaid
flowchart TB
    Login["kylver --session\n(SessionSupervisorBootstrap)"] -->|"starts & monitors"| Target["kylver-session.target"]
    Target --> WlSock["kylver-wayland.socket\n(%t/wayland-1)"]
    Target --> CtlSock["kylver-control.socket\n(%t/kylver-wayland-1.sock)"]
    WlSock -->|"LISTEN_FDS (wayland)"| Comp["kylver.service\n(Type=notify, --external-shell)"]
    CtlSock -->|"LISTEN_FDS (control)"| Comp
    Comp -->|"Wants / PartOf + After READY=1"| Shell["kylver-shell.service"]
    Comp -->|"Wants / PartOf + After READY=1"| Portal["xdg-desktop-portal-kylver.service"]
    Login -.->|"holds flock(%t/wayland-1.lock)\nfor session lifetime"| WlSock
```

### 2.1 Named Socket Units (`kylver-wayland.socket`, `kylver-control.socket`)

Introduce two systemd user socket units staged under `systemd/` and installed alongside existing units by `xtask`:

- **`systemd/kylver-wayland.socket`**
  - `PartOf=kylver-session.target`
  - `ListenStream=%t/wayland-1`
  - `FileDescriptorName=wayland`
  - `SocketMode=0600`
  - `RemoveOnStop=true`
  - `Service=kylver.service`
- **`systemd/kylver-control.socket`**
  - `PartOf=kylver-session.target`
  - `ListenStream=%t/kylver-wayland-1.sock`
  - `FileDescriptorName=control`
  - `SocketMode=0600`
  - `RemoveOnStop=true`
  - `Service=kylver.service`

#### Collision Protection (`wayland-1.lock`)

Standard `libwayland-server` creates an advisory `flock` lockfile (`$XDG_RUNTIME_DIR/wayland-1.lock`) so other compositors calling `ListeningSocket::bind_auto` skip occupied display numbers. Because systemd `.socket` units do not create Wayland lockfiles, `SessionSupervisorBootstrap` (`kylver --session`) acquires and holds `flock` on `$XDG_RUNTIME_DIR/wayland-1.lock` for the duration of the supervised session and releases/removes it during session teardown.

#### `LISTEN_FDS` Adoption & Safe Fallback

Add a small socket-activation parser in `kylver-protocol::ipc` (e.g., `crates/kylver-protocol/src/ipc/activation.rs`):

- Reads `LISTEN_PID`, `LISTEN_FDS`, and `LISTEN_FDNAMES` from the process environment.
- Verifies `LISTEN_PID == getpid()` and `LISTEN_FDS > 0`, returning an empty map otherwise (so nested, headless, and `--no-systemd` runs behave identically to today).
- For each descriptor `3 + i`, validates via safe `rustix` calls that the FD is an open Unix stream listening socket (`SO_ACCEPTCONN`), sets `O_NONBLOCK` and `FD_CLOEXEC` (so spawned apps never inherit listening FDs), and wraps the raw descriptor once via `OwnedFd::from_raw_fd` inside a single quarantined helper carrying `#[expect(unsafe_code, reason = "...")]` and a `// SAFETY:` comment.
- Converts `OwnedFd` safely into `std::os::unix::net::UnixListener`.

In `kylver-compositor`:

- Replace direct `ListeningSocket` ownership in the DRM/nested/headless startup bundles with a `WaylandListener` enum:
  - `WaylandListener::Owned(ListeningSocket)` — existing self-bound behavior; dropping unlinks the socket and lockfile.
  - `WaylandListener::Inherited { listener: UnixListener, socket_name: String }` — adopted from `LISTEN_FDNAMES` (`"wayland"`), or from future CLI flags `--socket` / `--wayland-fd`; dropping closes `kylver`'s FD **without** unlinking the socket path owned by `systemd`.
- Update `IpcServer` (`crates/kylver-compositor/src/ipc/server.rs`) with `IpcServer::from_inherited(listener: UnixListener, socket_path: PathBuf)` that sets `unlink_on_drop = false` so `kylver-control.socket` stays live across restarts.
- `Display::handle().insert_client(stream, Arc::new(client_state))` accepts `UnixStream` from either variant identically, preserving `classify_accepted_client` (`SO_PEERCRED`) and `SO_PEERPIDFD` semantics untouched.

### 2.2 Restart-Aware `SessionSupervisorBootstrap`

Replace the `ActiveState`-only check in `crates/kylver-compositor/src/session.rs` with a pure decision model (`SessionWatchDecision`) driven by richer systemd unit state (`ActiveState`, `SubState`, `Result`, and whether a `Job` is queued):

| `ActiveState` | `SubState` / `Job` | `SessionWatchDecision` | Rationale |
| --- | --- | --- | --- |
| `active` / `activating` / `reloading` | any (including `auto-restart`) | `Continue` | Compositor is running or restarting. |
| `deactivating` | pending start/restart job, or within transition grace window | `Continue` | `systemctl --user restart kylver.service` passes through `deactivating` before starting the replacement. |
| `inactive` | pending start/restart job, or startup/restart transition grace not yet elapsed | `Continue` | Brief gap between `ExecStopPost` and next `ExecStart` during restart. |
| `inactive` | `SubState=dead`, no pending job, grace elapsed (or explicit logout marker present) | `TearDownClean` | Clean user logout (`quit_session` or `systemctl --user stop kylver.service`). |
| `failed` | no pending restart job (`StartLimitBurst` exhausted or non-restartable failure) | `TearDownFailed` | Unrecoverable compositor failure; return control cleanly to display manager / TTY. |
| `Unknown` / shutdown signal | `SIGTERM` / `SIGINT` / `SIGHUP` on `kylver --session` | `TearDownClean` | Display manager or logind ended the session. |

#### Explicit Logout vs. Restart Distinction

- On intentional logout (`kylver_shell_manager_v1.quit_session` / `Action::Quit`), `kylver` writes a short-lived `$XDG_RUNTIME_DIR/kylver-session-logout` sentinel before exiting `0` (and clears any lock marker). `SessionSupervisorBootstrap` observes the sentinel and tears down immediately with zero transition-grace delay.
- On `SIGTERM` from `systemctl --user restart kylver.service`, `kylver` does **not** write the logout sentinel; it exits cleanly while leaving the systemd-owned listening sockets and exported session environment intact.
- Prefer event-driven monitoring via `zbus` (`org.freedesktop.systemd1` `PropertiesChanged` / `JobRemoved` on `kylver.service`) with a `systemctl --user show -p ActiveState,SubState,Result,Job` fallback through the existing injectable `CommandRunner` trait so all unit tests stay hermetic.

### 2.3 Updated Systemd Unit Graph & Environment Ownership

- **`systemd/kylver.service`:**
  - `Requires=kylver-wayland.socket kylver-control.socket`
  - `After=graphical-session-pre.target kylver-wayland.socket kylver-control.socket`
  - `Wants=kylver-shell.service xdg-desktop-portal-kylver.service`
  - `Restart=on-failure`, `RestartSec=500ms`, `StartLimitIntervalSec=30s`, `StartLimitBurst=5`
  - Export `QT_WAYLAND_RECONNECT=1` (also included in `SessionEnv::for_compositor` so standalone sessions and child apps inherit it).
  - **Remove** `ExecStopPost=-/usr/bin/systemctl --user unset-environment ...` from `kylver.service`; move environment unsetting strictly to session teardown (`SessionSupervisorBootstrap::teardown_systemd_session` and standalone `kylver --session --no-systemd` exit). During a restart, `WAYLAND_DISPLAY` and `KYLVER_SOCKET` remain valid continuously because the `.socket` units keep them bound.
- **`systemd/kylver-shell.service`:**
  - `PartOf=kylver.service kylver-session.target`
  - `BindsTo=kylver.service`
  - `After=kylver.service graphical-session.target`
  - When `kylver.service` restarts, `PartOf`/`BindsTo` stops the old shell cleanly and `kylver.service`'s `Wants=kylver-shell.service` + `After=kylver.service` starts a fresh shell as soon as the new `kylver` emits `READY=1`.
- **`systemd/xdg-desktop-portal-kylver.service`:**
  - `PartOf=kylver.service graphical-session.target`
  - `After=graphical-session.target kylver.service pipewire.service`
  - Restarts alongside `kylver.service` so `WaylandCaptureClient` and `GlobalShortcutsBackend` never carry stale compositor connections.
- **`systemd/kylver-session.target`:**
  - `Wants=graphical-session-pre.target kylver-wayland.socket kylver-control.socket kylver.service kylver-shell.service xdg-desktop-portal-kylver.service xdg-desktop-autostart.target`
- **Installer & verification (`crates/xtask`, `crates/kylver-compositor/src/dbus/tests/packaging.rs`):**
  - Add `kylver-wayland.socket` and `kylver-control.socket` to `SYSTEMD_UNITS` in `crates/xtask/src/lib.rs`, `render_systemd_unit`, and `xtask/src/verify/runtime.rs` (teaching the unit verifier to validate `[Socket]` sections alongside `[Service]` and `[Unit]`).
  - Update `crates/kylver-compositor/src/dbus/tests/packaging.rs` to assert the updated unit graph and socket activation invariants.

---

## 3. Crash-Safe Compositor Handover & Security Invariants

### 3.1 Session D-Bus Takeover (`org.kylver.Compositor`)

In `crates/kylver-compositor/src/dbus.rs`, update `claim_bus_name` to request `org.kylver.Compositor` with `RequestNameFlags::AllowReplacement | RequestNameFlags::ReplaceExisting | RequestNameFlags::DoNotQueue` (matching `kylver-portal`'s existing `NameRequestPolicy`). If the name acquisition returns a transient error while the previous process's D-Bus socket is closing, retry with bounded backoff (`50 ms`, `100 ms`, `250 ms`) before degrading to unique-name-only operation.

### 3.2 Fail-Closed Lock-State Persistence Across Crash/Restart

A compositor crash or restart while the session is locked must **never** bypass the lock screen:

- Persist an empty `0o600` sentinel file at `$XDG_RUNTIME_DIR/kylver-session-locked` (via atomic write-and-rename) whenever `KylverState` enters `SessionLockPhase::Locking` or `Locked`.
- Remove `$XDG_RUNTIME_DIR/kylver-session-locked` **only** when the session unlocks legitimately (verified PAM unlock via `ext-session-lock-v1.unlock_and_destroy` or trusted `systemd-logind` `UnlockSession`), or during full session teardown (`SessionSupervisorBootstrap::teardown_systemd_session`).
- During DRM/nested startup (`KylverState` initialization, before accepting normal client rendering), check for `$XDG_RUNTIME_DIR/kylver-session-locked`. If present:
  - Dispatch `Action::LockSession` immediately so outputs stay blanked/locked and normal input is blocked.
  - Let the existing built-in `LockerSupervisor` (`crates/kylver-compositor/src/locker_supervisor.rs`) spawn isolated `kylver-shell --locker` automatically—guaranteeing the user always receives a working PAM unlock screen rather than a locked-out dead screen.

### 3.3 Recovery of Crash-Stranded Window Stash Freezes

`StashSuspendManager` (`crates/kylver-compositor/src/stash/`) freezes isolated `app-*.scope` systemd units and thaws them in `Drop`. On `SIGKILL` or an abort, `Drop` does not execute, leaving stashed apps frozen in cgroup v2.

- Atomically persist the active set of frozen unit names to `$XDG_RUNTIME_DIR/kylver-frozen-units.json` (`0o600`) whenever `freeze_unit` or `thaw_unit` succeeds (removing the file when the set becomes empty).
- On compositor startup, read `$XDG_RUNTIME_DIR/kylver-frozen-units.json` if present, invoke `UnitFreezer::thaw_unit` best-effort for each recorded unit (ignoring errors for already-exited scopes), and remove the file.

### 3.4 Package & Local Upgrades (`SO_PEERCRED`)

Keep `verify_external_shell_peer` (`crates/kylver-compositor/src/shell_protocol/peer.rs`) rejecting `/proc/<pid>/exe` paths ending with ` (deleted)`—a running process whose executable was replaced on disk should not be granted privileged shell capabilities. Because `kylver.service` restarts `kylver-shell.service` via `PartOf=` + `Wants=`, running `systemctl --user restart kylver.service` (or a convenience `kylverctl session restart` subcommand delegating to systemd in `ExternalSystemd` mode) upgrades and re-authenticates both binaries together cleanly.

---

## 4. Seamless Client & Daemon Reconnect

### 4.1 `kylver-settings` Wayland & Shell-Bridge Reconnect

Today `crates/kylver-settings/src/wayland_app/startup.rs` couples `SettingsState` to a single `Connection` and exits if `WaylandSource` returns EOF.

- **Split durable app state from ephemeral Wayland transport:**
  - Keep `SettingsState` (active `SettingsPage`, deep-link route, form inputs, `LiveSettingsHost`), `SingleInstanceServer`, and `ConfigWatcher` alive across disconnects.
  - Encapsulate `Connection`, `EventQueue`, `WaylandAppState`, `wl_surface`, `xdg_surface`, `xdg_toplevel`, `KylverRuneSurfaceV1`, and `CpuPanelRuntime`'s `memfd` ring attachment in a `WaylandSession` struct.
- **Bounded reconnect loop:**
  - On `WaylandSource` disconnect (`EPIPE` / `ECONNRESET` / `EOF`), drop `WaylandSession` and retry `Connection::connect_to_env()` on a `calloop` timer (`100 ms → 250 ms → 500 ms → 1 s`, up to a 15 s deadline before exiting cleanly if the session itself actually ended).
  - On reconnect, re-discover globals, recreate the `xdg_toplevel` and `kylver_rune_surface_v1`, rebuild/re-attach the `memfd` ring (resetting atlas sync state), and re-render the active `SettingsPage` immediately.
- **Shell-IPC resilience in `LiveSettingsHost`:**
  - Treat transient `"kylver-shell is not connected"` / connection-refused errors during a `kylver-shell.service` restart as retryable backoff rather than terminal failures, refreshing the active page automatically once the shell reconnects.

### 4.2 `kylver-shell` Re-Sync & Continuity

- Add a short startup connect backoff in `WaylandShellClient::connect_to_env` (`crates/kylver-shell-core/src/wayland/client.rs`) when connecting via `WAYLAND_DISPLAY` (non-`WAYLAND_SOCKET`) so transient startup races never count against systemd's restart burst.
- Extend `shell_protocol::manager::bound` (`crates/kylver-compositor/src/shell_protocol/manager.rs`) to also push initial `hdr_state_snapshot` and current `dpms_changed` state alongside `state_snapshot`, `theme_changed`, and `lock_state_changed`.
- Optionally persist lightweight runtime shell state in `$XDG_RUNTIME_DIR/kylver-shell-state.json` (Do Not Disturb toggle and active muted-app overrides) so restarting `kylver-shell.service` preserves notification policy seamlessly.

### 4.3 External System Service Reconnect Audit (`kylver-services`)

`tray`, `media`, `fcitx5`, `idle`, `notifications`, and `kylver-portal::settings` already subscribe to D-Bus `NameOwnerChanged` for service restarts. Audit and add matching reconnect / `NameOwnerChanged` resync loops to the remaining service watchers in `crates/kylver-services/src/`:

- **`pipewire`** — detect PipeWire/WirePlumber daemon disconnect and reconnect with bounded backoff, re-enumerating sinks, sources, and active streams (`pipewire.sec.pid`).
- **`network`** — subscribe to `NameOwnerChanged` for `org.freedesktop.NetworkManager` and refresh device/connection/VPN snapshots on reappearance.
- **`bluetooth`** — subscribe to `NameOwnerChanged` for `org.bluez` and re-enumerate adapters/paired devices on reappearance.
- **`power`** — subscribe to `NameOwnerChanged` for `org.freedesktop.UPower` and `org.freedesktop.UPower.PowerProfiles` / `net.hadess.PowerProfiles`.

### 4.4 `kylver-portal` Resilience

- Restarting `xdg-desktop-portal-kylver.service` alongside `kylver.service` cleanly closes active ScreenCast sessions (`Session.Closed`) while preserving rotating restore tokens on disk (`$XDG_STATE_HOME/kylver/portal-restore-tokens.json`).
- In `WaylandCaptureClient` (`crates/kylver-portal/src/wayland_capture/`), allow lazy re-spawn of the `kylver-pw-wl` worker thread on the next capture request if the previous worker exited due to a compositor disconnect.

---

## 5. Desktop State Snapshot & `xdg-session-management-v1`

### 5.1 Pure Layer-0 Runtime Session Snapshot

Define a versioned, pure serializable `SessionSnapshot` in Layer 0 (`kylver-tokens` for schema/TOML-or-JSON atomic I/O, `kylver-core` for extraction and restoration logic), stored at `$XDG_STATE_HOME/kylver/session-state.json` (`0o600`, atomic temp file + rename):

```json
{
  "schema_version": 1,
  "saved_at_unix_secs": 1797811200,
  "active_workspace": 2,
  "workspace_layouts": {
    "1": "kylver.master",
    "2": "kylver.scroll"
  },
  "night_light": {
    "enabled": true,
    "temperature_k": 4200,
    "mode": "manual"
  },
  "sessions": {
    "9f3c...opaque-id": {
      "app_id": "firefox",
      "desktop_id": "firefox.desktop",
      "last_seen_unix_secs": 1797811200,
      "toplevels": {
        "main-window": {
          "workspace": 2,
          "monitor_key": "dell-u2723qe-a1b2",
          "floating": false,
          "floating_rect": null,
          "maximized": false,
          "fullscreen": false,
          "stashed": false
        }
      }
    }
  }
}
```

- **Keying by `MonitorKey`:** Reference outputs by the Layer-0 `MonitorKey` contract from [Multi-Monitor Identity & Topology](./multi-monitor-identity-and-topology.md) (falling back to connector name until `#292` lands) so window restoration survives DRM output re-enumeration.
- **Persistence cadence:** Mark dirty on workspace switch, layout change, window placement/float/stash change, or session token mutation; flush with a 500 ms debounce timer plus an immediate synchronous flush on clean compositor shutdown (`SIGTERM` / `Action::Quit`).
- **Retention bounds:** Prune stale session entries beyond a configurable cap (e.g., max 64 sessions / 30-day TTL) so abandoned sessions never grow unbounded on disk.

### 5.2 `xdg-session-management-v1` Protocol Support

Upstream Wayland standardized **`xdg-session-management-v1`** to let clients restore window state and placement across compositor restarts, crashes, and reboots:

- **Protocol bindings (`protocols/`, `kylver-protocol`):**
  - Vendor `protocols/xdg-session-management-v1.xml` (mirroring `protocols/frog-color-management-v1.xml`) and generate server-side `wayland-scanner` bindings behind the `server` feature in `kylver-protocol`.
- **Pure reducer integration (`kylver-core`):**
  - Add pure session-store methods and actions (`RegisterSession`, `RemoveSession`, `RestoreToplevel`, `RecordToplevelPlacement`, `RemoveToplevelSession`) so placement restoration is 100% unit-testable without Smithay.
  - When a restored toplevel maps, seed its target workspace, output, floating state/geometry, maximized/fullscreen flags, and stash state **before** emitting the initial `Effect::ConfigureWindow` so the window appears in its exact previous slot with zero reflow or flicker.
- **Smithay dispatch (`crates/kylver-compositor/src/session_management.rs`):**
  - Advertise `xdg_session_manager_v1` globally to regular Wayland clients.
  - Enforce protocol invariants: reject duplicate live sessions for the same `session_id` with `xdg_session_manager_v1.error.in_use`, reject attaching two `xdg_toplevel_session_v1` objects to one `xdg_toplevel`, generate cryptographically random session IDs on `get_session(reason, None)`, and emit `created(id)` or `restored` accordingly.
  - Honor `reason::launch` vs `reason::recover` per spec and clean up live session ownership on client disconnect without deleting persisted placement entries.

### 5.3 Opt-In Application Relaunch (`[session].relaunch_on_restart`)

For applications that do not yet support Wayland client-side reconnect, add an **opt-in** `[session]` configuration toggle (`relaunch_on_restart = false` by default, with optional `relaunch_allowlist` / `relaunch_denylist` patterns):

- When enabled and `kylver` starts after a non-logout restart (detected when `$XDG_RUNTIME_DIR/kylver-session-logout` is absent and a recent `session-state.json` exists), `kylver` relaunches recorded `.desktop`-backed apps via `systemd-run --user --scope` (`app-*.scope` isolation, matching Window Stash expectations) once outputs and `kylver-shell` are ready.
- Applications supporting `xdg-session-management-v1` automatically reclaim their saved workspaces and geometries upon mapping.

---

## 6. Implementation Order & Crate Boundaries

Each milestone below is independently shippable and testable without breaking existing behavior:

| Order | Deliverable | Primary Crates / Files |
| --- | --- | --- |
| 1 | **Restart-Aware Session Supervision & Unit Graph** — pure `SessionWatchDecision`, systemd property/job monitoring, logout sentinel, `kylver.service` ↔ `kylver-shell.service` ↔ `xdg-desktop-portal-kylver.service` `Wants`/`PartOf` wiring, `ExecStopPost` cleanup move, `QT_WAYLAND_RECONNECT=1`, and D-Bus `AllowReplacement \| ReplaceExisting` takeover. | `crates/kylver-compositor/src/{session.rs,dbus.rs}`, `systemd/`, `crates/xtask/`, `crates/kylver-compositor/src/dbus/tests/packaging.rs` |
| 2 | **Systemd Socket Activation (`LISTEN_FDS`)** — `kylver-wayland.socket`, `kylver-control.socket`, session-held `wayland-1.lock`, quarantined `LISTEN_FDS` adoption in `kylver-protocol`, `WaylandListener` enum and inherited `IpcServer` support across backends, and `xtask` socket unit staging/verification. | `crates/kylver-protocol/src/ipc/`, `crates/kylver-compositor/src/{backend/,ipc/}`, `systemd/`, `crates/xtask/` |
| 3 | **Crash-Safe Lock & Window Stash Recovery** — `$XDG_RUNTIME_DIR/kylver-session-locked` fail-closed startup lock with `LockerSupervisor`, and `$XDG_RUNTIME_DIR/kylver-frozen-units.json` startup thaw sweep. | `crates/kylver-compositor/src/{session_lock/,stash/,backend/drm/startup.rs}` |
| 4 | **First-Party Client & External Service Reconnect** — `kylver-settings` Wayland/shell-bridge reconnect loop, `kylver-shell` startup retry + full bind re-sync + runtime DND state, `kylver-portal` lazy capture-worker reconnect, and `kylver-services` `NameOwnerChanged` / PipeWire reconnect hardening. | `crates/kylver-settings/`, `crates/kylver-shell-core/`, `crates/kylver-services/`, `crates/kylver-portal/` |
| 5 | **Desktop State Snapshot & `xdg-session-management-v1`** — Layer-0 `SessionSnapshot` schema + atomic persistence, `protocols/xdg-session-management-v1.xml` bindings, pure `kylver-core` restoration reducer actions, Smithay protocol host, and opt-in `.desktop` relaunch. | `protocols/`, `crates/kylver-tokens/`, `crates/kylver-core/`, `crates/kylver-protocol/`, `crates/kylver-compositor/` |

### Layering & `unsafe` Invariants

- **Layer 0 stays pure (`unsafe_code = "deny"`):** `SessionSnapshot` serialization, `SessionWatchDecision` state logic, and `xdg-session-management-v1` restoration rules live in `kylver-tokens` / `kylver-core` (or pure modules with zero Smithay/GPU deps).
- **Single quarantined `unsafe` site:** Only the `LISTEN_FDS` raw-FD wrapper (`OwnedFd::from_raw_fd`) in `kylver-protocol::ipc` requires `#[expect(unsafe_code, reason = "...")]` with a `// SAFETY:` proof after `LISTEN_PID` and `SO_ACCEPTCONN` validation.
- **`kylverctl` remains tiny:** No `tokio`, `zbus`, Smithay, or Rune dependencies added.

---

## 7. Verification Strategy

All tests run headlessly via `mise run test` (plus full packaging/VM validation via `mise run check` and `mise run qemu:arch:verify`):

1. **`SessionSupervisorBootstrap` state-machine tests (`crates/kylver-compositor/src/session.rs`):**
   - `active -> deactivating -> activating -> active` (manual restart) keeps the session running without calling `stop` or `unset-environment`.
   - `active -> deactivating -> auto-restart -> active` (crash recovery) keeps the session running.
   - `active -> inactive` with logout sentinel or settled `dead` state + no queued job runs full session teardown and unsets environment variables.
   - Terminal `failed` state (no queued restart job) and `SIGTERM` on `kylver --session` both tear down deterministically.
2. **Packaging & systemd unit verification (`crates/kylver-compositor/src/dbus/tests/packaging.rs`, `crates/xtask`):**
   - Assert `kylver-wayland.socket` and `kylver-control.socket` directives (`SocketMode=0600`, `FileDescriptorName=`, `RemoveOnStop=true`), `kylver.service` `Requires=`/`Wants=`/`QT_WAYLAND_RECONNECT=1`, absence of `ExecStopPost` env unsetting on `kylver.service`, and `PartOf=kylver.service` on shell and portal units.
3. **Hermetic `LISTEN_FDS` handover E2E (`crates/kylver-compositor/tests/session_lifecycle.rs`):**
   - Pre-bind Wayland and control Unix listeners in an isolated `TempDir`, launch headless `kylver` with `LISTEN_PID`/`LISTEN_FDS`/`LISTEN_FDNAMES`, verify `kylverctl status` and client connection, send `SIGTERM`, assert both socket paths still exist on disk, launch a second `kylver` inheriting the same FDs, and confirm a new client connects immediately.
4. **Crash-lock & crash-stash E2E tests:**
   - Pre-seed `$XDG_RUNTIME_DIR/kylver-session-locked`, start `kylver`, verify immediate `SessionLockPhase::Locking` and automatic `LockerSupervisor` spawn before any normal surface is mapped; verify marker is removed only after unlock.
   - Pre-seed `$XDG_RUNTIME_DIR/kylver-frozen-units.json` with mock `UnitFreezer`, verify startup calls `thaw_unit` for every recorded unit and deletes the manifest.
5. **`kylver-settings` reconnect integration test:**
   - Connect `kylver-settings` to a headless `kylver`, navigate to a non-default page (e.g., `displays`), terminate and restart `kylver` on the same socket, and assert `kylver-settings` stays alive on `displays` and commits a new `kylver_rune_surface_v1` frame.
6. **`xdg-session-management-v1` & `SessionSnapshot` tests:**
   - Pure `kylver-core` unit tests for snapshot serialization, retention pruning, and pre-configure placement restoration.
   - Headless Wayland protocol test: client creates session + names toplevel, moves to workspace 3 floating, compositor restarts, client calls `get_session(recover, id)` + `restore_toplevel`, and receives initial configure on workspace 3 with the saved floating geometry.
7. **Live QEMU Arch VM verification (`mise run qemu:arch:verify`):**
   - Boot a full `kylver-session.target` session, run `systemctl --user restart kylver.service`, and verify the session stays logged in with `kylver.service`, `kylver-shell.service`, and `xdg-desktop-portal-kylver.service` all returning `active`.
