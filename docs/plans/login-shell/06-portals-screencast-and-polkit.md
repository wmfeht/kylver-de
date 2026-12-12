# Component 06: XDG Desktop Portals, PipeWire ScreenCast & Native PolicyKit1 Agent

This plan specifies **Component 06** of the `kylver-de` Full Login Shell Roadmap: fixing the broken XDG Desktop Portal registration in `crates/kylver-compositor/src/dbus.rs`, shipping standards-compliant `kylver.portal` + `kylver-portals.conf` + D-Bus/systemd activation units, introducing an isolated **Layer 4** portal backend binary (`crates/kylver-portal`) serving `org.freedesktop.impl.portal.{Settings,ScreenCast,Screenshot,GlobalShortcuts}` over PipeWire + `ext-image-copy-capture-v1` / DMA-BUF with an interactive Rune source-picker modal in `kylver-shell`, and porting RuneShell's native zeroized **PolicyKit1 Authentication Agent** (`kylver-services::polkit` + `extensions/kylver.polkit/`).

Strict crate layering from `deny.toml` and `docs/architecture/workspace.md` is preserved throughout:
- `libpipewire` / `pipewire-rs` is quarantined strictly to the standalone **Layer 4** binary `crates/kylver-portal` (`kylver` compositor, `kylver-shell`, `kylver-settings`, and `kylverctl` never link PipeWire and DRM VSync rendering can never stall on ScreenCast encoding or consumer backpressure).
- Zero `gtk4` / `gdk4` dependencies are added to any Rust crate; `xdg-desktop-portal-gtk` is delegated purely at runtime via `kylver-portals.conf` for file dialogs, URI opening, background permissions, access prompts, and fallback notifications.
- `kylver-shell` remains 100% GPU-free (`0 MiB` VRAM), hosting both `extensions/kylver.polkit/` and `extensions/kylver.portal-picker/` inside the existing `LuauModalSurface` over `kylver_shell_v1`.

---

## Current State vs. Target State

| Capability | Current State in `kylver-de` | Target State (Component 06 Complete) |
| --- | --- | --- |
| **Portal Settings Backend** | `crates/kylver-compositor/src/dbus.rs` exports frontend `org.freedesktop.portal.Settings` at `/org/freedesktop/portal/desktop` on `org.kylver.Compositor`; `xdg-desktop-portal` never discovers it, so GTK/Qt/Firefox/Chromium/Electron apps ignore Kylver dark/light & accent themes | `crates/kylver-portal` claims `org.freedesktop.impl.portal.desktop.kylver`, exports backend `org.freedesktop.impl.portal.Settings` (v1) at `/org/freedesktop/portal/desktop`, and tracks live theme changes from `org.kylver.Compositor`; `dbus.rs` stops serving frontend `org.freedesktop.portal.Settings` |
| **Portal Discovery & Routing** | No `.portal`, `-portals.conf`, D-Bus `.service`, or portal systemd user unit exists under `data/` or `systemd/` | `data/kylver.portal`, `data/kylver-portals.conf`, `data/org.freedesktop.impl.portal.desktop.kylver.service`, and `systemd/xdg-desktop-portal-kylver.service` route `Settings`, `ScreenCast`, `Screenshot`, `GlobalShortcuts` to `kylver` and delegate `FileChooser`, `OpenURI`, `Access`, `Background`, `Notification` to `gtk` |
| **PipeWire ScreenCast Portal** | Completely absent; WebRTC browsers, OBS Studio, Discord, Zoom, and Slack cannot capture screens or windows | `org.freedesktop.impl.portal.ScreenCast` (v5) in `kylver-portal` streams monitor and window frames via `ext-image-copy-capture-v1` (DMA-BUF primary + `memfd` SHM fallback) into PipeWire `SPA_TYPE_OBJECT_Format` streams at 60Hz+ with restore tokens, cursor modes (`Hidden`/`Embedded`/`Metadata`), damage forwarding, and zero compositor stall |
| **Interactive Source Picker** | No monitor/window selection UI for portal requests | Framed 560px Rune modal (`extensions/kylver.portal-picker/`) in `kylver-shell` triggered over session D-Bus (`org.kylver.Shell.PortalPicker`), showing Monitor/Window tabs, fresh downscaled thumbnails, multi-select checkboxes, and `"Remember this selection"` persistence toggle |
| **Screenshot & Color Picker Portal** | Native `CaptureManager` (`capture.rs`) works via `kylverctl`/keybinds, but `org.freedesktop.impl.portal.Screenshot` is unimplemented | `org.freedesktop.impl.portal.Screenshot` (v2) implements `Screenshot` (direct + interactive via `CaptureOverlay`) and `PickColor` returning `(ddd)` sRGB values |
| **PolicyKit1 Auth Agent** | Zero Polkit agent; `pkexec`, GParted, Disks, virt-manager, and privileged systemd actions fail or hang without a prompt | Native `kylver-services::polkit::PolkitAgent` registers `org.freedesktop.PolicyKit1.AuthenticationAgent` on System D-Bus for the active `logind` session, verifies `uid == 0` callers, spawns multi-distro `polkit-agent-helper-1`, zeroizes credentials via `zeroize`, supports LUKS `udisksctl` unlock over stdin, and auto-opens `extensions/kylver.polkit/` |
| **Polkit Luau Capability & Modal** | `ExtensionCapability` and `ServiceDomain` lack `Polkit`; `ServiceSlice` has 16 slices; no `extensions/kylver.polkit/` | `ExtensionCapability::Polkit`, `ServiceDomain::Polkit`, `ServiceSlice::Polkit`, `shell.polkit.*`, `types/kylver-shell.d.luau`, and framed 420px `extensions/kylver.polkit/` modal with vendor/details disclosure, identity cycling, masked input, and `EffectSequencePreset::Shake` error feedback |

---

## Locked Architectural Decisions

1. **Single Well-Known Portal Backend Bus Name in Standalone Layer 4 Binary (`crates/kylver-portal`):**
   - Per the `xdg-desktop-portal` specification, each `.portal` file declares one `DBusName=` hosting all listed `org.freedesktop.impl.portal.*` interfaces at `/org/freedesktop/portal/desktop`.
   - `crates/kylver-portal` (installed to `/usr/bin/kylver-portal`, D-Bus-activated via `org.freedesktop.impl.portal.desktop.kylver.service` and supervised by `xdg-desktop-portal-kylver.service`) owns `org.freedesktop.impl.portal.desktop.kylver` and serves:
     - `org.freedesktop.impl.portal.Settings` (v1)
     - `org.freedesktop.impl.portal.ScreenCast` (v5)
     - `org.freedesktop.impl.portal.Screenshot` (v2)
     - `org.freedesktop.impl.portal.GlobalShortcuts` (v1)
   - `crates/kylver-compositor/src/dbus.rs` retains exclusive ownership of `org.kylver.Compositor` (`/org/kylver/Compositor`) for compositor control and adds a lightweight `GetAppearanceSettings` method + `AppearanceChanged` signal (while retiring the misregistered `org.freedesktop.portal.Settings` frontend interface on `org.kylver.Compositor`).
2. **Strict `org.freedesktop.impl.portal.Settings` Wire Compliance:**
   - The backend interface `org.freedesktop.impl.portal.Settings` (version `1`) differs subtly from the frontend `org.freedesktop.portal.Settings` (version `2`) that `xdg-desktop-portal` exposes to apps:
     - `ReadAll(as namespaces) -> a{sa{sv}}`
     - `Read(s namespace, s key) -> v` — returns the typed value directly inside a **single** D-Bus variant `v` (NOT double-wrapped like legacy frontend `Read` v1!).
     - `SettingChanged(s namespace, s key, v value)` signal emitted only for keys whose value changed.
     - `version` read-only property (`u` = `1`).
   - Supported `org.freedesktop.appearance` keys: `color-scheme` (`u`: `1` = dark, `2` = light), `accent-color` (`(ddd)` clamped sRGB in `[0.0, 1.0]`), and `contrast` (`u`: `0` = no preference, `1` = higher contrast).
3. **Strict `deny.toml` Crate Layering & PipeWire Quarantine:**
   - Add `{ crate = "pipewire", wrappers = ["kylver-portal"] }` and `{ crate = "libspa", wrappers = ["kylver-portal", "pipewire"] }` to `deny.toml` `[bans].deny`.
   - `crates/kylver-portal` is a **Layer 4** binary depending ONLY on Layer 0 (`kylver-protocol` with `client` feature, `kylver-tokens`), standard `wayland-client` + `wayland-protocols` (`ext-image-copy-capture-v1`, `ext-foreign-toplevel-list-v1`, `zwp_linux_dmabuf_v1` — zero `wayland-protocols-wlr` needed!), `zbus`, `tokio`, `pipewire`, `rustix`, `image`, `serde`, `serde_json`, `clap`, `tracing`, `anyhow`.
   - Zero `smithay`, `ash`, `wgpu`, `kylver-gpu`, `kylver-compositor`, `kylver-shell-*`, or `gtk4`/`gdk4` in `kylver-portal`.
4. **Zero-Stall Out-of-Process PipeWire ScreenCast Pipeline:**
   - `kylver-portal` connects to `kylver` as a Wayland client authenticated for screen capture (authorized via Component 05's `wp_security_context_v1` / compositor trust policy for `kylver-portal`) and consumes `ext-image-copy-capture-v1` frames on a dedicated capture thread, feeding a dedicated `pipewire::main_loop::MainLoop` thread.
   - Primary buffer path: **DMA-BUF zero-copy** (`SPA_DATA_DmaBuf`) negotiated via `SPA_FORMAT_VIDEO_modifier` against `ext_image_copy_capture_session_v1::dmabuf_format` constraints, with `SPA_META_VideoDamage` and `SPA_META_Cursor` metadata.
   - Automatic fallback path: **`memfd`-backed `wl_shm` (`SPA_DATA_MemFd`)** when running on `llvmpipe`/headless or when consumer and compositor share no compatible DRM format modifier.
   - Consumer-driven pacing: when a PipeWire stream enters `Paused`/`Unconnected` or drops frames, `kylver-portal` immediately stops requesting `ext_image_copy_capture_frame_v1::capture`, guaranteeing `0%` idle compositor GPU overhead.
5. **Non-Blocking Picker Handshake via Session D-Bus (`org.kylver.Shell.PortalPicker`):**
   - Existing compositor IPC (`crates/kylver-compositor/src/ipc.rs`) enforces a strict `SHELL_REPLY_TIMEOUT = 1500ms`, which is incompatible with a human-driven interactive picker modal.
   - Instead, `kylver-shell` exports `org.kylver.Shell.PortalPicker` at `/org/kylver/Shell/PortalPicker` on session D-Bus via `kylver-services::portal_picker::PortalPickerService` (verifying caller `uid == getuid()` via `DBusProxy::get_connection_unix_user`).
   - `kylver-portal` invokes `PickSources(request_id, app_id, options_json, candidates_json)` asynchronously and calls `CancelPick(request_id)` if the client closes the `org.freedesktop.impl.portal.Request` handle.
   - `kylver-shell` opens `extensions/kylver.portal-picker/` in `LuauModalSurface` via the same deadlock-free reactive `ServiceSlice` auto-modal pattern used by Polkit.
6. **Hardened Native PolicyKit1 Agent (`kylver-services::polkit`) & Secret Zeroization:**
   - Port RuneShell's `crates/runeshell-services/src/polkit.rs` faithfully into `crates/kylver-services/src/polkit.rs`, adding `zeroize = "1.8"` to `[workspace.dependencies]`.
   - Enforce `verify_sender_is_root` (`uid == 0`) on every `BeginAuthentication` and `CancelAuthentication` D-Bus call.
   - Resolve `polkit-agent-helper-1` across Linux distributions (`KYLVER_POLKIT_HELPER` env override → `/usr/lib/polkit-1/polkit-agent-helper-1` → `/usr/libexec/polkit-agent-helper-1` → `/usr/lib/{x86_64,aarch64}-linux-gnu/polkit-1/polkit-agent-helper-1`).
   - Never pass passwords or LUKS passphrases in process `argv`, environment variables, tracing spans, or Luau IPC diagnostics; overwrite all Rust secret buffers via `SecretBytes` (`zeroize::Zeroize`) immediately after writing to child stdin and wipe `state.password = ""` in Luau on every submit, cancel, error, close, and destroy.
   - Preserve `BeginAuthentication`'s `details: HashMap<String, String>` (`polkit.message`, `program`, `command_line`, vendor metadata) on `PolkitPrompt` so `extensions/kylver.polkit/` renders a clean collapsible vendor/details disclosure without cluttering the primary prompt.
7. **Quarantined `unsafe` & Workspace Lints:**
   - `kylver-services::polkit`, `kylver-services::portal_picker`, `kylver-luau`, `kylver-shell-core`, and `kylver-compositor/src/dbus.rs` remain **100% safe Rust** (`unsafe_code = "deny"`).
   - Any FFI `unsafe` required for `pipewire` / `libspa` raw buffer plane pointers or `SPA_TYPE_OBJECT_Format` pod serialization is quarantined strictly inside `crates/kylver-portal/src/pw_stream.rs` with `#[expect(unsafe_code, reason = "...")]`, one unsafe operation per block (`multiple_unsafe_ops_per_block = "deny"`), and explicit `// SAFETY:` proofs.

---

## Parallel Execution Schedule & Dependency DAG

Work packages within the same **Wave** own strictly disjoint modules/crates so they can execute concurrently across git worktrees or agents without merge conflicts.

```mermaid
flowchart TD
    WP060["Wave 0: WP-06-0 Workspace Wiring, deny.toml PipeWire Quarantine, zeroize, kylver-portal Scaffold & Portal Configs"]

    subgraph Wave1["Wave 1 — Core Backends, Native Services & Luau Schema (4 Parallel)"]
        WP061["WP-06-1: Compositor dbus.rs Fix & impl.portal.Settings Backend"]
        WP062["WP-06-2: Wayland ext-image-copy-capture-v1 Client & PipeWire Stream Engine"]
        WP063["WP-06-3: kylver-services PolkitAgent (zeroize + LUKS) & PortalPickerService"]
        WP064["WP-06-4: kylver-luau Polkit/Portal Capabilities, HostBridge & types/kylver-shell.d.luau"]
    end

    subgraph Wave2["Wave 2 — Portal D-Bus Interfaces & Shell Runtime Wiring (2 Parallel)"]
        WP065["WP-06-5: ScreenCast v5, Screenshot v2, GlobalShortcuts v1 & Restore Tokens"]
        WP066["WP-06-6: RealHostBridge Wiring & Auto-Modal Lifecycles in kylver-shell-core/kylver-shell"]
    end

    subgraph Wave3["Wave 3 — Bundled RuneShell-Style Luau Modals (2 Parallel)"]
        WP067["WP-06-7: extensions/kylver.polkit/ Framed 420px Auth & LUKS Modal"]
        WP068["WP-06-8: extensions/kylver.portal-picker/ Framed 560px ScreenCast Source Picker Modal"]
    end

    WP069["Wave 4: WP-06-9 End-to-End Integration Suite, Session Target Wiring & Full mise run check"]

    WP060 --> WP061
    WP060 --> WP062
    WP060 --> WP063
    WP060 --> WP064

    WP061 --> WP065
    WP062 --> WP065
    WP063 --> WP066
    WP064 --> WP066

    WP064 --> WP067
    WP066 --> WP067
    WP064 --> WP068
    WP066 --> WP068

    WP065 --> WP069
    WP066 --> WP069
    WP067 --> WP069
    WP068 --> WP069
```

### Workstream Summary

| Workstream | Focus Area | Work Packages |
| --- | --- | --- |
| **WS-Portal Config & Settings** | Crate scaffold, `kylver.portal`, `kylver-portals.conf`, D-Bus/systemd activation, `dbus.rs` bugfix, `impl.portal.Settings` | `WP-06-0` → `WP-06-1` → `WP-06-9` |
| **WS-PipeWire ScreenCast & Capture** | `ext-image-copy-capture-v1` DMA-BUF/SHM capture client, PipeWire `SPA` stream worker, `ScreenCast`/`Screenshot`/`GlobalShortcuts`, restore tokens | `WP-06-0` → `WP-06-2` → `WP-06-5` → `WP-06-9` |
| **WS-Polkit & Picker Services** | Native `PolicyKit1` System D-Bus agent (`zeroize`, multi-distro helper, LUKS unlock), `org.kylver.Shell.PortalPicker` service, `ServiceHub` slices | `WP-06-0` → `WP-06-3` → `WP-06-6` → `WP-06-9` |
| **WS-Luau Bridge & Modals** | `Polkit`/`Portal` capabilities, `shell.polkit.*`/`shell.portal.*`, `types/kylver-shell.d.luau`, `kylver.polkit` & `kylver.portal-picker` modals | `WP-06-0` → `WP-06-4` → `WP-06-6` → (`WP-06-7` ∥ `WP-06-8`) → `WP-06-9` |

---

## Detailed Work Packages (Waves 0–4)

### Wave 0 — Workspace Foundations & Portal Configuration (Sequential Gate)

#### `WP-06-0`: Workspace Wiring, `deny.toml` PipeWire Quarantine, `zeroize`, `kylver-portal` Scaffold & XDG Portal Configs
- **Owns:** `Cargo.toml`, `Cargo.lock`, `deny.toml`, `crates/kylver-portal/Cargo.toml`, `crates/kylver-portal/src/main.rs`, `data/kylver.portal`, `data/kylver-portals.conf`, `data/org.freedesktop.impl.portal.desktop.kylver.service`, `systemd/xdg-desktop-portal-kylver.service`, `mise.toml`
- **Depends on:** None (aligns with Component 01's `XDG_CURRENT_DESKTOP=kylver` activation-environment export)
- **Reference sources:** `Cargo.toml`, `deny.toml`, `data/kylver.desktop`, `systemd/kylver.service`, `systemd/kylver-shell.service`, `mise.toml`
- **Tasks:**
  1. **Workspace dependencies & crate membership (`Cargo.toml`, `deny.toml`):**
     - Add `"crates/kylver-portal"` to Layer 4 in `[workspace].members`.
     - Add `zeroize = "1.8"` and `pipewire = "0.8"` (or latest `crates.io` release compatible with Ubuntu/Arch `libpipewire-0.3` and allowed MIT license in `deny.toml`) to `[workspace.dependencies]`.
     - Add explicit bans in `deny.toml` `[bans].deny`:
       - `{ crate = "pipewire", wrappers = ["kylver-portal"] }`
       - `{ crate = "libspa", wrappers = ["kylver-portal", "pipewire"] }`
       confirming `kylver`, `kylver-compositor`, `kylver-gpu`, `kylver-shell`, `kylver-services`, `kylver-settings`, and `kylverctl` never depend on PipeWire.
  2. **Scaffold `crates/kylver-portal`:**
     - `Cargo.toml` inheriting workspace metadata/lints (`unsafe_code = "deny"`, `allow_attributes = "deny"`), depending on `anyhow`, `clap`, `image`, `kylver-protocol = { workspace = true, features = ["client"] }`, `kylver-tokens`, `pipewire`, `rustix`, `serde`, `serde_json`, `thiserror`, `tokio`, `tracing`, `tracing-subscriber`, `wayland-client`, `wayland-protocols`, `zbus`.
     - `src/main.rs` CLI entrypoint supporting `--replace` (passes `RequestNameFlags::ReplaceExisting` for developer restarts), `--offline` (test mode skipping host PipeWire/Wayland), and `--verbose`, setting up tracing, connecting to session D-Bus, claiming `org.freedesktop.impl.portal.desktop.kylver`, and exiting cleanly on `SIGTERM`/`SIGINT` or bus disconnect.
  3. **Author XDG Desktop Portal configuration & activation files:**
     - `data/kylver.portal` (installed to `/usr/share/xdg-desktop-portal/portals/kylver.portal`):
       ```ini
       [portal]
       DBusName=org.freedesktop.impl.portal.desktop.kylver
       Interfaces=org.freedesktop.impl.portal.Settings;org.freedesktop.impl.portal.ScreenCast;org.freedesktop.impl.portal.Screenshot;org.freedesktop.impl.portal.GlobalShortcuts;
       UseIn=kylver;
       ```
     - `data/kylver-portals.conf` (installed to `/usr/share/xdg-desktop-portal/kylver-portals.conf`):
       ```ini
       [preferred]
       default=gtk
       org.freedesktop.impl.portal.Settings=kylver
       org.freedesktop.impl.portal.ScreenCast=kylver
       org.freedesktop.impl.portal.Screenshot=kylver
       org.freedesktop.impl.portal.GlobalShortcuts=kylver
       org.freedesktop.impl.portal.FileChooser=gtk
       org.freedesktop.impl.portal.OpenURI=gtk
       org.freedesktop.impl.portal.Access=gtk
       org.freedesktop.impl.portal.Background=gtk
       org.freedesktop.impl.portal.Notification=gtk
       ```
     - `data/org.freedesktop.impl.portal.desktop.kylver.service` (installed to `/usr/share/dbus-1/services/org.freedesktop.impl.portal.desktop.kylver.service`):
       ```ini
       [D-Bus Service]
       Name=org.freedesktop.impl.portal.desktop.kylver
       Exec=/usr/bin/kylver-portal
       SystemdService=xdg-desktop-portal-kylver.service
       ```
     - `systemd/xdg-desktop-portal-kylver.service` (installed to `/usr/lib/systemd/user/xdg-desktop-portal-kylver.service`):
       ```ini
       [Unit]
       Description=Kylver XDG Desktop Portal Backend
       Documentation=https://github.com/wmfeht/kylver-de
       PartOf=graphical-session.target
       After=graphical-session.target kylver.service pipewire.service
       ConditionEnvironment=WAYLAND_DISPLAY

       [Service]
       Type=dbus
       BusName=org.freedesktop.impl.portal.desktop.kylver
       ExecStart=/usr/bin/kylver-portal
       Restart=on-failure
       RestartSec=1
       Slice=session.slice
       ```
  4. **Update `mise.toml`:** Add `-p kylver-portal` to `build`, `build:debug`, and `build:release` tasks and include `kylver_portal=info` in `RUST_LOG`.
- **Done criteria:** `cargo check --workspace --all-targets --all-features` and `mise run deny` pass cleanly; `kylver-portal --help` runs; all four portal config/activation files are syntactically valid INI.

---

### Wave 1 — Core Backends, Native Services & Luau Schema (4 Parallel Workstreams)

#### `WP-06-1`: Compositor `dbus.rs` Portal Bugfix & Standards-Compliant `org.freedesktop.impl.portal.Settings` Backend
- **Owns:** `crates/kylver-compositor/src/dbus.rs`, `crates/kylver-portal/src/settings.rs`
- **Depends on:** `WP-06-0`
- **Reference sources:** `crates/kylver-compositor/src/dbus.rs` (`PortalSettings`, `portal_settings_from_tokens`, `namespace_matches_any`, `CompositorDbusInterface`, `DbusBridge`), `crates/kylver-tokens/src/tokens.rs`
- **Tasks:**
  1. **Fix `crates/kylver-compositor/src/dbus.rs`:**
     - Remove the broken `org.freedesktop.portal.Settings` export from `org.kylver.Compositor` at `/org/freedesktop/portal/desktop` (`PORTAL_SETTINGS_INTERFACE_NAME` / `PortalSettingsInterface`).
     - Keep `org.kylver.Compositor` at `/org/kylver/Compositor` clean and extend `CompositorDbusInterface` with:
       - `GetAppearanceSettings() -> (u color_scheme, (ddd) accent_color, u contrast)` returning live values derived from `portal_settings_from_tokens(&tokens)`.
       - `#[zbus(signal, name = "AppearanceChanged")] async fn appearance_changed(emitter, color_scheme: u32, accent_color: (f64, f64, f64), contrast: u32)` emitted whenever `DbusBridge::poll` observes a `theme_store.revision()` change with a non-empty `PortalSettings::diff`.
     - Retain and update all existing unit tests for `PortalSettings`, `portal_settings_from_tokens`, `DbusBridge::poll`, and `CompositorDbusInterface`.
  2. **Implement `org.freedesktop.impl.portal.Settings` in `crates/kylver-portal/src/settings.rs`:**
     - Export `#[zbus::interface(name = "org.freedesktop.impl.portal.Settings")]` on `/org/freedesktop/portal/desktop` under `org.freedesktop.impl.portal.desktop.kylver`:
       - `ReadAll(namespaces: Vec<String>) -> HashMap<String, HashMap<String, OwnedValue>>` with full XDG glob semantics (`""`, empty slice, exact match, `"prefix.*"`).
       - `Read(namespace: String, key: String) -> Result<OwnedValue, PortalSettingsError>` returning the **unwrapped single variant `v`** required by `org.freedesktop.impl.portal.Settings` v1 (`u` for `color-scheme`/`contrast`, `(ddd)` for `accent-color`), or `org.freedesktop.portal.Error.NotFound` for unknown keys.
       - `#[zbus(property, name = "version")] fn version(&self) -> u32 { 1 }`.
       - `#[zbus(signal, name = "SettingChanged")] async fn setting_changed(emitter, namespace: &str, key: &str, value: Value<'_>)`.
     - **Live theme sync & resilience:**
       - On startup, query `org.kylver.Compositor.GetAppearanceSettings()` over session D-Bus and subscribe to `AppearanceChanged` signals (plus `NameOwnerChanged` for `org.kylver.Compositor` so compositor restarts automatically re-sync).
       - If `org.kylver.Compositor` is momentarily unavailable during early boot, seed initial `PortalSettings` from `kylver_tokens::ThemeStore::load_default()` so apps launching early never get stale or missing appearance settings.
     - Derive `contrast`: `1` (higher contrast) when active theme tokens explicitly set a high-contrast preset/flag (or future `tokens.high_contrast`), otherwise `0`.
- **Done criteria:** Unit tests verify `ReadAll` globbing, single-variant `Read` encoding (explicitly asserting no double-wrapped variant), `SettingChanged` diff emission, and offline `ThemeStore` fallback; `dbus.rs` no longer exports `org.freedesktop.portal.Settings` on `org.kylver.Compositor`.

#### `WP-06-2`: `kylver-portal` Wayland Capture Client (`ext-image-copy-capture-v1`) & PipeWire Video Stream Engine
- **Owns:** `crates/kylver-portal/src/wayland_capture.rs`, `crates/kylver-portal/src/pw_stream.rs`, `crates/kylver-portal/src/dmabuf_pool.rs`
- **Depends on:** `WP-06-0` (consumes Component 03 multi-output `wl_output` registry & Component 05 `ext-image-copy-capture-v1` / `ext-foreign-toplevel-list-v1` / `wp_security_context_v1` at runtime)
- **Reference sources:** `crates/kylver-compositor/src/capture.rs`, `crates/kylver-gpu/src/capture_readback.rs`, `docs/plans/login-shell/README.md` (C03 & C05 contracts)
- **Tasks:**
  1. **Wayland Capture Client (`wayland_capture.rs`):**
     - Connect to `WAYLAND_DISPLAY` on a dedicated `kylver-pw-wl` worker thread using `wayland-client` + `wayland-protocols` (`ext_image_copy_capture_v1`, `ext_output_image_capture_source_manager_v1`, `ext_foreign_toplevel_image_capture_source_manager_v1`, `ext_foreign_toplevel_list_v1`, `wl_output`, `wl_shm`, `zwp_linux_dmabuf_v1`).
     - Maintain live catalogs of:
       - Connected outputs (`connector_name`, `description`, logical `x, y, width, height`, physical mode, scale, refresh mHz, `wl_output` proxy).
       - Open toplevel windows (`identifier`, `app_id`, `title`, `ext_foreign_toplevel_handle_v1` proxy).
     - Support **one-shot snapshot capture** (used for both `Screenshot` portal and downscaled `320×180` source-picker thumbnails) and **continuous session capture** (`ext_image_copy_capture_session_v1` with `Options::PaintCursors` when `cursor_mode == Embedded`, or separate `ext_image_copy_capture_cursor_session_v1` when `cursor_mode == Metadata`).
     - Handle `ext_image_copy_capture_session_v1::{buffer_size, shm_format, dmabuf_device, dmabuf_format, done, stopped}` events cleanly, signalling format renegotiation on resize and stream termination if a shared window closes or a monitor unplugs.
  2. **DMA-BUF & `memfd` Buffer Pool (`dmabuf_pool.rs`):**
     - Implement a 3-slot reusable buffer pool per stream:
       - **DMA-BUF path:** Allocate `DRM_FORMAT_XRGB8888` / `ARGB8888` / `XBGR8888` / `ABGR8888` DMA-BUFs matching the negotiated `(fourcc, modifier)` on the `dmabuf_device` render node (`/dev/dri/renderD*` via `gbm` or DRM dumb/render allocation), import as `wl_buffer` via `zwp_linux_dmabuf_v1`, and share the prime FD directly into PipeWire `SPA_DATA_DmaBuf`.
       - **SHM fallback path:** Create `memfd_create` (`rustix::fs::memfd_create`) pools exported both as `wl_shm_pool`/`wl_buffer` to the compositor and as `SPA_DATA_MemFd` to PipeWire — zero extra memcpy between Wayland capture and PipeWire delivery!
  3. **PipeWire Stream Engine (`pw_stream.rs`, tightly quarantined `#[expect(unsafe_code)]`):**
     - Run a dedicated `pw-screencast` OS thread hosting `pipewire::main_loop::MainLoop`, `Context`, and `Core`, receiving typed control commands (`CreateStream`, `UpdateParams`, `DestroyStream`, `Shutdown`) over `pipewire::channel::channel`.
     - For each active stream, create a `pw_stream` with properties:
       - `media.type = "Video"`, `media.category = "Capture"`, `media.role = "Screen"`
       - `node.name = "kylver-screencast-<session>-<idx>"`
       - `node.description = "Kylver ScreenCast (<target_label>)"`
     - Build `SPA_TYPE_OBJECT_Format` parameter pods advertising:
       1. Preferred DMA-BUF format pod with `SPA_FORMAT_VIDEO_modifier` enum + `SPA_POD_PROP_FLAG_DONT_FIXATE` (falling back gracefully when modifier negotiation yields `DRM_FORMAT_MOD_INVALID`).
       2. `SPA_DATA_MemFd` SHM format pod (`BGRx`, `BGRA`, `RGBA`) with `size = (w, h)` and `framerate = 0/1 .. max_refresh/1`.
     - On `param_changed(SPA_PARAM_Format)`: parse negotiated format + modifier, update `SPA_PARAM_Buffers` (`blocks`, `size`, `stride`, `align = 16`, `dataType = DmaBuf | MemFd`) and `SPA_PARAM_Meta` (`SPA_META_Header`, `SPA_META_VideoDamage` up to 16 rects, `SPA_META_Cursor` when `cursor_mode == Metadata`).
     - On `state_changed`:
       - Emit assigned `node_id: u32` once `StreamState::Paused` is reached (unblocking `ScreenCast.Start`).
       - Start/pause `ext-image-copy-capture-v1` frame requests strictly on `StreamState::Streaming` vs `Paused`/`Unconnected`/`Error`.
     - On captured frame ready: dequeue a PipeWire buffer (`pw_stream_dequeue_buffer`), populate `spa_buffer` plane FD/offset/stride, `SPA_META_Header` monotonic `pts`, `SPA_META_VideoDamage` rects, and optional `SPA_META_Cursor` bitmap/hotspot/position, and call `pw_stream_queue_buffer`.
- **Done criteria:** Pure unit tests verify FourCC↔`SPA_VIDEO_FORMAT` mapping, modifier intersection, damage-rect clamping, `memfd` SHM pool lifecycle, and state machine transitions (`Created → Paused(node_id) → Streaming → Paused → Destroyed`) without requiring a live PipeWire daemon; `cargo clippy` passes with zero `multiple_unsafe_ops_per_block` or `undocumented_unsafe_blocks` warnings.

#### `WP-06-3`: Native PolicyKit1 Authentication Agent (`kylver-services::polkit`) & `PortalPickerService`
- **Owns:** `crates/kylver-services/Cargo.toml`, `crates/kylver-services/src/polkit.rs`, `crates/kylver-services/src/portal_picker.rs`, `crates/kylver-services/src/lib.rs`
- **Depends on:** `WP-06-0`
- **Reference sources:** RuneShell `crates/runeshell-services/src/polkit.rs` (lines 1–1731), `crates/kylver-services/src/lib.rs` (`ServiceSlice`, `SliceRevisions`, `ShellSnapshot`, `ServiceHub`, `ServiceHub::start_session_services`)
- **Tasks:**
  1. **Add `zeroize.workspace = true` to `crates/kylver-services/Cargo.toml`.**
  2. **Implement `crates/kylver-services/src/polkit.rs` (100% safe Rust, ported & enhanced from RuneShell):**
     - Constants: `POLKIT_BUS_NAME`, `POLKIT_AUTHORITY_PATH`, `POLKIT_AUTHORITY_INTERFACE`, `POLKIT_AGENT_PATH`, `POLKIT_AGENT_INTERFACE`, `DEFAULT_UDISKSCTL_PROGRAM = "udisksctl"`.
     - **Multi-distro helper discovery (`resolve_polkit_helper_path()`):**
       1. `KYLVER_POLKIT_HELPER` env var (validated absolute path, non-empty).
       2. `/usr/lib/polkit-1/polkit-agent-helper-1` (Arch, Debian/Ubuntu, openSUSE).
       3. `/usr/libexec/polkit-agent-helper-1` (Fedora, RHEL, NixOS, Gentoo).
       4. `/usr/lib/x86_64-linux-gnu/polkit-1/polkit-agent-helper-1` and `/usr/lib/aarch64-linux-gnu/polkit-1/polkit-agent-helper-1` (Debian multiarch).
       5. Fallback default `/usr/lib/polkit-1/polkit-agent-helper-1` (overridable via `PolkitHelperConfig` for deterministic mock-script tests).
     - Types: `PolkitDbusError` (`org.freedesktop.PolicyKit1.Error.{Cancelled,Failed}`), `PolkitPromptKind` (`Polkit` | `DriveUnlock { device, label }`), `PolkitIdentity`, `PolkitPromptStatus` (`AwaitingInput` | `Authenticating` | `Error(String)`), `PolkitPrompt` (extending RuneShell's struct with `details: BTreeMap<String, String>` preserving `polkit.message`, `program`, `command_line`, vendor metadata from `BeginAuthentication`), `PolkitSnapshot`, `HelperLine`, `SubmitOutcome`, `SecretBytes` (with `zeroize::Zeroize` on `zeroize_now()` and `Drop`).
     - Validation helpers: `validate_block_device_path` (strict `/dev/...`, no `-` prefix, no traversal/whitespace/control chars), `validate_polkit_cookie`, `validate_polkit_username`, `parse_username_from_passwd`, `parse_polkit_identities`, `parse_helper_line`.
     - System D-Bus agent (`PolkitDbusInterface` implementing `org.freedesktop.PolicyKit1.AuthenticationAgent`):
       - `verify_sender_is_root` (`uid == 0` via `DBusProxy::get_connection_unix_user`) on both `BeginAuthentication` and `CancelAuthentication`.
       - `resolve_session_id`: reads `XDG_SESSION_ID` or calls `org.freedesktop.login1.Manager.GetSessionByPID(pid)` → `Session.Id`.
       - `register(&self, rt)` / `unregister(&self)` + automatic `UnregisterAuthenticationAgent` and `cancel_all()` on `Drop`.
       - `submit(&self, cookie, username, password)`: spawns `polkit-agent-helper-1 <username>` (or `udisksctl unlock --no-user-interaction --block-device=<dev> --key-file /dev/stdin` for `DriveUnlock`), pipes credentials strictly over stdin, zeroizes `SecretBytes` immediately before awaiting helper exit, supports live cancellation via `oneshot` + `kill_on_drop(true)` + `child.start_kill()`, retains prompt in `PolkitPromptStatus::Error(msg)` on failure for retry, and resolves `BeginAuthentication` reply on success/cancel.
       - Queue priority: Polkit requests insert ahead of queued `DriveUnlock` prompts (`action_id = "org.kylver.drive-unlock"`), duplicate `DriveUnlock` requests for the same device deduplicate cleanly.
       - Offline constructors: `PolkitAgent::offline()` and `PolkitAgent::offline_with_helpers(config)` + `enqueue_test_prompt(...)`.
  3. **Implement `crates/kylver-services/src/portal_picker.rs` (100% safe Rust):**
     - Exports `org.kylver.Shell.PortalPicker` at `/org/kylver/Shell/PortalPicker` on Session D-Bus (`verify_sender_is_self_uid` checking `caller_uid == rustix::process::getuid().as_raw()`).
     - Methods:
       - `PickSources(request_id: String, app_id: String, options_json: String, candidates_json: String) -> Result<(bool, String, bool), PortalPickerDbusError>` (awaits a `oneshot` resolved when the user clicks Share/Cancel in `kylver.portal-picker`, or cancelled via `CancelPick`).
       - `CancelPick(request_id: String) -> Result<(), PortalPickerDbusError>`.
     - Types: `PortalSourceKind` (`Monitor` | `Window`), `PortalCandidate` (`id`, `kind`, `title`, `subtitle`, `app_id`, `width`, `height`, `thumbnail_path`), `PortalPickerRequest` (`request_id`, `app_id`, `allow_monitors`, `allow_windows`, `multiple`, `allow_persist`, `cursor_mode`, `candidates`), `PortalPickerSnapshot` (`active: Option<PortalPickerRequest>`, `queue_len: usize`).
     - Methods: `PortalPickerService::offline()`, `start(&self, rt, running, on_change)`, `snapshot()`, `confirm(request_id, selected_ids, persist)`, `cancel(request_id)`, `enqueue_test_request(...)`, `stop()`.
  4. **Wire into `crates/kylver-services/src/lib.rs`:**
     - Add `ServiceSlice::Polkit` and `ServiceSlice::PortalPicker` (update `ServiceSlice::ALL` from 16 to 18, `SliceRevisions::{polkit, portal_picker}`, `ShellSnapshot::{polkit, portal_picker}`, `ServiceHubInner`, `ServiceHub::{polkit, portal_picker}`).
     - In `ServiceHub::start_session_services()`:
       - Subscribe to `polkit` and `portal_picker` snapshots and push into `ServiceSlice::Polkit` / `ServiceSlice::PortalPicker`.
       - Spawn bounded retry task (e.g. up to 5 attempts with 1s→2s→4s backoff) calling `polkit.register(&rt)` so early session startup before `polkitd` is ready still succeeds without blocking `kylver-shell`.
       - Start `portal_picker` D-Bus export on the session bus.
     - In `ServiceHubInner::stop()`: call `self.polkit.cancel_all()` and `self.portal_picker.stop()`.
- **Done criteria:** Comprehensive offline unit tests in `crates/kylver-services/src/polkit.rs` (helper protocol parsing, `SecretBytes` zeroization, retry → success → cancel flow with mock shell helper, in-flight helper kill on cancel, `udisksctl` stdin-only assertion + zero secret in argv, malformed `/dev/` rejection, multi-distro helper resolution) and `portal_picker.rs` (queueing, confirm, cancel, drop-on-shutdown) all pass under `mise run test`.

#### `WP-06-4`: Luau Capability Schema, `HostBridge` Domains & Type Definitions (`Polkit` + `Portal`)
- **Owns:** `crates/kylver-luau/src/ext_manifest.rs`, `crates/kylver-luau/src/host_bridge.rs`, `crates/kylver-luau/src/ext_api.rs`, `crates/kylver-luau/src/lib.rs`, `types/kylver-shell.d.luau`
- **Depends on:** `WP-06-0`
- **Reference sources:** RuneShell `crates/runeshell-luau/src/{manifest.rs,api.rs,host_bridge.rs}`, `crates/kylver-luau/src/{ext_manifest.rs,host_bridge.rs,ext_api.rs}`, `types/kylver-shell.d.luau`
- **Tasks:**
  1. **`crates/kylver-luau/src/ext_manifest.rs`:**
     - Add `ExtensionCapability::Polkit` (`#[serde(rename = "polkit", alias = "Polkit")]` → `"polkit"`).
     - Add `ExtensionCapability::Portal` (`#[serde(rename = "portal", alias = "Portal")]` → `"portal"`).
  2. **`crates/kylver-luau/src/host_bridge.rs`:**
     - Add `ServiceDomain::Polkit` (`required_capability() => ExtensionCapability::Polkit`) and `ServiceDomain::Portal` (`required_capability() => ExtensionCapability::Portal`).
     - Add default convenience methods `HostBridge::polkit_call(...)` and `HostBridge::portal_call(...)` delegating to `self.service_call(...)`.
  3. **`crates/kylver-luau/src/ext_api.rs`:**
     - Add `matches_ns("polkit") => Some(ExtensionCapability::Polkit)` and `matches_ns("portal") => Some(ExtensionCapability::Portal)` to `required_capability_for_topic`.
     - Register `shell.polkit` via `build_polkit_table` exposing:
       `snapshot`, `state`, `status`, `active`, `queue`, `respond`, `submit`, `cancel`, `select_identity`, `unlock_drive`, `on_change` (topic `"polkit.changed"`).
       *(Supporting both `snapshot`/`respond` and RuneShell's `state`/`status`/`active`/`submit` keeps full parity with `extensions/runeshell.polkit` and Kylver naming conventions.)*
     - Register `shell.portal` via `build_portal_table` exposing:
       `snapshot`, `active`, `confirm`, `cancel`, `on_change` (topic `"portal.changed"`).
     - Wire `ServiceDomain::Polkit` → `ctx.host.polkit_call(...)` and `ServiceDomain::Portal` → `ctx.host.portal_call(...)` in `call_service_domain`.
  4. **`types/kylver-shell.d.luau`:**
     - Declare strict Luau types: `PolkitIdentity`, `PolkitPromptKind`, `PolkitPromptStatus`, `PolkitPrompt`, `PolkitSnapshot`, `PolkitSubmitOutcome`, `ShellPolkitModule`.
     - Declare strict Luau types: `PortalSourceKind`, `PortalCandidate`, `PortalPickerRequest`, `PortalPickerSnapshot`, `ShellPortalModule`.
     - Add `polkit: ShellPolkitModule` and `portal: ShellPortalModule` fields to `ShellModule`.
- **Done criteria:** Unit tests in `crates/kylver-luau` verify manifest parsing for `"polkit"` and `"portal"`, capability denial when an extension omits `capabilities = ["polkit"]` or `["portal"]`, topic gating for `"polkit.changed"` / `"portal.changed"`, and `HostBridge` dispatch for every `shell.polkit.*` and `shell.portal.*` method.

---

### Wave 2 — Portal D-Bus Interfaces & Shell Runtime Wiring (2 Parallel Workstreams)

#### `WP-06-5`: `ScreenCast` v5, `Screenshot` v2, `GlobalShortcuts` v1 D-Bus Backends & Restore Token Store
- **Owns:** `crates/kylver-portal/src/request.rs`, `crates/kylver-portal/src/restore_tokens.rs`, `crates/kylver-portal/src/picker_client.rs`, `crates/kylver-portal/src/screencast.rs`, `crates/kylver-portal/src/screenshot.rs`, `crates/kylver-portal/src/global_shortcuts.rs`
- **Depends on:** `WP-06-1`, `WP-06-2`
- **Reference sources:** XDG Desktop Portal `org.freedesktop.impl.portal.{Request,Session,ScreenCast,Screenshot,GlobalShortcuts}` specs, `crates/kylver-protocol/src/ipc.rs` (`CaptureAction`, `ControlRequest`)
- **Tasks:**
  1. **`Request` & `Session` Lifecycle Helpers (`request.rs`):**
     - Implement `org.freedesktop.impl.portal.Request` (`Close()`) exported transiently at the caller-provided `handle: ObjectPath` for the duration of every interactive method call (`Start`, `Screenshot`, `PickColor`, `BindShortcuts`), holding a `tokio_util::sync::CancellationToken` / `oneshot` that aborts in-flight picker or capture operations and returns portal response code `1` (cancelled).
     - Implement `org.freedesktop.impl.portal.Session` (`Close()` + `Closed(a{sv})` signal) exported at `session_handle: ObjectPath` and removed deterministically on `Close()`, client bus disconnect, or target window/output destruction.
  2. **Restore Token Persistence (`restore_tokens.rs`):**
     - Store persistent ScreenCast grants in `$XDG_STATE_HOME/kylver/portal-restore-tokens.json` (atomic temp-file + `0o600` chmod + rename, schema versioned, bounded to 128 entries with LRU eviction).
     - Key entries by `(app_id, token_uuid)` → `{ target_kind, connector_name_or_app_id, window_title_hint, cursor_mode, persist_mode, updated_unix_ms }`.
     - Validate `persist_mode`: `0` = never save; `1` = keep in memory for `kylver-portal` lifetime; `2` = persist to disk until revoked.
     - Automatically revoke and drop expired or mismatched `(app_id, token)` entries (one app can never redeem another app's restore token).
  3. **Shell Picker D-Bus Client (`picker_client.rs`):**
     - Typed `zbus::Proxy` calling `org.kylver.Shell.PortalPicker` (`/org/kylver/Shell/PortalPicker`): `PickSources(request_id, app_id, options_json, candidates_json)` and `CancelPick(request_id)`.
     - Capture fresh downscaled `320×180` PNG thumbnails for candidate outputs and windows into `$XDG_RUNTIME_DIR/kylver-portal-thumbs/<request_id>/` (`0o700` dir) with a 250ms total budget (proceeding gracefully with icon/placeholder fallback for any thumbnail that times out) and delete the request's thumbnail directory via RAII guard as soon as `PickSources` settles or cancels.
  4. **`org.freedesktop.impl.portal.ScreenCast` v5 (`screencast.rs`):**
     - Properties: `AvailableSourceTypes = 3` (`1` Monitor | `2` Window), `AvailableCursorModes = 7` (`1` Hidden | `2` Embedded | `4` Metadata), `version = 5`.
     - `CreateSession(handle, session_handle, app_id, options) -> (u, a{sv})`: registers `Session` object and initializes idle `ScreenCastSessionState`.
     - `SelectSources(handle, session_handle, app_id, options) -> (u, a{sv})`: validates `types`, `multiple`, `cursor_mode`, `restore_token`, `persist_mode`, transitions session `Created → SourcesSelected`.
     - `Start(handle, session_handle, app_id, parent_window, options) -> (u, a{sv})`:
       - Attempts restore-token auto-match if `restore_token` was supplied and target still exists.
       - Otherwise calls `picker_client.pick_sources(...)` raced against `Request.Close()`.
       - Spawns PipeWire stream(s) via `pw_stream` (`WP-06-2`), awaits `node_id` assignment (bounded 5s timeout), optionally issues/updates `restore_token`, and returns `(0, { "streams": Vec<(u32, HashMap<String, OwnedValue>)>, "restore_token": ... })` with each stream dict containing `id`, `position: (i32, i32)`, `size: (i32, i32)`, `source_type: u32`, and `mapping_id: String`.
  5. **`org.freedesktop.impl.portal.Screenshot` v2 (`screenshot.rs`):**
     - `Screenshot(handle, app_id, parent_window, options) -> (u, a{sv})`:
       - When `interactive == false`: grabs full focused output via `wayland_capture` one-shot snapshot, writes PNG atomically to `$XDG_CACHE_HOME/kylver/portal-screenshots/screenshot-<ts>.png` (`0o600`), returns `(0, { "uri": "file://..." })`.
       - When `interactive == true`: invokes `kylver` capture overlay (`ControlRequest::Capture { action: CaptureAction::Overlay { mode: Some(Screenshot) } }` or picker capture mode) and waits for the resulting saved PNG path or cancellation.
     - `PickColor(handle, app_id, parent_window, options) -> (u, a{sv})`:
       - Activates interactive color pick (crosshair click via shell/compositor), samples 1×1 pixel from the composited output, converts 8-bit sRGB to normalized `(f64, f64, f64)` in `[0.0, 1.0]`, and returns `(0, { "color": (r, g, b) })`.
  6. **`org.freedesktop.impl.portal.GlobalShortcuts` v1 (`global_shortcuts.rs`):**
     - Implements `CreateSession`, `ListShortcuts`, `BindShortcuts` (v1) with `Activated` / `Deactivated` / `ShortcutsChanged` signals, validating shortcut descriptors and bridging bound app shortcut IDs cleanly with `kylver` compositor IPC (`kylver-protocol`) so apps declaring portal global shortcuts (OBS push-to-talk, Discord mute) initialize cleanly without portal startup errors.
- **Done criteria:** Unit tests cover `ScreenCast` state transitions (`CreateSession → SelectSources → Start → Close`), restore-token app-isolation & atomic persistence, `Request.Close()` cancellation returning response code `1`, `Screenshot` URI formatting & PNG write, `PickColor` RGB normalization, and `GlobalShortcuts` session lifecycle.

#### `WP-06-6`: `RealHostBridge` Wiring & Auto-Modal Lifecycles in `kylver-shell-core` / `kylver-shell`
- **Owns:** `crates/kylver-shell-core/src/luau_host.rs`, `crates/kylver-shell-core/src/host.rs`, `crates/kylver-shell/src/main.rs`
- **Depends on:** `WP-06-3`, `WP-06-4`
- **Reference sources:** RuneShell `crates/runeshell-core/src/{host.rs,luau_host.rs}` (`attach_polkit_auto_modal`, `query_polkit`), `crates/kylver-shell-core/src/{luau_host.rs,host.rs}`, `crates/kylver-shell/src/main.rs`
- **Tasks:**
  1. **Wire `ServiceDomain::Polkit` and `ServiceDomain::Portal` in `crates/kylver-shell-core/src/luau_host.rs`:**
     - Update `slice_to_domain`, `service_event_topic` (`ServiceSlice::Polkit => "polkit.changed"`, `ServiceSlice::PortalPicker => "portal.changed"`), and `snapshot_domain_to_json`.
     - Implement `RealHostBridge::handle_polkit_call(&self, method, mut params)`:
       - `"snapshot" | "state" | "status"` → `serialize_json(&self.hub.polkit().snapshot())`.
       - `"active"` → `serialize_json(&self.hub.polkit().snapshot().active)`.
       - `"queue"` → `serialize_json(&self.hub.polkit().snapshot().queue)`.
       - `"select_identity"` → parses `(cookie?, username)` (defaulting `cookie` to active prompt), calls `self.hub.polkit().select_identity(&cookie, &username)`.
       - `"submit" | "respond"` → extracts `(cookie, username?, password)` while **immediately zeroizing** the extracted password string inside `params` (via `zeroize::Zeroize` on the moved `String` after converting to `SecretBytes` or taking ownership directly without cloning into debug/log buffers), executes `self.try_block_on(self.hub.polkit().submit(&cookie, &username, password))`, and returns structured JSON `{ "ok": bool, "outcome": "succeeded" | "failed" | "cancelled", "error": ... }`.
       - `"cancel"` → cancels explicit or active cookie via `self.hub.polkit().cancel(cookie)`.
       - `"unlock_drive"` → calls `self.hub.polkit().unlock_drive(device, label)` and returns the generated cookie string.
     - Implement `RealHostBridge::handle_portal_call(&self, method, params)`:
       - `"snapshot" | "state" | "status"` → `serialize_json(&self.hub.portal_picker().snapshot())`.
       - `"active"` → `serialize_json(&self.hub.portal_picker().snapshot().active)`.
       - `"confirm"` → parses `(request_id, selected_ids: Vec<String>, persist: bool)`, calls `self.hub.portal_picker().confirm(...)`.
       - `"cancel"` → parses `request_id?`, calls `self.hub.portal_picker().cancel(...)`.
  2. **Install Deadlock-Free Auto-Modal Subscribers in `crates/kylver-shell-core/src/host.rs` & `crates/kylver-shell/src/main.rs`:**
     - Add `ShellHost::attach_polkit_auto_modal(&self)` (porting RuneShell's exact `try_lock()` + `hub.spawn_blocking(...)` lock-avoidance pattern from `runeshell-core/src/host.rs` lines 3870–3949):
       - Subscribes to `[ServiceSlice::Polkit]` on `ServiceHub`.
       - When `snap.polkit.active` becomes `Some(active)` and `kylver.polkit` is not currently open in `ActiveModalState`, opens `kylver.polkit` with `{ mode, cookie, action_id, message, device?, label? }`.
       - When `snap.polkit.active` becomes `None` while `kylver.polkit` is open, closes it with reason `"polkit-cleared"`.
     - Add `ShellHost::attach_portal_picker_auto_modal(&self)` following the exact same pattern:
       - Subscribes to `[ServiceSlice::PortalPicker]` on `ServiceHub`.
       - Auto-opens `kylver.portal-picker` when a `PickSources` request arrives and auto-closes with `"portal-cancelled"` when `CancelPick` clears the queue.
     - Add `ShellHost::handle_shell_command` routing for `"polkit"` (including `unlockDrive <device> [label]` matching RuneShell CLI UX) and `"portal-picker"` so `kylverctl shell dispatch polkit unlockDrive /dev/nvme0n1p3 "Backup"` works out of the box.
     - Call both `host.attach_polkit_auto_modal()` and `host.attach_portal_picker_auto_modal()` inside `build_shell_bundle` in `crates/kylver-shell/src/main.rs` whenever extensions are enabled.
- **Done criteria:** Integration tests in `kylver-shell-core` verify: (a) enqueuing a Polkit prompt on an offline `ServiceHub` automatically opens `kylver.polkit` in `ActiveModalState` and dispatches `ShellAction::ShowPanel("luau-modal")`, (b) cancelling clears the modal cleanly without deadlock even when called re-entrantly, (c) `shell.polkit.{snapshot,respond,submit,cancel,select_identity,unlock_drive}` round-trip cleanly, and (d) enqueuing/cancelling a `PortalPickerRequest` opens/closes `kylver.portal-picker`.

---

### Wave 3 — Bundled RuneShell-Style Luau Modals (2 Parallel Workstreams)

#### `WP-06-7`: Native PolicyKit1 & Drive Unlock Modal (`extensions/kylver.polkit/`)
- **Owns:** `extensions/kylver.polkit/manifest.toml`, `extensions/kylver.polkit/init.luau`, `crates/kylver-luau/tests/ext_kylver_polkit_tests.rs`
- **Depends on:** `WP-06-4`, `WP-06-6`
- **Reference sources:** RuneShell `extensions/runeshell.polkit/{manifest.toml,init.luau}`, `crates/kylver-luau/src/view_node.rs` (`EffectSequencePreset::Shake`), `crates/kylver-shell-ui/src/luau_modal.rs`
- **Tasks:**
  1. **Author `extensions/kylver.polkit/manifest.toml`:**
     ```toml
     id = "kylver.polkit"
     name = "Authentication Prompt"
     version = "1.0.0"
     description = "Native PolicyKit1 authentication and LUKS encrypted drive unlock modal"
     entry = "init.luau"
     kinds = ["modal"]
     capabilities = ["polkit", "ui", "ipc"]

     [modal]
     placement = "center"
     width = 420.0
     max_width_fraction = 0.90
     max_height_fraction = 0.80
     keys = "exclusive"
     backdrop_dim = true
     dismiss_on_outside_click = false
     dismiss_on_escape = false
     chrome = "card"
     preload_on_start = false
     commands = ["polkit"]
     ```
     *(Setting `dismiss_on_escape = false` guarantees `on_key` intercepts `Escape` and calls `shell.polkit.cancel(cookie)` so D-Bus `BeginAuthentication` never hangs!)*
  2. **Author `extensions/kylver.polkit/init.luau` (`--!strict`):**
     - Port all security invariants and state synchronization from `extensions/runeshell.polkit/init.luau`, renaming `MODAL_ID = "kylver.polkit"` and `"org.kylver.drive-unlock"`.
     - **Visual layout (framed 420px card, `inner_width = 390`, RuneShell tokens & WCAG `>= 3.0:1` contrast):**
       - **Header row:** 40×40 rounded icon badge (`accent.bg`/`accent.fg` normal, `urgent.bg`/`danger` on error) + semibold 15px action `message` + subtle 11px `action_id` or `drive_device` subtitle.
       - **Collapsible Vendor / Technical Details Disclosure:** Compact toggle row (`"Details ▸"` / `"Details ▾"`, toggled via click action `toggle_details` or `Ctrl+D`) revealing `action_id`, `program`, `command_line`, and any vendor keys present in `prompt.details` inside a raised `surface.raised` info block — hidden by default to keep routine prompts clean.
       - **Identity selector (Polkit mode):** Single-user chip when `#identities == 1`; interactive pill buttons (`variant = "pill"` vs `"ghost"`) + `"Tab"` hint when `#identities > 1`, calling `shell.polkit.select_identity(cookie, username)`.
       - **Masked password input field (42px height):** Always renders UTF-8 bullets (`•`, NEVER plaintext), placeholder (`prompt_text` / `"Enter password..."` / `"Enter passphrase..."`), accent border when idle, `danger` border on error, wrapped with native **`effect_sequence = if not modal_ctx.reduce_motion and state.error_seq > 0 then { preset = "shake", amplitude = 8, trigger = state.error_seq } else nil`** so failed authentication triggers a crisp horizontal shake while honoring `reduce_motion`.
       - **Authenticating banner:** Pulsing 4px `ui.progress` + `"Verifying credentials..."` / `"Unlocking encrypted drive..."`; disables duplicate submit and text edits while in flight.
       - **Error banner:** `urgent.bg` + `danger` border & text displaying sanitized PAM/udisksctl error feedback.
       - **Footer:** Keyboard hint (`"Enter submit · Tab switch user · Esc cancel"`) + `"Cancel"` (`ghost`) and `"Authenticate"` / `"Unlock"` (`primary`) buttons.
     - **Strict security & lifecycle invariants:**
       - `wipe_password(state)` executes immediately before calling `shell.polkit.respond` / `submit`, on error, on cancel, on `on_close`, and on `destroy`.
       - `on_ipc("state")` exposes `password_len` ONLY — never plaintext.
       - `on_event("polkit.changed")` returns `false` with zero host calls when `not state.opened` (zero idle CPU).
  3. **Write `crates/kylver-luau/tests/ext_kylver_polkit_tests.rs`:**
     - Test password masking (asserting rendered `ViewNode` tree never contains the typed plaintext password!), immediate password wiping on submit/error/cancel/close, identity cycling via `Tab`/`Shift+Tab`, details disclosure toggle, error shake `error_seq` increment + `reduce_motion` suppression, queued prompt auto-advance after first prompt succeeds, and zero idle host calls when closed.
- **Done criteria:** `mise run luau-check` passes with zero `--!strict` diagnostics; all tests in `ext_kylver_polkit_tests.rs` pass.

#### `WP-06-8`: Interactive ScreenCast Source Picker Modal (`extensions/kylver.portal-picker/`)
- **Owns:** `extensions/kylver.portal-picker/manifest.toml`, `extensions/kylver.portal-picker/init.luau`, `crates/kylver-luau/tests/ext_kylver_portal_picker_tests.rs`
- **Depends on:** `WP-06-4`, `WP-06-6`
- **Reference sources:** `extensions/kylver.wallpaper-picker/manifest.toml`, `crates/kylver-shell-ui/src/luau_modal.rs` (`LuauModalSurface`, `ScaledImagePool`), `types/kylver-shell.d.luau`
- **Tasks:**
  1. **Author `extensions/kylver.portal-picker/manifest.toml`:**
     ```toml
     id = "kylver.portal-picker"
     name = "Screen Share Picker"
     version = "1.0.0"
     description = "Interactive XDG Desktop Portal ScreenCast monitor and window source picker"
     entry = "init.luau"
     kinds = ["modal"]
     capabilities = ["portal", "ui"]

     [modal]
     placement = "center"
     width = 560.0
     max_width_fraction = 0.90
     max_height_fraction = 0.82
     keys = "exclusive"
     backdrop_dim = true
     dismiss_on_outside_click = true
     dismiss_on_escape = false
     chrome = "card"
     preload_on_start = false
     commands = ["portal-picker"]
     ```
  2. **Author `extensions/kylver.portal-picker/init.luau` (`--!strict`):**
     - **Header:** App context badge (`"<app_id> wants to share your screen"` or `"Select a screen or window to share"`) + segmented tab switcher (`Monitors` | `Windows`, automatically hiding disallowed tabs when `allow_monitors` / `allow_windows` is false).
     - **Candidate grid (`ui.scroll` + 2-column `ui.grid`):**
       - Each source card renders a 16:9 preview thumbnail via `ui.image` (loaded from the ephemeral `thumbnail_path` in `$XDG_RUNTIME_DIR/kylver-portal-thumbs/` and cached in `LuauModalSurface`'s bounded 64-entry `ScaledImagePool`, which clears automatically on modal hide/dismiss) with a clean themed fallback icon card when no thumbnail exists.
       - Displays connector name + resolution (`"DP-1 · 2560×1440"`) for monitors, or window title + `app_id` for windows.
       - Active selection highlight ring (`accent` 2px border + subtle `accent.bg` tint; checkmark badge in multi-select mode when `multiple == true`).
     - **Persistence & Footer:**
       - When `allow_persist == true`: renders `"Remember this selection"` `ui.toggle` (`persist = true/false`).
       - Footer actions: `"Cancel"` (`ghost`, calls `shell.portal.cancel(request_id)`) and `"Share"` (`primary`, disabled until at least 1 source is selected, calls `shell.portal.confirm(request_id, selected_ids, persist)`).
     - **Keyboard navigation:** `ArrowLeft`/`ArrowRight`/`ArrowUp`/`ArrowDown` move focus across candidate cards, `Tab` switches Monitors/Windows tab, `Space` toggles selection, `Enter` confirms when `>= 1` source selected, `Escape` cancels cleanly via `shell.portal.cancel(request_id)`.
     - **Outside-click / close safety:** `on_close(state, reason)` cancels any unresolved `request_id` unless `reason == "apply"` or `reason == "portal-cancelled"`, ensuring `ScreenCast.Start` never stalls.
  3. **Write `crates/kylver-luau/tests/ext_kylver_portal_picker_tests.rs`:**
     - Verify single-select vs multi-select behavior, tab filtering when only monitors or only windows are requested, `"Remember this selection"` toggle visibility & payload, keyboard navigation + `Enter` confirm + `Escape` cancel, and `on_close("outside_click")` calling `shell.portal.cancel`.
- **Done criteria:** `mise run luau-check` passes cleanly; all tests in `ext_kylver_portal_picker_tests.rs` pass; thumbnail pool is verified empty after modal close.

---

### Wave 4 — End-to-End Integration, Session Wiring & Verification (Sequential Gate)

#### `WP-06-9`: End-to-End Portal/PipeWire/Polkit Integration Suite, Session Target Wiring & Documentation
- **Owns:** `crates/kylver-portal/tests/**`, `crates/kylver-compositor/src/dbus.rs` (extending INI validation tests), `systemd/kylver-session.target`, `docs/architecture/workspace.md`
- **Depends on:** `WP-06-5`, `WP-06-6`, `WP-06-7`, `WP-06-8`
- **Reference sources:** `crates/kylver-compositor/src/dbus.rs` (`systemd_user_units_and_wayland_session_desktop_entry_are_valid`), `systemd/kylver-session.target`, `docs/architecture/workspace.md`
- **Tasks:**
  1. **Extend INI/packaging validation tests in `crates/kylver-compositor/src/dbus.rs`:**
     - Assert `data/kylver.portal` declares `DBusName=org.freedesktop.impl.portal.desktop.kylver`, `UseIn=kylver;`, and all four `org.freedesktop.impl.portal.*` interfaces.
     - Assert `data/kylver-portals.conf` sets `default=gtk`, maps `Settings`, `ScreenCast`, `Screenshot`, `GlobalShortcuts` to `kylver`, and maps `FileChooser`, `OpenURI`, `Access`, `Background`, `Notification` to `gtk`.
     - Assert `data/org.freedesktop.impl.portal.desktop.kylver.service` and `systemd/xdg-desktop-portal-kylver.service` match `BusName` and `ExecStart=/usr/bin/kylver-portal`.
  2. **Add isolated private-bus integration tests in `crates/kylver-portal/tests/`:**
     - Using an ephemeral `dbus-daemon --session` (auto-skipped gracefully if `dbus-daemon` is absent in minimal containers, with deterministic unit tests covering the same logic unconditionally):
       - Start `kylver-portal --offline` + mock `org.kylver.Compositor` + `PortalPickerService` on the private bus.
       - Call `org.freedesktop.impl.portal.Settings.{ReadAll, Read}` and verify live `SettingChanged` signal delivery upon `org.kylver.Compositor.AppearanceChanged`.
       - Exercise `org.freedesktop.impl.portal.ScreenCast.{CreateSession, SelectSources, Start}` → picker modal request arrives → confirm/cancel → restore token persisted & reused on second `Start`.
       - Exercise `org.freedesktop.impl.portal.Screenshot.{Screenshot, PickColor}` and `Request.Close()` mid-flight cancellation.
  3. **Update `docs/architecture/workspace.md`:** Document `crates/kylver-portal` in Layer 4, its PipeWire quarantine rule in `deny.toml`, and the `org.kylver.Shell.PortalPicker` + `org.freedesktop.PolicyKit1.AuthenticationAgent` service contracts.
  4. **Run full verification suite:** `mise run check` (`fmt`, `compile`, `clippy`, `doc`, `test`, `deny`, `typos`, `luau-check`).
- **Done criteria:** Full `mise run check` passes with zero warnings; `cargo tree -p kylver -p kylver-shell -p kylver-settings -p kylverctl` confirms zero `pipewire` or `gtk4` crates in non-portal binaries; all portal, ScreenCast, and Polkit tests pass cleanly in isolated headless CI.

---

## Performance Targets & Verification Matrix

### Target Budgets

| Metric | Component 06 Target | Notes |
| --- | --- | --- |
| ScreenCast streaming cadence (DMA-BUF path) | **`60–240 Hz` (display native)** | Zero compositor DRM render-loop stall; dedicated `kylver-portal` process + `pw-screencast` thread |
| Idle compositor GPU overhead when ScreenCast paused/closed | **`0%` / `0` capture passes** | `ext-image-copy-capture-v1` capture stops immediately on PipeWire `Paused`/`Unconnected` |
| Source picker thumbnail capture latency | **`<= 250 ms` total cap** | Downscaled `320×180` PNGs in `$XDG_RUNTIME_DIR/kylver-portal-thumbs/`; graceful fallback on timeout; deleted immediately on close |
| `kylver-shell` GPU memory with Polkit & Picker modals | **`0 MiB`** | CPU-only Rune layouts inside `LuauModalSurface`; `ScaledImagePool` (64-entry LRU) cleared on `on_hide` |
| Polkit credential lifetime in RAM | **Zeroized immediately after stdin write** | `SecretBytes` (`zeroize`) + Luau `state.password = ""` on submit, cancel, error, close, and destroy |
| Theme change → Portal `SettingChanged` propagation | **`< 15 ms`** | Direct `AppearanceChanged` signal from `org.kylver.Compositor` → `org.freedesktop.impl.portal.Settings.SettingChanged` |

### Environment Validation Matrix

- **Headless CI (`mise run check`):**
  - All Rust unit & integration tests across `kylver-compositor`, `kylver-portal`, `kylver-services`, `kylver-luau`, `kylver-shell-core`, `kylver-shell-ui`, `kylver-shell` with zero host D-Bus, PipeWire, or Wayland side effects (`DBUS_SESSION_BUS_ADDRESS=unix:path=/nonexistent/...`).
  - Mock executable script tests for `polkit-agent-helper-1` (retry, success, failure, in-flight kill on cancel) and `udisksctl` (stdin-only passphrase, zero argv leak, path traversal rejection).
  - `mise run deny` enforcing `pipewire` quarantine to `kylver-portal` and zero `gtk4`/`gdk4`/`wayland-protocols-wlr` leakage.
  - `mise run luau-check` verifying `--!strict` compliance of `extensions/kylver.polkit/init.luau` and `extensions/kylver.portal-picker/init.luau` against `types/kylver-shell.d.luau`.
- **Live Desktop Session Validation (DRM TTY & Nested Dev with `xdg-desktop-portal` + `xdg-desktop-portal-gtk` + `pipewire` + `polkitd`):**
  - **Settings portal:** Verify `busctl --user call org.freedesktop.portal.Desktop /org/freedesktop/portal/desktop org.freedesktop.portal.Settings ReadOne ss org.freedesktop.appearance color-scheme` returns `1` (dark) and flips to `2` (light) live on `kylverctl theme set kylver-light`, updating Firefox, Chromium, and GTK4 apps instantaneously.
  - **GTK fallback portals:** Open file picker (`FileChooser`) and click external link (`OpenURI`) inside Firefox/Electron and verify clean delegation to `xdg-desktop-portal-gtk`.
  - **PipeWire ScreenCast:** Share a monitor and a single window in Chromium/Firefox WebRTC (`getDisplayMedia`), OBS Studio (`PipeWire Screen Capture`), and Discord; verify interactive `kylver.portal-picker` modal thumbnails, 60Hz+ smooth video, cursor mode toggling, `"Remember this selection"` restore token reuse, and clean teardown when stopping share.
  - **Screenshot & PickColor:** Invoke `org.freedesktop.portal.Screenshot.Screenshot` (interactive + non-interactive) and `PickColor` via `ashpd-demo` / `gdbus` and verify PNG URI + accurate sRGB tuple.
  - **Polkit & LUKS unlock:** Trigger `pkexec id` from a terminal; verify `kylver.polkit` auto-opens with exclusive focus, details disclosure expands, wrong password shakes & allows retry, `Esc` cancels cleanly (`pkexec` exits with code `126`), and correct password authorizes; test `kylverctl shell dispatch polkit unlockDrive /dev/<luks> "Test"` against a loopback LUKS volume.

---

## Key Technical Risks & Mitigations

| Risk | Impact | Mitigation |
| --- | --- | --- |
| **`xdg-desktop-portal` fails to discover `kylver.portal` due to missing `XDG_CURRENT_DESKTOP` at D-Bus activation time** | Apps see no `Settings` or `ScreenCast` backend; portal falls back solely to `gtk` | Coordinate with Component 01 so `kylver` exports `XDG_CURRENT_DESKTOP=kylver`, `WAYLAND_DISPLAY`, and `XDG_SESSION_TYPE=wayland` via `dbus-update-activation-environment --systemd` BEFORE `graphical-session.target` / `xdg-desktop-portal.service` starts, and verify with `kylverctl doctor` (`WP-06-9`). |
| **DMA-BUF modifier negotiation mismatch between `kylver` (Vulkan/GBM) and PipeWire consumers (Chromium/OBS/NVIDIA)** | Black frames, garbled pitch, or `SPA_PARAM_Format` negotiation failure | Always advertise both modifier-negotiated DMA-BUF (`SPA_POD_PROP_FLAG_DONT_FIXATE`) and a `memfd` SHM (`SPA_DATA_MemFd`) fallback pod in `pw_stream.rs`; validate explicit modifier intersection and automatically fall back to SHM when modifiers fail to intersect. |
| **`kylver-portal` screen capture blocked by Component 05's `wp_security_context_v1` hardening** | `ext-image-copy-capture-v1` returns permission denied to `kylver-portal` | Ensure `kylver-portal` connects on the host (non-sandboxed) Wayland socket and is explicitly recognized by the compositor's capture trust check (same-UID host binary check / `SO_PEERCRED` verification), while keeping Flatpak/sandboxed apps strictly restricted to the portal D-Bus API. |
| **Polkit registration race with `polkitd` or another desktop's polkit agent** | `RegisterAuthenticationAgent` fails on early login or another agent steals prompts | Implement bounded exponential retry in `ServiceHub::start_session_services()`, log clear structured diagnostics if another agent already owns the session (`AlreadyExists`), and do not ship conflicting autostart agents in the Kylver session. |
| **Deadlock between `ExtensionManager` mutex and reactive `ServiceHub` auto-modal hooks** | `kylver-shell` UI freeze when a Polkit or Picker event arrives during a Luau callback | Reuse RuneShell's proven `try_lock()` + `hub.spawn_blocking(...)` deferral pattern in `attach_polkit_auto_modal` / `attach_portal_picker_auto_modal` and test re-entrant modal transitions in `WP-06-6`. |
| **Secret leakage via Luau strings, IPC diagnostics, or crash dumps** | Credential exposure in logs or memory | Never log `params` for `polkit.submit`/`respond`; extract and overwrite Rust `SecretBytes` via `zeroize` immediately after stdin write; wipe `state.password = ""` in Luau on every exit path; expose only `password_len` in IPC `state`. |

---

## Global Definition of Done (Every Work Package)

Every work package (`WP-06-0` through `WP-06-9`) MUST satisfy:
1. `mise run fmt` (`cargo fmt --all --check`) passes with zero diffs.
2. `mise run clippy` (`cargo clippy --workspace --all-targets --all-features -- -D warnings`) passes with zero warnings.
3. `mise run doc` (`RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --all-features`) passes cleanly.
4. `mise run test` passes completely headless and isolated from the host session, with new deterministic unit/integration tests covering every added state machine, D-Bus interface, security validator, and Luau extension.
5. `mise run deny` passes with strict crate layering (`pipewire` confined to `kylver-portal`, zero `gtk4`/`gdk4`, zero `smithay`/`ash`/`wgpu` leakage).
6. `mise run typos` and `mise run luau-check` pass with zero errors across all `--!strict` `.luau` files and `types/kylver-shell.d.luau`.
7. Zero regressions to Stage B Direct Scanout, `kylver-shell`'s `0 MiB` GPU invariant, or existing `kylver_shell_v1` protocol compatibility.
