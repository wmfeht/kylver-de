# Component 07: Hardware Keys, System OSDs, Bar Tooltips & Session/Utility Modals

This plan specifies **Component 07** (`P1 — Daily-Driver Core`) of `kylver-de`'s full Linux Wayland login-shell roadmap: wiring native **XF86 hardware media, volume, brightness, lock, and shell-modal keybindings** through the pure Elm compositor reducer and `kylver_shell_v1` (with zero bash/`wpctl`/`playerctl` shell-outs and lock-screen opt-in gating), expanding **`extensions/kylver.osd`** into a multi-domain reactive HUD with startup-hydration suppression, replacing `TooltipManager`'s dummy `[0.0, 0.0, 1.0, 1.0]` anchor with a mounted **`TooltipSurface`** matching RuneShell's exact `400ms` warm-handoff UX, porting **`extensions/kylver.menu-dialog`** (option selector, text input, native keybind cheatsheet, and confirmation prompt), and unifying **Session & Destructive Power Confirmation** across StartMenu, `kylver.power`, and `Mod+Shift+P`.

All work strictly upholds the 5-layer crate DAG in `deny.toml` (`kylver-core` / `kylver-protocol` at Layer 0, `kylver-luau` / `kylver-kit` at Layer 1, `kylver-compositor` at Layer 2, `kylver-services` / `kylver-shell-core` / `kylver-shell-ui` at Layer 3, thin binaries at Layer 4), preserves `unsafe_code = "deny"`, keeps `kylver-shell` at `0 MiB` GPU memory, and ensures every `.luau` file passes `mise run luau-check` under `--!strict`.

---

## Current State vs. Target State

| Capability Area | Current State in `kylver-de` | Target State (End of Component 07) |
| --- | --- | --- |
| **Hardware Media, Audio & Brightness Keys** | Zero `XF86Audio*`, `XF86MonBrightness*`, `XF86KbdBrightness*`, or `XF86ScreenSaver` bindings in `BUILTIN_KEYBINDS` (`crates/kylver-luau/src/keybinds.rs`) or `workflows/keybinds/keybinds.luau`; `canonicalize_key_name` (`crates/kylver-core/src/lib.rs:1033`) and `format_key_name` (`keybinds.rs:410`) lack XF86 mappings | Complete XF86 audio, mic-mute, MPRIS2 media transport, display/keyboard backlight, lock (`Mod+Escape` / `XF86ScreenSaver`), and shell-modal bindings routed natively via `kylver_shell_v1` directly to `kylver-services::{pipewire,media,monitor,notifications}` — zero `wpctl`/`playerctl` subprocess forks |
| **Lock-Screen Hardware Key Policy** | No lock-screen key filtering exists in `KylverState::handle_key_event` (`crates/kylver-compositor/src/state.rs:3741`) | While Component 02's `ext-session-lock-v1` is active, all non-hardware bindings are strictly blocked; opt-in `allow_when_locked` allowlist in `keybinds.toml` permits safe audio/media/brightness XF86 keys only, with key-repeat enabled for continuous volume/brightness steps and ignored for toggles |
| **Numbered Workspace Keybinds (`1..5` vs `1..9`)** | `workflows/keybinds/keybinds.luau:268` loops `for ws = 1, 5 do` and `fallback_keybind` (`crates/kylver-luau/src/workflow.rs:468-477`) only binds `1..=5`, contradicting `crates/kylver-settings/src/pages/keybinds.rs:162-169` (`Mod + 1..9`) | `keybinds.luau`, `fallback_keybind`, and Settings agree on **`Mod+1..9`** and **`Mod+Shift+1..9`**; `StatusBar::build_workspace_slots` continues showing a `1..=5` floor plus any active/occupied `6..=9` |
| **Shell Utility & Modal Shortcuts** | `Mod+Shift+V` is bound to `window_switch_float_tile` (`keybinds.luau:241`, `keybinds.rs:186`); no chords for clipboard, emoji picker, theme picker, DND/notification dismiss, power menu, bar toggle, or keybind cheatsheet | `window_switch_float_tile` cleanly moved to `Mod+Ctrl+V`; `Mod+Shift+V` (clipboard), `Mod+Period` (emojis), `Mod+Shift+T` (theme picker), `Mod+Shift+N` (DND toggle / dismiss notification), `Mod+Shift+P` (power menu), `Mod+Shift+B` (bar toggle), `Mod+Slash` (keybind cheatsheet), `Mod+Escape` (lock) all registered with zero chord conflicts |
| **Multi-Domain Reactive OSD (`extensions/kylver.osd`)** | Only subscribes to `osd.*` and `pipewire.changed` default sink volume (`extensions/kylver.osd/init.luau:277-370`); no mic, brightness, keyboard layout, Caps/Num Lock, power profile, or Night Light reactivity | Reactive bottom-center HUD pills for **7 domains**: speaker volume/mute, mic volume/mute, display & keyboard brightness (`monitor.changed`), XKB layout (`compositor.changed`), Caps/Num Lock toggles, Power Profile (`power.changed`), and Night Light toggle/Kelvin — with per-domain startup/re-hydration suppression and `settings_schema` toggles |
| **Floating Bar Tooltips** | `host.rs:1519-1533` constructs `TooltipRequest` with dummy `anchor_rect: [0.0, 0.0, 1.0, 1.0]` & hardcoded `DEFAULT_OUTPUT_*` and discards the returned `TooltipCommand`; `host.rs:2211-2219` ticks `watchdog_tick(now, true)` and discards the result; `TOOLTIP_PAD_X/Y` is `8×4px`; no tooltip surface is mounted | Real hovered widget rects captured from both `StatusBar` and `LuauBarExtensions` (and panel controls) across all 4 bar edges & multi-output monitors; mounted click-through `TooltipSurface` (`PanelRole::Hud`, `SurfaceLayer::Overlay`, `KeyboardMode::None`) with RuneShell parity: **`400ms` delay, `400ms` warm-handoff (`0ms` neighbor switch), `100ms` real-hover watchdog, `6px` offset, `1px` border, `10×7px` padding**, WCAG-compliant contrast |
| **Utility Modals & Session Confirmation** | `LuauModalSurface::on_command` (`luau_modal.rs:223`) drops JSON modal arguments (`json!({})`); no `kylver.menu-dialog`; `StartMenu::trigger_power_action` (`start_menu/state.rs:1745-1784`) immediately calls `ShellAction::Quit` (killing only the shell) or spawns raw `systemctl` with zero confirmation | `ShellAction::OpenModal` and `LuauModalSurface` pass full structured JSON args; bundled **`extensions/kylver.menu-dialog`** provides `select`, `input`, native `keybindings` cheatsheet (zero bash), `power`, and `confirm` modes; all destructive actions (**Logout, Suspend, Reboot, Shutdown**) from StartMenu, `kylver.power`, and `Mod+Shift+P` flow through a unified Rune confirmation modal wired to `quit_session` (Component 01) and native `zbus` `org.freedesktop.login1.Manager` calls |

---

## Locked Architectural Decisions

1. **Zero-Fork Compositor → Shell Hardware Key Pipeline (`kylver_shell_v1`):**
   - `kylver-compositor` MUST NEVER spawn `wpctl`, `pactl`, `playerctl`, `brightnessctl`, or `systemctl` in response to hardware keybinds.
   - Instead, `kylver-core::Action` and `kylver-core::Effect` gain typed, pure variants (`AudioCommand`, `MediaCommand`, `BrightnessCommand`, `NotificationCommand`, `ShellModalTarget`, `SessionControlCommand`) that flow cleanly through `reduce_with_layout` → `KylverState::execute_effect` → `kylver_shell_manager_v1.shell_command(seq = 0, target, action, args_json)` (or `bar_command` for bar toggle). Using `seq = 0` as a fire-and-forget notification convention on the existing `shell_command` event requires **zero breaking wire changes** to `protocols/kylver-shell-v1.xml` (though `HostRuntime::handle_shell_command` skips emitting `shell_reply` when `seq == 0`).
   - Inside `kylver-shell`, `kylver-shell-core::hardware_dispatch` executes the action asynchronously on `ServiceHub`'s Tokio runtime directly against `PipeWireService`, `MediaService`, `MonitorService` (sysfs + DDC/CI), `NotificationService`, `PowerService` (`org.freedesktop.login1.Manager`), and `LuauModalSurface`.
2. **Strict Lock-Screen Hardware Key Allowlist (Coordination with Component 02):**
   - `KeybindSpec` gains `pub allow_when_locked: bool` and `pub repeatable: bool` metadata, and `KeybindOverrides` (`~/.config/kylver/keybinds.toml`) exposes `[lockscreen]` toggles (`allow_audio_keys = true`, `allow_media_keys = true`, `allow_brightness_keys = true`).
   - In `KylverState::handle_key_event`, when `state.is_session_locked()` (Component 02) is `true`, the compositor bypasses `WorkflowRegistry::dispatch_key` for every action except those explicitly marked `allow_when_locked` AND enabled in `[lockscreen]`. All other chords (`Mod+Return`, `Mod+Space`, `Mod+Shift+E`, `Mod+Shift+V`, `Mod+Shift+P`, etc.) are swallowed or forwarded strictly to the active `ext-session-lock-v1` lock surface.
   - Repeat handling: `KylverState::handle_key_event` checks whether an intercepted hardware action is continuous (`AudioRaise`, `AudioLower`, `DisplayBrightnessUp/Down`, `KbdBrightnessUp/Down`) and supports keyboard auto-repeat, while discrete toggles (`AudioMute`, `MicMute`, `MediaPlayPause`, `LockSession`, modal opens) ignore synthetic repeat events.
3. **Resolving the `Mod+Shift+V` & `Mod+1..9` Keybind Conflicts Cleanly:**
   - Because `workflows/keybinds/keybinds.luau:241` and `crates/kylver-luau/src/keybinds.rs:182-187` currently bind `window_switch_float_tile` to `Mod+Shift+V`, and `KeyChord::parse` aliases `Alt` to `Mod`, assigning Clipboard History to `Mod+Shift+V` requires rebinding `window_switch_float_tile` to **`Mod+Ctrl+V`** (guaranteed conflict-free against every existing chord and verified by `builtin_catalog_has_unique_valid_default_chords`).
   - Both `workflows/keybinds/keybinds.luau` and `fallback_keybind` in `crates/kylver-luau/src/workflow.rs` expand from `1..=5` to **`1..=9`**, eliminating the discrepancy with `crates/kylver-settings/src/pages/keybinds.rs:162-169`.
4. **Per-Domain Startup & Re-Hydration Suppression in `extensions/kylver.osd`:**
   - Every reactive OSD domain (`sink`, `source`, `display_brightness`, `kbd_brightness`, `xkb_layout`, `keyboard_locks`, `power_profile`, `night_light`) maintains an explicit `DomainBaseline` (`hydrated: boolean`, `last_fingerprint: string`, `last_available: boolean`).
   - During `M.init`, baseline values are seeded from synchronous snapshots where available. When a service arrives asynchronously after startup (e.g., PipeWire or UPower transitioning `available: false -> true`, or the very first `monitor.changed` / `compositor.changed` snapshot arriving over Wayland), the first valid snapshot hydrates the baseline **without displaying an OSD pill**. Only subsequent state deltas trigger `show_osd(...)`, and identical duplicate snapshots are deduplicated via fingerprint comparison.
5. **Click-Through `TooltipSurface` on `SurfaceLayer::Overlay` with Real Output-Local Anchors:**
   - `TooltipSurface` (`TOOLTIP_SURFACE_ID = "bar-tooltip"`) is mounted unconditionally in `crates/kylver-shell/src/main.rs` using `PanelRole::Hud`, `SurfaceLayer::Overlay`, `KeyboardMode::None`, `glass_blur_px = 0`, `initially_visible = false`.
   - `PanelRole::Hud` already enforces strict compositor-level `PointerPassThrough` across `crates/kylver-compositor/src/state.rs:1864`, `backend/drm.rs:2891`, and `backend/nested.rs:1028`, guaranteeing the tooltip never steals pointer focus from the bar widget underneath (which would otherwise cause an enter/leave flicker loop).
   - `TooltipManager` padding constants in `crates/kylver-shell-core/src/overlay_host.rs` are updated to RuneShell's exact Omarchy parity values: **`TOOLTIP_PAD_X = 10.0`**, **`TOOLTIP_PAD_Y = 7.0`**, **`TOOLTIP_OFFSET_PX = 6.0`**, **`TOOLTIP_BORDER_WIDTH = 1.0`**, **`TOOLTIP_INITIAL_DELAY = 400ms`**, **`TOOLTIP_WARM_WINDOW = 400ms`**, **`TOOLTIP_WATCHDOG_INTERVAL = 100ms`**.
   - Every tooltip request carries its real widget `LogicalRect` (captured via `El::on_layout` and translated via `translate_bar_rect_to_monitor_with_bleed` or panel-surface origin) plus target `(monitor_name, monitor_global_id)` so `HostRuntime` clamps against that output's true logical dimensions and dynamically updates `set_geometry(x, y, w, h)` + `set_viewport((w, h), scale)` before showing.
6. **Single-Source Confirmation & Utility Modal Architecture (`kylver.menu-dialog`):**
   - Port `extensions/runeshell.menu-dialog/` to `extensions/kylver.menu-dialog/` with **zero Omarchy/Hyprland shell-outs**: its `keybindings` mode reads live effective bindings directly from `shell.compositor.keybinds()` (combining `BUILTIN_KEYBINDS` + `KeybindOverrides` + `workflows/keybinds` metadata).
   - Add first-class `confirm` and `power` modes to `kylver.menu-dialog` (sharing RuneShell's `confirm.luau` visual card pattern: compact `380–420px` card, icon, strong heading, detail line, optional auto-countdown via `shell.timer.every_ms(1000, ...)`, `Cancel` vs `danger` action button, `←`/`→`/`Tab` focus toggle, `Enter` confirm, `Esc` cancel).
   - Destructive session actions (**Logout, Suspend, Reboot, Shutdown**) from `StartMenu`, `kylver.power`, `Mod+Shift+P`, and (optionally) `Mod+Shift+E` all route through `ShellAction::RequestSessionAction { action, skip_confirm }` → `kylver.menu-dialog` (`mode = "confirm"`), executing on confirmation via `kylver_shell_manager_v1.quit_session` (Component 01) for Logout or native `zbus` `org.freedesktop.login1.Manager` calls in `kylver-services::power::PowerService` for Suspend/Reboot/PowerOff.

---

## Parallel Execution Schedule & Dependency DAG

Work packages within the same **Wave** own strictly disjoint files/modules so they can execute concurrently across worktrees or agents without merge conflicts.

```mermaid
flowchart TD
    WP0["Wave 0: WP-07-0 Core KeyChord XF86, Actions/Effects, Service APIs & Surface Contracts"]

    subgraph Wave1["Wave 1 — Disjoint Core, Service, Tooltip & OSD Implementations (4 Parallel)"]
        WP1["WP-07-1: Compositor Key Dispatch,\nLock Allowlist & Mod+1..9 Workflow"]
        WP2["WP-07-2: Shell Hardware Dispatch,\nMonitor/Power Bridges & Luau API"]
        WP3["WP-07-3: Real Tooltip Anchor Capture,\nOverlay Math & TooltipSurface UI"]
        WP4["WP-07-4: Multi-Domain Reactive OSD\n(extensions/kylver.osd)"]
    end

    subgraph Wave2["Wave 2 — ShellHost Integration, Utility Modal & Session Confirm (3 Parallel)"]
        WP5["WP-07-5: ShellHost Wiring\n(Hardware, Tooltips, Modal Args, Session)"]
        WP6["WP-07-6: LuauModalSurface Args &\nextensions/kylver.menu-dialog"]
        WP7["WP-07-7: StartMenu & kylver.power\nSession Confirmation Wiring"]
    end

    WP8["Wave 3: WP-07-8 kylver-shell Mounting, E2E Integration Tests & Verification"]

    WP0 --> WP1
    WP0 --> WP2
    WP0 --> WP3
    WP0 --> WP4

    WP1 --> WP5
    WP2 --> WP5
    WP3 --> WP5

    WP0 --> WP6
    WP2 --> WP6
    WP0 --> WP7

    WP4 --> WP8
    WP5 --> WP8
    WP6 --> WP8
    WP7 --> WP8
```

### Workstream Summary

| Workstream | Focus Area | Work Packages |
| --- | --- | --- |
| **WS-Keybinds & Hardware** | XF86 normalization, `BUILTIN_KEYBINDS`, `Mod+1..9` fix, lock-screen allowlist, zero-fork compositor→shell dispatch | `WP-07-0` → (`WP-07-1` ∥ `WP-07-2`) → `WP-07-5` |
| **WS-Multi-Domain OSD** | Reactive `kylver.osd` across 7 hardware/system domains, startup/re-hydration suppression, per-domain settings | `WP-07-0` → `WP-07-4` → `WP-07-8` |
| **WS-Bar Tooltips** | Real widget `on_layout` anchor capture, `10×7px` RuneShell constants, multi-output clamping, click-through `TooltipSurface`, 100ms real-hover watchdog | `WP-07-0` → `WP-07-3` → `WP-07-5` → `WP-07-8` |
| **WS-Modals & Session Confirm** | Structured `LuauModalSurface` args, `kylver.menu-dialog` (`select`/`input`/`keybindings`/`confirm`/`power`), `logind` + `quit_session` confirmation flow | `WP-07-0` → (`WP-07-6` ∥ `WP-07-7`) → `WP-07-8` |

---

## Detailed Work Package Specifications

### Wave 0 — Core Contracts, Keysym Normalization & Service Primitives (Sequential Gate)

#### `WP-07-0`: Core `KeyChord` XF86 Normalization, Declarative Hardware/Shell Actions, Service Primitives & Surface Contracts
- **Owns:** `crates/kylver-core/src/lib.rs`, `crates/kylver-luau/src/{manifest.rs,keybinds.rs}`, `crates/kylver-services/src/{monitor.rs,power.rs,lib.rs}`, `crates/kylver-shell-core/src/surface.rs`, `types/kylver-workflow.d.luau`
- **Depends on:** Component 01 (`quit_session` protocol contract) and Component 02 (`LockSession` hook) — stubbed cleanly behind trait/method interfaces so `WP-07-0` compiles standalone if developed in parallel.
- **Reference sources:** `crates/kylver-core/src/lib.rs:980-1335`, `crates/kylver-luau/src/keybinds.rs:23-224,410-453`, `crates/kylver-services/src/{monitor.rs,power.rs}`, `crates/kylver-shell-core/src/surface.rs:622-715`
- **Tasks:**
  1. **XF86 Keysym Canonicalization (`crates/kylver-core/src/lib.rs`):**
     - Extend `canonicalize_key_name` (`crates/kylver-core/src/lib.rs:1033`) to normalize XKB hardware keysyms and ergonomic aliases cleanly to lowercase canonical names:
       - Audio: `"xf86audioraisevolume"` (`"volumeup"`), `"xf86audiolowervolume"` (`"volumedown"`), `"xf86audiomute"` (`"mute"`), `"xf86audiomicmute"` (`"micmute"`)
       - Media: `"xf86audioplay"`, `"xf86audiopause"`, `"xf86audionext"`, `"xf86audioprev"`, `"xf86audiostop"`
       - Brightness: `"xf86monbrightnessup"`, `"xf86monbrightnessdown"`, `"xf86kbdbrightnessup"`, `"xf86kbdbrightnessdown"`
       - Session/Power: `"xf86screensaver"`, `"xf86sleep"`, `"xf86poweroff"`
     - Extend `Action` and `Effect` in `crates/kylver-core/src/lib.rs` with pure, serializable hardware & shell-utility commands (zero side effects in `reduce_with_layout`):
       ```rust
       #[derive(Debug, Clone, Copy, PartialEq, Eq)]
       pub enum AudioAction {
           VolumeStep { delta_pct: i8 }, // e.g. +5 / -5
           ToggleMute,
           ToggleMicMute,
       }

       #[derive(Debug, Clone, Copy, PartialEq, Eq)]
       pub enum MediaAction {
           PlayPause,
           Play,
           Pause,
           Next,
           Previous,
           Stop,
       }

       #[derive(Debug, Clone, Copy, PartialEq, Eq)]
       pub enum BrightnessTarget {
           Display,
           Keyboard,
       }

       #[derive(Debug, Clone, Copy, PartialEq, Eq)]
       pub enum BrightnessAction {
           Step { target: BrightnessTarget, delta_pct: i8 },
       }

       #[derive(Debug, Clone, Copy, PartialEq, Eq)]
       pub enum NotificationAction {
           ToggleDnd,
           DismissLatest,
           DismissAll,
       }
       ```
     - Add `Action` / `Effect` variants: `Audio(AudioAction)`, `Media(MediaAction)`, `Brightness(BrightnessAction)`, `Notifications(NotificationAction)`, `LockSession`, `ToggleBar`, `OpenPowerMenu`, `OpenShellModal { modal_id: String, args_json: Option<String> }` (covering clipboard, emojis, theme-picker, keybind cheatsheet).
     - Add `KeyboardLockState { pub caps_lock: bool, pub num_lock: bool }` and optional `xkb_layout: Option<XkbLayoutSummary>` / `night_light: Option<NightLightSnapshot>` fields to `CompositorSnapshot` (`crates/kylver-protocol/src/ipc.rs` or `kylver-core` re-export, coordinating with Components 03 & 04) so `compositor.changed` delivers lock-key and layout state to `kylver.osd`.
  2. **Keybind Catalog, Lock-Screen Metadata & Conflict Resolution (`crates/kylver-luau/src/{manifest.rs,keybinds.rs}`):**
     - Add `Capability::HardwareControl` (`"hardware.control"`) and `Capability::ShellControl` (`"shell.control"`) to `crates/kylver-luau/src/manifest.rs` (or allow hardware/shell actions under `SessionControl` + `HardwareControl` so third-party workflows stay least-privileged).
     - Extend `KeybindCategory` in `crates/kylver-luau/src/keybinds.rs` with `HardwareMedia` (`"Hardware & Media"`) and `SystemOverlays` (`"System & Overlays"`), updating `KeybindCategory::ALL`.
     - Extend `KeybindSpec` with:
       ```rust
       pub struct KeybindSpec {
           pub id: &'static str,
           pub category: KeybindCategory,
           pub label: &'static str,
           pub description: &'static str,
           pub default_chord: &'static str,
           /// Whether this binding may fire while `ext-session-lock-v1` is active (subject to user config).
           pub allow_when_locked: bool,
           /// Whether holding the key repeats this action continuously.
           pub repeatable: bool,
       }
       ```
     - Extend `KeybindOverrides` (`~/.config/kylver/keybinds.toml`) with:
       ```rust
       #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
       #[serde(default)]
       pub struct LockscreenKeybindPolicy {
           pub allow_audio_keys: bool,      // default: true
           pub allow_media_keys: bool,      // default: true
           pub allow_brightness_keys: bool, // default: true
       }
       ```
     - Reassign `window_switch_float_tile` from `"Mod+Shift+V"` to `"Mod+Ctrl+V"` to eliminate collision with `clipboard_open`.
     - Populate `BUILTIN_KEYBINDS` with all new canonical entries:
       - `audio_volume_up` (`XF86AudioRaiseVolume`, `allow_when_locked = true`, `repeatable = true`)
       - `audio_volume_down` (`XF86AudioLowerVolume`, `allow_when_locked = true`, `repeatable = true`)
       - `audio_mute_toggle` (`XF86AudioMute`, `allow_when_locked = true`, `repeatable = false`)
       - `audio_mic_mute_toggle` (`XF86AudioMicMute`, `allow_when_locked = true`, `repeatable = false`)
       - `media_play_pause` (`XF86AudioPlay`, `allow_when_locked = true`, `repeatable = false`)
       - `media_pause` (`XF86AudioPause`, `allow_when_locked = true`, `repeatable = false`)
       - `media_next` (`XF86AudioNext`, `allow_when_locked = true`, `repeatable = false`)
       - `media_prev` (`XF86AudioPrev`, `allow_when_locked = true`, `repeatable = false`)
       - `brightness_up` (`XF86MonBrightnessUp`, `allow_when_locked = true`, `repeatable = true`)
       - `brightness_down` (`XF86MonBrightnessDown`, `allow_when_locked = true`, `repeatable = true`)
       - `kbd_brightness_up` (`XF86KbdBrightnessUp`, `allow_when_locked = true`, `repeatable = true`)
       - `kbd_brightness_down` (`XF86KbdBrightnessDown`, `allow_when_locked = true`, `repeatable = true`)
       - `session_lock` (`Mod+Escape`), `session_lock_hw` (`XF86ScreenSaver`)
       - `clipboard_open` (`Mod+Shift+V`), `emoji_picker` (`Mod+Period`), `theme_picker` (`Mod+Shift+T`)
       - `notifications_dnd_toggle` (`Mod+Shift+N`), `notifications_dismiss` (`Mod+Ctrl+N`)
       - `power_menu` (`Mod+Shift+P`), `bar_toggle` (`Mod+Shift+B`), `keybinds_cheatsheet` (`Mod+Slash`)
     - Extend `format_key_name` (`keybinds.rs:410`) to format every `xf86*` canonical name back to canonical XKB casing (`"XF86AudioRaiseVolume"`, `"XF86MonBrightnessUp"`, `"XF86KbdBrightnessUp"`, `"XF86ScreenSaver"`, etc.).
     - Update `types/kylver-workflow.d.luau` with typed `kylver.action.*` signatures for all new actions.
  3. **Service Primitives for Keyboard Backlight, Reactive Monitor Slice & `logind` Power (`crates/kylver-services/src/{monitor.rs,power.rs,lib.rs}`):**
     - In `crates/kylver-services/src/monitor.rs`:
       - Add pure-Rust keyboard backlight discovery/control over `/sys/class/leds/*kbd_backlight/{brightness,max_brightness}` (`KbdBacklightStatus`, `read_kbd_backlight_status`, `read_kbd_backlight_status_in`, `set_kbd_backlight_percent`, `adjust_kbd_backlight_percent`) with `upower`/`org.freedesktop.UPower.KbdBacklight` D-Bus fallback when sysfs is root-owned (zero `brightnessctl` needed when UPower exposes `SetBrightness`).
       - Add `MonitorSnapshot { pub display_backlight: BacklightStatus, pub kbd_backlight: KbdBacklightStatus, pub night_light_enabled: bool, pub night_light_kelvin: u32 }` and add `ServiceSlice::Monitor` to `ServiceHub` (`crates/kylver-services/src/lib.rs`) with `ServiceHub::adjust_display_brightness(delta_pct)`, `ServiceHub::adjust_kbd_brightness(delta_pct)`, and `ServiceHub::set_night_light(enabled, kelvin)` methods that bump `slices.monitor` immediately so `monitor.changed` fans out to `kylver.osd` and `kylver.monitor`.
     - In `crates/kylver-services/src/power.rs`:
       - Add `SessionPowerAction` (`Lock`, `Logout`, `Suspend`, `Reboot`, `Shutdown`) and `PowerCapabilities { pub can_suspend: bool, pub can_reboot: bool, pub can_poweroff: bool }`.
       - Add native `zbus` system-bus calls on `org.freedesktop.login1` (`/org/freedesktop/login1`, interface `org.freedesktop.login1.Manager`): `Suspend(true)`, `Reboot(true)`, `PowerOff(true)` plus `CanSuspend()`, `CanReboot()`, `CanPowerOff()` probing, with deterministic in-memory mock recording in `PowerService::offline()`.
  4. **Shell Action & Surface Contracts (`crates/kylver-shell-core/src/surface.rs`):**
     - Add `pub const TOOLTIP_SURFACE_ID: &str = "bar-tooltip";` and `SurfaceSpec::tooltip()` (`role: PanelRole::Hud`, `layer: SurfaceLayer::Overlay`, `keyboard_mode: KeyboardMode::None`, `initially_visible: false`, `glass_blur_px: 0`, `glass_opacity_u8: 255`).
     - Update `ShellAction` variants cleanly:
       - `OpenModal { modal_id: String, args: serde_json::Value }` (breaking internal enum update, replacing bare `OpenModal(String)` — or add `OpenModalWithArgs` alongside helper constructor `ShellAction::open_modal(id)`).
       - `ShowTooltip { owner: String, text: String, anchor_rect: Option<LogicalRect>, monitor_name: Option<String>, monitor_global_id: Option<u32>, is_panel: bool }`
       - `HideTooltip { owner: Option<String> }`
       - `RequestSessionAction { action: SessionPowerAction, skip_confirm: bool }`
       - `ExecuteSessionAction(SessionPowerAction)`
       - `QuitSession` (distinct from `ShellAction::Quit` which exits `kylver-shell` only; wired to `kylver_shell_manager_v1.quit_session` from Component 01)
       - `LockSession` (wired to Component 02 lock request)
- **Done criteria:** `cargo check --workspace --all-targets --all-features` passes; `builtin_catalog_has_unique_valid_default_chords` verifies zero default chord conflicts across all old + new bindings; unit tests cover XF86 `KeyChord::parse` + `format_key_chord` round-trips, mock sysfs keyboard backlight read/write, and `PowerService::offline()` `SessionPowerAction` recording.

---

### Wave 1 — Disjoint Core, Service, Tooltip & OSD Implementations (4 Parallel Workstreams)

#### `WP-07-1`: Compositor Hardware Key Dispatch, Lock-Screen Allowlist & `Mod+1..9` Workflow Parity
- **Owns:** `crates/kylver-luau/src/workflow.rs`, `workflows/keybinds/{manifest.toml,keybinds.luau}`, `crates/kylver-compositor/src/{state.rs,shell_protocol.rs}`, `crates/kylver-settings/src/pages/keybinds.rs`
- **Depends on:** `WP-07-0`
- **Reference sources:** `workflows/keybinds/keybinds.luau:238-279`, `crates/kylver-luau/src/workflow.rs:412-502,561-731`, `crates/kylver-compositor/src/state.rs:2581-2620,3741-3840`, `crates/kylver-settings/src/pages/keybinds.rs:156-175`
- **Tasks:**
  1. **Workflow Runtime & Luau Action Constructors (`crates/kylver-luau/src/workflow.rs`):**
     - Expose all new `kylver.action.*` constructors in `build_kylver_api` (`audio_volume_step`, `audio_toggle_mute`, `audio_toggle_mic_mute`, `media_play_pause`, `media_pause`, `media_next`, `media_prev`, `brightness_step`, `kbd_brightness_step`, `lock_session`, `toggle_bar`, `open_power_menu`, `open_shell_modal`, `notifications_toggle_dnd`, `notifications_dismiss`) and parse them in `parse_single_action`.
     - Map each new action in `required_capability` (`Audio`/`Media`/`Brightness` → `Capability::HardwareControl`; `OpenShellModal`/`ToggleBar`/`Notifications` → `Capability::ShellControl`; `LockSession`/`OpenPowerMenu`/`Quit` → `Capability::SessionControl`).
     - Update `fallback_keybind` (`workflow.rs:437-484`) to bind workspaces **`1..=9`** (`SwitchWorkspace(1..=9)` and `MoveFocusedToWorkspace(1..=9)`) plus baseline XF86 audio/media/brightness/lock keys so even a fallback session without Luau workflows retains full hardware-key ergonomics.
     - Add `WorkflowRegistry::dispatch_key_with_policy(&self, chord, ctx, locked: bool, is_repeat: bool) -> Option<Vec<Action>>`:
       - When `locked == true`: consult `self.overrides.lockscreen` + `action_allowed_when_locked(&action)` and filter/drop any non-allowlisted action before returning.
       - When `is_repeat == true`: filter out non-repeatable actions (`ToggleMute`, `ToggleMicMute`, `MediaPlayPause`, `LockSession`, `OpenShellModal`, `OpenPowerMenu`, `Quit`, etc.) while keeping continuous step actions (`VolumeStep`, `Brightness::Step`, `ResizeFocused`).
  2. **Bundled Default Keybinds Workflow (`workflows/keybinds/{manifest.toml,keybinds.luau}`):**
     - Declare `"hardware.control"` and `"shell.control"` in `workflows/keybinds/manifest.toml`.
     - In `workflows/keybinds/keybinds.luau`:
       - Fix line `268` from `for ws = 1, 5 do` to **`for ws = 1, 9 do`** for both `Mod+<ws>` and `Mod+Shift+<ws>`.
       - Update `window_switch_float_tile` default chord from `"Mod+Shift+V"` to `"Mod+Ctrl+V"`.
       - Bind all `XF86Audio*`, `XF86MonBrightness*`, `XF86KbdBrightness*`, `XF86ScreenSaver`, `Mod+Escape`, `Mod+Shift+V`, `Mod+Period`, `Mod+Shift+T`, `Mod+Shift+N`, `Mod+Ctrl+N`, `Mod+Shift+P`, `Mod+Shift+B`, and `Mod+Slash` via `kylver.chord("<id>", "<default>")` so every one is rebindable in `kylver-settings`.
       - Route `session_quit` (`Mod+Shift+E`) to `open_shell_modal("menu.confirm", { action = "logout" })` (or `quit()` if `defaults.confirm_session_quit == false`).
  3. **Compositor Execution & Lock-Key State Tracking (`crates/kylver-compositor/src/{state.rs,shell_protocol.rs}`):**
     - In `KylverState::handle_key_event` (`state.rs:3741`):
       - Track XKB locked modifiers (`modifiers.caps_lock`, `modifiers.num_lock`) on every key event; when either changes, update `self.keyboard_locks` and call `self.push_shell_state_snapshot()` so `kylver.osd` immediately receives `compositor.changed`.
       - Pass `is_locked = self.is_session_locked()` (Component 02 hook, defaulting `false` when unlocked) and `is_repeat` into `workflow_registry.dispatch_key_with_policy(...)`.
       - Note on un-modified XF86 keys: ensure `KeyChord` is constructed cleanly when `modifiers` has no `Mod/Ctrl/Shift`, and bypass `allow_alt_mod` interference when matching hardware keysyms.
     - In `KylverState::execute_effect` (`state.rs:2581-2620`):
       - `Effect::Audio(cmd)` → `self.shell.send_shell_command(0, "audio", action_tag, &args_json)`
       - `Effect::Media(cmd)` → `self.shell.send_shell_command(0, "media", action_tag, &args_json)`
       - `Effect::Brightness(cmd)` → `self.shell.send_shell_command(0, "brightness", action_tag, &args_json)`
       - `Effect::Notifications(cmd)` → `self.shell.send_shell_command(0, "notifications", action_tag, &args_json)`
       - `Effect::ToggleBar` → `self.shell.send_bar_command("toggle")`
       - `Effect::OpenPowerMenu` → `self.shell.send_shell_command(0, "luau-modal", "open", r#"["menu.power",{}]"#)`
       - `Effect::OpenShellModal { modal_id, args_json }` → `self.shell.send_shell_command(0, "luau-modal", "toggle", &payload_json)`
       - `Effect::LockSession` → invoke Component 02's `self.request_session_lock()` (falling back to notifying `kylver-shell` `"session"` `"lock"` when lock handler is external).
     - Add `ShellProtocolState::send_hardware_command(...)` helper in `shell_protocol.rs` using `seq = 0` fire-and-forget semantics.
  4. **Settings Keybinds Page Sync (`crates/kylver-settings/src/pages/keybinds.rs`):**
     - Verify `KeybindCategory::ALL` renders the new `Hardware & Media` and `System & Overlays` sections with search keywords (`"volume brightness media mute lock clipboard emoji theme power dnd cheatsheet"`).
     - Add a compact `"Allow media & brightness keys on lock screen"` toggle row inside the `Hardware & Media` section bound to `KeybindOverrides.lockscreen`.
- **Done criteria:** `mise run luau-check` passes on `workflows/keybinds/keybinds.luau`; unit & headless compositor tests prove: (a) `Mod+6`..`Mod+9` and `Mod+Shift+6`..`Mod+Shift+9` switch/move windows, (b) `XF86AudioRaiseVolume` / `XF86MonBrightnessUp` emit `kylver_shell_manager_v1.shell_command` without spawning any OS process, (c) when session is locked, `XF86AudioMute` passes when enabled while `Mod+Return` and `Mod+Shift+V` are strictly blocked, and (d) Caps/Num Lock toggles update `CompositorSnapshot.keyboard_locks`.

#### `WP-07-2`: Shell-Side Native Hardware Command Dispatcher & Luau Host API Extensions
- **Owns:** `crates/kylver-shell-core/src/hardware_dispatch.rs` (new), `crates/kylver-shell-core/src/luau_host.rs`, `crates/kylver-luau/src/ext_api.rs`, `types/kylver-shell.d.luau`
- **Depends on:** `WP-07-0`
- **Reference sources:** `crates/kylver-shell-core/src/luau_host.rs:953-982,3049-3153,3314-3355`, `crates/kylver-services/src/{pipewire.rs,media.rs,monitor.rs,power.rs}`
- **Tasks:**
  1. **Native Hardware Command Dispatcher (`crates/kylver-shell-core/src/hardware_dispatch.rs`):**
     - Implement `dispatch_hardware_command(hub: &ServiceHub, dispatcher: &ShellDispatcher, target: &str, action: &str, args: &[String]) -> Result<serde_json::Value, String>` handling:
       - `target == "audio"`:
         - `"volume-step"` (`delta_pct`): reads default sink from `hub.pipewire().snapshot().default_sink()`, computes `next_vol = clamp_volume(cur + delta_pct / 100.0)` (capped at `1.0` unless over-amplification enabled in `ShellConfig`, max `1.5`), calls `hub.pipewire().set_volume(sink.id, next_vol)` on `hub.runtime_handle()` (updating optimistic state immediately so rapid key repeats stay smooth!).
         - `"toggle-mute"`: calls `hub.pipewire().toggle_mute(default_sink.id)`.
         - `"toggle-mic-mute"`: reads `default_source()`, calls `hub.pipewire().toggle_mute(source.id)`.
       - `target == "media"`:
         - `"play-pause"` / `"play"` / `"pause"` / `"next"` / `"previous"`: invokes `hub.media().play_pause()` / `play()` / `pause()` / `next()` / `previous()` asynchronously on `hub.runtime_handle()`.
       - `target == "brightness"`:
         - `"display-step"` (`delta_pct`): calls `hub.adjust_display_brightness(delta_pct)` on a blocking worker, triggering `ServiceSlice::Monitor` → `monitor.changed` event (coordinating with Component 03's DDC/CI backend when no sysfs backlight is present).
         - `"kbd-step"` (`delta_pct`): calls `hub.adjust_kbd_brightness(delta_pct)` on a blocking worker, triggering `monitor.changed`.
       - `target == "notifications"`:
         - `"toggle-dnd"`: toggles `hub.notifications().set_dnd(!current)` and returns `{ dnd }`.
         - `"dismiss-latest"` / `"dismiss-all"`: dismisses active toast(s) via `hub.notifications()`.
       - `target == "session"`:
         - `"lock"` → `dispatcher.dispatch(ShellAction::LockSession)`
         - `"logout"` / `"suspend"` / `"reboot"` / `"shutdown"` → `dispatcher.dispatch(ShellAction::RequestSessionAction { action, skip_confirm })`
  2. **Reactive `monitor.changed` & Keybinds / Session Luau Host Bridges (`crates/kylver-shell-core/src/luau_host.rs`, `crates/kylver-luau/src/ext_api.rs`, `types/kylver-shell.d.luau`):**
     - Wire `ServiceSlice::Monitor` into `slice_to_domain`, `service_event_topic` (`"monitor.changed"`), `snapshot_domain_to_json`, and `wire_service_events_to_extensions`.
     - Expose `shell.monitor` (or `shell.compositor.kbd_brightness_get/set/adjust` + `shell.compositor.night_light_get/set` + `shell.compositor.keybinds()`) in `RealHostBridge` and `ext_api.rs`:
       - `shell.compositor.keybinds()` returns the live merged array of `{ id, chord, default_chord, label, description, category, overridden }` directly from `kylver_luau::BUILTIN_KEYBINDS` + `KeybindOverrides::load_default()` (so `kylver.menu-dialog` renders the keybind cheatsheet with **zero** subprocess forks!).
     - Expose `shell.power.capabilities()` (`{ can_suspend, can_reboot, can_poweroff }`) and `shell.power.session_action(action, skip_confirm?)` in `RealHostBridge` and `ext_api.rs` (gated by `ExtensionCapability::Power`):
       - When `skip_confirm == false` (default), dispatches `ShellAction::RequestSessionAction { action, skip_confirm: false }`.
       - When `skip_confirm == true` (invoked by `kylver.menu-dialog`'s confirmed button), dispatches `ShellAction::ExecuteSessionAction(action)`.
     - Update `UiCommand::ShowTooltip` / `UiCommand::HideTooltip` in `luau_host.rs:2189-2199` to populate the updated `ShellAction::ShowTooltip` (with `owner: ext_id.to_owned()`, `anchor_rect: None` so `HostRuntime` looks up `bar_anchors` for `ext_id`) and `ShellAction::HideTooltip { owner: Some(ext_id.to_owned()) }`.
     - Update `types/kylver-shell.d.luau` with all new `shell.compositor.*`, `shell.monitor.*`, and `shell.power.*` strict Luau signatures.
- **Done criteria:** Unit tests verify `dispatch_hardware_command` drives `ServiceHub::offline()` across audio volume/mute/mic-mute, MPRIS transport, mock sysfs display + keyboard brightness (emitting `ServiceSlice::Monitor`), notification DND/dismiss, and `shell.compositor.keybinds()` returning all `BUILTIN_KEYBINDS` with `KeybindOverrides` applied.

#### `WP-07-3`: Real Bar Widget Anchor Capture, RuneShell Tooltip Geometry & `TooltipSurface` UI
- **Owns:** `crates/kylver-shell-core/src/overlay_host.rs`, `crates/kylver-shell-ui/src/tooltip.rs` (new), `crates/kylver-shell-ui/src/{bar/status_bar.rs,luau_bar.rs,luau_renderer.rs,lib.rs}`
- **Depends on:** `WP-07-0`
- **Reference sources:** `docs/omarchy-bar-parity.md:173-175`, `runeshell/crates/runeshell-core/src/overlay_host.rs:583-700`, `crates/kylver-shell-core/src/overlay_host.rs:17-31,502-645`, `crates/kylver-shell-ui/src/{bar/status_bar.rs:1298-1440,luau_bar.rs:321-360,luau_renderer.rs:2911-2942}`
- **Tasks:**
  1. **RuneShell Tooltip Padding & Geometry Parity (`crates/kylver-shell-core/src/overlay_host.rs`):**
     - Update padding constants to exact RuneShell/Omarchy parity (`docs/omarchy-bar-parity.md:175`):
       - `TOOLTIP_INITIAL_DELAY = 400ms` (retained)
       - `TOOLTIP_WARM_WINDOW = 400ms` (retained)
       - `TOOLTIP_WATCHDOG_INTERVAL = 100ms` (retained)
       - `TOOLTIP_OFFSET_PX = 6.0` (retained)
       - `TOOLTIP_BORDER_WIDTH = 1.0` (retained)
       - **`TOOLTIP_PAD_X = 10.0`** (updated from `8.0`)
       - **`TOOLTIP_PAD_Y = 7.0`** (updated from `4.0`)
     - Verify and extend `compute_tooltip_rect` and `compute_panel_tooltip_rect` (`overlay_host.rs:504-597`) for all 4 bar edges + multi-output bounds clamping:
       - `BarEdge::Top`: centered horizontally on `anchor_rect.x + anchor_rect.width * 0.5`, placed below at `anchor_rect.y + anchor_rect.height + 6.0`
       - `BarEdge::Bottom`: centered horizontally, placed above at `anchor_rect.y - 6.0 - th`
       - `BarEdge::Left`: centered vertically on `anchor_rect.y + anchor_rect.height * 0.5`, placed right at `anchor_rect.x + anchor_rect.width + 6.0`
       - `BarEdge::Right`: centered vertically, placed left at `anchor_rect.x - 6.0 - tw`
       - Panel control (`is_panel == true`): placed below `anchor_rect.y + anchor_rect.height + 6.0`, automatically flipping above (`anchor_rect.y - 6.0 - th`) when `below_y + th > mon_h - 6.0`.
       - Clamp `(x, y)` strictly within `[6.0, max(6.0, mon_w - tw - 6.0)] × [6.0, max(6.0, mon_h - th - 6.0)]` so tooltips never clip off left/right/top/bottom monitor edges on narrow or HiDPI screens.
     - Add `TooltipManager::active_snapshot(&self) -> Option<TooltipSnapshot>` (`{ owner_id, text, rect, border_width, corner_radius, monitor_global_id }`) shared via `Arc<TooltipManager>` between `ShellHost` and `TooltipSurface`.
  2. **Real Widget Anchor Capture in `StatusBar`, `LuauBarExtensions` & `luau_renderer.rs`:**
     - **Built-in `StatusBar` (`crates/kylver-shell-ui/src/bar/status_bar.rs`):**
       - Wire `Arc<BarAnchorRegistry>` into `StatusBarState` (passed via `status_bar_factory_with_zone_indicators`) so `record_layout(key, rect)` translates each built-in bar control (`bar-launcher-btn`, `bar-ws-1..9`, `bar-layout-chip`, `bar-window-count`, `bar-clock`) through `translate_bar_rect_to_monitor_with_bleed(...)` into `BarAnchorRegistry`.
       - Attach `.on_hover_change` to built-in `StatusBar` buttons emitting `ShellAction::ShowTooltip { owner: key, text, anchor_rect: Some(translated), monitor_name, monitor_global_id, is_panel: false }` on hover enter and `ShellAction::HideTooltip { owner: Some(key) }` on leave:
         - Launcher button → `"Start Menu (Mod+Space)"`
         - Active workspace pill → `"Workspace N (<layout>) — Click to cycle layout"`
         - Inactive workspace pill → `"Workspace N (<count> windows)"`
         - Layout chip → `"Active layout: <layout> — Click to cycle"`
     - **Luau Bar & Panel Widgets (`crates/kylver-shell-ui/src/luau_renderer.rs:2911-2942`, `luau_bar.rs`):**
       - Pass the surface's monitor metadata (`monitor_name`, `monitor_global_id`, `bar_edge`, `bar_thickness`, `floating_margins`, `output_size`, `bleed_px`, `is_panel`, `panel_origin`) in `RenderViewCtx`.
       - When a `ViewNode` declares `events.tooltip`, attach an `.on_layout` capture on that exact element storing its translated output-local `LogicalRect` in a small `Arc<Mutex<Option<LogicalRect>>>` cell captured by the `.on_hover_change` closure! That way, even multi-button bar extensions (e.g. `kylver.tray` with 5 icons, `kylver.workspaces` with 9 pills, or `kylver.indicators`) anchor tooltips to the **exact hovered icon** rather than the whole extension bounding box!
       - Emit `ShellAction::ShowTooltip { owner: node_owner_key, text, anchor_rect: captured_rect, monitor_name, monitor_global_id, is_panel }` on `hovered == true` and `ShellAction::HideTooltip { owner: Some(node_owner_key) }` on `hovered == false`.
  3. **`TooltipSurface` Component (`crates/kylver-shell-ui/src/tooltip.rs` & `lib.rs`):**
     - Implement `pub struct TooltipSurface` holding `tooltips: Arc<TooltipManager>`, implementing `ShellComponent`:
       - `spec()`: returns `SurfaceSpec::tooltip()` (`panel_id: "bar-tooltip"`, `role: PanelRole::Hud` [click-through `PointerPassThrough`], `layer: SurfaceLayer::Overlay`, `keyboard_mode: KeyboardMode::None`, `initially_visible: false`, `glass_blur_px: 0`).
       - `interested_slices()`: `&[ServiceSlice::Theme, ServiceSlice::Config]`.
       - `desired_geometry(&self, _output_size, _floating)`: returns `self.tooltips.active_rect().unwrap_or(LogicalRect { x: 0.0, y: 0.0, width: 1.0, height: 1.0 })`.
       - `view(&self, ctx, _cx)`:
         - Reads `self.tooltips.active_snapshot()`. When `None`, returns empty `el()`.
         - Resolves WCAG-compliant surface and text colors from `KylverLook` (`bg = look.kit.alpha(look.bg_popover, 0.96)`, `border = look.border_base`, `fg = look.text_strong` verified `>= 4.5:1` contrast against `bg`, falling back to `readable_accent_ink` if a custom theme produces low contrast).
         - Renders:
           ```rust
           el().key("floating-tooltip-root")
               .w_full()
               .h_full()
               .center()
               .px(TOOLTIP_PAD_X) // 10.0
               .py(TOOLTIP_PAD_Y) // 7.0
               .fill(bg)
               .border(snap.border_width, border) // 1.0
               .radius(look.round(6.0))
               .child(
                   text(&snap.text)
                       .font(look.kit.ty.small.lh(14.0))
                       .color(fg)
                       .align(rune::Align::Center),
               )
           ```
     - Re-export `TooltipSurface` and `TOOLTIP_SLICES` from `crates/kylver-shell-ui/src/lib.rs`.
- **Done criteria:** Unit tests verify: (a) `TOOLTIP_PAD_X == 10.0`, `TOOLTIP_PAD_Y == 7.0`, `TOOLTIP_OFFSET_PX == 6.0`, `TOOLTIP_BORDER_WIDTH == 1.0`, (b) clamping across all 4 `BarEdge`s (`Top`, `Bottom`, `Left`, `Right`) and panel flip-above near bottom screen edge, (c) multi-button Luau extension captures distinct per-icon `anchor_rect`s rather than `[0, 0, 1, 1]`, and (d) `TooltipSurface` renders non-zero Rune instances with `PanelRole::Hud` + `SurfaceLayer::Overlay` + `KeyboardMode::None` and WCAG `>= 4.5:1` text contrast across all bundled dark and light presets.

#### `WP-07-4`: Multi-Domain Reactive OSD (`extensions/kylver.osd`)
- **Owns:** `extensions/kylver.osd/{manifest.toml,init.luau}`
- **Depends on:** `WP-07-0`
- **Reference sources:** `extensions/kylver.osd/{manifest.toml,init.luau}`, `crates/kylver-shell-core/src/luau_host.rs:3337-3354`
- **Tasks:**
  1. **Manifest Capabilities & Per-Domain Settings (`extensions/kylver.osd/manifest.toml`):**
     - Expand `capabilities = ["ui", "ipc", "timer", "pipewire", "power", "compositor"]` (adding `"monitor"` if registered as a distinct capability, or using `"compositor"` + `"monitor.changed"` topic).
     - Add `[defaults]` & `[[settings_schema]]` booleans so users can selectively disable noisy OSD domains in `kylver-settings`:
       - `show_volume = true`
       - `show_mic = true`
       - `show_brightness = true`
       - `show_kbd_brightness = true`
       - `show_kbd_layout = true`
       - `show_lock_keys = true`
       - `show_power_profile = true`
       - `show_night_light = true`
  2. **Per-Domain Deduplication & Startup-Hydration Guard (`extensions/kylver.osd/init.luau`):**
     - Define a strict Luau `DomainState` helper:
       ```lua
       type DomainTracker = {
           hydrated: boolean,
           last_fingerprint: string?,
           was_available: boolean,
       }
       ```
     - Implement `update_domain(tracker: DomainTracker, available: boolean, fingerprint: string): boolean`:
       - If `not available`: set `tracker.was_available = false`; return `false` (never flash an OSD when a daemon disconnects).
       - If `not tracker.hydrated` or `not tracker.was_available`: record `tracker.hydrated = true`, `tracker.was_available = true`, `tracker.last_fingerprint = fingerprint`; return `false` (**suppress startup & service-reconnect hydration**).
       - If `tracker.last_fingerprint == fingerprint`: return `false` (**deduplicate identical snapshots**).
       - Otherwise update `tracker.last_fingerprint = fingerprint` and return `true` (show OSD!).
     - Subscribe in `M.init(ctx)` to:
       - `shell.on("osd.*")`
       - `shell.pipewire.on_change()` (`pipewire.changed`)
       - `shell.on("monitor.changed")`
       - `shell.compositor.on_change()` (`compositor.changed`)
       - `shell.power.on_change()` (`power.changed`)
     - Seed initial baselines in `M.init(ctx)` from synchronous `shell.pipewire.audio_status()`, `shell.compositor.brightness_get()`, `shell.compositor.kbd_brightness_get()`, `shell.compositor.snapshot()`, and `shell.power.state()`.
  3. **All 7 Reactive OSD Domains & RuneShell Pill Styling (`extensions/kylver.osd/init.luau`):**
     - **Default Sink (Speaker):** `extract_default_sink_reading(payload)` → `icon = "volume"`, `label = muted ? "Muted" : "Volume"`, `percent = 0..=150`, `muted`, warning border/bar tint when `percent > 100`.
     - **Default Source (Microphone):** `extract_default_source_reading(payload)` (`snap.default_source_id` / `snap.sources`) → `icon = "mic"`, `label = muted ? "Mic Muted" : "Microphone"`, `percent = 0..=150`, `muted`, glyph `󰍭` / `󰍬`.
     - **Display Brightness (`monitor.changed`):** `display_backlight.available == true` → `icon = "brightness"`, `label = "Brightness"`, `percent = 1..=100`, dynamic sun glyph (`󰃞` `<= 33%`, `󰃟` `<= 66%`, `󰃠` `> 66%`).
     - **Keyboard Brightness (`monitor.changed`):** `kbd_backlight.available == true` → `icon = "keyboard-brightness"`, `label = "Keyboard"`, `percent = 0..=100`, glyph `󰌌`.
     - **XKB Keyboard Layout (`compositor.changed`):** reads `payload.xkb_layout` (`short` / `name` / `index`) → `icon = "keyboard"`, `label = short ~= "" ? short .. " · " .. name : name`, no progress bar.
     - **Caps Lock & Num Lock (`compositor.changed`):** reads `payload.keyboard_locks` (`caps_lock`, `num_lock`) tracked independently → `icon = "caps-lock"` (`󰪛`) `"Caps Lock On"` / `"Caps Lock Off"` (muted style when Off), `icon = "num-lock"` (`󰎠`) `"Num Lock On"` / `"Num Lock Off"`.
     - **Power Profile (`power.changed`):** reads `payload.power_profiles.active_profile` → `"power-saver"` (`󰌪` `"Power Saver"`), `"balanced"` (`󰾅` `"Balanced"`), `"performance"` (`󰓅` `"Performance"`).
     - **Night Light (`monitor.changed` / `compositor.changed`):** reads `night_light_enabled` + `night_light_kelvin` → enabled: `icon = "night-light"` (`󰖔`), `label = "Night Light"`, `progress_text = string.format("%dK", kelvin)`, `percent` mapped across `2000K..=6500K`; disabled: `label = "Night Light Off"`, `muted = true`, no progress bar.
     - Retain explicit imperative topics (`osd.show`, `osd.volume`, `osd.brightness`, `osd.close`, `osd.hide`) and IPC actions (`ping`, `show`, `volume`, `brightness`, `close`, `state`).
- **Done criteria:** `mise run luau-check` passes cleanly on `extensions/kylver.osd/init.luau`; headless Luau extension tests verify: (a) initial snapshot hydration across all 7 domains emits zero OSD pills (`render_hud == nil`), (b) service reconnect `available: false -> true` suppresses spurious OSD, (c) subsequent change in each of the 7 domains renders a valid bottom-center `ViewNode` pill with expected glyph/label/progress and auto-dismisses after `timeout_ms` via virtual timers, and (d) disabling `show_lock_keys = false` suppresses Caps/Num Lock pills while preserving volume/brightness.

---

### Wave 2 — `ShellHost` Integration, Utility Modal & Session Confirmation (3 Parallel Workstreams)

#### `WP-07-5`: `ShellHost` Wiring for Hardware Dispatch, Real Tooltips, Modal Args & Session Actions
- **Owns:** `crates/kylver-shell-core/src/host.rs`
- **Depends on:** `WP-07-1`, `WP-07-2`, `WP-07-3`
- **Reference sources:** `crates/kylver-shell-core/src/host.rs:530-555,1023-1086,1441-1553,1801-1846,2160-2220`
- **Tasks:**
  1. **Hardware Command Routing in `HostRuntime::handle_shell_command` (`host.rs:1801-1846`):**
     - Route targets `"audio"`, `"media"`, `"brightness"`, `"notifications"`, and `"session"` directly to `crate::hardware_dispatch::dispatch_hardware_command(&self.hub, &self.dispatcher, target, action, &args)`.
     - Skip sending `self.wayland.shell_reply(...)` when `seq == 0` (fire-and-forget compositor keybind dispatch) while preserving full replies for `kylverctl shell` (`seq > 0`).
  2. **Real Floating Tooltip Coordinator & Watchdog (`host.rs:1023-1086,1519-1533,2160-2220`):**
     - Store `tooltips: Arc<TooltipManager>` on `ShellHost` / `HostRuntime` and expose `ShellHost::tooltips(&self) -> Arc<TooltipManager>` so `main.rs` passes the exact same handle into `TooltipSurface`.
     - Track `hovered_panel_id: Option<String>` and `hovered_panel_surface: Option<SurfaceKey>` in `HostRuntime`:
       - On `WaylandEvent::PointerMove { surface_id, .. }`: update `hovered_panel_id`; if `self.tooltips.pending_or_visible_request()` exists, call `self.tooltips.hover_heartbeat(&req.owner_id, now)`.
       - On `WaylandEvent::PointerLeave { surface_id }`: clear `hovered_panel_id` if matching and call `let cmd = self.tooltips.dismiss(now, true); self.apply_tooltip_command(cmd);` (preserving the `400ms` warm-handoff window when gliding across bar elements or gaps!).
       - On `WaylandEvent::PointerButton { pressed: true, .. }`: immediately call `let cmd = self.tooltips.dismiss(now, false); self.apply_tooltip_command(cmd);` so tooltips vanish cleanly on click.
     - Replace the dummy `[0.0, 0.0, 1.0, 1.0]` handler at `host.rs:1519-1533`:
       - On `ShellAction::ShowTooltip { owner, text, anchor_rect, monitor_name, monitor_global_id, is_panel }`:
         - Resolve `anchor`: use explicit `anchor_rect`, else look up `self.bar_anchors.get(monitor_name.as_deref(), monitor_global_id, &owner).or_else(|| self.bar_anchors.any_for_owner(&owner))`, else fall back to `fallback_anchor_for_section(...)`.
         - Resolve `monitor_size` and `monitor_global_id` from `self.outputs` matching `monitor_global_id` or `monitor_name`, falling back to focused output (never hardcoded `1440×900` when real outputs exist!).
         - Call `let cmd = self.tooltips.hover_enter(request, Instant::now()); self.apply_tooltip_command(cmd);`.
       - On `ShellAction::HideTooltip { owner }`:
         - If `owner` is `Some(id)`, call `self.tooltips.hover_leave(&id, Instant::now())`; else `self.tooltips.dismiss(Instant::now(), false)`. Apply resulting `TooltipCommand`.
     - Fix `tick_timers` (`host.rs:2211-2219`):
       - Compute real `hover_alive = self.hovered_panel_id.is_some()`.
       - Apply the returned `TooltipCommand` from `watchdog_tick(now, hover_alive)` / `tick(now)` via `self.apply_tooltip_command(cmd)`!
     - Implement `HostRuntime::apply_tooltip_command(&mut self, cmd: TooltipCommand)`:
       - `TooltipCommand::Show(req)`: retrieve `rect = self.tooltips.active_rect()` (computed by `TooltipManager::apply_geometry` via `compute_request_tooltip_rect`), update `TOOLTIP_SURFACE_ID` panel's `logical_size = (rect.width, rect.height)`, call `driver.set_viewport((rect.width, rect.height), panel.scale)`, `sync_panel_properties(&mut panel, rect)` (issuing exact `kylver_shell_panel_v1.set_geometry(x, y, w, h)`), `set_panel_visibility(TOOLTIP_SURFACE_ID, true)`, and refresh its `SurfaceContext` so Rune renders the updated text immediately.
       - `TooltipCommand::Hide`: `self.set_panel_visibility(TOOLTIP_SURFACE_ID, false)`.
       - `TooltipCommand::ScheduleTick(_)` / `TooltipCommand::Noop`: handled naturally by `next_timeout`.
  3. **Structured Modal Args & Session Action Execution (`host.rs:1441-1553`):**
     - Update `ShellAction::OpenModal { modal_id, args }` to forward `[modal_id, args.to_string()]` to `LUAU_MODAL_SURFACE_ID`'s `on_command("open", ...)`.
     - Handle `ShellAction::RequestSessionAction { action, skip_confirm }`:
       - If `action == SessionPowerAction::Lock`: dispatch `ShellAction::LockSession` immediately (no confirmation needed).
       - If `skip_confirm || !self.latest_snapshot.config.session.confirm_power_actions`: dispatch `ShellAction::ExecuteSessionAction(action)`.
       - Otherwise open `kylver.menu-dialog` in `confirm` mode with `{ mode = "confirm", session_action = action.as_str(), countdown_secs = cfg.confirm_countdown_secs }`, dismissing StartMenu and any open bar popout first so the modal receives clean `KeyboardMode::Exclusive` focus.
     - Handle `ShellAction::ExecuteSessionAction(action)`:
       - `Logout` → `self.wayland.quit_session()` (Component 01 protocol request; falls back to `self.should_quit = true` only in standalone/test harness without compositor support).
       - `Lock` → `self.wayland.lock_session()` (Component 02 protocol request).
       - `Suspend` / `Reboot` / `Shutdown` → spawn async `self.hub.power().execute_session_action(action)` on Tokio runtime (logging structured error & showing an error toast if `logind` rejects or lacks privilege).
- **Done criteria:** Deterministic `MockTransport` unit tests in `crates/kylver-shell-core/src/host.rs` verify: (a) `ShowTooltip` with real anchor schedules a `400ms` timer, shows `bar-tooltip` at exact clamped `set_geometry(x, y, w, h)` on `tick(t0 + 400ms)`, switches in `0ms` during warm handoff to a neighbor widget, hides on `PointerLeave` / `PointerButton` / `100ms` stale watchdog, (b) `ShellCommand(seq=0, "audio", "volume-step", ...)` updates `PipeWireService` with zero `shell_reply`, and (c) `RequestSessionAction(Reboot, false)` opens `kylver.menu-dialog` in `confirm` mode while `ExecuteSessionAction(Logout)` invokes `quit_session`.

#### `WP-07-6`: `LuauModalSurface` JSON Argument Handoff & `extensions/kylver.menu-dialog`
- **Owns:** `crates/kylver-shell-ui/src/luau_modal.rs`, `extensions/kylver.menu-dialog/{manifest.toml,init.luau,confirm.luau}` (new)
- **Depends on:** `WP-07-0`, `WP-07-2`
- **Reference sources:** `crates/kylver-shell-ui/src/luau_modal.rs:183-279`, `runeshell/extensions/runeshell.menu-dialog/{manifest.toml,init.luau}`, `runeshell/extensions/omarchy.theme-picker/confirm.luau`
- **Tasks:**
  1. **Pass Real JSON Arguments & Live Output Metrics in `LuauModalSurface` (`crates/kylver-shell-ui/src/luau_modal.rs`):**
     - In `LuauModalSurface::on_command` (`luau_modal.rs:194-275`):
       - Parse `args.get(1)` (when present) as `serde_json::Value` (`serde_json::from_str`), falling back to `serde_json::json!({})` when omitted; also record the invoked alias (`requested`, e.g. `"menu.keybindings"`, `"menu.confirm"`, `"menu.power"`, `"menu.input"`, `"menu.select"`) in `args["_command"]` when `args["mode"]` is absent so command aliases automatically select the right mode!
       - Populate `ActiveModal.args` and `ModalCtx.args` with the parsed JSON object instead of hardcoded `json!({})`.
       - Store last-seen `(output_name, output_size, scale, is_light, corner_radius, reduce_motion)` from `on_context` so `on_modal_open` receives real output dimensions and theme flags rather than hardcoded `1920×1080`.
  2. **Port & Enhance `extensions/kylver.menu-dialog/`:**
     - **`manifest.toml`:**
       ```toml
       id = "kylver.menu-dialog"
       name = "Menu Dialog"
       version = "1.0.0"
       description = "Framed Rune utility modal for option selection, text input, keybind cheatsheet, power menu, and action confirmation"
       entry = "init.luau"
       kinds = ["modal"]
       capabilities = ["fs", "process", "ui", "ipc", "compositor", "power", "timer"]

       [modal]
       placement = "center"
       max_width_fraction = 0.90
       max_height_fraction = 0.85
       keys = "exclusive"
       backdrop_dim = true
       dismiss_on_outside_click = true
       dismiss_on_escape = false
       chrome = "card"
       preload_on_start = false
       commands = [
         "menu-dialog",
         "menu.select",
         "menu.input",
         "menu.keybindings",
         "menu.confirm",
         "menu.power",
       ]
       ```
     - **`init.luau` (`--!strict`):**
       - Port RuneShell's `select` (single & multi-select, fuzzy prefix/substring/subsequence scoring, `MAX_VISIBLE_ROWS = 12`, atomic `selectionFile` + `doneFile` settlement on submit, Escape, outside click, `on_modal_close`, re-open, or `destroy` so callers never hang) and `input` (single-line text input with UTF-8 backspace, placeholder, password masking).
       - Port `keybindings` mode and **replace** the RuneShell `omarchy-menu-keybindings --records` subprocess call (`runeshell.menu-dialog/init.luau:708`) with native **`shell.compositor.keybinds()`** — grouping rows cleanly by `Shell & Apps`, `Windows & Layout`, `Workspaces & Session`, `Hardware & Media`, `System & Overlays`, with live fuzzy search across chord, label, description, and category.
       - Add **`power` mode** (`menu.power`, invoked by `Mod+Shift+P`): compact `380px` option list with Nerd Font icons (`󰌾 Lock`, `󰤄 Suspend`, `󰍃 Log Out`, `󰜉 Reboot`, `󰐥 Shut Down`), capability-filtered via `shell.power.capabilities()` (greying out unavailable Suspend/Reboot/PowerOff with explanation subtext). Selecting `Lock` executes immediately; selecting any destructive action (`Suspend`, `Logout`, `Reboot`, `Shutdown`) transitions in-place to `mode = "confirm"` without modal flicker!
       - Delegate **`confirm` mode** (`menu.confirm`) rendering to `confirm.luau`.
     - **`confirm.luau` (`--!strict`, matching `runeshell/extensions/omarchy.theme-picker/confirm.luau`):**
       - Compact `380–420px` framed card (`padding = { v = 20, h = 24 }`, `gap = 16`, concentric corner radius capped at `12px`, `pop` spring transition respecting `reduce_motion`).
       - Displays domain icon (`󰍃`/`󰤄`/`󰜉`/`󰐥`/`󰀪`), strong title (e.g. `"Shut Down System?"`, `"Log Out of Kylver?"`), concise explanatory detail (and optional countdown readout `"Proceeding automatically in 12s..."` driven by `shell.timer.every_ms(1000, "menu_dialog.confirm_tick")`, cancelled deterministically on Escape/Cancel/Close/Destroy).
       - Action row with `Cancel` (`ghost` / `primary` when focused) and destructive primary button (`danger` variant, e.g. `"Shut Down"`, `"Reboot"`, `"Log Out"`, `"Suspend"`):
         - Default focus lands on **Confirm** for deliberate `Mod+Shift+P` → select → `Enter` flow (or configurable `default_focus = "cancel"` for accidental-press safety on `Mod+Shift+E`!).
         - Full keyboard control: `Left`/`Right`/`h`/`l`/`Tab` switches focused button, `Enter` executes focused button, `Escape` always cancels cleanly and settles `doneFile` if present.
- **Done criteria:** `mise run luau-check` passes on `extensions/kylver.menu-dialog/{init,confirm}.luau`; Rust tests in `luau_modal.rs` and extension tests verify: (a) `LuauModalSurface::on_command("open", &["menu.confirm", json_args])` delivers parsed JSON args to `on_modal_open`, (b) `select` / `input` settle `selectionFile` + `doneFile` on submit, Escape, outside click, and destroy, (c) `keybindings` mode populates from `shell.compositor.keybinds()` with zero process spawns and filters accurately, (d) `power` → `confirm` transition works via keyboard (`Down`, `Enter`, `Enter`) and calls `shell.power.session_action(action, true)`, and (e) countdown timer ticks and auto-confirms under virtual timers and cancels cleanly on `Escape`.

#### `WP-07-7`: StartMenu & `kylver.power` Unified Session Confirmation Wiring
- **Owns:** `crates/kylver-shell-ui/src/start_menu/{state.rs,view.rs}`, `extensions/kylver.power/{init.luau,panel.luau}`
- **Depends on:** `WP-07-0`
- **Reference sources:** `crates/kylver-shell-ui/src/start_menu/state.rs:1745-1784`, `crates/kylver-shell-ui/src/start_menu/mod.rs:655-680`, `extensions/kylver.power/{init.luau,panel.luau}`
- **Tasks:**
  1. **StartMenu Power Route Migration (`crates/kylver-shell-ui/src/start_menu/{state.rs,view.rs}`):**
     - Refactor `StartMenuState::trigger_power_action` (`start_menu/state.rs:1745-1784`):
       - Remove all hardcoded `ShellAction::LaunchApp { program: "systemctl" | "loginctl", ... }` subprocess spawns and remove bare `ShellAction::Quit` for Logout!
       - Emit `self.dismiss(tx)` followed by:
         - `PowerActionKind::Lock` → `ShellAction::RequestSessionAction { action: SessionPowerAction::Lock, skip_confirm: true }`
         - `PowerActionKind::Logout` → `ShellAction::RequestSessionAction { action: SessionPowerAction::Logout, skip_confirm: false }`
         - `PowerActionKind::Suspend` → `ShellAction::RequestSessionAction { action: SessionPowerAction::Suspend, skip_confirm: false }`
         - `PowerActionKind::Reboot` → `ShellAction::RequestSessionAction { action: SessionPowerAction::Reboot, skip_confirm: false }`
         - `PowerActionKind::Shutdown` → `ShellAction::RequestSessionAction { action: SessionPowerAction::Shutdown, skip_confirm: false }`
       - Support Shift-click / Shift+Enter shortcut (`skip_confirm: true`) for power users who want instant execution.
     - Update existing StartMenu unit test (`crates/kylver-shell-ui/src/start_menu/mod.rs:655-680`) to assert `ShellAction::RequestSessionAction { action: SessionPowerAction::Logout, skip_confirm: false }` instead of `ShellAction::Quit`.
  2. **Session Action Strip in `extensions/kylver.power/` (`init.luau`, `panel.luau`):**
     - Add a compact Rune-styled `"Session"` footer strip inside `extensions/kylver.power/panel.luau` (5 icon buttons with tooltips: Lock `󰌾`, Suspend `󰤄`, Log Out `󰍃`, Reboot `󰜉`, Shut Down `󰐥`, capability-gated via `shell.power.capabilities()`).
     - Handle `session_action` in `extensions/kylver.power/init.luau`: close the `kylver.power` popout panel (`shell.ui.close_panel(EXT_ID)`) and invoke `shell.power.session_action(action, false)` so all destructive actions open the exact same `kylver.menu-dialog` confirmation prompt!
- **Done criteria:** `mise run luau-check` passes on `extensions/kylver.power/{init,panel}.luau`; StartMenu tests confirm zero `systemctl`/`loginctl` `LaunchApp` emissions and verify `RequestSessionAction` dispatch for all 5 `PowerActionKind` variants; `kylver.power` extension tests verify session footer rendering and confirmation delegation.

---

### Wave 3 — Mounting, Two-Process E2E & Verification Gate (Sequential Cutover)

#### `WP-07-8`: `kylver-shell` Surface Mounting, End-to-End Integration Suite & Parity Verification
- **Owns:** `crates/kylver-shell/src/main.rs`, `crates/kylver-compositor/tests/`, `crates/kylver-shell-core/tests/`, `crates/kylver-shell-ui/tests/`
- **Depends on:** `WP-07-4`, `WP-07-5`, `WP-07-6`, `WP-07-7`
- **Reference sources:** `crates/kylver-shell/src/main.rs:191-379`
- **Tasks:**
  1. **Unconditional `TooltipSurface` Mount (`crates/kylver-shell/src/main.rs`):**
     - Mount `TooltipSurface::new(host.tooltips())` under `TOOLTIP_SURFACE_ID` (`"bar-tooltip"`) right alongside `NotificationToastSurface` and `CaptureHudSurface` (outside `if !cli.no_extensions` so built-in `StatusBar` buttons always have live floating tooltips even in `--no-extensions` mode).
     - Pass `host.bar_anchors()` into `status_bar_factory_with_zone_indicators(...)` so built-in `StatusBar` widget rects populate `BarAnchorRegistry` alongside `LuauBarExtensions`.
     - Verify `extensions/kylver.menu-dialog` is discovered and loaded cleanly in bundled extension startup tests (`build_shell_bundle`).
  2. **End-to-End Automated Test Suite:**
     - **Two-process E2E (`crates/kylver-compositor/tests/`):**
       - Inject `XF86AudioRaiseVolume`, `XF86AudioMute`, `XF86AudioMicMute`, `XF86AudioPlay`, `XF86MonBrightnessUp`, `Mod+6`, `Mod+Shift+9`, `Mod+Shift+P`, `Mod+Slash`, `Mod+Shift+B` into `KylverState::handle_key_event` connected to a live `kylver-shell` harness and assert end-to-end state updates + OSD visibility + `kylver.menu-dialog` modal appearance.
       - Verify lock-screen gating: enable simulated session lock → confirm `XF86AudioRaiseVolume` dispatches while `Mod+Return`, `Mod+Shift+V`, and `Mod+Shift+P` are blocked.
     - **Tooltip E2E (`crates/kylver-shell-core/tests/` + `crates/kylver-shell-ui/tests/`):**
       - Verify pointer hover over a `StatusBar` workspace pill and a Luau bar extension icon captures real non-dummy `LogicalRect`s, stays hidden at `399ms`, reveals `bar-tooltip` at `400ms` with `set_geometry` offset `6px` below the widget, switches at `0ms` to a neighboring widget within the `400ms` warm window, and hides on `PointerLeave`, `PointerButton`, and `100ms` stale watchdog expiry.
       - Verify compositor hit-testing skips `bar-tooltip` (`PanelRole::Hud`), preventing hover-oscillation flicker.
     - **Session Confirmation E2E:**
       - Trigger `StartMenu::trigger_power_action(PowerActionKind::Logout)` → assert `kylver.menu-dialog` opens in `confirm` mode → press `Escape` (assert session stays alive) → re-open → press `Enter` (assert `quit_session` request arrives at compositor).
     - **Multi-Domain OSD Startup Suppression E2E:**
       - Boot shell with all services hydrating asynchronously → assert `kylver.osd` stays hidden (`visible == false`) through initial hydration → trigger mic mute, display brightness, keyboard brightness, Caps Lock, XKB layout, power profile, and Night Light changes → assert each renders the expected OSD pill and auto-dismisses.
- **Done criteria:** Full `mise run check` (`fmt`, `clippy`, `doc`, `test`, `deny`, `typos`, `luau-check`) passes with zero warnings and zero regressions.

---

## Verification Matrix

| Verification Layer | Command / Harness | What It Validates |
| --- | --- | --- |
| **Pure Unit Tests (`kylver-core`, `kylver-luau`)** | `cargo test -p kylver-core -p kylver-luau` | XF86 `KeyChord::parse` & `format_key_chord`, zero default conflicts in `BUILTIN_KEYBINDS`, `Mod+1..9` workflow + fallback bindings, `LockscreenKeybindPolicy`, `allow_when_locked` / `repeatable` filtering |
| **Service Unit Tests (`kylver-services`)** | `cargo test -p kylver-services` | Mock sysfs keyboard backlight (`/sys/class/leds/*kbd_backlight`), `ServiceSlice::Monitor` revision bump, `PowerService::offline()` `SessionPowerAction` & `PowerCapabilities` |
| **Shell Core & Tooltip State Machine (`kylver-shell-core`)** | `cargo test -p kylver-shell-core` | `TOOLTIP_PAD_X=10`, `TOOLTIP_PAD_Y=7`, 4-edge + panel flip-above + multi-output clamping, `400ms`/`0ms`/`100ms` watchdog lifecycle with real `hover_alive`, `hardware_dispatch` zero-fork execution, `RequestSessionAction` → `kylver.menu-dialog` → `quit_session` |
| **UI & Luau Extension Tests (`kylver-shell-ui`, `kylver-shell`)** | `cargo test -p kylver-shell-ui -p kylver-shell` | `TooltipSurface` WCAG contrast & Rune layout, per-icon `on_layout` anchor capture in `StatusBar` + `LuauBarExtensions`, `LuauModalSurface` JSON args handoff, `kylver.osd` 7-domain startup suppression + deduplication, `kylver.menu-dialog` all 5 modes (`select`, `input`, `keybindings`, `power`, `confirm`) + atomic `doneFile` settlement, `StartMenu` & `kylver.power` confirmation flow |
| **Compositor & Two-Process E2E (`kylver-compositor`)** | `cargo test -p kylver-compositor` | `handle_key_event` XF86 dispatch over `kylver_shell_v1`, lock-screen allowlist enforcement, Caps/Num Lock snapshot broadcasts, `PanelRole::Hud` pointer pass-through on `bar-tooltip`, zero process spawns for media/volume keys |
| **Strict Luau Static Analysis** | `mise run luau-check` | `--!strict` type checking of `workflows/keybinds/keybinds.luau`, `extensions/kylver.osd/init.luau`, `extensions/kylver.menu-dialog/{init,confirm}.luau`, and `extensions/kylver.power/{init,panel}.luau` against `types/*.d.luau` |
| **Nested & Bare-Metal Manual Smoke** | `mise run dev` & `mise run vt:release` | Physical laptop/keyboard `XF86Audio*` / `XF86MonBrightness*` / `XF86KbdBrightness*` keys with live PipeWire & sysfs; bar tooltip warm-handoff glide across top/bottom/left/right & floating bar; `Mod+Shift+P` → Shutdown Cancel/Confirm; `Mod+Slash` live keybind cheatsheet |

---

## Key Technical Risks & Mitigations

| Risk | Impact | Mitigation |
| --- | --- | --- |
| **Tooltip hover oscillation / flicker loop** | If the floating tooltip surface intercepts pointer events, hovering near the bar edge causes `PointerLeave(bar)` → `HideTooltip` → `PointerEnter(bar)` infinite flicker | Mount `TooltipSurface` with `PanelRole::Hud` (`SurfaceLayer::Overlay`, `KeyboardMode::None`), which is already strictly skipped during compositor pointer hit-testing (`state.rs:1864`, `drm.rs:2891`, `nested.rs:1028`), plus keep a `6px` gap (`TOOLTIP_OFFSET_PX = 6.0`) off the anchor rect. |
| **Spurious OSD storm on login or daemon restart** | Initial PipeWire, UPower, backlight, and compositor snapshots arriving over the first ~500ms after login could flash 4–5 overlapping OSD pills | Enforce per-domain `DomainTracker` startup and `available: false -> true` re-hydration suppression in `extensions/kylver.osd/init.luau`, verified with multi-domain async hydration tests. |
| **Lock-screen keybind privilege escalation** | An accidental bypass while `ext-session-lock-v1` is active could let an attacker open a terminal (`Mod+Return`), clipboard history (`Mod+Shift+V`), or power menu (`Mod+Shift+P`) | Gate hardware key dispatch on an explicit allowlist (`allow_when_locked = true` ONLY on audio/media/brightness actions + user `[lockscreen]` opt-in), enforced directly in `kylver-compositor` before any workflow callback runs. |
| **`Mod+Shift+V` collision breaking existing tests or user muscle memory** | `window_switch_float_tile` currently uses `Mod+Shift+V`, colliding with Clipboard History (`Mod+Shift+V`) | Reassign `window_switch_float_tile` to `Mod+Ctrl+V`, update `BUILTIN_KEYBINDS` and `workflows/keybinds/keybinds.luau` together in `WP-07-0`/`WP-07-1`, and rely on `builtin_catalog_has_unique_valid_default_chords` CI test to guarantee zero canonical collisions. |
| **Rapid hardware key repeat flooding Tokio / PipeWire / sysfs** | Holding `XF86AudioRaiseVolume` or `XF86MonBrightnessUp` at 30 Hz repeat rate could queue slow blocking writes and lag OSD feedback | Use `PipeWireService::set_volume_optimistic` immediately on each step and coalesce/debounce in-flight sysfs/DDC backlight writes in `hardware_dispatch.rs` (latest-target-wins single worker slot), while ignoring repeats on discrete toggle keys (`Mute`, `PlayPause`, `Lock`). |
| **`kylver.menu-dialog` blocking external IPC callers on Escape or crash** | Scripts or CLI tools awaiting `doneFile` would hang indefinitely if a modal is dismissed via outside-click, Escape, replacement, or hot-reload | Preserve RuneShell's `settle_request` invariant across every exit path (`submit`, `cancel`, `Escape`, `on_modal_close`, `on_modal_open` re-entry, and `destroy`) and test every path explicitly in `WP-07-6`. |
| **Multi-output tooltip placement on heterogeneous scale / geometry monitors** | Tooltip placed using primary monitor dimensions clips off a smaller secondary monitor or appears on the wrong output | Carry `(monitor_name, monitor_global_id)` on `TooltipRequest`, resolve dimensions from `HostRuntime.outputs`, clamp to `[6.0, mon_w - tw - 6.0] × [6.0, mon_h - th - 6.0]`, and pass the target output when updating `bar-tooltip` geometry (coordinating cleanly with Component 03's multi-output `OutputRegistry`). |

---

## Global Definition of Done

Every work package (`WP-07-0` through `WP-07-8`) MUST satisfy:
1. `mise run fmt` — zero formatting diffs.
2. `mise run clippy` — `cargo clippy --workspace --all-targets --all-features -- -D warnings`.
3. `mise run doc` — `RUSTDOCFLAGS='-D warnings'`.
4. `mise run test` — all existing and new unit, extension, and headless/two-process integration tests pass cleanly.
5. `mise run deny` — zero crate-layering, license, or advisory violations.
6. `mise run typos` & `mise run luau-check` — all `.luau` files strict-typed against `types/*.d.luau`.
7. Zero new `unsafe` code introduced by Component 07, zero bash/`wpctl`/`playerctl`/`systemctl` subprocess forks in the hardware-key or session-action paths, and `kylver-shell` remains strictly `0 MiB` GPU memory.
