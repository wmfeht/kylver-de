# Full Login Shell Roadmap & Gap Analysis

> **Goal:** Bring `kylver` (Smithay + Vulkan/`wgpu` compositor), `kylver-shell` (GPU-free Rune + Luau desktop shell), `kylver-settings`, and `kylverctl` from a Stage B single-monitor compositor/shell prototype to a secure, daily-driver **Linux Wayland login shell** launchable directly from a display manager (GDM, SDDM, greetd) or TTY.
>
> **Style & Implementation Reference:** [`wmfeht/runeshell`](https://github.com/wmfeht/runeshell) — sharing the same Rune UI design language (`startmenu-style` / `kylver-kit`), `ViewNode` Luau extension architecture (`manifest.toml`, `init.luau`, `panel.luau`, `carousel.luau`), compact `tokio` + `zbus` service hub, WCAG contrast math, and native PAM + Polkit Rust services.

---

## 1. Executive Summary

`kylver-de` already has a remarkably strong foundation:
- **Stage B single-pass Vulkan/`wgpu` compositor** with bare-metal DRM/KMS, Direct Scanout, hardware cursor plane, explicit sync (`wp_linux_drm_syncobj_manager_v1`), `GPU_LOST` recovery, in-compositor Rune SSD (`kylver-ssd`), and XWayland with bidirectional clipboard bridging.
- **Out-of-process GPU-free Rune shell** (`kylver-shell`) streaming `Instance` + dirty `R8` glyph atlas rings over `memfd` via privileged `kylver_shell_v1`, plus unprivileged `kylver_rune_surface_v1` powering `kylver-settings`.
- **10 live session services** already implemented and running in `kylver-services` (SNI/DBusMenu tray, MPRIS2, NetworkManager, UPower/PPD, PipeWire/WirePlumber, BlueZ, Idle/ScreenSaver, Fcitx5, `org.freedesktop.Notifications`, and clipboard history).

However, a deep audit of the repository reveals **9 cohesive component gaps** that currently prevent `kylver-de` from serving as a complete, secure, daily-driver login session:

1. **Session wiring is broken for real logins:** `systemd/kylver-shell.service` cannot bind `kylver_shell_manager_v1` (due to `is_trusted_shell`), `kylver` spawns a duplicate shell without crash-restart, `dbus-update-activation-environment` only fires when XWayland starts and omits `XDG_CURRENT_DESKTOP`, POSIX signals are unhandled, and Logout only exits `kylver-shell` while leaving the compositor running.
2. **Zero screen-locking or idle automation:** No `ext-session-lock-v1`, no native PAM locker, no `ext-idle-notify-v1` / `zwp_idle_inhibit_manager_v1`, no `logind` `PrepareForSleep` pre-suspend lock, and no DRM DPMS display power-off (`IdleStateMachine` is unwired and Settings timeouts do nothing).
3. **Strictly single-monitor with stubbed fractional scale:** DRM picks only the first connected output, has zero `udev` hotplug or post-resume re-enumeration, hardcodes `wp_fractional_scale_v1` to `1.0`, hardcodes `scale: 1.0` / `Transform::Normal` on scanout planes, lacks XWayland HiDPI scaling, and leaves `DrmCtmController` Night Light unwired.
4. **Incomplete input & IME stack:** `libinput` `DeviceAdded` is ignored (no touchpad/pointer settings), XKB layout is hardcoded to default (no runtime layout switching), `zwp_text_input_v3` / `zwp_input_method_v2` are absent (breaking Fcitx5/CJK input), and `wl_touch` / `zwp_pointer_gestures_v1` / `zwp_tablet_v2` are missing.
5. **Missing data-control & security protocols:** Missing `zwlr_data_control_v1` / `ext-data-control-v1` actively breaks `kylver-services::clipboard_history` (`wl-paste --watch`) and screenshot-to-clipboard; clipboard content vanishes on app exit; `zwlr_screencopy_manager_v1` is exposed to all untrusted clients without `wp_security_context_v1`; `xdg_toplevel` maximize/unmaximize is a no-op.
6. **Broken portal backend & missing ScreenCast/Polkit:** `dbus.rs` serves frontend `org.freedesktop.portal.Settings` on `org.kylver.Compositor` instead of `org.freedesktop.impl.portal.Settings` with `kylver-portals.conf`, so GTK/Qt/browsers never see theme/accent settings; PipeWire ScreenCast portal is absent (breaking browser/OBS/Discord screen sharing); no Polkit authentication agent exists.
7. **Missing hardware keys, OSD triggers, tooltips & confirmation modals:** No `XF86Audio*`, `XF86MonBrightness*`, `XF86ScreenSaver`, or lid/power switch handling; OSD only reacts to PipeWire sink volume; `TooltipManager` ticks against a dummy `[0, 0, 1, 1]` anchor with no mounted tooltip surface; destructive power actions have no confirmation dialog.
8. **5 running services lack UI & RuneShell parity gaps:** Bluetooth, Media (MPRIS2), Clipboard History, Fcitx5/Keyboard Layout, and Idle/Status Indicators run in `kylver-services` and `RealHostBridge` with **zero** bundled Luau extensions; Theme Picker carousel, Emoji Picker, Clock Calendar popup, VPN controls, and Power panel session actions are also absent.
9. **Launcher & Settings daily-driver gaps:** Launcher lacks inline calculator, command runner, and clipboard/emoji/theme provider routes; `kylver-settings` lacks Input, Displays/Night Light, Network/VPN, Bluetooth, Audio, Power/Lock/Idle, and Startup Apps pages.

---

## 2. Current State vs. Target Login Shell Matrix

| Capability Area | Current State in `kylver-de` | Target Full Login Shell State | Owning Component |
| --- | --- | --- | --- |
| **DM / TTY Login & `systemd --user`** | `data/kylver.desktop` runs `/usr/bin/kylver` directly; `kylver-shell.service` rejected by `is_trusted_shell`; double-spawn race; no crash restart; no `SIGTERM`/`SIGINT` handler; Logout only kills `kylver-shell` | Clean session bootstrap (`kylver-session.target` + `graphical-session.target`), unified shell trust & crash supervision, unconditional env import + teardown cleanup, graceful POSIX signal shutdown, real `quit_session`, XDG autostart, keyring, install/packaging & `kylverctl doctor` | [01 — Session Lifecycle & Packaging](./01-session-lifecycle-and-packaging.md) |
| **Screen Lock, Idle & DPMS** | No `ext-session-lock-v1`; no PAM locker; `loginctl lock-session` is a no-op; `IdleStateMachine` unwired; no `ext-idle-notify-v1` / `zwp_idle_inhibit_manager_v1`; no DRM DPMS; no `PrepareForSleep` inhibitor | Spec-compliant `ext-session-lock-v1` compositor lock state, native zeroized PAM locker in RuneShell style, `logind` pre-suspend lock inhibitor, working dim → DPMS off → lock → suspend pipeline, lid & power-button handling | [02 — Session Lock, Idle & DPMS](./02-session-lock-idle-and-dpms.md) |
| **Multi-Monitor, Hotplug & Scaling** | Single `KylverState::output`; `pick_primary_connector` picks 1st output; zero `udev` hotplug; `wp_fractional_scale_v1` hardcoded `1.0`; DRM planes hardcoded `scale: 1.0` / `Transform::Normal`; no XWayland HiDPI; `DrmCtmController` unwired | Dynamic multi-output DRM/KMS + `udev` hotplug + post-resume re-enumeration, true per-output fractional scaling & rotation, XWayland HiDPI scaling, `zwlr_output_management_v1` + `zwlr_gamma_control_v1`, live Night Light CTM schedule & DDC/CI brightness | [03 — Multi-Monitor, Scaling & Color](./03-multi-monitor-scaling-and-color.md) |
| **Input, XKB, IME & Gestures** | `InputEvent::DeviceAdded` ignored; XKB hardcoded to default; no `zwp_text_input_v3` / `zwp_input_method_v2`; no `wl_touch`, `zwp_pointer_gestures_v1`, or `zwp_tablet_v2`; cursor loaded once from env | Full `libinput` per-device config (`input.toml`), live XKB layout/variant/repeat switching, full Wayland IME stack (Fcitx5/IBus), `wl_touch` + client pinch/swipe forwarding + tablet support, live cursor theme/size reload | [04 — Input, IME & Gestures](./04-input-ime-and-gestures.md) |
| **Data Control, Clipboard & Core Protocols** | No `zwlr_data_control_v1` / `ext-data-control-v1` (breaks `wl-paste --watch` & screenshot copy); clipboard lost on app close; `zwlr_screencopy_v1` open to all clients; maximize is a no-op; `xdg_activation_v1` unvalidated | `ext-data-control-v1` + `zwlr_data_control_v1`, clipboard persistence, `wp_security_context_v1` + gated screencopy, hardened IPC/activation, real maximize state, `wp_presentation_time`, `wp_tearing_control_v1`, `wp_content_type_v1`, `xdg_dialog_v1`, `xdg_system_bell_v1`, `ext_foreign_toplevel_list_v1`, `ext-image-copy-capture-v1` | [05 — Data Control & Desktop Protocols](./05-data-control-and-desktop-protocols.md) |
| **XDG Portals, ScreenCast & Polkit** | `org.freedesktop.portal.Settings` on wrong bus/interface; no `kylver-portals.conf`; no PipeWire ScreenCast portal; zero Polkit agent | Standards-compliant `org.freedesktop.impl.portal.*` backend (`Settings`, `ScreenCast` over PipeWire, `Screenshot`) + `kylver-portals.conf` + Rune picker modal; native `PolicyKit1` agent (`kylver-services::polkit` + `kylver.polkit` modal) | [06 — Portals, ScreenCast & Polkit](./06-portals-screencast-and-polkit.md) |
| **Hardware Keys, OSDs, Tooltips & Modals** | Zero `XF86Audio*`/`XF86MonBrightness*`/`XF86ScreenSaver` bindings; `Mod+1..5` vs `1..9` mismatch; OSD only handles PipeWire volume; tooltip surface unmounted; no confirmation modals | Full XF86 media/volume/brightness/lock/modal bindings, multi-domain reactive OSD, floating bar tooltip surface (`400ms` delay + warm handoff), destructive power confirmation modal & `kylver.menu-dialog` | [07 — Hardware Keys, OSD, Tooltips & Modals](./07-hardware-keys-osd-tooltips-and-modals.md) |
| **Shell Extensions & RuneShell Parity** | 12 bundled extensions; 5 running services (Bluetooth, Media, Clipboard, Fcitx5, Idle) have zero UI; no Theme Picker carousel, Emoji Picker, Clock calendar, or VPN; `kylver.power` calls unsupported charge-limit bridge APIs | Complete bundled suite: `kylver.bluetooth`, `kylver.media`, `kylver.clipboard`, `kylver.keyboard-layout`, `kylver.indicators`, `kylver.theme-picker`, `kylver.emojis`, plus Clock calendar, Network VPN, Power session actions & charge-limit support, Monitor Night Light | [08 — Shell Extensions & RuneShell Parity](./08-shell-extensions-and-runeshell-parity.md) |
| **Launcher & Settings App** | StartMenu has apps/windows/recent/pins/routes; `kylver-settings` has 8 pages (missing Input, Displays/Night Light, Network, Bluetooth, Audio, Power/Lock, Startup Apps) | Launcher with inline calculator, command runner, and clipboard/emoji/theme routes; Settings expanded to cover all daily-driver system, hardware, and session domains | [09 — Launcher & Settings Completion](./09-launcher-and-settings-completion.md) |

---

## 3. Locked Architectural Decisions & Invariants

Every component implementation plan MUST uphold these non-negotiable invariants from [`docs/architecture/workspace.md`](../../architecture/workspace.md), [`docs/architecture/adr-001-shell-boundary-and-protocol.md`](../../architecture/adr-001-shell-boundary-and-protocol.md), `Cargo.toml`, and `deny.toml`:

1. **Strict 5-Layer Crate DAG (`deny.toml`):**
   - **Layer 0** (`kylver-tokens`, `kylver-protocol`, `kylver-core`): Pure Rust, zero Smithay / Vulkan / `wgpu` / Rune.
   - **Layer 1** (`kylver-luau`, `kylver-kit`): Shared scripting & self-contained UI kit; zero compositor or shell runtime deps.
   - **Layer 2** (`kylver-gpu`, `kylver-ssd`, `kylver-compositor`): Compositor-only; never imported by `kylver-shell`, `kylver-settings`, or `kylverctl`.
   - **Layer 3** (`kylver-services`, `kylver-shell-core`, `kylver-shell-ui`): GPU-free shell stack; never imported by `kylver` or `kylverctl`.
   - **Layer 4** (`kylver`, `kylver-shell`, `kylver-settings`, `kylverctl`, `kylver-shell-harness`): Thin binaries. `kylverctl` stays tiny (no Rune, Smithay, GPU, `mlua`, `tokio`, or `zbus`).
   - **Hard bans:** Zero `gtk4`/`gdk4`; zero `wlr-layer-shell` in Kylver crates; zero GLES/EGL (`renderer_gl` remains retired).
2. **Quarantined `unsafe` & Workspace Lints:**
   - `unsafe_code = "deny"`, `allow_attributes = "deny"` (must use `#[expect(..., reason = "...")]`), `multiple_unsafe_ops_per_block = "deny"`, `undocumented_unsafe_blocks = "deny"`, `RUSTDOCFLAGS='-D warnings'`.
   - Any new `unsafe` (e.g., `SO_PEERCRED`, POSIX signal setup, volatile zeroization, or Vulkan/DRM FFI) MUST be minimized, preferred via safe crates (`rustix`, `zeroize`, `signal-hook`), or strictly isolated with `#[expect(unsafe_code, reason = "...")]` + `// SAFETY:` comments.
3. **Protocol Boundary (`kylver_shell_v1` vs `kylver_rune_surface_v1` vs Standard Wayland):**
   - Privileged shell surfaces and compositor controls flow over `kylver_shell_v1` (`is_trusted_shell` gated).
   - Unprivileged GPU-free first-party apps (`kylver-settings`, optional portal picker helper) use `kylver_rune_surface_v1`.
   - Standard Wayland ecosystem interoperability (`ext-session-lock-v1`, `ext-idle-notify-v1`, `zwp_idle_inhibit_manager_v1`, `ext-data-control-v1`, `zwlr_data_control_v1`, `zwp_text_input_v3`, `zwp_input_method_v2`, `zwlr_output_management_v1`, `wp_security_context_v1`, etc.) is implemented cleanly in `kylver-compositor` so third-party tools and apps work seamlessly alongside Kylver's native shell.
4. **Pure Elm Core & Sandboxed `--!strict` Luau:**
   - All compositor state transitions go through `kylver-core`'s pure reducer `(State, Action) -> (DesiredState, Effects[])` with zero side effects inside the reducer.
   - All Luau scripts (`extensions/`, `workflows/`, `layouts/`, `decorations/`) MUST declare `--!strict`, pass `mise run luau-check` against `types/*.d.luau`, declare minimal `capabilities` in `manifest.toml`, and stay within VM interrupt budgets.
5. **Zero-Bash Desktop Glue & Immutable System Defaults:**
   - Prefer native Rust services, `zbus`, atomic TOML configs, Luau workflows, and `systemd --user` units over shell scripts.
   - Immutable distro defaults live under `/usr/share/kylver/` (with `$XDG_DATA_DIRS` fallback for local installs); sparse user overrides live strictly under `~/.config/kylver/` (and transient state under `$XDG_STATE_HOME/kylver/`).
6. **RuneShell Style & UX Fidelity (`wmfeht/runeshell`):**
   - Preserve WCAG `>= 3.0:1` non-text contrast (`readable_accent_ink`, `readable_checked_toggle_colors`), Strata translucent accent toggles, spacing ramp (`xxs=2..xxl=24`), row heights (`36`/`48px`), concentric parametric roundness (`0–200%`), `SurfaceEffects` glow/shadow, `400ms` warm-handoff tooltips, framed card modals (`420`/`480`/`680px` with backdrop scrim & bounded LRU image cache), and frameless 3D-cascade coverflow carousels.
   - Follow RuneShell's extension structure (`manifest.toml` + `[[settings_schema]]` + stateful `init.luau` + pure `ViewNode` builder `panel.luau`/`carousel.luau`/`card.luau`) and `ServiceHub` snapshot/slice-revision + `offline()`/`in_memory()` testability pattern.

---

## 4. Component Breakdown & Implementation Plan Index

| # | Priority | Component | Implementation Plan | Primary Crates / Directories |
| --- | --- | --- | --- | --- |
| **01** | **P0 — Login Blocker** | **Session Lifecycle, Login Entry, Supervision & Packaging** | [01-session-lifecycle-and-packaging.md](./01-session-lifecycle-and-packaging.md) | `crates/kylver`, `kylver-compositor` (`lib.rs`, `shell_protocol.rs`, `xwayland.rs`, `backend/{drm,nested}.rs`), `kylver-protocol`, `kylver-shell-core`, `kylverctl`, `systemd/`, `data/`, `mise.toml` |
| **02** | **P0 — Login Blocker** | **Screen Lock (`ext-session-lock-v1` + PAM), Idle Automation & DPMS** | [02-session-lock-idle-and-dpms.md](./02-session-lock-idle-and-dpms.md) | `kylver-core`, `kylver-compositor` (lock, idle, DPMS, logind), `kylver-services` (`pam.rs`, `idle.rs`), `kylver-shell-core`, `kylver-shell-ui` (lock surface), `kylver-luau` (`Lock` cap) |
| **03** | **P0 — Login Blocker** | **Multi-Monitor DRM/KMS, Hotplug, Fractional Scale & Display Color** | [03-multi-monitor-scaling-and-color.md](./03-multi-monitor-scaling-and-color.md) | `kylver-core`, `kylver-gpu`, `kylver-compositor` (`backend/drm.rs`, `monitors.rs`, `state.rs`, `ctm.rs`, `xwayland.rs`), `kylver-services/src/monitor.rs`, `kylver-protocol`, `kylverctl` |
| **04** | **P1 — Daily-Driver Core** | **Input Stack: `libinput` Config, XKB Switching, IME & Gestures/Touch** | [04-input-ime-and-gestures.md](./04-input-ime-and-gestures.md) | `kylver-tokens` (`input.toml`), `kylver-core`, `kylver-compositor` (`state.rs`, `focus.rs`, `backend/drm.rs`, `cursor_theme.rs`, new `input_config.rs` / `ime.rs`), `kylver-protocol`, `kylverctl` |
| **05** | **P1 — Daily-Driver Core** | **Data Control, Clipboard Persistence & Core Desktop/Security Protocols** | [05-data-control-and-desktop-protocols.md](./05-data-control-and-desktop-protocols.md) | `kylver-compositor` (`state.rs`, `capture.rs`, `ipc.rs`, new `data_control.rs`, `security_context.rs`, `foreign_toplevel.rs`), `kylver-services/src/clipboard_history.rs`, `kylver-gpu` |
| **06** | **P1 — Daily-Driver Core** | **XDG Desktop Portals, PipeWire ScreenCast & Native Polkit Agent** | [06-portals-screencast-and-polkit.md](./06-portals-screencast-and-polkit.md) | `kylver-compositor/src/dbus.rs`, new portal backend (`kylver-portal` or `kylver-compositor` + PipeWire), `kylver-services/src/polkit.rs`, `kylver-luau` (`Polkit` cap), `kylver-shell-core`, `extensions/kylver.polkit/`, `data/` (`kylver-portals.conf`, `kylver.portal`) |
| **07** | **P1 — Daily-Driver Core** | **Hardware Keys, System OSDs, Bar Tooltips & Session/Utility Modals** | [07-hardware-keys-osd-tooltips-and-modals.md](./07-hardware-keys-osd-tooltips-and-modals.md) | `workflows/keybinds/`, `kylver-luau/src/keybinds.rs`, `kylver-compositor`, `kylver-shell-core` (`host.rs`, tooltip anchor), `kylver-shell-ui` (tooltip + confirm modal), `extensions/kylver.osd/`, `extensions/kylver.menu-dialog/` |
| **08** | **P2 — Parity & Polish** | **Shell Extensions & RuneShell Parity Suite** | [08-shell-extensions-and-runeshell-parity.md](./08-shell-extensions-and-runeshell-parity.md) | `extensions/kylver.{bluetooth,media,clipboard,keyboard-layout,indicators,theme-picker,emojis}/`, updates to `kylver.{clock,network,power,monitor}/`, `kylver-services` (`network.rs` VPN, `power.rs` charge limit), `kylver-shell-core/src/luau_host.rs`, `types/kylver-shell.d.luau` |
| **09** | **P2 — Parity & Polish** | **Launcher Enhancements & Daily-Driver Settings Completion** | [09-launcher-and-settings-completion.md](./09-launcher-and-settings-completion.md) | `kylver-services/src/launcher/`, `kylver-shell-ui/src/start_menu/`, `kylver-settings/src/{state.rs,host.rs,view.rs,pages/*}` |

---

## 5. Cross-Component Dependency DAG & Phased Rollout

```mermaid
flowchart TD
    subgraph Phase1["Phase 1 — Bootable & Secure Login Foundation (P0)"]
        C01["01: Session Lifecycle,\nSupervision & Packaging"]
        C02["02: Screen Lock (PAM),\nIdle & DPMS"]
        C03["03: Multi-Monitor DRM,\nHotplug, Scaling & Color"]
    end

    subgraph Phase2["Phase 2 — Core Desktop Protocols, Input & Portals (P1)"]
        C04["04: Input Stack, XKB,\nIME & Gestures"]
        C05["05: Data Control, Clipboard\n& Desktop/Security Protocols"]
        C06["06: XDG Portals, PipeWire\nScreenCast & Polkit Agent"]
        C07["07: Hardware Keys, OSDs,\nTooltips & Utility Modals"]
    end

    subgraph Phase3["Phase 3 — Shell Parity & Complete Settings (P2)"]
        C08["08: Shell Extensions &\nRuneShell Parity Suite"]
        C09["09: Launcher Enhancements\n& Settings Completion"]
    end

    C01 --> C02
    C01 --> C06
    C01 --> C07
    C03 --> C02
    C03 --> C06
    C05 --> C06
    C02 --> C07
    C04 --> C07
    C03 --> C08
    C04 --> C08
    C05 --> C08
    C07 --> C08
    C02 --> C09
    C03 --> C09
    C04 --> C09
    C08 --> C09
```

### Key Cross-Component Integration Contracts
- **`C01 -> C02, C06, C07`:** `kylver_shell_v1` gains `quit_session` and reliable trusted-shell supervision (`C01`), which `C02` (lock recovery), `C06` (portal & polkit lifecycle), and `C07` (session confirmation modal) depend on.
- **`C03 -> C02, C06, C08`:** Multi-output `OutputId` registry (`C03`) lets `C02` mount lock surfaces and DPMS across every monitor, `C06` offer per-monitor PipeWire ScreenCast sources, and `C08` render Night Light & per-monitor DDC brightness in `kylver.monitor` / `kylver.indicators`.
- **`C05 -> C06, C08`:** `ext-data-control-v1` / `zwlr_data_control_v1` (`C05`) unblocks `kylver.clipboard` (`C08`), while `ext-image-copy-capture-v1` + `wp_security_context_v1` (`C05`) back `ScreenCast` and hardened screen capture (`C06`).
- **`C04 -> C07, C08, C09`:** Runtime XKB & `libinput` state (`C04`) feeds OSD layout notifications (`C07`), `kylver.keyboard-layout` (`C08`), and the Settings Input page (`C09`).
- **`C08 -> C09`:** Newly wired extensions and service commands (`C08`) align with Launcher provider routes and Settings pages (`C09`).

---

## 6. Key Technical Risks & Mitigations

| Risk | Impact | Mitigation |
| --- | --- | --- |
| **Lockscreen bypass or crash-unlock (`C02`)** | Full security compromise if locker crashes or regular clients/VT-switch leak input | Enforce strict `ext-session-lock-v1` compositor contract: outputs stay black/censored on locker crash, never unlock without explicit `unlock_and_destroy`, and compositor immediately respawns built-in locker while blocking client input and non-emergency IPC. |
| **Multi-output DRM refactor destabilizing Stage B single-pass Vulkan (`C03`)** | Frame drops, CRTC starvation, or `GPU_LOST` regressions on bare metal | Refactor incrementally behind an `OutputRegistry` abstraction preserving existing single-output fast path, keeping per-output `ScanoutSwapchain` + `DirectScanout` tests passing in headless and nested CI before enabling multi-CRTC DRM hotplug. |
| **Systemd vs. compositor shell ownership race (`C01`)** | Duplicate bars, missing `kylver_shell_manager_v1` global, or dead shell after crash | Establish a single explicit ownership model: compositor-owned `WAYLAND_SOCKET` pair with bounded backoff supervisor in standalone/DM mode, OR `SO_PEERCRED` + socket-activation handoff when `kylver --external-shell` is paired with `kylver-shell.service` under `kylver-session.target`. |
| **PipeWire ScreenCast & Portal D-Bus coupling (`C06`)** | Adding `pipewire` / heavy D-Bus dependencies directly into `kylver-compositor` could bloat compositor or risk blocking the DRM render loop | Keep PipeWire encoding/streaming off the compositor render thread (dedicated worker thread or lightweight `kylver-portal` helper binary consuming `ext-image-copy-capture-v1` / DMA-BUF frames). |
| **Luau extension bloat & frame-budget overruns (`C07`, `C08`)** | Slow bar redraws or excessive memory from image thumbnails | Mirror `runeshell`'s slice-revision subscriptions (hidden surfaces never redraw), bounded 64-entry LRU `ScaledImagePool` cleared on modal close, and `MALLOC_ARENA_MAX=2` in systemd unit. |
| **Cargo dependency creep violating `deny.toml` (`All`)** | CI failure or accidental GPU/Smithay leakage into `kylver-shell` / `kylverctl` | Validate every work package against `mise run check` (`fmt`, `clippy -D warnings`, `doc -D warnings`, `test`, `deny`, `typos`, `luau-check`). |

---

## 7. Global Definition of Done (Every Component & Work Package)

Every work package across plans `01` through `09` MUST satisfy:
1. `mise run fmt` (zero formatting diffs)
2. `mise run clippy` (`cargo clippy --workspace --all-targets --all-features -- -D warnings`)
3. `mise run doc` (`RUSTDOCFLAGS='-D warnings'`)
4. `mise run test` (isolated headless workspace unit + integration tests; new pure/mockable unit & integration tests added for every state machine, protocol handler, and Luau extension)
5. `mise run deny` (strict crate layering & license/advisory checks)
6. `mise run typos` & `mise run luau-check` (all `.luau` files `--!strict` against `types/*.d.luau`)
7. Zero new `unsafe` outside explicitly justified, documented boundaries, and zero regressions to Stage B Direct Scanout or GPU-free `kylver-shell` invariants.
