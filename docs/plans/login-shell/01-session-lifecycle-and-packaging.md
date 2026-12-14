# Component 01: Session Lifecycle, Login Entry, Supervision & Packaging

This plan specifies **Component 01 (`P0 — Login Blocker`)** of `kylver-de`'s Full Login Shell Roadmap ([`README.md`](./README.md)): turning `kylver`, `kylver-shell`, `kylver-settings`, and `kylverctl` into a reliable, cleanly supervised Linux Wayland login session launchable from any display manager (GDM, SDDM, greetd) or bare TTY, with zero-bash session wiring, real Logout, graceful POSIX signal teardown, XDG autostart & keyring integration, layered `$XDG_DATA_DIRS` asset discovery, native Rust atomic packaging, and `kylverctl doctor` diagnostics.

Component 01 establishes the session lifecycle and trusted-shell foundation required by downstream components **C02** (lock recovery), **C06** (portal & Polkit service lifecycle), and **C07** (destructive power confirmation modals), while strictly preserving the 5-layer workspace DAG (`deny.toml`), `unsafe_code = "deny"`, Stage B Direct Scanout invariants, and GPU-free `kylver-shell` (`0 MiB` VRAM).

---

## Current State vs. Target State

| Capability Area | Current State in `kylver-de` | Target Component 01 State |
| --- | --- | --- |
| **Shell Ownership & Trust (`kylver_shell_v1`)** | `systemd/kylver-session.target` pulls in both `kylver.service` (`spawn_shell: true`) and `kylver-shell.service`; `ListeningSocket::accept()` assigns `ClientState::default()` (`is_trusted_shell: false`), so `kylver-shell.service` is rejected by `GlobalDispatch<KylverShellManagerV1, ()>::can_view` and double-spawns race | Explicit `ShellOwnershipMode::{CompositorOwned, ExternalSystemd, Disabled}`; compositor-owned `WAYLAND_SOCKET` pair with exponential-backoff crash supervisor + circuit breaker in standalone/DM mode, OR `--external-shell` authenticating `kylver-shell.service` via `SO_PEERCRED` (`uid` + canonical `/proc/<pid>/exe` + optional systemd cgroup check) with clean restart handoff |
| **Shell Crash Recovery** | `drm.rs` and `nested.rs` poll `shell_child.try_wait()`, log a warning, and set `shell_child = None`, leaving the desktop permanently without bar, launcher, or notifications | Pure deterministic `ShellSupervisor` (`250ms → 500ms → 1s → 2s → 4s` backoff, `30s` healthy reset window, `5` crashes in `60s` circuit breaker, live status in `CompositorSnapshot`, manual recovery via `kylverctl shell restart`) |
| **DM / TTY Entry & `systemd --user` Wiring** | `data/kylver.desktop` runs `/usr/bin/kylver` directly; no `kylver-session.target` bootstrap or teardown; `kylver.service` and `kylver-session.target` lack `xdg-desktop-autostart.target` and environment cleanup | Zero-bash native Rust `kylver --session` entrypoint (`data/kylver.desktop` executes `/usr/bin/kylver --session`) delegating cleanly to `kylver-session.target` when `systemd --user` + `kylver.service` are present, or supervising in-process on non-systemd hosts; guaranteed target stop + `systemctl --user unset-environment` on exit |
| **Activation Environment Propagation** | `sync_activation_environment` in `xwayland.rs` only runs when `XWaylandEvent::Ready` fires and omits `XDG_CURRENT_DESKTOP`, `XDG_SESSION_DESKTOP`, and `KYLVER_SOCKET` | Unconditional synchronous startup import of `WAYLAND_DISPLAY`, `KYLVER_SOCKET`, `XDG_CURRENT_DESKTOP=kylver`, `XDG_SESSION_DESKTOP=kylver`, `XDG_SESSION_TYPE=wayland`, `XCURSOR_THEME`, `XCURSOR_SIZE` **before** `SdNotifyGuard::notify_ready`; `DISPLAY` updated asynchronously on `XWaylandEvent::Ready`; unset cleanly on teardown |
| **POSIX Signals & Real Logout** | Zero `SIGTERM`/`SIGINT`/`SIGHUP` handlers in `kylver` or `kylver-shell`; `PowerActionKind::Logout` in `start_menu/state.rs` queues `ShellAction::Quit`, killing only `kylver-shell` while leaving `kylver` running | Async-signal-safe `signal-hook` self-pipe integrated into `drm.rs`, `nested.rs`, `headless.rs`, `kylver-shell-core`, and `kylver --session` for clean `STOPPING=1`, CTM reset, child reaping, and socket unlink; `kylver_shell_manager_v1.quit_session` (`v2`) wired end-to-end to `PowerActionKind::Logout` |
| **XWayland Resilience** | `XWaylandEvent::Error` only logs a warning; `XwmHandler::disconnected` cleans up windows but never respawns `Xwayland` | Bounded `XWaylandSupervisor` with exponential backoff (`500ms..8s`, `5` restarts / `60s` cap) that respawns `Xwayland` + `X11Wm` and refreshes `DISPLAY` in the session activation environment |
| **XDG Autostart & Keyring** | No XDG autostart runner or `xdg-desktop-autostart.target` ordering; no `gnome-keyring-daemon` unlock/env propagation | Systemd sessions delegate to `xdg-desktop-autostart.target` (no double-launch); standalone sessions run native Rust `AutostartRunner` (`$XDG_CONFIG_HOME/autostart` + `$XDG_CONFIG_DIRS/autostart` with `OnlyShowIn`/`NotShowIn`/`Hidden`/`TryExec` filtering); optional `gnome-keyring-daemon` startup & `SSH_AUTH_SOCK` / `GNOME_KEYRING_CONTROL` propagation |
| **Layered Asset Discovery & Config** | `ShellConfig::load_default()` ignores `/usr/share/kylver/shell.toml`; `kylver-tokens`, `kylver-luau`, `kylver-shell-core`, and `kylver-settings` hardcode `/usr/share/kylver/*` without `$XDG_DATA_DIRS` or `~/.local/share/kylver` | Unified Layer-0 `kylver_tokens::paths` XDG data search resolver (`$XDG_DATA_DIRS` ← `<exe>/../share/kylver` ← `~/.local/share/kylver` ← dev repo ← env/CLI ← `~/.config/kylver`); deep TOML table layering for `ShellConfig` (`/usr/share/kylver/shell.toml` ← local data ← `~/.config/kylver/shell.toml`) |
| **Packaging, D-Bus Activation & Diagnostics** | No install/uninstall target, no D-Bus `.service` files, no `Conflicts=` or `MALLOC_ARENA_MAX=2` in `kylver-shell.service`, no `kylverctl doctor` | Pure-Rust `crates/xtask` atomic installer/uninstaller (`--dry-run`, `--local`, `--destdir`, `--prefix`, `--purge-config`) tested in hermetic `TempDir` sandboxes, Arch `PKGBUILD`, D-Bus `.service` activation files, `MALLOC_ARENA_MAX=2` + `MALLOC_MMAP_THRESHOLD_=131072` + notification `Conflicts=`, and `kylverctl doctor` (`--json`, `--strict`) |

---

## Locked Architectural Decisions

1. **Zero `unsafe` Code & Edition 2024 Environment Safety:**
   - Workspace `unsafe_code = "deny"` and `allow_attributes = "deny"` remain untouched across every new module in Component 01.
   - Peer credential inspection uses safe `rustix::net::sockopt::socket_peercred` (`rustix` `"net"` feature) and `rustix::process::{getuid, kill_process}` (`rustix` `"process"` feature) — zero `libc` FFI or `unsafe` blocks.
   - Rust 2024 marks `std::env::set_var` / `std::env::remove_var` as `unsafe`. Session bootstrap MUST NEVER call `set_var`/`remove_var`; instead, `SessionEnv` is constructed as an immutable `BTreeMap<String, String>` and passed explicitly via `Command::envs(...)` to child processes, `systemctl --user set-environment KEY=VAL`, and `dbus-update-activation-environment`.
   - POSIX signal handling uses `signal-hook` (`0.3`, dual `MIT OR Apache-2.0`, compliant with `deny.toml`) via `signal_hook::low_level::pipe::register` into a non-blocking `UnixStream::pair()` — 100% safe Rust, immune to multi-threaded `tokio`/Vulkan/PipeWire thread signal masks where `signalfd` can miss signals delivered to worker threads.

2. **Explicit Two-Mode Shell Ownership (`ShellOwnershipMode`):**
   - `ShellOwnershipMode::CompositorOwned` (default for `kylver`, nested dev, bare TTY without systemd, and `--session --no-systemd`):
     - Compositor creates a `UnixStream::pair()`, clears `FD_CLOEXEC` with safe `rustix::io::fcntl_setfd`, spawns `kylver-shell` with `WAYLAND_SOCKET=<fd>`, and inserts the server end with `ClientState::trusted_shell()`.
     - Regular Wayland connections on `WAYLAND_DISPLAY` NEVER receive `is_trusted_shell = true`.
     - `ShellSupervisor` monitors child exit and restarts with bounded exponential backoff (`250ms` base, `2×` factor, `4s` cap, resets after `30s` uptime, opens circuit breaker after `5` crashes in `60s`).
   - `ShellOwnershipMode::ExternalSystemd` (`kylver --external-shell`, used by `systemd/kylver.service`):
     - Compositor NEVER spawns `kylver-shell`.
     - Incoming Wayland connections on `ListeningSocket` are inspected via `verify_external_shell_peer(&stream, &expected_shell_exe, current_uid)`:
       1. `SO_PEERCRED` returns `ucred.uid == current_uid` and `Some(pid)`.
       2. `std::fs::read_link(format!("/proc/{pid}/exe"))` does not end with `" (deleted)"` and `fs::canonicalize(peer_exe) == fs::canonicalize(expected_shell_exe)` (resolved via `resolve_shell_binary(config.shell_binary.as_deref())`).
       3. When `INVOCATION_ID` is present in the compositor environment (running under `systemd --user`), `/proc/{pid}/cgroup` is checked for `kylver-shell.service` (logged as a warning if cgroup v2 hierarchy differs, while UID + canonical executable equality remains mandatory).
     - Verified peers receive `ClientState::trusted_shell()`; all other clients receive `ClientState::default()`.
     - Reconnecting `kylver-shell.service` (e.g., after `systemctl --user restart kylver-shell.service`) cleanly replaces any dead manager binding in `ShellProtocolState` without restarting `kylver`.
   - `ShellOwnershipMode::Disabled` (`kylver --no-shell`): neither spawns nor trusts external shell connections.

3. **Zero-Bash Login Entry (`kylver --session`) & Deadlock-Free `systemd --user` Ordering:**
   - `data/kylver.desktop` invokes `Exec=/usr/bin/kylver --session` (`TryExec=/usr/bin/kylver`, `DesktopNames=kylver`).
   - When `kylver --session` launches from GDM, SDDM, greetd, or a TTY:
     - **Systemd-managed path** (when `--no-systemd` is not set, `systemctl --user` is reachable, and `kylver.service` is installed/loadable):
       1. Imports login/PAM variables (`XDG_SEAT`, `XDG_VTNR`, `XDG_SESSION_ID`, `XDG_SESSION_CLASS`, `LANG`, `PATH`) plus `XDG_CURRENT_DESKTOP=kylver`, `XDG_SESSION_DESKTOP=kylver`, `XDG_SESSION_TYPE=wayland` into `systemd --user`.
       2. Resets failed state on `kylver.service` and `kylver-shell.service`.
       3. Starts `kylver-session.target` and monitors `kylver.service` until clean exit or fatal stop; forwards `SIGTERM`/`SIGINT`/`SIGHUP` into teardown.
       4. On exit, runs `systemctl --user stop kylver-session.target graphical-session.target xdg-desktop-autostart.target` and unsets session env keys.
     - **Standalone in-process fallback path** (when `--no-systemd` is passed or `systemd --user` / `kylver.service` is unavailable):
       1. Runs the compositor directly in-process with `ShellOwnershipMode::CompositorOwned`.
       2. Publishes startup `SessionEnv` to D-Bus (and `systemd --user` if active) synchronously before `SdNotifyGuard::notify_ready`.
       3. Runs optional `KeyringBridge` unlock and native Rust `AutostartRunner` (skipped if `xdg-desktop-autostart.target` is active).
       4. On exit, runs `SessionLifecycle::teardown()` (stops shell child + XWayland, unsets env vars, resets CTM, removes sockets).
   - **Critical `Type=notify` Ordering Guarantee:** `kylver.service` MUST publish `WAYLAND_DISPLAY`, `KYLVER_SOCKET`, `XDG_CURRENT_DESKTOP`, `XDG_SESSION_DESKTOP`, `XDG_SESSION_TYPE`, `XCURSOR_THEME`, and `XCURSOR_SIZE` synchronously to `systemd --user` and D-Bus **before** calling `SdNotifyGuard::notify_ready(...)`. Because `kylver-shell.service` declares `After=kylver.service` and `ConditionEnvironment=WAYLAND_DISPLAY`, systemd evaluates `ConditionEnvironment` only after `kylver.service` sends `READY=1`, guaranteeing `WAYLAND_DISPLAY` is already populated.

4. **Protocol Backwards-Compatibility for Real Logout (`kylver_shell_manager_v1` v2):**
   - Bump `kylver_shell_manager_v1` in `protocols/kylver-shell-v1.xml` from `version="1"` to `version="2"` and add `<request name="quit_session" since="2"/>`.
   - `kylver-compositor` advertises version `2` and maps `Request::QuitSession` → `state.dispatch(Action::Quit)` (`Effect::QuitCompositor` → `state.should_quit = true`).
   - `kylver-shell-core` binds `version.min(2)`, keeps `ShellAction::Quit` strictly for exiting `kylver-shell` alone (used in tests/restarts), and adds `ShellAction::QuitSession` wired from `StartMenuState::trigger_power_action(PowerActionKind::Logout)` (and ready for Component 07 confirmation modals and Component 08 `kylver.power`).

5. **Single Source of Truth for XDG Paths & Layered TOML (`kylver-tokens::paths`):**
   - All 5 workspace layers depend on Layer 0 (`kylver-tokens`). Adding `crates/kylver-tokens/src/paths.rs` provides one tested, allocation-light resolver for `$XDG_DATA_DIRS`, `$XDG_DATA_HOME`, `$XDG_CONFIG_HOME`, `$XDG_STATE_HOME`, `$XDG_CACHE_HOME`, and prefix-relative `<exe_dir>/../share/kylver` across `kylver-tokens`, `kylver-services`, `kylver-luau`, `kylver-shell-core`, `kylver-settings`, and `kylverctl`.
   - `ShellConfig` adopts deep TOML table layering (`system /usr/share/kylver/shell.toml` ← `$XDG_DATA_DIRS` ← `~/.local/share/kylver/shell.toml` ← `~/.config/kylver/shell.toml`), while mutations from `kylver-settings` continue writing atomically only to `~/.config/kylver/shell.toml`.

6. **RuneShell-Grade Packaging & Memory Hygiene — Adapted to Zero-Bash Rust:**
   - Adopt RuneShell's proven production unit practices (`MALLOC_ARENA_MAX=2`, `MALLOC_MMAP_THRESHOLD_=131072`, notification daemon `Conflicts=mako.service dunst.service swaync.service hokum.service`, D-Bus `.service` activation with `# managed-by: kylver` marker, atomic staging + backup/rollback directory swaps, `--dry-run`, and hermetic `TempDir` integration tests).
   - Implement the installer/uninstaller as a pure-Rust workspace tool (`crates/xtask`, using only `std` + `clap` + `anyhow`) invoked via `mise run install-local`, `mise run uninstall-local`, `mise run install-destdir`, and `packaging/arch/PKGBUILD` — zero bash scripts to maintain or shellcheck.
   - Keep `kylverctl` strictly within Layer 4 dependency boundaries: `kylverctl doctor` uses only `std`, `kylver-protocol`, `kylver-tokens`, and `serde_json` (zero `tokio`, `zbus`, `smithay`, `rune`, or `mlua`).

---

## Parallel Execution Schedule & Dependency DAG

Work packages within the same **Wave** own strictly disjoint files/crates so they can execute concurrently across git worktrees or agents without merge conflicts.

```mermaid
flowchart TD
    WP0["Wave 01-0: WP-01-0 Protocol v2 (quit_session), XDG Paths & Workspace Deps"]

    subgraph Wave1["Wave 01-1 — Core Primitives & Independent Subsystems (4 Parallel)"]
        WP1["WP-01-1: Shell Ownership, SO_PEERCRED Trust & Crash Supervisor"]
        WP2["WP-01-2: POSIX Signal Pipe, Session Env, XDG Autostart & Keyring"]
        WP3["WP-01-3: kylver-shell Real Logout & Signal Shutdown"]
        WP4["WP-01-4: Layered shell.toml & XDG_DATA_DIRS Asset Discovery"]
    end

    subgraph Wave2["Wave 01-2 — XWayland Resilience & Native Packaging (2 Parallel)"]
        WP5["WP-01-5: Bounded XWayland Crash Auto-Restart & Async DISPLAY Sync"]
        WP6["WP-01-6: Systemd Units, D-Bus Activation, xtask Installer & PKGBUILD"]
    end

    subgraph Wave3["Wave 01-3 — Runtime Cutover & Diagnostics (2 Parallel)"]
        WP7["WP-01-7: Compositor Backends, kylver --session Entry & IPC"]
        WP8["WP-01-8: kylverctl doctor Diagnostics & shell restart CLI"]
    end

    WP9["Wave 01-4: WP-01-9 E2E Session Lifecycle Tests & Architecture Docs"]

    WP0 --> WP1
    WP0 --> WP2
    WP0 --> WP3
    WP0 --> WP4

    WP2 --> WP5
    WP0 --> WP6
    WP4 --> WP6

    WP1 --> WP7
    WP2 --> WP7
    WP5 --> WP7

    WP0 --> WP8
    WP4 --> WP8
    WP6 --> WP8

    WP3 --> WP9
    WP6 --> WP9
    WP7 --> WP9
    WP8 --> WP9
```

### Workstream Summary

| Workstream | Focus Area | Work Packages |
| --- | --- | --- |
| **WS-Protocol & Paths** | `kylver_shell_v1` v2 `quit_session`, `ControlRequest::ShellRestart`, `CompositorSnapshot` supervision fields, `kylver_tokens::paths` | `WP-01-0` |
| **WS-Shell Supervision** | `ShellOwnershipMode`, `SO_PEERCRED` + `/proc/<pid>/exe` verifier, exponential-backoff `ShellSupervisor`, `kylver-shell` logout & signal exit | `WP-01-1` ∥ `WP-01-3` → `WP-01-7` |
| **WS-Session & Daemons** | `signal-hook` self-pipe, unconditional `SessionEnv` sync, XDG autostart, keyring unlock, bounded XWayland restart, `kylver --session` | `WP-01-2` → `WP-01-5` → `WP-01-7` |
| **WS-Assets, Packaging & Doctor** | Deep-layered `ShellConfig`, `$XDG_DATA_DIRS` resolution, systemd/D-Bus units, pure-Rust `xtask` installer, Arch `PKGBUILD`, `kylverctl doctor` | `WP-01-4` → `WP-01-6` → `WP-01-8` |
| **WS-Verification** | End-to-end two-process logout, crash-loop recovery, external-shell trust, signal teardown, and docs | `WP-01-9` |

---

## Detailed Work Packages (Waves 01-0 to 01-4)

### Wave 01-0 — Protocol, Shared Paths & Workspace Foundation (Sequential Gate)

#### `WP-01-0`: Protocol v2 (`quit_session`), Shared XDG Path Resolver & Workspace Dependencies
- **Owns:** `Cargo.toml`, `Cargo.lock`, `protocols/kylver-shell-v1.xml`, `crates/kylver-protocol/src/{ipc.rs,wayland.rs}`, `crates/kylver-tokens/src/{lib.rs,paths.rs}`
- **Depends on:** None
- **Reference sources:** [`protocols/kylver-shell-v1.xml`](../../../protocols/kylver-shell-v1.xml), [`crates/kylver-protocol/src/ipc.rs`](../../../crates/kylver-protocol/src/ipc.rs), [`crates/kylver-protocol/src/wayland.rs`](../../../crates/kylver-protocol/src/wayland.rs), [`crates/kylver-tokens/src/loader.rs`](../../../crates/kylver-tokens/src/loader.rs)
- **Tasks:**
  1. **Workspace dependencies (`Cargo.toml`):**
     - Add `signal-hook = "0.3"` to `[workspace.dependencies]` (MIT/Apache-2.0, zero `unsafe` in Kylver crates).
     - Enable `rustix` features `["fs", "net", "process"]` in `[workspace.dependencies]` (or crate-locally in `kylver-compositor`) for safe `socket_peercred`, `getuid`, and `kill_process`.
  2. **Protocol v2 (`protocols/kylver-shell-v1.xml` & `crates/kylver-protocol/src/wayland.rs`):**
     - Bump `<interface name="kylver_shell_manager_v1" version="2">` and append:
       ```xml
       <request name="quit_session" since="2">
         <description summary="request the compositor to end the user session cleanly">
           Asks the compositor to perform a graceful logout shutdown (equivalent to
           `Action::Quit` / `kylverctl quit`), tearing down the compositor, shell,
           and systemd session targets cleanly.
         </description>
       </request>
       ```
     - Update compile-time request exhaustive match tests in `crates/kylver-protocol/src/wayland.rs` to cover `ManagerRequest::QuitSession`.
  3. **IPC control & snapshot extensions (`crates/kylver-protocol/src/ipc.rs`):**
     - Add `ControlRequest::ShellRestart` (`#[serde(rename = "shell-restart")]`) so `kylverctl shell restart` can reset an open `ShellSupervisor` circuit breaker and respawn `kylver-shell` in `CompositorOwned` mode (or return a clear hint to run `systemctl --user restart kylver-shell.service` in `ExternalSystemd` mode).
     - Add optional backwards-compatible (`#[serde(default, skip_serializing_if = "Option::is_none")]`) telemetry fields to `CompositorSnapshot`:
       - `shell_ownership_mode: Option<String>` (`"compositor-owned"` | `"external-systemd"` | `"disabled"`)
       - `shell_supervisor_state: Option<String>` (`"running"` | `"backoff"` | `"circuit-open"` | `"external"` | `"disabled"`)
       - `shell_restart_count: Option<u32>`
       - `xwayland_restart_count: Option<u32>`
     - Add `sd_notify_status(status: &str)` helper alongside existing `sd_notify_ready` / `sd_notify_stopping` for updating systemd status text (e.g., when XWayland becomes ready or shell circuit breaker trips).
  4. **Unified Layer-0 XDG resolver (`crates/kylver-tokens/src/paths.rs`):**
     - Implement pure, environment-injectable (`XdgEnv`) path resolution helpers and re-export from `crates/kylver-tokens/src/lib.rs`:
       ```rust
       pub const SYSTEM_DATA_SUBDIR: &str = "kylver";
       pub const DEFAULT_XDG_DATA_DIRS: &str = "/usr/local/share:/usr/share";
       pub const DEFAULT_XDG_CONFIG_DIRS: &str = "/etc/xdg";

       #[derive(Debug, Clone, Default)]
       pub struct XdgEnv {
           pub home: Option<PathBuf>,
           pub xdg_config_home: Option<PathBuf>,
           pub xdg_config_dirs: Option<String>,
           pub xdg_data_home: Option<PathBuf>,
           pub xdg_data_dirs: Option<String>,
           pub xdg_state_home: Option<PathBuf>,
           pub xdg_cache_home: Option<PathBuf>,
           pub exe_dir: Option<PathBuf>,
           pub cwd: Option<PathBuf>,
       }

       /// Returns deduplicated data roots for `kylver/<subdir>` in ascending precedence:
       /// 1. `$XDG_DATA_DIRS` entries (reversed, so `/usr/share/kylver/<subdir>` is lowest
       ///    and `/usr/local/share/kylver/<subdir>` overrides it)
       /// 2. `<exe_dir>/../share/kylver/<subdir>` (relocatable prefix installs)
       /// 3. `$XDG_DATA_HOME/kylver/<subdir>` (fallback `~/.local/share/kylver/<subdir>`)
       pub fn kylver_data_dirs(env: &XdgEnv, subdir: &str) -> Vec<PathBuf>;

       /// Same as `kylver_data_dirs`, followed by optional dev checkout (`./<subdir>`,
       /// `<exe_dir>/../../<subdir>`), optional explicit env/CLI override, and finally
       /// `$XDG_CONFIG_HOME/kylver/<subdir>` as highest precedence.
       pub fn kylver_layered_asset_dirs(
           env: &XdgEnv,
           subdir: &str,
           env_override: Option<&Path>,
           explicit_override: Option<&Path>,
           include_dev_tree: bool,
       ) -> Vec<PathBuf>;

       /// Returns ascending-precedence file candidates for system/data defaults such as
       /// `shell.toml` or `theme.toml` (e.g. `/usr/share/kylver/shell.toml` ->
       /// `/usr/local/share/kylver/shell.toml` -> `~/.local/share/kylver/shell.toml`).
       pub fn kylver_data_file_candidates(env: &XdgEnv, rel_file: &str) -> Vec<PathBuf>;
       ```
- **Done criteria:** `cargo check --workspace --all-targets --all-features` and `mise run deny` pass; unit tests verify `kylver_shell_manager_v1::Request::QuitSession`, `ControlRequest::ShellRestart` serde round-trip, backwards-compatible `CompositorSnapshot` deserialization without new fields, and `XdgEnv` precedence/deduplication across custom `$XDG_DATA_DIRS`, missing vars, and relocatable prefixes.

---

### Wave 01-1 — Core Primitives & Independent Subsystems (4 Parallel Workstreams)

#### `WP-01-1`: Unified Shell Ownership, `SO_PEERCRED` Trust Verifier & Crash-Loop Supervisor
- **Owns:** `crates/kylver-compositor/src/shell_supervisor.rs`, `crates/kylver-compositor/src/shell_protocol.rs`, `crates/kylver-compositor/src/state.rs` (only `ClientState`, `KylverState` shell manager version `2` + telemetry + `QuitSession` dispatch)
- **Depends on:** `WP-01-0`
- **Reference sources:** [`crates/kylver-compositor/src/shell_protocol.rs`](../../../crates/kylver-compositor/src/shell_protocol.rs), [`crates/kylver-compositor/src/state.rs`](../../../crates/kylver-compositor/src/state.rs)
- **Tasks:**
  1. **Define `ShellOwnershipMode` and `ShellSupervisor` (`crates/kylver-compositor/src/shell_supervisor.rs`):**
     - Implement pure, clock-injected `ShellSupervisorPolicy` and `ShellSupervisorState`:
       ```rust
       #[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
       pub enum ShellOwnershipMode {
           #[default]
           CompositorOwned,
           ExternalSystemd,
           Disabled,
       }

       #[derive(Debug, Clone, Copy, PartialEq, Eq)]
       pub struct SupervisorPolicy {
           pub initial_backoff: Duration,       // 250ms
           pub max_backoff: Duration,           // 4s
           pub healthy_reset_window: Duration,  // 30s
           pub crash_window: Duration,          // 60s
           pub max_crashes_in_window: usize,    // 5
       }

       #[derive(Debug, Clone, Copy, PartialEq, Eq)]
       pub enum SupervisorStatus {
           Disabled,
           External,
           Idle,
           Running { pid: u32 },
           BackoffPending { attempt: u32, restart_at: Instant },
           CircuitOpen { crashes_in_window: usize },
       }
       ```
     - Implement `ShellSupervisor`:
       - `start_initial(&mut self, display: &DisplayHandle, socket_name: &str, env: &SessionEnv, now: Instant)`
       - `poll(&mut self, display: &DisplayHandle, socket_name: &str, env: &SessionEnv, now: Instant) -> SupervisorPollOutcome` (reaps exited `Child` via `try_wait()`, records crash or resets backoff if uptime `>= healthy_reset_window`, spawns replacement once `now >= restart_at`, or transitions to `CircuitOpen` and logs actionable recovery hint `kylverctl shell restart`).
       - `next_wakeup(&self, now: Instant) -> Option<Duration>` so `drm.rs` / `headless.rs` `calloop` timeout wakes right when a backoff timer expires without busy-spinning.
       - `force_restart(&mut self, display: &DisplayHandle, socket_name: &str, env: &SessionEnv, now: Instant) -> anyhow::Result<()>` (resets circuit breaker, terminates any live child cleanly, spawns fresh `kylver-shell`).
       - `shutdown(&mut self, grace: Duration)`: sends `SIGTERM` via safe `rustix::process::kill_process(Pid::from_raw(pid), Signal::Term)`, polls `try_wait()` up to `grace` (`2s`), then sends `SIGKILL` + blocking `wait()` so zero orphaned `kylver-shell` processes survive compositor exit.
  2. **Implement `SO_PEERCRED` + canonical executable verification (`crates/kylver-compositor/src/shell_protocol.rs`):**
     - Define `ExternalShellTrustConfig { expected_uid: Uid, expected_exe: PathBuf, require_systemd_unit: Option<String> }` and `TrustDecision::{TrustedShell { pid: i32, exe: PathBuf }, Untrusted { reason: TrustRejectionReason }}`.
     - Implement `classify_accepted_client(stream: &UnixStream, mode: ShellOwnershipMode, trust: Option<&ExternalShellTrustConfig>) -> ClientState`:
       - In `CompositorOwned` or `Disabled`: always returns `ClientState::default()` (`is_trusted_shell: false`).
       - In `ExternalSystemd`: reads `rustix::net::sockopt::socket_peercred(stream)`, verifies `ucred.uid == expected_uid` and `ucred.pid` is `Some(pid)`, reads `/proc/{pid}/exe`, rejects deleted executables (`(deleted)` suffix), compares `fs::canonicalize(peer_exe) == fs::canonicalize(expected_exe)`, and checks `/proc/{pid}/cgroup` when `require_systemd_unit` is set (warning on cgroup mismatch, never silently weakening UID+exe equality).
       - Split pure predicate `verify_peer_identity(uid, expected_uid, peer_exe_link, expected_exe_canon)` for hermetic unit testing without touching `/proc`.
     - Update `spawn_trusted_shell_with_args` to accept extra session env pairs (`&[(String, String)]`) so `kylver-shell` inherits `KYLVER_SOCKET`, `XDG_CURRENT_DESKTOP=kylver`, `XDG_SESSION_DESKTOP=kylver`, and keyring variables cleanly without relying on `std::env::set_var`.
     - Advertise `kylver_shell_manager_v1` at version `2` in `state.rs` (`create_global::<Self, KylverShellManagerV1, _>(&display_handle, 2, ())`), and handle `kylver_shell_manager_v1::Request::QuitSession` in `shell_protocol.rs` by dispatching `Action::Quit`.
     - Ensure `ShellProtocolState::register_manager` cleanly prunes dead managers and resets `last_snapshot_json = None` so a restarted `kylver-shell.service` immediately receives a full `state_snapshot` and `theme_changed`.
- **Done criteria:** Zero `unsafe` blocks; unit tests verify exponential backoff schedule (`250ms -> 500ms -> 1s -> 2s -> 4s`), healthy-uptime reset (`>= 30s`), circuit-breaker trip (`5` crashes in `60s`), `force_restart` reset, `verify_peer_identity` (matching UID + canonical exe accepted; wrong UID, wrong exe, symlink mismatch, `(deleted)` exe all rejected), and `QuitSession` dispatching `Action::Quit` → `state.should_quit == true`.

#### `WP-01-2`: POSIX Signal Pipe, Session Env Sync, Native XDG Autostart & Keyring Bridge
- **Owns:** `crates/kylver-compositor/src/{signals.rs,session.rs,autostart.rs,keyring.rs}`, `crates/kylver-compositor/Cargo.toml` (add `signal-hook.workspace = true`)
- **Depends on:** `WP-01-0`
- **Reference sources:** [`crates/kylver-compositor/src/xwayland.rs`](../../../crates/kylver-compositor/src/xwayland.rs) (`sync_activation_environment`), [`crates/kylver-compositor/src/cursor_theme.rs`](../../../crates/kylver-compositor/src/cursor_theme.rs), [`crates/kylver-protocol/src/ipc.rs`](../../../crates/kylver-protocol/src/ipc.rs)
- **Tasks:**
  1. **Async-signal-safe POSIX signal source (`crates/kylver-compositor/src/signals.rs`):**
     - Implement `ShutdownSignalWatcher` backed by `UnixStream::pair()` (both ends non-blocking + `CLOEXEC`) and `signal_hook::low_level::pipe::register` for `SIGTERM`, `SIGINT`, and `SIGHUP`:
       - `poll_fd(&self) -> anyhow::Result<OwnedFd>` for zero-CPU `calloop::generic::Generic` registration in `drm.rs` and `headless.rs`.
       - `drain_signal(&self) -> Option<ReceivedSignal>` (`Term` | `Int` | `Hup`) for non-blocking checks in both `calloop` callbacks and `nested.rs`'s `winit` loop.
       - Safe RAII unregister on `Drop` via `signal_hook::low_level::unregister(SigId)`.
  2. **Session Environment & Activation Sync (`crates/kylver-compositor/src/session.rs`):**
     - Define `SESSION_ENV_KEYS`: `["WAYLAND_DISPLAY", "DISPLAY", "KYLVER_SOCKET", "XDG_CURRENT_DESKTOP", "XDG_SESSION_DESKTOP", "XDG_SESSION_TYPE", "XCURSOR_THEME", "XCURSOR_SIZE"]`.
     - Define immutable `SessionEnv` (`BTreeMap<String, String>`) builder (`SessionEnv::for_compositor(wayland_display, control_socket, cursor_theme, cursor_size, extra_env)`):
       - Sets `XDG_CURRENT_DESKTOP="kylver"`, `XDG_SESSION_DESKTOP="kylver"`, `XDG_SESSION_TYPE="wayland"`, `WAYLAND_DISPLAY`, `KYLVER_SOCKET` (when present), `XCURSOR_THEME`, `XCURSOR_SIZE`, plus any keyring exports (`GNOME_KEYRING_CONTROL`, `SSH_AUTH_SOCK`).
     - Implement `SessionEnvSync` with injectable command runner (`CommandRunner` trait for unit tests):
       - `publish_startup(&self, env: &SessionEnv)`: runs **synchronously** (bounded `3s` timeout per child) `systemctl --user set-environment K=V...` (when systemd user manager is reachable) and `dbus-update-activation-environment --systemd WAYLAND_DISPLAY KYLVER_SOCKET XDG_CURRENT_DESKTOP XDG_SESSION_DESKTOP XDG_SESSION_TYPE XCURSOR_THEME XCURSOR_SIZE` (passing values via `.envs(env.as_map())`, zero `set_var`).
       - `publish_xwayland_display(&self, display: &str)`: updates `DISPLAY` asynchronously in `systemd --user` and D-Bus when `XWaylandEvent::Ready` fires.
       - `unset_session_env(&self)`: runs `systemctl --user unset-environment WAYLAND_DISPLAY DISPLAY KYLVER_SOCKET XDG_CURRENT_DESKTOP XDG_SESSION_DESKTOP XDG_SESSION_TYPE XCURSOR_THEME XCURSOR_SIZE` on session exit.
     - Implement `SessionSupervisorBootstrap` (`run_session_entry(...)` backing `kylver --session`):
       - Detects whether `systemd --user` is active AND `kylver.service` is installed (`systemctl --user cat kylver.service` exit `0`).
       - If systemd-managed (and `--no-systemd` is false): imports PAM/TTY session vars (`XDG_SEAT`, `XDG_VTNR`, `XDG_SESSION_ID`, `XDG_SESSION_CLASS`, `LANG`, `PATH`, `XDG_CURRENT_DESKTOP=kylver`, `XDG_SESSION_DESKTOP=kylver`, `XDG_SESSION_TYPE=wayland`), resets failed state, starts `kylver-session.target`, waits for `kylver.service` termination (watching `ShutdownSignalWatcher` so `SIGTERM`/`SIGINT`/`SIGHUP` from the DM stops the target cleanly), then runs `systemctl --user stop kylver-session.target graphical-session.target xdg-desktop-autostart.target` + `unset_session_env()`.
       - Otherwise returns `SessionEntryAction::RunInProcess` so `kylver` runs directly in-process with `ShellOwnershipMode::CompositorOwned`, `SessionEnvSync`, `KeyringBridge`, and `AutostartRunner`.
  3. **Native Rust XDG Autostart (`crates/kylver-compositor/src/autostart.rs`):**
     - Pure desktop-entry parser & filter per Freedesktop Autostart Specification v0.5:
       - `discover_autostart_entries(config_home: Option<&Path>, config_dirs: &[PathBuf], desktop_names: &[&str], path_env: Option<&OsStr>) -> Vec<AutostartEntry>`:
         - User `$XDG_CONFIG_HOME/autostart/<name>.desktop` completely shadows `/etc/xdg/autostart/<name>.desktop` (even if the user file sets `Hidden=true`, disabling the system entry!).
         - Evaluates `Hidden=true`, `X-GNOME-Autostart-enabled=false`, `Type=Application`, `OnlyShowIn`, `NotShowIn`, and `TryExec` (absolute path or `$PATH` executable check).
         - Parses `Exec=` quoting and strips Desktop Entry field codes (`%f`, `%F`, `%u`, `%U`, `%d`, `%D`, `%n`, `%N`, `%i`, `%c`, `%k`, `%v`, `%m`, unescaping `%%` → `%`).
         - Parses optional `Path=` working dir and `X-GNOME-Autostart-Delay` (clamped `0..=30s`).
       - `AutostartRunner::launch_if_not_systemd_managed(env: &SessionEnv, systemd_autostart_active: bool)`:
         - Skips launch when `systemd_autostart_active == true` (preventing double-launch alongside `xdg-desktop-autostart.target`).
         - Otherwise spawns detached processes with `env` (`WAYLAND_SOCKET` removed, `Stdin/Stdout/Stderr::null()`), honoring delayed entries via lightweight non-blocking timer tasks.
  4. **Keyring / Secrets Integration (`crates/kylver-compositor/src/keyring.rs`):**
     - Implement `parse_keyring_env_output(stdout: &str) -> Vec<(String, String)>` whitelisting only `GNOME_KEYRING_CONTROL`, `GNOME_KEYRING_PID`, and `SSH_AUTH_SOCK` (ignoring malformed/arbitrary lines).
     - Implement `try_unlock_keyring(existing_ssh_auth_sock: bool) -> Vec<(String, String)>`:
       - Checks if `gnome-keyring-daemon` exists on `$PATH`.
       - Runs `gnome-keyring-daemon --start --components=pkcs11,secrets` (adding `,ssh` only when `!existing_ssh_auth_sock`) with a `2s` timeout.
       - Returns parsed env pairs to merge into `SessionEnv` prior to `SessionEnvSync::publish_startup`, degrading silently when absent.
- **Done criteria:** Zero `unsafe` blocks; unit tests cover `ShutdownSignalWatcher` pipe wakeups, `SessionEnvSync` command sequences with a mock runner (verifying startup includes `XDG_CURRENT_DESKTOP=kylver`, `KYLVER_SOCKET`, `WAYLAND_DISPLAY` and teardown unsets all keys), `AutostartRunner` shadowing (`Hidden=true` override), `OnlyShowIn`/`NotShowIn`, `TryExec`, `Exec=` quoting/field-code stripping, `systemd_autostart_active` suppression, and `parse_keyring_env_output` whitelist filtering.

#### `WP-01-3`: `kylver-shell` Real Logout (`QuitSession`) & Graceful POSIX Signal Shutdown
- **Owns:** `crates/kylver-shell-core/src/{surface.rs,wayland.rs,host.rs,signals.rs}`, `crates/kylver-shell-core/Cargo.toml` (add `signal-hook.workspace = true`), `crates/kylver-shell-ui/src/start_menu/{state.rs,mod.rs}`, `crates/kylver-shell/src/main.rs`
- **Depends on:** `WP-01-0`
- **Reference sources:** [`crates/kylver-shell-core/src/host/mod.rs`](../../../crates/kylver-shell-core/src/host/mod.rs), [`crates/kylver-shell-core/src/wayland.rs`](../../../crates/kylver-shell-core/src/wayland.rs), [`crates/kylver-shell-ui/src/start_menu/state.rs`](../../../crates/kylver-shell-ui/src/start_menu/state.rs), [`crates/kylver-shell/src/main.rs`](../../../crates/kylver-shell/src/main.rs)
- **Tasks:**
  1. **Bind `kylver_shell_manager_v1` v2 & expose `quit_session()` (`crates/kylver-shell-core/src/wayland.rs`):**
     - Update registry bind in `Dispatch<wl_registry::WlRegistry, ()>`: bind `version.min(2)` (instead of `version.min(1)`), recording negotiated manager version.
     - Add `pub fn quit_session(&self) -> bool` on `WaylandShellState`: if `manager` is bound with `manager.version() >= 2`, invoke `manager.quit_session()` and return `true`; otherwise log a warning and return `false`.
  2. **Distinguish `ShellAction::Quit` vs `ShellAction::QuitSession` (`crates/kylver-shell-core/src/{surface.rs,host.rs}`):**
     - Add `ShellAction::QuitSession` variant to `ShellAction` in `surface.rs`.
     - Add `fn quit_session(&self) -> bool` to `HostTransport` (implemented by `WaylandShellState` and `MockTransport` in `host.rs`).
     - In `HostRuntime::handle_action`:
       - `ShellAction::Quit` retains existing behavior (`self.should_quit = true`, exiting only `kylver-shell`).
       - `ShellAction::QuitSession` calls `let sent = self.wayland.quit_session();`: if `sent`, flushes the Wayland connection cleanly and waits for compositor disconnect (preventing a race where `kylver-shell` exits early and triggers `ShellSupervisor` respawn right before the compositor exits!); if `!sent` (older v1 compositor or mock without manager), falls back to `self.should_quit = true`.
  3. **Wire `PowerActionKind::Logout` (`crates/kylver-shell-ui/src/start_menu/{state.rs,mod.rs}`):**
     - Update `StartMenuState::trigger_power_action`:
       ```rust
       PowerActionKind::Logout => {
           self.dismiss(tx);
           self.queue_action(ShellAction::QuitSession);
       }
       ```
     - Update `crates/kylver-shell-ui/src/start_menu/mod.rs` test asserting Logout dispatches `ShellAction::QuitSession`.
  4. **Graceful POSIX signals in `kylver-shell` (`crates/kylver-shell-core/src/signals.rs`, `host.rs`):**
     - Register `signal_hook::low_level::pipe::register` for `SIGTERM`, `SIGINT`, and `SIGHUP` into a non-blocking `UnixStream::pair()` and attach it to `ShellHost::run_with_client`'s `calloop::EventLoop` as a `Generic` read source.
     - On signal arrival: log signal name, set `rt.should_quit = true`, break cleanly out of the loop so `sd_notify_stopping()`, `runtime.shutdown()`, Wayland flush, and `TempConfigGuard` / `ExtensionHotReloadGuard` drop handlers all execute deterministically with exit code `0`.
- **Done criteria:** Zero `unsafe` blocks; unit tests verify `StartMenuState` Logout emits `ShellAction::QuitSession`, `HostRuntime` forwards `ShellAction::QuitSession` to `HostTransport::quit_session()` without premature shell exit, v1 fallback sets `should_quit`, and `ShellHost` exits cleanly (`Ok(())`) upon receiving a signal event on its `calloop` pipe source.

#### `WP-01-4`: Layered `shell.toml` & Unified `$XDG_DATA_DIRS` Asset Discovery
- **Owns:** `crates/kylver-tokens/src/{loader.rs,wallpaper.rs}`, `crates/kylver-services/src/{config.rs,lib.rs,theme.rs}`, `crates/kylver-luau/src/{layout.rs,workflow.rs,decoration.rs}`, `crates/kylver-shell-core/src/luau_host.rs`, `crates/kylver-settings/src/host.rs`
- **Depends on:** `WP-01-0`
- **Reference sources:** [`crates/kylver-services/src/config.rs`](../../../crates/kylver-services/src/config.rs), [`crates/kylver-tokens/src/loader.rs`](../../../crates/kylver-tokens/src/loader.rs), [`crates/kylver-luau/src/layout.rs`](../../../crates/kylver-luau/src/layout.rs), [`crates/kylver-shell-core/src/luau_host.rs`](../../../crates/kylver-shell-core/src/luau_host.rs), [`crates/kylver-settings/src/host.rs`](../../../crates/kylver-settings/src/host.rs)
- **Tasks:**
  1. **Layered `ShellConfig` (`crates/kylver-services/src/{config.rs,lib.rs}`):**
     - Add `pub const SYSTEM_SHELL_CONFIG_PATH: &str = "/usr/share/kylver/shell.toml";`.
     - Implement recursive TOML table merge `merge_toml_tables(base: &mut toml::Table, overlay: toml::Table)` (tables merge key-by-key recursively; scalars and arrays in `overlay` replace `base`).
     - Implement `ShellConfig::load_layered(layer_paths: &[PathBuf]) -> Result<Self, ServiceError>` and `ShellConfig::load_default()`:
       - Loads ascending layers from `kylver_tokens::paths::kylver_data_file_candidates(&XdgEnv::from_env(), "shell.toml")` (covering `/usr/share/kylver/shell.toml`, `/usr/local/share/kylver/shell.toml`, `~/.local/share/kylver/shell.toml`) followed by `default_shell_config_path()` (`~/.config/kylver/shell.toml`), skipping missing files and warning (without aborting startup) if an individual layer has invalid TOML.
     - Add `system_shell_configs: Vec<PathBuf>` to `ServicePaths` (populated in `ServicePaths::live()`, isolated in `ServicePaths::in_dir()`, empty in `ServicePaths::offline()`).
     - Ensure `ShellConfig::save_atomic` always writes only to the user path (`~/.config/kylver/shell.toml`), never mutating `/usr/share/kylver/` or `~/.local/share/kylver/`.
  2. **`$XDG_DATA_DIRS` + `~/.local/share/kylver` in `kylver-tokens` (`loader.rs`, `wallpaper.rs`):**
     - Update `default_themes_dirs()` to use `kylver_data_dirs(&XdgEnv::from_env(), "themes")` + `user_themes_dir()`.
     - Update `ThemeStore::load_default()` (and `kylver-services/src/theme.rs`) to layer all existing `theme.toml` files from `kylver_data_file_candidates(..., "theme.toml")` before applying `user_theme_path()` so local installs (`~/.local/share/kylver/theme.toml`) and distro defaults (`/usr/share/kylver/theme.toml`) both work transparently.
     - Update `default_wallpaper_dirs()` to preserve priority: `~/.config/kylver/wallpapers` → `~/Pictures/Wallpapers` → `~/.local/share/kylver/wallpapers` → `$XDG_DATA_DIRS` `kylver/wallpapers` (including `/usr/share/kylver/wallpapers`).
  3. **`$XDG_DATA_DIRS` + `~/.local/share/kylver` in `kylver-luau` (`layout.rs`, `workflow.rs`, `decoration.rs`):**
     - Refactor `LayoutPluginRegistry::default_roots`, `WorkflowRegistry::default_roots`, and `DecorationPluginRegistry::default_roots` to delegate to `kylver_tokens::paths::kylver_layered_asset_dirs(...)`:
       - Ascending precedence: `$XDG_DATA_DIRS` (reversed) → `<exe_dir>/../share/kylver/<kind>` → `~/.local/share/kylver/<kind>` → dev repo `./<kind>` → `$KYLVER_<KIND>_DIR` → explicit CLI arg → `~/.config/kylver/<kind>`.
     - Keep deterministic `default_roots_with(env, ...)` helpers for unit tests.
  4. **`$XDG_DATA_DIRS` + `~/.local/share/kylver` in `kylver-shell-core` & `kylver-settings`:**
     - Update `discover_bundled_extensions_dir` / `discover_bundled_extensions_dir_with` in `crates/kylver-shell-core/src/luau_host.rs` to check `KYLVER_EXTENSIONS_DIR` → `<exe_dir>/../share/kylver/extensions` → `$XDG_DATA_HOME/kylver/extensions` (`~/.local/share/kylver/extensions`) → `$XDG_DATA_DIRS` (`<dir>/kylver/extensions`, e.g., `/usr/local/share/kylver/extensions`, `/usr/share/kylver/extensions`) → `./extensions` → `<exe_dir>/../../extensions`.
     - Update `LiveSettingsHost` in `crates/kylver-settings/src/host.rs` to load layered `ShellConfig` via `ServicePaths::live()` / `ShellConfig::load_default()` and resolve bundled extensions/layouts/decorations via `kylver_tokens::paths`.
- **Done criteria:** Hermetic `TempDir` unit tests verify: (a) `ShellConfig::load_layered` deep-merges system defaults + user overrides (e.g., system sets `bar.floating = true` & `idle.lock_secs = 600`, user overrides only `bar.position = "bottom"`, both survive), (b) malformed user `shell.toml` degrades gracefully to system layer instead of dropping distro defaults, (c) custom `$XDG_DATA_DIRS` and `~/.local/share/kylver` resolve themes, wallpapers, layouts, workflows, decorations, and extensions in exact ascending precedence order.

---

### Wave 01-2 — XWayland Resilience & Native Rust Packaging (2 Parallel Workstreams)

#### `WP-01-5`: Bounded XWayland Crash Auto-Restart & Async `DISPLAY` Sync
- **Owns:** `crates/kylver-compositor/src/xwayland.rs`
- **Depends on:** `WP-01-2`
- **Reference sources:** [`crates/kylver-compositor/src/xwayland.rs`](../../../crates/kylver-compositor/src/xwayland.rs), `WP-01-2` (`SessionEnvSync`)
- **Tasks:**
  1. **Remove startup env-sync coupling from `xwayland.rs`:**
     - Replace `sync_activation_environment(&state.socket_name, &display_str)` with `SessionEnvSync::publish_xwayland_display(&display_str)` (only updating `DISPLAY` asynchronously once `XWaylandEvent::Ready` fires; Wayland/XDG/KYLVER_SOCKET are already published unconditionally at compositor startup).
  2. **Add bounded `XWaylandSupervisor` state inside `XWaylandHost`:**
     - Policy: `initial_backoff = 500ms`, `max_backoff = 8s`, `healthy_reset_window = 30s`, `max_restarts_in_window = 5`, `crash_window = 60s`.
     - On `XWaylandEvent::Error` or `XwmHandler::disconnected` (signaled via a flag on `KylverState`, e.g. `state.xwayland_needs_restart = true`), schedule restart with exponential backoff unless `shutting_down == true` or circuit breaker is tripped.
     - In `XWaylandHost::dispatch(&mut self, state: &mut KylverState)`: check if a scheduled restart is due (`Instant::now() >= restart_at`), respawn `XWayland::spawn(...)`, insert the new calloop source, increment `state.xwayland_restart_count`, and on `Ready` re-start `X11Wm`, re-apply default X11 root cursor, push snapshot, and re-publish `DISPLAY`.
     - Add `XWaylandHost::next_wakeup(&self, now: Instant) -> Option<Duration>` and `XWaylandHost::shutdown(&mut self, state: &mut KylverState)` (marks `shutting_down = true` so intentional exit never schedules a restart).
- **Done criteria:** Pure unit tests verify `XWaylandRestartPolicy` backoff, healthy-uptime reset, circuit-breaker cap (`5` restarts / `60s`), and suppression during `shutdown()`; existing `xwayland_host_starts_x11wm_when_xwayland_is_installed` test continues to pass.

#### `WP-01-6`: Systemd Units, D-Bus Activation, Desktop Entry, Native Rust `xtask` Installer & Arch `PKGBUILD`
- **Owns:** `Cargo.toml` (add `"crates/xtask"` member), `crates/xtask/**`, `data/kylver.desktop`, `data/dbus/{org.kylver.Notifications.service.in,org.kylver.Compositor.service.in}`, `systemd/{kylver-session.target,kylver.service,kylver-shell.service}`, `packaging/arch/PKGBUILD`, `mise.toml`
- **Depends on:** `WP-01-0`, `WP-01-4`
- **Reference sources:** [`systemd/kylver-session.target`](../../../systemd/kylver-session.target), [`systemd/kylver.service`](../../../systemd/kylver.service), [`systemd/kylver-shell.service`](../../../systemd/kylver-shell.service), [`data/kylver.desktop`](../../../data/kylver.desktop), RuneShell `systemd/runeshell.service`, `scripts/install-local.sh`, `scripts/uninstall-local.sh`, `tests/install_scripts_test.rs`
- **Tasks:**
  1. **Update `data/kylver.desktop`:**
     ```ini
     [Desktop Entry]
     Name=Kylver
     Comment=Kylver Wayland Desktop Environment
     Exec=/usr/bin/kylver --session
     TryExec=/usr/bin/kylver
     Type=Application
     DesktopNames=kylver
     ```
  2. **Fix and harden `systemd/` user units (using `@BIN_DIR@` / `@DATA_DIR@` template placeholders, defaulting to `/usr/bin` & `/usr/share/kylver` in repo or rendered cleanly by `xtask`):**
     - `systemd/kylver-session.target`:
       ```ini
       [Unit]
       Description=Kylver Wayland Desktop Session
       Documentation=https://github.com/wmfeht/kylver-de
       BindsTo=graphical-session.target
       Wants=graphical-session-pre.target kylver.service kylver-shell.service xdg-desktop-autostart.target
       After=graphical-session-pre.target kylver.service
       Before=xdg-desktop-autostart.target
       ```
     - `systemd/kylver.service`:
       ```ini
       [Unit]
       Description=Kylver Wayland Compositor
       Documentation=https://github.com/wmfeht/kylver-de
       PartOf=graphical-session.target
       Before=graphical-session.target kylver-session.target xdg-desktop-autostart.target
       Wants=graphical-session-pre.target
       After=graphical-session-pre.target

       [Service]
       Type=notify
       ExecStart=/usr/bin/kylver --external-shell
       ExecStopPost=-/usr/bin/systemctl --user unset-environment WAYLAND_DISPLAY DISPLAY KYLVER_SOCKET XDG_CURRENT_DESKTOP XDG_SESSION_DESKTOP XDG_SESSION_TYPE XCURSOR_THEME XCURSOR_SIZE
       Restart=on-failure
       RestartSec=1s
       TimeoutStartSec=15s
       TimeoutStopSec=10s
       Environment=XDG_CURRENT_DESKTOP=kylver
       Environment=XDG_SESSION_TYPE=wayland
       Environment=XDG_SESSION_DESKTOP=kylver
       Environment=RUST_LOG=kylver=info,kylver_compositor=info,kylver_gpu=info,kylver_luau=info

       [Install]
       WantedBy=kylver-session.target
       ```
     - `systemd/kylver-shell.service` (incorporating RuneShell memory tuning & notification `Conflicts=`):
       ```ini
       [Unit]
       Description=Kylver Out-of-Process Desktop Shell
       Documentation=https://github.com/wmfeht/kylver-de
       PartOf=kylver-session.target
       BindsTo=kylver.service
       After=kylver.service graphical-session.target
       Conflicts=mako.service dunst.service swaync.service hokum.service
       ConditionEnvironment=WAYLAND_DISPLAY

       [Service]
       Type=notify
       ExecStart=/usr/bin/kylver-shell
       Restart=on-failure
       RestartSec=1s
       TimeoutStartSec=15s
       TimeoutStopSec=5s
       Environment=MALLOC_ARENA_MAX=2
       Environment=MALLOC_MMAP_THRESHOLD_=131072
       Environment=RUST_LOG=kylver_shell=info,kylver_shell_core=info,kylver_shell_ui=info,kylver_services=info,kylver_luau=info

       [Install]
       WantedBy=kylver-session.target
       ```
  3. **Add D-Bus `.service` activation templates (`data/dbus/`):**
     - `data/dbus/org.kylver.Notifications.service.in`:
       ```ini
       # managed-by: kylver
       [D-BUS Service]
       Name=org.freedesktop.Notifications
       Exec=@SHELL_BIN@
       SystemdService=kylver-shell.service
       ```
     - `data/dbus/org.kylver.Compositor.service.in`:
       ```ini
       # managed-by: kylver
       [D-BUS Service]
       Name=org.kylver.Compositor
       Exec=/usr/bin/false
       SystemdService=kylver.service
       ```
  4. **Build pure-Rust `crates/xtask` installer & uninstaller (zero bash!):**
     - Dependencies: `clap`, `anyhow` (and `tempfile` dev-dep) — zero `unsafe`, passes `deny.toml`.
     - Subcommands:
       - `xtask install [--local | --destdir <DIR> --prefix <PATH>] [--dry-run] [--skip-build] [--bin-dir <DIR>] [--enable-systemd]`
       - `xtask uninstall [--local] [--dry-run] [--purge-config] [--bin-dir <DIR>]`
     - Exact installed asset layout (all 4 binaries + full asset tree):
       - Binaries (`0755`): `kylver`, `kylver-shell`, `kylver-settings`, `kylverctl` → `<bin_dir>/` (`~/.local/bin` in `--local` mode, `<destdir><prefix>/bin` in `--destdir` mode).
       - Bundled data (`<data_dir>/kylver/`, i.e. `~/.local/share/kylver/` or `<destdir><prefix>/share/kylver/`):
         - `extensions/` (atomically swapped via temp dir + backup/rollback so stale bundled extensions disappear while `~/.config/kylver/extensions/` is never touched)
         - `layouts/`
         - `decorations/`
         - `workflows/`
         - `types/` (`kylver-shell.d.luau`, `kylver-layout.d.luau`, `kylver-workflow.d.luau`, `kylver-decoration.d.luau`)
         - `themes/` (`data/themes/*.toml`)
       - Desktop entries (`0644`):
         - `kylver-settings.desktop` → `<share_dir>/applications/kylver-settings.desktop` (with `Exec=` pointing to installed `kylver-settings`)
         - `kylver.desktop` → `<destdir><prefix>/share/wayland-sessions/kylver.desktop` (in `--destdir` system mode; printed as an informational hint in `--local` mode since DMs read `/usr/share/wayland-sessions/`)
       - Systemd user units (`0644`, with `# managed-by: kylver` header and proper systemd quoting/escaping `\` → `\\`, `"` → `\"`, `%` → `%%`, preserving `MALLOC_ARENA_MAX=2` & `MALLOC_MMAP_THRESHOLD_=131072`):
         - `kylver-session.target`, `kylver.service`, `kylver-shell.service` → `$XDG_CONFIG_HOME/systemd/user/` (`--local`) or `<destdir><prefix>/lib/systemd/user/` (`--destdir`).
       - D-Bus activation files (`0644`, `# managed-by: kylver` marker; refuses to clobber unmanaged user files):
         - `org.kylver.Notifications.service`, `org.kylver.Compositor.service` → `$XDG_DATA_HOME/dbus-1/services/` (`--local`) or `<destdir><prefix>/share/dbus-1/services/` (`--destdir`).
       - In `--local` mode (unless `--dry-run`): optionally runs `systemctl --user daemon-reload` (via injectable runner for tests), never touches `~/.config/kylver/*`.
       - In `uninstall`: stops/disables `kylver-session.target` / `kylver.service` / `kylver-shell.service` (if `--local` and not `--dry-run`), removes only `# managed-by: kylver` unit/D-Bus files, binaries, and `<data_dir>/kylver`, preserves `~/.config/kylver/` unless `--purge-config` is passed.
  5. **Wire `mise.toml` tasks & reference Arch `packaging/arch/PKGBUILD`:**
     - Add `mise` tasks `install-local`, `uninstall-local`, and `install-destdir` invoking `cargo run -p xtask -- ...`.
     - Author `packaging/arch/PKGBUILD` documenting runtime deps (`vulkan-icd-loader`, `mesa`, `libinput`, `seatd` / `systemd`, `xorg-xwayland`, `pipewire`, `wireplumber`, `wl-clipboard`, `polkit`) and optional deps (`gnome-keyring`, `ffmpeg`, `fcitx5`), using `cargo run --release --locked -p xtask -- install --destdir "$pkgdir" --prefix /usr --skip-build`.
- **Done criteria:** Hermetic `TempDir` integration tests in `crates/xtask/tests/install_test.rs` (mirroring RuneShell's `tests/install_scripts_test.rs`) verify:
  - `--dry-run` on both `install` and `uninstall` produces zero filesystem changes (`snapshot_tree` equality) and zero `systemctl` invocations.
  - Full `--local` install + idempotent second run + atomic stale-extension cleanup + `~/.config/kylver` preservation.
  - Path-with-spaces and `%` systemd escaping, `0755`/`0644` permissions, `MALLOC_ARENA_MAX=2` + `MALLOC_MMAP_THRESHOLD_=131072`, `Conflicts=`, and `# managed-by: kylver` unmanaged-file protection.
  - `--destdir` system packaging installs every binary, desktop entry, unit file, D-Bus file, and asset subtree to exact FHS paths.
  - `uninstall` vs `uninstall --purge-config`.

---

### Wave 01-3 — Runtime Integration & `kylverctl doctor` (2 Parallel Workstreams)

#### `WP-01-7`: Compositor Backends (`drm.rs`, `nested.rs`, `headless.rs`), `kylver --session` CLI & Control IPC
- **Owns:** `crates/kylver/src/main.rs`, `crates/kylver-compositor/src/{lib.rs,ipc.rs}`, `crates/kylver-compositor/src/backend/{drm.rs,nested.rs,headless.rs}`
- **Depends on:** `WP-01-1`, `WP-01-2`, `WP-01-5`
- **Reference sources:** [`crates/kylver/src/main.rs`](../../../crates/kylver/src/main.rs), [`crates/kylver-compositor/src/lib.rs`](../../../crates/kylver-compositor/src/lib.rs), [`crates/kylver-compositor/src/backend/drm.rs`](../../../crates/kylver-compositor/src/backend/drm.rs), [`crates/kylver-compositor/src/backend/nested.rs`](../../../crates/kylver-compositor/src/backend/nested.rs), [`crates/kylver-compositor/src/backend/headless.rs`](../../../crates/kylver-compositor/src/backend/headless.rs), [`crates/kylver-compositor/src/ipc/mod.rs`](../../../crates/kylver-compositor/src/ipc/mod.rs)
- **Tasks:**
  1. **Extend `kylver` CLI (`crates/kylver/src/main.rs`) and `CompositorConfig` (`crates/kylver-compositor/src/lib.rs`):**
     - Add flags to `Cli`:
       - `--session`: run as a full login session entrypoint (DM/TTY bootstrap via `SessionSupervisorBootstrap`).
       - `--external-shell` (`conflicts_with = "no_shell"`): sets `ShellOwnershipMode::ExternalSystemd` (used by `systemd/kylver.service`).
       - `--shell-bin <PATH>`: explicit `kylver-shell` path for both spawning and `SO_PEERCRED` canonical exe verification.
       - `--no-systemd`: force standalone in-process session mode even if `systemd --user` is active.
       - `--no-autostart`: skip native XDG autostart execution.
       - `--no-keyring`: skip `gnome-keyring-daemon` unlock/env probe.
     - Replace `spawn_shell: bool` on `CompositorConfig` with `shell_ownership: ShellOwnershipMode`, `shell_binary: Option<PathBuf>`, `session_mode: bool`, `allow_systemd_session: bool`, `enable_autostart: bool`, `enable_keyring: bool` (keeping `CompositorConfig::default()` test-safe: `ShellOwnershipMode::Disabled`, `session_mode: false`, `enable_autostart: false`, `enable_keyring: false`).
  2. **Wire startup, signal handling, supervision, and teardown across `drm.rs`, `nested.rs`, and `headless.rs`:**
     - Register `ShutdownSignalWatcher` at backend start (in `drm.rs` and `headless.rs` via `calloop` `Generic` fd; in `nested.rs` polled each frame iteration). On `SIGTERM`/`SIGINT`/`SIGHUP`, set `state.should_quit = true`.
     - Replace `Arc::new(ClientState::default())` on `listener.accept()` with `Arc::new(classify_accepted_client(&stream, config.shell_ownership, external_trust.as_ref()))`.
     - Build `SessionEnv` once `socket_name` and `control_socket` are bound (merging optional `try_unlock_keyring()` exports when `config.enable_keyring` is true).
     - When `!state.headless_mode`: call `session_env_sync.publish_startup(&session_env)` **synchronously before** calling `SdNotifyGuard::notify_ready(...)` and before spawning `kylver-shell` / initial commands.
     - Replace ad-hoc `shell_child` tracking with `ShellSupervisor`:
       - Poll `shell_supervisor.poll(...)` in the event loop and factor `shell_supervisor.next_wakeup(now)` + `xwayland.next_wakeup(now)` into `drm.rs`'s `wait_timeout`.
       - Sync `shell_supervisor.status()` into `KylverState` for `CompositorSnapshot`.
     - When `config.enable_autostart && !state.headless_mode`: run `AutostartRunner::launch_if_not_systemd_managed(&session_env, systemd_autostart_active)` right after readiness.
     - **Deterministic teardown sequence on loop exit** (identical order across `drm.rs`, `nested.rs`, `headless.rs`):
       1. `xwayland.shutdown(&mut state)` (suppresses restarts during shutdown)
       2. `shell_supervisor.shutdown(Duration::from_secs(2))` (`SIGTERM` → wait → `SIGKILL` + reap)
       3. `rt.ctm.reset(&rt.drm, rt.crtc)` & `rt.pending_release_syncs.signal_all_and_clear()` (`drm.rs`)
       4. Drop `IpcServer` (flushes pending responses and removes `kylver-*.sock`) and `ListeningSocket` (removes Wayland socket + `.lock`)
       5. If `session_env_published`: call `session_env_sync.unset_session_env()`
       6. Drop `SdNotifyGuard` (emits `STOPPING=1`)
  3. **Wire `ControlRequest::ShellRestart` in `crates/kylver-compositor/src/ipc.rs`:**
     - Queue a `pending_shell_restart: bool` flag on `KylverState` when `ControlRequest::ShellRestart` arrives:
       - In `CompositorOwned`: calls `shell_supervisor.force_restart(...)` and responds `Ok("kylver-shell restarted")`.
       - In `ExternalSystemd`: responds `Err("shell is managed externally by systemd; run `systemctl --user restart kylver-shell.service`")`.
       - In `Disabled`: responds `Err("kylver-shell is disabled (--no-shell)")`.
- **Done criteria:** All existing `kylver-compositor` tests pass (updated for `CompositorConfig::shell_ownership`); CLI flag parsing unit tests verify `--external-shell` vs `--no-shell` conflict, `--session` defaults, and `ControlRequest::ShellRestart` dispatch across all 3 `ShellOwnershipMode` variants.

#### `WP-01-8`: `kylverctl doctor` Diagnostics & `kylverctl shell restart`
- **Owns:** `crates/kylverctl/src/{cli.rs,doctor.rs,format.rs,main.rs}`
- **Depends on:** `WP-01-0`, `WP-01-4`, `WP-01-6`
- **Reference sources:** [`crates/kylverctl/src/cli.rs`](../../../crates/kylverctl/src/cli.rs), [`crates/kylverctl/src/main.rs`](../../../crates/kylverctl/src/main.rs), [`crates/kylverctl/Cargo.toml`](../../../crates/kylverctl/Cargo.toml)
- **Tasks:**
  1. **Extend `kylverctl` CLI (`crates/kylverctl/src/cli.rs`):**
     - Add `ShellSubcommand::Restart` → `ControlRequest::ShellRestart`.
     - Add `Command::Doctor { #[arg(long, default_value_t = false)] strict: bool }`:
       - Handled directly in `execute()` (`main.rs`) without requiring a live compositor IPC socket (still probes the socket if reachable to report live session health!).
  2. **Implement `crates/kylverctl/src/doctor.rs` (zero new dependencies — pure `std` + `kylver-protocol` + `kylver-tokens` + `serde_json`):**
     - Define structured serializable schema:
       ```rust
       #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
       #[serde(rename_all = "kebab-case")]
       pub enum CheckStatus { Pass, Warn, Fail }

       #[derive(Debug, Clone, PartialEq, Eq, Serialize)]
       pub struct DoctorCheck {
           pub id: &'static str,
           pub category: &'static str,
           pub status: CheckStatus,
           pub summary: String,
           #[serde(skip_serializing_if = "Option::is_none")]
           pub detail: Option<String>,
           #[serde(skip_serializing_if = "Option::is_none")]
           pub remediation: Option<String>,
       }

       #[derive(Debug, Clone, PartialEq, Eq, Serialize)]
       pub struct DoctorReport {
           pub overall: CheckStatus,
           pub checks: Vec<DoctorCheck>,
       }
       ```
     - Implement 6 diagnostic groups with injectable `DoctorContext` (so every check is 100% unit-testable in `TempDir` without inspecting the host machine):
       1. **`binaries`:** Verifies `kylver`, `kylver-shell`, `kylver-settings`, `kylverctl` exist & are executable (`Fail` if missing); checks optional tools `Xwayland`, `wl-copy`, `wl-paste`, `ffmpeg`, `dbus-update-activation-environment`, `systemctl`, `gnome-keyring-daemon` (`Warn` if absent).
       2. **`runtime_env`:** Checks `XDG_RUNTIME_DIR` exists, is a directory, and has `0700` permissions (`Fail` if missing or world/group-readable); inspects `WAYLAND_DISPLAY`, `DISPLAY`, `KYLVER_SOCKET`, `XDG_CURRENT_DESKTOP` (warns if not `kylver` during a live session), `XDG_SESSION_TYPE`, `DBUS_SESSION_BUS_ADDRESS`.
       3. **`compositor_ipc`:** Probes `socket_path` via `send_request(&socket_path, &ControlRequest::Status)` — when reachable, verifies `shell_connected == true`, `shell_supervisor_state != "circuit-open"`, and reports active layout/output count; when offline, emits `Warn` (session not currently running) rather than crashing.
       4. **`hardware_seat`:** Checks `/dev/dri/card*` and `/dev/dri/renderD*` readability, Vulkan ICD JSON manifests (`/usr/share/vulkan/icd.d`, `/etc/vulkan/icd.d`, `VK_ICD_FILENAMES`), and seat provider (`/run/systemd/seats` or `/run/seatd.sock` / `LIBSEAT_BACKEND`).
       5. **`assets_config`:** Uses `kylver_tokens::paths` to verify bundled `extensions/`, `layouts/master`, `decorations/default`, `workflows/keybinds`, `types/kylver-shell.d.luau`, and `wayland-sessions/kylver.desktop`; validates user `theme.toml` syntax via `ThemeOverride::from_toml_file` and checks `shell.toml` readability.
       6. **`systemd_dbus`:** Checks installed `kylver-session.target`, `kylver.service`, `kylver-shell.service`, and `org.kylver.Notifications.service` across `$XDG_CONFIG_HOME/systemd/user`, `/usr/lib/systemd/user`, `$XDG_DATA_HOME/dbus-1/services`, and `/usr/share/dbus-1/services`; warns if `kylver.service` omits `--external-shell` (double-spawn misconfiguration!) or if `kylver-shell.service` is missing `MALLOC_ARENA_MAX=2` or notification `Conflicts=`.
     - Exit code policy: `ExitCode::SUCCESS` when `overall == Pass` or (`overall == Warn && !strict`); `ExitCode::FAILURE` when `overall == Fail` or (`overall == Warn && strict`).
- **Done criteria:** `kylverctl` dependency tree remains tiny (`mise run deny` confirms zero `tokio`, `zbus`, `rune`, `smithay`, or `mlua`); unit tests verify every check group (healthy, offline, bad `XDG_RUNTIME_DIR` mode `0755`, missing `--external-shell` in `kylver.service`, `--strict` exit code, and `--json` output schema) plus `kylverctl shell restart` mock socket round-trip.

---

### Wave 01-4 — End-to-End Integration Verification & Docs (Sequential Gate)

#### `WP-01-9`: End-to-End Session Lifecycle Tests & Documentation Refresh
- **Owns:** `crates/kylver-compositor/tests/session_lifecycle.rs`, `crates/kylver-compositor/tests/two_process_e2e.rs`, `docs/architecture/workspace.md`, `README.md`
- **Depends on:** `WP-01-3`, `WP-01-6`, `WP-01-7`, `WP-01-8`
- **Reference sources:** [`crates/kylver-compositor/tests/two_process_e2e.rs`](../../../crates/kylver-compositor/tests/two_process_e2e.rs), [`docs/architecture/workspace.md`](../../architecture/workspace.md)
- **Tasks:**
  1. **Add `crates/kylver-compositor/tests/session_lifecycle.rs` (isolated headless integration tests running in `mise run test`):**
     - **Real Logout E2E:** Spawn headless `kylver` + real `kylver-shell --no-watchers --no-extensions` (or `WaylandShellClient` v2), issue `quit_session`, assert compositor sets `should_quit`, exits cleanly with code `0`, removes its IPC and Wayland sockets, and emits `STOPPING=1` to a mock `TempDir` `NOTIFY_SOCKET` datagram socket.
     - **Shell Crash-Loop Supervision & Recovery E2E:** Spawn headless `kylver` in `CompositorOwned` mode pointing `--shell-bin` at a tiny mock helper that binds `kylver_shell_manager_v1` then crashes (`exit 1`); verify compositor automatically respawns it with backoff, increments `shell_restart_count`, opens the circuit breaker after `5` crashes, and respawns cleanly when `kylverctl shell restart` (`ControlRequest::ShellRestart`) is sent.
     - **External Systemd Trust (`SO_PEERCRED`) E2E:** Spawn headless `kylver --external-shell --shell-bin <test-shell-bin>`:
       - Connect a normal untrusted Wayland client over `WAYLAND_DISPLAY` → verify `kylver_shell_manager_v1` is NOT advertised in its registry.
       - Connect the matching `<test-shell-bin>` over `WAYLAND_DISPLAY` → verify `SO_PEERCRED` + `/proc/<pid>/exe` grants `is_trusted_shell = true`, binds `kylver_shell_manager_v1`, disconnects, reconnects (simulating `systemctl --user restart kylver-shell.service`), and receives fresh `state_snapshot` + `theme_changed`.
     - **POSIX Signal Teardown E2E:** Spawn `kylver --backend headless --no-shell` with a `TempDir` `NOTIFY_SOCKET` + `--control-socket`, wait for `READY=1`, send `SIGTERM` via `rustix::process::kill_process`, assert `STOPPING=1` arrives on `NOTIFY_SOCKET`, exit status is `0`, and control socket file is removed.
     - **Signal Teardown for `kylver-shell` E2E:** Send `SIGTERM` to a running `kylver-shell` attached to a headless compositor with a mock `NOTIFY_SOCKET`; verify `STOPPING=1` arrives and exit status is `0`.
  2. **Update documentation:**
     - Document the 2 shell ownership modes, `kylver --session`, `kylverctl doctor`, and `mise run install-local` / `install-destdir` in `README.md` and `docs/architecture/workspace.md`.
- **Done criteria:** Full `mise run check` (`fmt`, `compile`, `clippy`, `doc`, `test`, `deny`, `typos`, `luau-check`) passes with zero warnings and zero regressions across `two_process_e2e.rs`, `settings_app_e2e.rs`, `capture_integration.rs`, `headless_wayland.rs`, and `xtask` install tests.

---

## Performance Targets & Verification Matrix

### Operational & Lifecycle Targets

| Metric | Component 01 Target | Notes |
| --- | --- | --- |
| Startup activation env sync budget | **`< 500 ms`** (`3 s` hard timeout) | Synchronous before `READY=1`; degrades cleanly if D-Bus / `systemd --user` is unavailable |
| Shell crash recovery (first crash) | **`250 ms` backoff** | Exponential `250ms → 500ms → 1s → 2s → 4s`; resets after `30s` healthy uptime |
| Crash-loop circuit breaker threshold | **`5` crashes / `60 s`** | Prevents fork-bomb / CPU spin; recoverable via `kylverctl shell restart` |
| Graceful `SIGTERM` / Logout teardown | **`< 2.5 s`** (`2 s` child grace) | Resets DRM CTM, reaps `kylver-shell` & `Xwayland`, unsets env, removes sockets, sends `STOPPING=1` |
| `kylver-shell` steady-state RSS & GPU VRAM | **`0 MiB` VRAM**, bounded glibc arenas | `MALLOC_ARENA_MAX=2` + `MALLOC_MMAP_THRESHOLD_=131072` in `kylver-shell.service` |
| `kylverctl` dependency footprint | **Layer 4 tiny binary** | Zero `tokio`, `zbus`, `rune`, `smithay`, or `mlua` even with `doctor` |

### Environment Validation Matrix

- **Headless CI (Automated in `mise run test`):**
  - Pure unit tests: `XdgEnv` path precedence, deep TOML `ShellConfig` layering, `ShellSupervisor` backoff/circuit-breaker, `verify_peer_identity` trust checks, `AutostartRunner` desktop-entry filtering, `parse_keyring_env_output`, `XWaylandRestartPolicy`, `kylverctl doctor` check matrix.
  - Isolated `TempDir` integration tests: `crates/xtask/tests/install_test.rs` (`--dry-run`, `--local`, `--destdir`, `--purge-config`, unmanaged-file protection) and `crates/kylver-compositor/tests/session_lifecycle.rs` (real Logout, crash recovery, `SO_PEERCRED` external shell, `SIGTERM` + `NOTIFY_SOCKET` `READY=1`/`STOPPING=1`).
- **Nested Dev (`mise run dev` / `mise run dev:release`):**
  - Verify `CompositorOwned` spawns `kylver-shell`, killing `kylver-shell` (`kill -9`) auto-respawns the bar within `~250ms`, clicking **Power → Log Out** in Start Menu exits the nested compositor cleanly, `Ctrl+C` (`SIGINT`) exits cleanly removing `kylver-dev-*.sock`, and `kylverctl doctor` reports live status.
- **Bare-Metal TTY & Display Manager (GDM / SDDM / greetd):**
  - Install via `mise run install-destdir` (or Arch `PKGBUILD`), select **Kylver** from DM session list (`data/kylver.desktop` → `/usr/bin/kylver --session`).
  - Verify `systemctl --user status kylver-session.target kylver.service kylver-shell.service` are all `active (running)` with a single `kylver-shell` PID, `systemctl --user show-environment` contains `WAYLAND_DISPLAY`, `DISPLAY`, `KYLVER_SOCKET`, `XDG_CURRENT_DESKTOP=kylver`, `XDG_SESSION_TYPE=wayland`, `systemctl --user restart kylver-shell.service` seamlessly re-attaches the bar, XDG autostart apps launch once (no duplicates), keyring unlocks automatically, and **Log Out** returns cleanly to the DM greeter with session env vars unset and zero orphaned user processes.

---

## Key Technical Risks & Mitigations

| Risk | Impact | Mitigation |
| --- | --- | --- |
| **`ConditionEnvironment=WAYLAND_DISPLAY` race in `kylver-shell.service`** | `kylver-shell.service` skips startup (`ConditionEnvironment` unmet) if `kylver.service` emits `READY=1` before `WAYLAND_DISPLAY` reaches `systemd --user` | Execute `SessionEnvSync::publish_startup` synchronously (with `3s` timeout) strictly **before** `SdNotifyGuard::notify_ready`; verify ordering in `kylverctl doctor` and integration tests. |
| **Signal delivery to background `tokio` / Vulkan threads masking `signalfd`** | `SIGTERM` kills `kylver` or `kylver-shell` abruptly without CTM reset, `STOPPING=1`, or socket cleanup | Use `signal-hook` self-pipe (`signal_hook::low_level::pipe::register`) instead of late-initialized `signalfd`; signal handler writes to the pipe regardless of which thread catches the signal. |
| **`SO_PEERCRED` + `/proc/<pid>/exe` bypass or false rejection on upgrades** | Untrusted client could bind `kylver_shell_manager_v1`, or live package upgrade could append ` (deleted)` to `/proc/<pid>/exe` | Require strict `ucred.uid == current_uid` AND canonical executable equality against `resolve_shell_binary`; reject ` (deleted)` by default (log clear remediation to restart `kylver.service` after package upgrades); never enable `ExternalSystemd` trust unless `--external-shell` is explicitly passed. |
| **Double-launching XDG autostart apps under `systemd --user`** | Duplicate tray applets, Polkit agents, or IM daemons on login | Check whether `xdg-desktop-autostart.target` is active/queued under `systemd --user`; native `AutostartRunner` only executes in standalone/non-systemd sessions (or when explicitly opted in). |
| **Rust 2024 `std::env::set_var` `unsafe` violation** | Fails workspace `unsafe_code = "deny"` lint or introduces UB in multi-threaded compositor/shell startup | Construct immutable `SessionEnv` maps and pass them via `Command::envs(...)` and `systemctl --user set-environment`, keeping zero `std::env::set_var` calls across the entire workspace. |
| **Accidental clobbering of user files during local install/uninstall** | Data loss in `~/.config/kylver` or user-authored systemd/D-Bus overrides | Enforce `# managed-by: kylver` markers on all generated unit and D-Bus files, refuse to overwrite unmarked files, stage directory swaps atomically with rollback, and guard every code path with hermetic `TempDir` tests in `crates/xtask/tests/install_test.rs`. |

---

## Global Definition of Done (Every Work Package)

Every work package `WP-01-0` through `WP-01-9` MUST satisfy:
1. `mise run fmt` (`cargo fmt --all --check` — zero diffs)
2. `mise run clippy` (`cargo clippy --workspace --all-targets --all-features -- -D warnings`)
3. `mise run doc` (`RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --all-features`)
4. `mise run test` (all isolated headless unit & integration tests pass, including new tests for every state machine, parser, trust check, installer path, and doctor check)
5. `mise run deny` (strict 5-layer crate DAG, license, and advisory compliance)
6. `mise run typos` & `mise run luau-check`
7. Zero `unsafe` code added in Component 01, zero bash glue scripts added, and zero regressions to Stage B Direct Scanout or GPU-free `kylver-shell` (`0 MiB` VRAM).
