# Session Lifecycle, Security, Portals & Packaging

Kylver runs as a complete Linux Wayland login session managed by `systemd --user` (with a standalone fallback), isolates screen-capture and portal dependencies into a dedicated daemon, and packages everything through pure-Rust `xtask` tooling.

## 1. Session Bootstrap & Shell Ownership

### Shell Ownership Modes (`ShellOwnershipMode`)
`kylver` enforces explicit single-owner supervision for `kylver-shell`:

| Mode | Trigger | Connection, Authentication & Recovery |
| --- | --- | --- |
| **`CompositorOwned`** *(default)* | `kylver`, `mise run dev`, `kylver --session --no-systemd` | Compositor spawns `kylver-shell` over a private pre-authenticated `UnixStream::pair()` (`WAYLAND_SOCKET`, `is_trusted_shell = true`). `ShellSupervisor` restarts crashes with exponential backoff (`250 ms → 500 ms → 1 s → 2 s → 4 s`, resetting after 30 s healthy uptime) and opens a circuit breaker after 5 crashes in 60 s. Recover manually via `kylverctl shell restart`. |
| **`ExternalSystemd`** | `kylver --external-shell` (`systemd/kylver.service`) | `systemd --user` manages `kylver.service`, `kylver-shell.service`, and `xdg-desktop-portal-kylver.service` under `kylver-session.target`. Compositor never spawns a shell child and authenticates incoming `WAYLAND_DISPLAY` connections via safe `rustix` `SO_PEERCRED` (same UID + canonical `/proc/<pid>/exe` match against `--shell-bin`, with advisory cgroup check). Restart via `systemctl --user restart kylver-shell.service`. |
| **`Disabled`** | `kylver --no-shell` | Disables shell spawning and external shell trust (headless CI and minimal compositor debugging). |

### Login Entrypoint (`kylver --session`) & Teardown
- **Login bootstrap:** `data/kylver.desktop` (for GDM, SDDM, greetd) or a bare Linux TTY invokes `kylver --session`. When `systemd --user` and `kylver.service` are available, it imports login environment variables, starts `kylver-session.target`, and waits until logout. Otherwise (or with `--no-systemd`), it falls back to standalone `CompositorOwned` execution with optional native XDG autostart (`--no-autostart`) and `gnome-keyring-daemon` unlocking (`--no-keyring`).
- **Deterministic teardown:** Both `kylver` and `kylver-shell` install async-signal-safe `SIGTERM`/`SIGINT`/`SIGHUP` `calloop` self-pipe watchers and emit `sd_notify` `READY=1` / `STOPPING=1` over `NOTIFY_SOCKET`. Logout (`kylver_shell_manager_v1.quit_session`) and POSIX signals cleanly reap child daemons, thaw frozen stashed scopes, remove control IPC and Wayland sockets, unset published session variables, and exit with status `0`.

## 2. Session Lock, Idle, DPMS & Privilege Elevation

- **Direct `ext-session-lock-v1` server (`kylver-compositor::session_lock`):** Implemented directly on `KylverState` (rather than Smithay 0.7's `SessionLockManagerState`) to enforce strict active lock ownership, dead-output pruning, exclusive lock input routing, and dead-man crash detection (`SessionLockPhase::LockedCrashed` blanks outputs and blocks normal input if a locker dies).
- **Crash-resilient `LockerSupervisor` (`locker_supervisor.rs`):** Whenever the compositor enters `Locking` or `LockedCrashed` without a live `ext-session-lock-v1` client, it spawns and supervises an isolated GPU-free `kylver-shell --locker` process with bounded exponential backoff (`200 ms → 3 s`), resetting once locked or unlocked.
- **Native PAM lock auth (`kylver-services::pam`):** Authenticates passwords against quarantined `libpam` FFI (`data/pam/kylver-lock`) without external SUID helpers or setuid binaries.
- **Idle & DPMS (`kylver-compositor::{idle,dpms,logind}`):** Integrates `ext-idle-notify-v1`, `zwp_idle_inhibitor_v1`, and `systemd-logind` sleep/lid signals to drive the 4-stage idle pipeline (dim → lock → DPMS off → suspend).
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
`kylver-services::portal_picker` exposes `PickSources` and `CancelPick` at `/org/kylver/Shell/PortalPicker` inside `kylver-shell`. Every call verifies same-UID ownership via `org.freedesktop.DBus.GetConnectionUnixUser`. Queued requests render in the GPU-free Luau `kylver.portal-picker` modal using ephemeral `320×180` thumbnails in `$XDG_RUNTIME_DIR/kylver-portal-thumbs/` that `kylver-portal` removes as soon as the dialog settles or cancels.

## 4. Control CLI, Diagnostics & Packaging (`kylverctl`, `xtask`, `packaging/`)

- **`kylverctl`:** Lightweight native CLI over the compositor Unix IPC socket (`status`, `windows`, `layout`, `theme`, `sync`, `capture`, `shell restart`, `window stash/unstash`, `overview`, etc.). `kylverctl doctor` (`--json`, `--strict`) validates binaries, `XDG_RUNTIME_DIR` (`0700`), live IPC and `ShellSupervisor` health, DRI/Vulkan/seat readiness, bundled assets/TOML syntax, and `systemd --user` / D-Bus unit consistency.
- **Pure-Rust installer & FHS stager (`crates/xtask`):** Backs `mise run install-local`, `mise run uninstall-local`, and `mise run install-destdir -- --destdir <DIR> --prefix <PATH>` with atomic binary placement, atomic asset directory swaps with rollback, and `# managed-by: kylver` protection on managed user units.
- **Arch Linux packaging & QEMU verification (`packaging/arch/`):** `mise run pkg:arch:stage`, `pkg:arch`, `pkg:arch:container`, and `pkg:arch:verify` build and validate reproducible `.pkg.tar.*` archives (`PKGBUILD`, `.SRCINFO`, FHS payload, permissions). `mise run qemu:arch` and `qemu:arch:verify` install the package onto an Arch Linux QEMU VM and verify full login boot headlessly via QMP.
