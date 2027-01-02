# Session Lifecycle, Security, Portals & Packaging

Kylver runs as a complete Linux Wayland login session managed by `systemd --user` (with a standalone fallback), isolates screen-capture and portal dependencies into a dedicated daemon, and packages everything through pure-Rust `xtask` tooling.

## 1. Session Bootstrap & Shell Ownership

### Shell Ownership Modes (`ShellOwnershipMode`)
`kylver` enforces explicit single-owner supervision for `kylver-shell`:

| Mode | Trigger | Connection, Authentication & Recovery |
| --- | --- | --- |
| **`CompositorOwned`** *(default)* | `kylver`, `mise run dev`, `kylver --session --no-systemd` | Compositor spawns `kylver-shell` over a private pre-authenticated `UnixStream::pair()` (`WAYLAND_SOCKET`, `is_trusted_shell = true`). `ShellSupervisor` restarts crashes with exponential backoff (`250 ms → 500 ms → 1 s → 2 s → 4 s`, resetting after 30 s healthy uptime) and opens a circuit breaker after 5 crashes in 60 s. Recover manually via `kylverctl shell restart`. |
| **`ExternalSystemd`** | `kylver --external-shell` (`systemd/kylver.service`) | `systemd --user` manages `kylver.service`, `kylver-shell.service`, and `xdg-desktop-portal-kylver.service` under `kylver-session.target`. Compositor never spawns a shell child and authenticates incoming `WAYLAND_DISPLAY` connections via safe `rustix` `SO_PEERCRED` (same UID + canonical `/proc/<pid>/exe` match against `--shell-bin`, with advisory cgroup check). Restart via `systemctl --user restart kylver-shell.service`. |
| **`Disabled`** | `--no-shell`, `KYLVER_NO_SHELL`, or `[shell] enabled = false` | Disables shell spawning, `SO_PEERCRED` trust, and `kylver_shell_manager_v1` exposure (for headless CI, minimal debugging, or custom `zwlr_layer_shell_v1` setups). Tracks `ShellDisableReason` (`cli_flag`, `env_var`, `config`). |

### Declarative Shell & Lock Configuration
Shared Layer-0 `kylver_tokens::shell_process_config` (`ShellProcessConfig`, `LockProcessConfig`, `LockerCommandConfig`, `ShellDisableReason`, `parse_no_shell_env`) loads the layered path stack `/usr/share/kylver/shell.toml` → `~/.config/kylver/shell.toml` → `~/.config/kylver/kylver.toml` identically across `kylver`, `kylver-shell`, `kylver-compositor`, and `kylverctl`. **`~/.config/kylver/kylver.toml` is the canonical write target** (used by `kylverctl shell disable`/`enable`) so session toggles stay isolated from `kylver-settings` writes to `shell.toml`:

```toml
# ~/.config/kylver/kylver.toml
[shell]
enabled = false          # Default: true.

[lock]
command = ["hyprlock"]   # Optional foreground-only argv array; default: unset.
builtin_locker = true    # Default: true. Set false to prevent spawning `kylver-shell --locker`.

[overview]
show_top_chrome = true   # Default: true. Applies to kylver_shell_v1 Bar/Top and wlr-layer-shell Top.
```

Resolution precedence (highest to lowest):

1. `--no-shell` (`ShellDisableReason::CliFlag`, immutable for process lifetime)
2. `KYLVER_NO_SHELL=1` / truthy (`ShellDisableReason::EnvVar`, immutable for process lifetime)
3. `[shell] enabled = false` in `kylver.toml` (`ShellDisableReason::Config`, overrides `--external-shell`)
4. `[shell] enabled = false` in `shell.toml` (`ShellDisableReason::Config`, overrides `--external-shell`)
5. `--external-shell` (`ExternalSystemd`)
6. Default (`CompositorOwned`)

`KylverState` retains `base_shell_ownership` (`CompositorOwned` or `ExternalSystemd`) alongside the active `shell_ownership_mode` and `shell_disable_reason`, and hot-reloads `[shell] enabled` through `pending_shell_ownership_mode` and `ShellSupervisor::set_mode` whenever the disable reason is not immutable (`CliFlag` / `EnvVar`):
- **`CompositorOwned`:** `true → false` terminates the child cleanly, prunes panels, and runs `sync_output_exclusive_insets` + `sync_overlay_keyboard_focus`; `false → true` resets backoff and spawns `kylver-shell`.
- **`ExternalSystemd`:** Backends construct `external_trust` from `effective_base_shell_ownership()` and read live `shell_supervisor.mode()` at accept time (in DRM and headless loops) so starting disabled and later hot-reloading `enabled = true` works without restarting the compositor. Transitioning `true → false` rejects new `SO_PEERCRED` connections and disconnects existing `kylver_shell_v1` clients via `kill_client(..., DisconnectReason::ConnectionClosed)`.

### Login Entrypoint (`kylver --session`), Systemd Decoupling & Teardown
- **Login bootstrap:** `data/kylver.desktop` (for GDM, SDDM, greetd) or a bare Linux TTY invokes `kylver --session`. When `systemd --user` and `kylver.service` are available, `SessionSupervisorBootstrap` imports login environment variables (importing `KYLVER_NO_SHELL=1` when `--no-shell` or truthy `KYLVER_NO_SHELL` is set, and unsetting any stale value otherwise). When disabled, it starts `NON_SHELL_SESSION_UNITS` (`kylver.service`, `kylver-broker.service`, `xdg-desktop-portal-kylver.service`, `xdg-desktop-autostart.target`) directly instead of `kylver-session.target` to avoid pulling an enabled `kylver-shell.service` into the transaction, and logs a hint to run `kylverctl shell disable` if the unit is still enabled. Without systemd (or with `--no-systemd`), it falls back to standalone execution with optional native XDG autostart (`--no-autostart`) and `gnome-keyring-daemon` unlocking (`--no-keyring`).
- **Systemd unit decoupling:** `kylver-shell.service` is omitted from static `Wants=` in `systemd/kylver.service` and `systemd/kylver-session.target`, and uses `[Install] WantedBy=kylver-session.target kylver.service` (keeping `PartOf=`, `BindsTo=kylver.service`, and `After=`). `systemd/90-kylver.preset` (`enable kylver.service`, `enable kylver-shell.service`) and `systemctl --global preset` in `packaging/arch/kylver-de.install` keep the built-in shell enabled by default on fresh installs while letting users run `systemctl --user disable --now kylver-shell.service` cleanly.
- **Condition guards & `Type=notify` defense-in-depth:** Because systemd evaluates `Conflicts=` (`mako.service`, `dunst.service`, `swaync.service`, `hokum.service`) during transaction assembly *before* conditions, keeping `kylver-shell.service` out of transactions is required to protect third-party notification daemons. As startup safety nets, `kylver-shell.service` sets `ConditionEnvironment=!KYLVER_NO_SHELL` and `ExecCondition=/usr/bin/kylver-shell --check-enabled` (rewritten by `xtask` for non-`/usr/bin` local prefixes; exits `0` enabled / `1` disabled without initializing Wayland, D-Bus, or GPU). On normal daemon startup without `--locker` or `--check-enabled`, `kylver-shell` re-checks config/env and sends `sd_notify_ready` before exiting `0` when `NOTIFY_SOCKET` is set so `Type=notify` + `Restart=on-failure` does not trigger `Result=protocol` crash-loops. Local `xtask` installs leave disabled or inactive `kylver-shell.service` units untouched.
- **D-Bus activation shadowing:** `kylverctl shell disable` creates the XDG shadow symlink `$XDG_DATA_HOME/dbus-1/services/org.kylver.Notifications.service -> /dev/null` when `/usr/share/dbus-1/services/org.kylver.Notifications.service` exists (or removes the managed user file on local-only installs) so calls to `org.freedesktop.Notifications` do not reactivate `kylver-shell.service`; `kylverctl shell enable` removes the shadow symlink.
- **Deterministic teardown:** Both `kylver` and `kylver-shell` install async-signal-safe `SIGTERM`/`SIGINT`/`SIGHUP` `calloop` self-pipe watchers and emit `sd_notify` `READY=1` / `STOPPING=1` over `NOTIFY_SOCKET`. Logout (`kylver_shell_manager_v1.quit_session`) and POSIX signals cleanly reap child daemons, thaw frozen stashed scopes, remove control IPC and Wayland sockets, unset published session variables (including `KYLVER_NO_SHELL`, also cleared in `kylver.service` `ExecStopPost` so a crash never leaks it into the next login), and exit with status `0`.
- **Transient `systemd --user` outages:** While `systemd --user` re-executes (for example from a package manager hook), `SessionSupervisorBootstrap` keeps the session alive through up to 10 seconds of consecutive failed `kylver.service` state polls; any valid state resets that window, and a stopped or failed service still ends the session immediately. Shutdown signals interrupt the wait. One-shot `systemctl --user` calls during bootstrap, environment sync, and teardown retry transient bus connection errors for up to 5 seconds, which keeps a brief outage during teardown from leaving `kylver.service` running after `kylver --session` exits.

## 2. Session Lock, Idle, DPMS & Privilege Elevation

- **Direct `ext-session-lock-v1` server (`kylver-compositor::session_lock`):** Implemented directly on `KylverState` (rather than Smithay 0.7's `SessionLockManagerState`) to enforce strict active lock ownership, dead-output pruning, exclusive lock input routing, and dead-man crash detection (`SessionLockPhase::LockedCrashed` blanks outputs and blocks normal input if a locker dies).
- **Decoupled, crash-resilient `LockerSupervisor` (`locker_supervisor.rs`):** Configured via `LockerCommandConfig` (hot-reloaded on the next lock cycle without disrupting active locks), with unified `[lock]` keys (`lock_on_sleep`, `lid_close_action`, `command`, `builtin_locker`) loaded over `FrameSchedulingConfig::default_config_paths()` (`shell.toml` → `kylver.toml`):
  - Default (`command` unset, `builtin_locker = true`): spawns and supervises GPU-free `kylver-shell --locker` with bounded exponential backoff (`200 ms → 3 s`), even when `[shell] enabled = false` or `KYLVER_NO_SHELL=1` (preventing surprise lockout when replacing only the bar/launcher; `--locker` explicitly bypasses both checks in `kylver-shell`).
  - Custom (`[lock] command = ["hyprlock"]`): runs a foreground-only argv array (do not pass daemonize flags; empty arrays are rejected), omits `--locker`, and applies `scrub_user_app_env` so external lockers do not inherit compositor allocator overrides.
  - Disabled (`command` unset, `builtin_locker = false`): `LockerSupervisor` spawns no child. Managed lock requests (`Mod+Escape`, idle, IPC, logind) route through `request_managed_session_lock()`, which refuses entering `Locking` without a live locker to avoid an unrecoverable blank screen. Direct external `ext_session_lock_manager_v1.lock()` clients (e.g., `swaylock`, `hyprlock`) still work unconditionally because `request_session_lock` installs `ActiveLockSession` before dispatching `Action::LockSession`.
- **Native PAM lock auth (`kylver-services::pam`):** Authenticates passwords against quarantined `libpam` FFI (`data/pam/kylver-lock`) without external SUID helpers or setuid binaries.
- **Idle, DPMS & suspend bypass (`kylver-compositor::{idle,dpms,logind}`):** Integrates `ext-idle-notify-v1`, `zwp_idle_inhibitor_v1`, and `systemd-logind` sleep/lid signals to drive the 4-stage idle pipeline (dim → lock → DPMS off → suspend). When `locker_command_is_disabled() && !session_lock.has_live_lock()`, both `logind/bridge.rs` and `backend/drm/dpms_lid.rs` bypass the 4-second `WaitingForLock` timeout and proceed with suspend immediately with a warning.
- **Native PolicyKit1 authentication agent (`kylver-services::polkit`):** Registers `/org/freedesktop/PolicyKit1/AuthenticationAgent` on the system bus inside `kylver-shell`. Every `BeginAuthentication` / `CancelAuthentication` call verifies the sender owns `org.freedesktop.PolicyKit1` via `org.freedesktop.DBus.GetNameOwner`. Passwords entered in the GPU-free `kylver.polkit` modal pass strictly over stdin to `polkit-agent-helper-1` (or `udisksctl unlock` for LUKS drives) and are wiped immediately via `zeroize::Zeroize` (plus `state.password = ""` on every Luau exit path).

## 3. Out-of-Process XDG Desktop Portal (`kylver-portal`)

`kylver-portal` (`systemd/xdg-desktop-portal-kylver.service`, D-Bus activation `data/org.freedesktop.impl.portal.desktop.kylver.service`) owns `org.freedesktop.impl.portal.desktop.kylver` at `/org/freedesktop/portal/desktop`. `data/kylver.portal` (`UseIn=kylver;`) and `data/kylver-portals.conf` route four interfaces to `kylver` while delegating `FileChooser`, `OpenURI`, `Access`, `Background`, and `Notification` to `gtk` (`default=gtk`).

`deny.toml` quarantines `pipewire` and `libspa` strictly to `kylver-portal`, preventing ScreenCast consumers from ever stalling the compositor's DRM render loop or inflating `kylver-shell` memory.

| Interface | Behavior & Security Contract |
| --- | --- |
| **`org.freedesktop.impl.portal.Settings` (v1)** | Serves `org.freedesktop.appearance` (`color-scheme`, `accent-color`, `contrast`), seeded from `kylver-tokens` and synced live via `org.kylver.Compositor.GetAppearanceSettings` / `AppearanceChanged`, emitting `SettingChanged` strictly for changed keys. |
| **`org.freedesktop.impl.portal.ScreenCast` (v5)** | Drives `ext-image-copy-capture-v1` + `ext-foreign-toplevel-list-v1` into dedicated PipeWire (`pw-screencast`) video streams using `DRIVER \| ALLOC_BUFFERS` buffer pools, persistent `WlBuffer` slot reuse, per-slot damage tracking, demand-driven pause/resume pacing, and single-use rotating restore tokens persisted atomically (`0o600`) at `$XDG_STATE_HOME/kylver/portal-restore-tokens.json` keyed by `(app_id, token)`. |
| **`org.freedesktop.impl.portal.Screenshot` (v2)** | Supports non-interactive output capture, interactive overlay capture, and 1×1 sRGB `PickColor` with atomic `0o600` PNG output under `$XDG_CACHE_HOME/kylver/portal-screenshots` and cooperative `Request.Close()` cancellation. |
| **`org.freedesktop.impl.portal.GlobalShortcuts` (v1)** | Manages per-session validated shortcut bindings bridged over `kylver-protocol` IPC with deterministic cleanup on `Session.Close()` or caller bus disconnect. |

### ScreenCast Buffer Lifecycle & Format Negotiation
- **Producer-allocated pools (`ALLOC_BUFFERS`):** `kylver-portal` allocates 4-slot GBM DMA-BUF pools (falling back to zero-copy `memfd` SHM when modifiers are disjoint or unavailable), runs probe-backed modifier fixation (`tiled → LINEAR → INVALID → MemFd`), imports each slot once into a persistent `WlBuffer` via `ExternalSlotRegistry`, and destroys it only on `remove_buffer` or teardown.
- **Lease cap & cursor updates:** At most 1 slot is leased to Wayland at a time (`min = 3` buffers in `CursorMode::Metadata`, `2` otherwise), keeping a spare PipeWire buffer available for empty-plane `SPA_META_Cursor` updates (`chunk.flags = SPA_CHUNK_FLAG_EMPTY` across all planes) on static desktops.
- **Per-slot damage (`SlotDamage`):** Each slot tracks accumulated damage from ready frames targeting other slots and resets to full-frame damage on `Unknown`, `BufferConstraints`, `Pause`, or `RegisterBuffer`.
- **Sync portability:** `SPA_META_SyncTimeline` / `SPA_DATA_SyncObj` metadata is runtime-gated behind `pw_get_library_version() >= 1.2.0`; PipeWire 1.0.x builds and runs with implicit kernel `dma_resv` synchronization.
- **Planar `NV12`/`P010` negotiation:** Even-dimension captures (`width % 2 == 0 && height % 2 == 0`) prefer `NV12` (limited-range BT.709) ahead of packed SDR RGB and `P010` (limited-range BT.2020 PQ) ahead of packed HDR10 RGB, falling back to packed RGB on odd dimensions and excluding planar formats from SHM offers. On the compositor side, `DmabufGlobal` accepts 2-plane `NV12`/`P010` through Smithay 0.7 `zwp_linux_buffer_params_v1::create_immed` while `set_default_feedback` keeps planar formats out of `v4+` app `default_dmabuf_feedback` (legacy `v1–v3` clients still observe `global_data.formats`, because Smithay 0.7 shares that table between `create_immed` validation and `v3` modifier events).

### Shell Source Picker (`org.kylver.Shell.PortalPicker`)
`kylver-services::portal_picker` exposes `PickSources` and `CancelPick` at `/org/kylver/Shell/PortalPicker` inside `kylver-shell`. Every call verifies same-UID ownership via `org.freedesktop.DBus.GetConnectionUnixUser`. Queued requests render in the GPU-free Luau `kylver.portal-picker` modal using ephemeral `320×180` thumbnails in `$XDG_RUNTIME_DIR/kylver-portal-thumbs/` that `kylver-portal` removes as soon as the dialog settles or cancels. When `kylver-shell` is disabled and no replacement owns the bus name, `DbusPickerClient` (`classify_picker_dbus_error`) maps `org.freedesktop.DBus.Error.ServiceUnknown` / `NameHasNoOwner` to `PickerError::Unavailable`, while `Settings`, non-interactive `Screenshot` + `PickColor`, and `GlobalShortcuts` continue working normally.

## 4. Graceful Degradation When `kylver-shell` Is Disabled

| Subsystem | Behavior With `ShellOwnershipMode::Disabled` |
| --- | --- |
| **Workflows & keybinds** (`state/effects.rs`) | Shell-relayed actions (launcher, bar, power menu, HDR popover, media/audio/brightness/notification relays) become clean no-ops, logging once at `info` (and subsequently `debug`) with the active `ShellDisableReason`. Bind `spawn` actions to third-party tools (`fuzzel`, `wpctl`, `brightnessctl`, `playerctl`, `makoctl`, `wlogout`). |
| **Capture & recording** (`state/capture_actions.rs`) | Direct captures (`kylverctl capture screenshot`, `record-start/stop/toggle`, `ext-image-copy-capture-v1`, `zwlr_screencopy_v1`, `grim` + `slurp`) work without the shell. Only `OpenCaptureOverlay` requires `kylver-shell`, returning an explicit error (and warning on keybind dispatch). |
| **Global Overview (`Mod+O`)** | Fully functional for open and stashed windows (rendered in-compositor); ghost app launcher cards are empty without `sync_app_catalog_fd` from `kylver-shell`. |
| **Window stash (`StashSuspendManager`)** | Wayland `xdg_toplevel::State::Suspended` continues working. Isolated cgroup `FreezeUnit` is intentionally withheld because `is_activity_snapshot_fresh()` requires fresh PipeWire/MPRIS/SNI PID data from `kylver-shell`, preserving the never-freeze-active-media guarantee. |
| **XDG Desktop Portal (`kylver-portal`)** | `Settings` (backed directly by `org.kylver.Compositor`), non-interactive `Screenshot` / `PickColor`, and `GlobalShortcuts` keep working; `ScreenCast` returns `PickerError::Unavailable` unless another picker owns `org.kylver.Shell.PortalPicker`. |
| **Settings app (`kylver-settings`)** | Runs independently over `kylver_rune_surface_v1`; local-file and compositor-IPC pages keep working, while shell-backed pages and sections display `shell_disabled_banner`. |
| **`kylverctl` & `doctor`** | `shell status`, `shell disable`, and `shell enable` work both live and offline (editing `~/.config/kylver/kylver.toml`, toggling `kylver-shell.service`, and managing `/dev/null` D-Bus shadowing). `ControlRequest::ShellReload` returns `Ok` when disabled, `status` reports `disabled ({reason})` with active `wlr-layer-shell` counts, and `doctor` treats disabled shell, disabled/missing `kylver-shell.service`, `/dev/null`-shadowed or removed `org.kylver.Notifications.service`, and missing `kylver-shell` binary (when `builtin_locker = false`) as `Pass` while noting withheld stash cgroup freezing. |

## 5. Control CLI, Diagnostics & Packaging (`kylverctl`, `xtask`, `packaging/`)

- **`kylverctl`:** Lightweight native CLI over the compositor Unix IPC socket (`status`, `layers`, `windows`, `layout`, `theme`, `sync`, `capture`, `shell status/enable/disable/restart/reload`, `window stash/unstash`, `overview`, etc.). `shell status`, `shell enable`, and `shell disable` fall back offline when no compositor socket is reachable. `kylverctl doctor` (`--json`, `--strict`) loads layered `[shell]` + `[lock]` config to validate binaries, `XDG_RUNTIME_DIR` (`0700`), live IPC and `ShellSupervisor` health, DRI/Vulkan/seat readiness, bundled assets/TOML syntax, and `systemd --user` / D-Bus unit consistency.
- **Pure-Rust installer & FHS stager (`crates/xtask`):** Backs `mise run install-local`, `mise run uninstall-local`, and `mise run install-destdir -- --destdir <DIR> --prefix <PATH>` with atomic binary placement, atomic asset directory swaps with rollback, `ExecCondition=` path rewriting for non-`/usr/bin` installs, and `# managed-by: kylver` protection on managed user units (without re-enabling or restarting a disabled `kylver-shell.service`).
- **Arch Linux packaging & QEMU verification (`packaging/arch/`):** `mise run pkg:arch:stage`, `pkg:arch`, `pkg:arch:container`, and `pkg:arch:verify` build and validate reproducible `.pkg.tar.*` archives (`PKGBUILD`, `.SRCINFO`, `systemd/90-kylver.preset`, FHS payload, permissions). `mise run qemu:arch` and `qemu:arch:verify` install the package onto an Arch Linux QEMU VM and verify full login boot headlessly via QMP.
