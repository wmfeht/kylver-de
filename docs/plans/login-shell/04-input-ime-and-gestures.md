# Component 04: Input Stack (`libinput` Config, XKB Switching, IME & Gestures/Touch)

> **Parent Roadmap:** [`docs/plans/login-shell/README.md`](./README.md) (`C04` — Priority **P1 — Daily-Driver Core**)
> **Scope:** Bring `kylver-de` from hardcoded default XKB/libinput settings and keyboard+pointer-only forwarding to a complete, live-reconfigurable Linux Wayland input stack: declarative layered `input.toml`, hotplug `libinput` device configuration, runtime XKB layout switching with VT-switch modifier hygiene, full Wayland IME (`zwp_text_input_v3`, `zwp_input_method_v2`, `zwp_virtual_keyboard_manager_v1`) with candidate popup rendering and `kylver-shell`/`kylver-settings` text-field integration, `wl_touch` + `zwp_pointer_gestures_v1` + `zwp_tablet_v2`, and dynamic HiDPI cursor theme/size reloading.
>
> **Upstream Dependencies:** `C01` (session activation environment) and `C03` (per-output `OutputId` & fractional `scale_120` for HiDPI cursors and touch/tablet output mapping; `C04` works cleanly on single-output today and scales automatically once `C03`'s `OutputRegistry` lands).
> **Downstream Consumers:** `C07` (layout-switch OSD & hardware key hygiene), `C08` (`kylver.keyboard-layout` bar extension synchronized with Fcitx5 + compositor XKB state), and `C09` (`kylver-settings` Input page writing `~/.config/kylver/input.toml` and invoking `kylverctl input`).

---

## Current State vs. Target State

| Capability | Current State in `kylver-de` | Target State (End of Component 04) |
| --- | --- | --- |
| **Declarative Input Config (`input.toml`)** | Absent; no `input.toml` schema in `kylver-tokens` or `/usr/share/kylver/` | Layered immutable `/usr/share/kylver/input.toml` + sparse `~/.config/kylver/input.toml` in `kylver-tokens` with atomic write-temp-rename `InputConfigStore` and live `ThemeWatcher` (`notify`) hot-reload in `kylver-compositor` |
| **`libinput` Device Configuration & Hotplug** | `handle_drm_input` (`backend/drm.rs`) delegates straight to `handle_input_event`; `InputEvent::DeviceAdded` / `DeviceRemoved` hit `_ => {}` (no tap-to-click, natural scroll, accel, DWT, click method, or per-device overrides) | `DeviceRegistry` tracks live `input::Device` handles on `DeviceAdded`/`DeviceRemoved`, classifies device capabilities, resolves global + `[[device]]` overrides, applies all `libinput` `config_*` setters immediately on hotplug and on live reload / `kylverctl input` IPC, and scales `PointerAxis` by per-device `scroll_factor` |
| **Runtime XKB Layout Switching** | `seat.add_keyboard(XkbConfig::default(), 200, 25)` hardcoded once at startup in `state.rs`; zero layout switching, zero repeat reconfiguration, zero XKB state in `CompositorSnapshot` | Live `KeyboardHandle::set_xkb_config` + `change_repeat_info` + `cycle_layout` / `set_layout_index(u32)`; `CompositorSnapshot.input.keyboard` exposes active layout name, short code (`US`/`DE`/etc.), active index, and full layout list over `kylver_shell_v1` and `kylverctl input layout`; `switch_keyboard_layout` verb on `kylver_shell_manager_v1` and Luau `shell.compositor` |
| **VT Switch Modifier Hygiene** | `SessionEvent::PauseSession` (`backend/drm.rs`) suspends `libinput` without releasing pressed keys or clearing `ModifiersState`; switching back after `Ctrl+Alt+F2` leaves `Ctrl`/`Alt` stuck in compositor & clients | `KylverState::reset_input_state_for_session_pause()` cleanly synthesizes releases for all pressed keycodes, zeroes depressed/latched modifiers (preserving locked layout group), cancels active touches/gestures/grabs before `libinput.suspend()`, and re-syncs device config on `ActivateSession` |
| **Wayland IME Stack (`Fcitx5` / `IBus`)** | Zero `zwp_text_input_v3`, `zwp_input_method_v2`, or `zwp_virtual_keyboard_manager_v1` in `kylver-compositor`; `kylver-shell-core` and `kylver-settings` do not bind `zwp_text_input_manager_v3`; CJK/dead-key IME is non-functional | Full Smithay `TextInputManagerState`, `InputMethodManagerState`, and `VirtualKeyboardManagerState`; IME popup surfaces rendered above overlays clamped to output bounds near cursor rect; keyboard grab forwarded to Fcitx5/IBus while preserving VT switch & `Super` compositor hotkeys; `text-input-v3` wired into `kylver-shell` (Launcher, Search, Wi-Fi password, Lock screen) and `kylver-settings` |
| **Touch (`wl_touch`), Pointer Gestures & Tablets** | `FocusTarget` implements `TouchTarget` and `PointerTarget::gesture_*`, and `impl TabletSeatHandler` exists as an empty stub, but `seat.add_touch()`, `PointerGesturesState`, and `TabletManagerState` are never registered; `Touch*`, `GesturePinch*`, `GestureHold*`, and `TabletTool*` hit `_ => {}` | `seat.add_touch()`, `PointerGesturesState`, and `TabletManagerState` registered; `Touch*` routed to shell panels, popups, and clients (and `wl_touch` bound in `kylver-shell-core`/`kylver-settings` -> `rune::Runtime::touch`); `GesturePinch*` / `GestureHold*` and non-compositor swipes forwarded to clients while cleanly arbitrating compositor 3/4-finger workspace/overview swipes; `TabletTool*` mapped to output geometry with fallback pointer emulation |
| **Dynamic HiDPI Cursor Theme & Size** | `CursorThemeCache::from_env()` loaded once at startup from `$XCURSOR_THEME`/`$XCURSOR_SIZE` in `scene.rs`, `drm.rs`, and `xwayland.rs`; single nominal size (blurry at 1.5x/2.0x) with no runtime reload | `CursorThemeCache` reloads dynamically from `input.toml` (`generation` counter), loads native physical-pixel frames via `get_for_scale(icon, scale_120)` for crisp HiDPI rendering on both KMS cursor plane and `wgpu` software cursor, updates live `X11Wm::set_cursor`, updates child-process `XCURSOR_THEME`/`XCURSOR_SIZE`, and notifies `dbus-update-activation-environment --systemd` |

---

## Locked Architectural Decisions

1. **Strict 5-Layer Crate DAG (`deny.toml`) & Zero New `unsafe`:**
   - Pure config types, validation, sparse-override merging, and atomic TOML persistence (`input.rs`) live in **Layer 0** (`kylver-tokens`) with zero Smithay, `libinput`, or Wayland dependencies so `kylver-compositor` (Layer 2), `kylver-settings` (Layer 4), and `kylverctl` (Layer 4) share one authoritative schema.
   - Wire types (`InputSnapshot`, `KeyboardLayoutSnapshot`, `InputDeviceSummary`, `InputCommand`, `ControlRequest::Input`) live in **Layer 0** (`kylver-protocol`) and pure reducer actions (`Action::CycleKeyboardLayout`, `Action::SetKeyboardLayoutIndex`) live in **Layer 0** (`kylver-core`).
   - All Smithay / `libinput` / `xkbcommon` server plumbing stays strictly inside **Layer 2** (`kylver-compositor`).
   - Client `zwp_text_input_v3` and `wl_touch` stay strictly inside **Layer 3/4** (`kylver-shell-core` and `kylver-settings`), keeping `kylver-shell` 100% GPU-free and `kylverctl` tiny (zero Smithay, Rune, `tokio`, or `zbus`).
   - Workspace `unsafe_code = "deny"` remains intact across every file touched by Component 04: all `libinput`, `xkbcommon`, Smithay protocol handlers, `CursorThemeCache`, and `wayland-client` bindings are 100% safe Rust (`0` new `unsafe` blocks).
2. **Immutable System Defaults + Sparse User Overrides (`input.toml`):**
   - Mirrors `ThemeStore` (`crates/kylver-tokens/src/loader.rs`) and `MonitorConfigStore` (`crates/kylver-compositor/src/monitors.rs`):
     1. Built-in Rust defaults (`InputConfig::default()`).
     2. Immutable distro defaults at `/usr/share/kylver/input.toml` (`SYSTEM_INPUT_PATH`, with `$XDG_DATA_DIRS` fallback for dev checkouts / local prefixes).
     3. Sparse user overrides at `$XDG_CONFIG_HOME/kylver/input.toml` (falling back to `~/.config/kylver/input.toml`).
   - Programmatic mutations (`kylverctl input ...`, `kylver-settings` Input page) modify only the user override layer and persist via atomic temp-file + `rename`, then drain `KylverState::input_watcher` so the compositor never double-applies its own write.
   - Environment variable fallback for cursor (`$XCURSOR_THEME`, `$XCURSOR_SIZE`) applies only when `[cursor].theme` / `[cursor].size` are omitted from both system and user `input.toml`, guaranteeing declarative config always wins when explicitly set.
3. **Single XKB Source of Truth & RuneShell Fcitx5 Coexistence:**
   - The compositor owns hardware XKB layout state on `seat-0`'s `KeyboardHandle` and publishes `KeyboardLayoutSnapshot` (`active_index`, `active_name`, `active_short_code`, `layouts[]`, `model`, `options`, `repeat_delay`, `repeat_rate`) inside `CompositorSnapshot.input.keyboard`.
   - Short-code derivation (`"English (US)"` -> `"US"`, `"German"` -> `"DE"`, `"Japanese"` -> `"JP"`, etc.) lives in Rust (`kylver-compositor::xkb_state`) harmonized with RuneShell's `BUILTIN_XKB_CODES` (`extensions/omarchy.keyboard-layout/init.luau`) and the configured XKB layout token list — eliminating any need for Luau extensions to spawn `xkbcli` or `hyprctl`.
   - When Fcitx5 is active with multiple input methods (`fcitx5.input_methods.len() > 1`), Fcitx5 owns IM cycling (`shell.fcitx5.cycle` / D-Bus `org.fcitx.Fcitx.Controller1`), while secondary/middle-click or explicit `kylverctl input layout next` cycles compositor XKB layouts via `kylver_shell_manager_v1.switch_keyboard_layout`, preserving 100% behavioral parity with RuneShell's `omarchy.keyboard-layout`.
4. **IME Keyboard Grab Priority & Virtual Keyboard Loop Prevention:**
   - When an IME (`Fcitx5` / `IBus`) holds a `zwp_input_method_keyboard_grab_v2`, hardware keys MUST still pass through a strict compositor pre-filter **before** entering the IME grab:
     1. `Ctrl+Alt+F1..F12` VT switch (never blockable by any client or IME).
     2. Active session lock (`C02` integration point: when locked, IME grabs are suspended/deactivated and password fields advertise `ContentPurpose::Password` + `ContentHint::SensitiveData`).
     3. Global compositor `Super` (`Logo`) keybinds and active Overview / DnD-Escape intercepts.
   - All remaining keys route into `InputMethodKeyboardGrab::forward_key` / `forward_modifiers`.
   - Synthesized key events arriving via `zwp_virtual_keyboard_v1` MUST bypass the IME grab and compositor global-hotkey re-interception (except modifier tracking) and route directly to the focused `KeyboardTarget`, preventing infinite IME <-> virtual-keyboard feedback loops.
5. **IME Candidate Popup Placement & Layering:**
   - `zwp_input_method_v2` `PopupSurface`s are positioned in output-local logical coordinates anchored to `focused_surface_origin + text_input_cursor_rect`, preferring placement directly below the caret (`caret.y + caret.h + 4px`), flipping above the caret (`caret.y - popup_h - 4px`) when the bottom edge would overflow the output, and clamping horizontally to `[0, output_w - popup_w]`.
   - IME popups composite in `StageBSceneHost` (`backend/scene.rs`) at **Layer 8.5** — above `PanelLayer::Overlay` (so candidate windows render cleanly over Launcher, Wi-Fi password popovers, and Settings) and strictly below `dnd_icon` and `SoftwareCursor`.
6. **Deterministic Gesture Arbitration (`libinput` -> Compositor vs. Client):**
   - `GesturePinch*` (2+ fingers) and `GestureHold*` always forward to the focused pointer surface via `zwp_pointer_gestures_v1` (unless `[gestures].pinch_to_client = false` or overview mode is active), enabling native Chromium/Firefox/PDF pinch-to-zoom and kinetic scroll hold cancellation.
   - `GestureSwipe*` is arbitrated cleanly at `GestureSwipeBegin`:
     - If `fingers == config.gestures.workspace_swipe_fingers` (default `3`) or `fingers == config.gestures.overview_swipe_fingers` (default `4`), AND the focused client does not hold a pointer lock, the compositor claims the swipe (`ActiveGestureOwner::Compositor`) and drives `Action::LayoutGesture` / `Action::OverviewPanCamera` / `Action::OpenOverview` / `Action::CloseOverview`.
     - Otherwise (`ActiveGestureOwner::Client`), begin/update/end events forward verbatim through `PointerHandle::gesture_swipe_*` to the focused Wayland client.
     - Ownership never switches mid-gesture; `SessionEvent::PauseSession` cleanly emits `cancelled = true` to whichever owner holds the active gesture.
7. **Backwards-Compatible `kylver_shell_v1` & `CompositorSnapshot` Extensions:**
   - New fields on `CompositorSnapshot` (`input: InputSnapshot`) carry `#[serde(default)]` so existing snapshots, harnesses, and tests deserialize cleanly without breakage.
   - New requests on `kylver_shell_manager_v1` (`switch_keyboard_layout`, `set_keyboard_layout_index`) bump interface `version="2"` (preserving full `version="1"` compatibility for older clients).

---

## Parallel Execution Schedule & Dependency DAG

Work packages within the same **Wave** own strictly disjoint files/modules so they can execute concurrently across git worktrees or agents without merge conflicts.

```mermaid
flowchart TD
    WP0["Wave 04-0: WP-04-0 input.toml Schema, IPC/Protocol Contracts & Core Actions"]

    subgraph Wave1["Wave 04-1 — Independent Input Subsystems & CLI (4 Parallel)"]
        WP1["WP-04-1: libinput DeviceRegistry & Per-Device Config Engine"]
        WP2["WP-04-2: Runtime XKB Engine, Short Codes & VT Modifier Hygiene"]
        WP3["WP-04-3: Wayland IME Stack (text-input-v3, input-method-v2, virtual-keyboard-v1)"]
        WP4["WP-04-4: HiDPI Dynamic CursorThemeCache & kylverctl input CLI"]
    end

    subgraph Wave2["Wave 04-2 — Compositor State & Backend Wiring (2 Parallel)"]
        WP5["WP-04-5: KylverState Wiring, Touch/Gestures/Tablets, IPC & XWayland Cursor"]
        WP6["WP-04-6: DRM/Nested Backends (Hotplug, VT Hygiene, IME Popups & HiDPI Cursor)"]
    end

    subgraph Wave3["Wave 04-3 — Out-of-Process Shell & Settings Integration (2 Parallel)"]
        WP7["WP-04-7: Client text-input-v3 & wl_touch in kylver-shell-core & kylver-settings"]
        WP8["WP-04-8: Luau Keyboard Layout Bridge & Fcitx5 Event Harmonization"]
    end

    WP9["Wave 04-4: WP-04-9 End-to-End Headless Input, IME, Gesture & Cursor Test Suite"]

    WP0 --> WP1
    WP0 --> WP2
    WP0 --> WP3
    WP0 --> WP4

    WP1 --> WP5
    WP2 --> WP5
    WP3 --> WP5
    WP4 --> WP5

    WP1 --> WP6
    WP2 --> WP6
    WP3 --> WP6
    WP4 --> WP6

    WP5 --> WP7
    WP5 --> WP8

    WP6 --> WP9
    WP7 --> WP9
    WP8 --> WP9
```

### Workstream Summary

| Workstream | Focus Area | Work Packages |
| --- | --- | --- |
| **WS-Schema & Control** | `input.toml` schema, `InputConfigStore`, `kylver-protocol` IPC, `kylver_shell_v1` v2, `kylverctl input` | `WP-04-0` → `WP-04-4` → `WP-04-5` |
| **WS-Libinput & Backends** | `DeviceRegistry`, hotplug `DeviceAdded`/`DeviceRemoved`, per-device overrides, VT pause/resume | `WP-04-1` → (`WP-04-5` ∥ `WP-04-6`) |
| **WS-XKB & Keyboard** | Runtime XKB config/repeat/cycling, short codes, VT modifier hygiene, Fcitx5/Luau harmonization | `WP-04-2` → `WP-04-5` → `WP-04-8` |
| **WS-IME & Shell Text** | `zwp_text_input_v3`, `zwp_input_method_v2`, `zwp_virtual_keyboard_manager_v1`, IME popups, Rune shell/settings `text-input-v3` | `WP-04-3` → (`WP-04-5` ∥ `WP-04-6`) → `WP-04-7` |
| **WS-Touch, Gestures & Cursor** | `wl_touch`, `zwp_pointer_gestures_v1`, `zwp_tablet_v2`, HiDPI `CursorThemeCache`, XWayland/KMS cursor reload | `WP-04-4` → (`WP-04-5` ∥ `WP-04-6`) → `WP-04-7` → `WP-04-9` |

---

## Detailed Work Packages (Waves 04-0 – 04-4)

### Wave 04-0 — Pure Schemas, Protocol Contracts & Core Actions (Sequential Gate)

#### `WP-04-0`: Declarative `input.toml` Schema (`kylver-tokens`), IPC/Protocol Extensions & Core Actions
- **Owns:**
  - `crates/kylver-tokens/src/input.rs` (new), `crates/kylver-tokens/src/lib.rs`, `data/input.toml` (new)
  - `crates/kylver-protocol/src/ipc.rs`
  - `protocols/kylver-shell-v1.xml`
  - `crates/kylver-core/src/lib.rs`
  - `crates/kylver-luau/src/workflow.rs`, `types/kylver-workflow.d.luau`, `types/kylver-shell.d.luau`
- **Depends on:** None
- **Reference sources:**
  - `crates/kylver-tokens/src/loader.rs` (`SYSTEM_THEME_PATH`, `user_theme_path`, `ThemeStore` atomic persistence & sparse override merging)
  - `crates/kylver-compositor/src/monitors.rs` (`MonitorConfigStore` atomic temp+rename)
  - `crates/kylver-protocol/src/ipc.rs` (`MonitorCommand`, `CompositorSnapshot`)
  - `protocols/kylver-shell-v1.xml` (`kylver_shell_manager_v1`)
  - `crates/kylver-core/src/lib.rs` (`Action`, `Effect`)

##### Concrete `input.toml` Schema (`/usr/share/kylver/input.toml` & `~/.config/kylver/input.toml`)

```toml
# Immutable system defaults: /usr/share/kylver/input.toml
# Sparse user overrides:     ~/.config/kylver/input.toml

[keyboard]
rules = ""                  # Empty uses xkbcommon system default ("evdev")
model = ""                  # e.g. "pc105"
layout = "us"               # Comma-separated XKB layouts, e.g. "us,de,jp"
variant = ""                # Comma-separated variants matching layout slots, e.g. ",nodeadkeys,"
options = ""                # e.g. "grp:win_space_toggle,caps:escape"
repeat_delay = 250          # Milliseconds (clamped 100..=2000)
repeat_rate = 35            # Characters/sec (clamped 0..=200; 0 disables repeat)
numlock_by_default = false

[touchpad]
tap = true
tap_button_map = "lrm"      # "lrm" (1=L, 2=R, 3=M) | "lmr"
tap_and_drag = true
tap_drag_lock = false
natural_scroll = true
click_method = "clickfinger" # "button-areas" | "clickfinger" | "none"
scroll_method = "two-finger" # "two-finger" | "edge" | "on-button-down" | "no-scroll"
dwt = true                  # Disable-while-typing
dwtp = true                 # Disable-while-trackpointing
accel_speed = 0.0           # Clamped -1.0..=1.0
accel_profile = "adaptive"  # "adaptive" | "flat"
middle_emulation = false
left_handed = false
scroll_factor = 1.0         # Clamped 0.1..=10.0

[pointer]
accel_speed = 0.0           # Clamped -1.0..=1.0
accel_profile = "adaptive"  # "adaptive" | "flat"
natural_scroll = false
left_handed = false
middle_emulation = false
scroll_factor = 1.0         # Clamped 0.1..=10.0

[cursor]
# Omitted in system defaults so $XCURSOR_THEME / $XCURSOR_SIZE apply unless explicitly configured.
# theme = "Adwaita"
# size = 24                 # Logical pixels (clamped 16..=64)
hide_when_typing = false
inactive_timeout_ms = 0     # 0 disables auto-hide

[gestures]
workspace_swipe_fingers = 3 # 0 disables compositor workspace swipe
overview_swipe_fingers = 4  # 0 disables compositor overview swipe
workspace_swipe_invert = false
pinch_to_client = true

# Optional per-device override blocks (evaluated in declaration order; later matches override earlier):
# [[device]]
# match_name = "*Logitech*MX Master*" # Exact name or glob (`*` / `?`)
# vendor_id = 1133                    # Optional USB/PCI vendor ID (0x046d)
# product_id = 16514                  # Optional product ID
# accel_profile = "flat"
# accel_speed = -0.25
# natural_scroll = false
# scroll_factor = 1.5
# mapped_output = "DP-1"              # Touchscreens & graphics tablets
# calibration_matrix = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0]
```

##### Concrete Rust Types (`crates/kylver-tokens/src/input.rs` & `crates/kylver-protocol/src/ipc.rs`)

- **In `crates/kylver-tokens/src/input.rs`:**
  - Constants & path resolvers: `SYSTEM_INPUT_PATH = "/usr/share/kylver/input.toml"`, `user_input_path() -> Option<PathBuf>`.
  - Enums (`#[serde(rename_all = "kebab-case")]`): `TapButtonMap { Lrm, Lmr }`, `ClickMethod { ButtonAreas, Clickfinger, None }`, `ScrollMethod { TwoFinger, Edge, OnButtonDown, NoScroll }`, `AccelProfile { Adaptive, Flat }`.
  - Concrete resolved structs: `KeyboardConfig`, `TouchpadConfig`, `PointerConfig`, `CursorConfig`, `GesturesConfig`, `DeviceOverrideConfig`, `InputConfig` (with `InputConfig::normalized(self) -> Self` clamping numeric ranges and trimming strings).
  - Sparse override structs (`Option<T>` on every field, `#[serde(default)]`): `KeyboardConfigOverride`, `TouchpadConfigOverride`, `PointerConfigOverride`, `CursorConfigOverride`, `GesturesConfigOverride`, `InputConfigOverride` (with `apply_to(&self, target: &mut InputConfig)` and `from_toml_str` / `to_toml_string_pretty`).
  - `InputConfigStore`: mirrors `ThemeStore` — stores `system_path`, `user_path`, `Arc<RwLock<InputConfigSnapshot>>` (`config: InputConfig`, `revision: u64`), supports `load_default()`, `load_from_paths(system, user)`, `in_memory(InputConfig)`, `reload() -> Result<bool, TokenError>`, and `update_user_override(|ov: &mut InputConfigOverride| ...) -> Result<InputConfigSnapshot, TokenError>` using atomic write-temp-rename.
  - Pure wildcard matcher `device_pattern_matches(pattern: &str, device_name: &str) -> bool` (supporting `*` and `?` case-insensitively with zero regex crate dependency).
- **In `crates/kylver-protocol/src/ipc.rs`:**
  - `XkbLayoutEntry { pub index: u32, pub code: String, pub variant: String, pub name: String, pub short_code: String }`
  - `KeyboardLayoutSnapshot { pub active_index: u32, pub active_name: String, pub active_short_code: String, pub layouts: Vec<XkbLayoutEntry>, pub model: String, pub options: String, pub repeat_delay: i32, pub repeat_rate: i32 }`
  - `InputDeviceSummary { pub sysname: String, pub name: String, pub kind: String, pub vendor_id: u32, pub product_id: u32, pub tap_supported: bool, pub natural_scroll_supported: bool, pub mapped_output: Option<String> }`
  - `CursorSnapshot { pub theme: String, pub size: u32 }`
  - `InputSnapshot { pub keyboard: KeyboardLayoutSnapshot, pub cursor: CursorSnapshot, pub devices: Vec<InputDeviceSummary> }`
  - Add `#[serde(default)] pub input: InputSnapshot` to `CompositorSnapshot`.
  - Add `InputCommand` (`#[serde(tag = "op", rename_all = "kebab-case")]`): `Status`, `Devices`, `Reload`, `LayoutGet`, `LayoutNext`, `LayoutPrev`, `LayoutSet { target: String }` (accepts 0-based index or layout code like `"de"`), `KeyboardSet { layout, variant, model, options, repeat_delay, repeat_rate }`, `TouchpadSet { tap, tap_button_map, natural_scroll, click_method, scroll_method, dwt, accel_speed, accel_profile, middle_emulation, left_handed, scroll_factor }`, `PointerSet { accel_speed, accel_profile, natural_scroll, left_handed, middle_emulation, scroll_factor }`, `CursorSet { theme, size }`.
  - Add `ControlRequest::Input { command: InputCommand }`.
- **In `protocols/kylver-shell-v1.xml`:**
  - Bump `kylver_shell_manager_v1` to `version="2"` and add:
    - `<request name="switch_keyboard_layout" since="2">` (`delta: int`, `+1` for next, `-1` for previous)
    - `<request name="set_keyboard_layout_index" since="2">` (`index: uint`)
- **In `crates/kylver-core/src/lib.rs` & `crates/kylver-luau/src/workflow.rs`:**
  - Add `Action::CycleKeyboardLayout { delta: i32 }` and `Action::SetKeyboardLayoutIndex(u32)` emitting matching `Effect::CycleKeyboardLayout { delta: i32 }` and `Effect::SetKeyboardLayoutIndex(u32)`.
  - Expose `kylver.action.cycle_keyboard_layout(delta?: number)` and `kylver.action.set_keyboard_layout(index: number)` in `kylver-luau/src/workflow.rs` and `types/kylver-workflow.d.luau`.
  - Update `types/kylver-shell.d.luau` with `KeyboardLayoutSnapshot`, `XkbLayoutEntry`, `InputSnapshot`, `CompositorSnapshot.input`, `shell.compositor.switch_keyboard_layout`, and `shell.compositor.set_keyboard_layout`.

- **Tasks:**
  1. Implement `crates/kylver-tokens/src/input.rs`, re-export from `crates/kylver-tokens/src/lib.rs`, and add default `data/input.toml`.
  2. Add `InputSnapshot`, `KeyboardLayoutSnapshot`, `InputDeviceSummary`, `InputCommand`, and `ControlRequest::Input` to `crates/kylver-protocol/src/ipc.rs` with full `serde` round-trip tests.
  3. Add `switch_keyboard_layout` and `set_keyboard_layout_index` (`since="2"`) to `protocols/kylver-shell-v1.xml` and verify `kylver-protocol` code generation builds cleanly.
  4. Add keyboard layout actions/effects in `kylver-core` and workflow bindings + `.d.luau` type definitions in `kylver-luau` and `types/`.
- **Done criteria:** Unit tests verify sparse TOML merging (`/usr/share` + user override), range clamping (`accel_speed`, `repeat_delay`, `repeat_rate`, `scroll_factor`, `cursor.size`), glob device matching, atomic save/reload, `CompositorSnapshot` backwards-compatible deserialization (missing `input` field defaults cleanly), and `mise run luau-check`.

---

### Wave 04-1 — Independent Input Subsystems & CLI (4 Parallel Workstreams)

#### `WP-04-1`: Live `libinput` Device Registry, Hotplug & Per-Device Configuration Engine
- **Owns:** `crates/kylver-compositor/src/input_config.rs` (new)
- **Depends on:** `WP-04-0`
- **Reference sources:** `crates/kylver-tokens/src/input.rs`, `crates/kylver-compositor/src/backend/drm.rs` (`LibinputInputBackend`)
- **Tasks:**
  1. Implement `DeviceKind` classification from `input::Device` capabilities (`DeviceCapability::{Keyboard, Pointer, Touch, TabletTool, TabletPad, Gesture, Switch}` + `device.config_tap_finger_count() > 0` to distinguish touchpads from standard mice/trackballs).
  2. Implement pure config resolver `resolve_device_settings(config: &InputConfig, meta: &DeviceMetadata) -> ResolvedDeviceSettings` that:
     - Starts from `TouchpadConfig` (for touchpads) or `PointerConfig` (for mice/trackpoints).
     - Iterates `config.devices` in order, applying any `DeviceOverrideConfig` whose `match_name` (exact or glob), `sysname`, `vendor_id`, and `product_id` all match.
     - Produces resolved `scroll_factor`, `mapped_output`, optional `calibration_matrix`, and libinput knob values (100% pure and unit-testable without real `/dev/input` hardware).
  3. Implement `apply_settings_to_libinput_device(device: &mut input::Device, settings: &ResolvedDeviceSettings)` calling each `libinput` setter only when supported (checking `config_tap_finger_count() > 0`, `config_scroll_has_natural_scroll()`, `config_accel_is_available()`, `config_dwt_is_available()`, `config_click_methods()`, `config_scroll_methods()`, `config_middle_emulation_is_available()`, `config_left_handed_is_available()`, `config_calibration_has_matrix()`), logging non-fatal `ConfigStatus::Unsupported` at `debug!` and `ConfigStatus::Invalid` at `warn!`.
  4. Implement `DeviceRegistry`:
     - Stores connected `input::Device` handles keyed by sysname (`BTreeMap<String, TrackedDevice>`).
     - `on_device_added(&mut self, mut device: input::Device, config: &InputConfig) -> InputDeviceSummary`: classifies, resolves, applies config immediately, stores handle, returns summary.
     - `on_device_removed(&mut self, device: &input::Device) -> bool`: removes handle and cleans up cached `scroll_factor` / `mapped_output`.
     - `reapply_all(&mut self, config: &InputConfig) -> usize`: re-resolves and re-applies settings across every tracked `input::Device` on live `input.toml` reload or `kylverctl input` mutation.
     - `scroll_factor_for_sysname(&self, sysname: &str) -> f64` and `mapped_output_for_sysname(&self, sysname: &str) -> Option<&str>` for O(1) lookup on hot `PointerAxis` / `Touch*` / `TabletTool*` paths.
     - `summaries(&self) -> Vec<InputDeviceSummary>` for `CompositorSnapshot` and `kylverctl input devices`.
- **Done criteria:** Pure unit tests cover touchpad vs. mouse classification, stacked `[[device]]` glob + USB `vendor_id`/`product_id` override precedence, `scroll_factor` resolution, and `calibration_matrix` selection; `cargo check --workspace` passes with zero warnings.

#### `WP-04-2`: Runtime XKB Layout Engine, Short-Code Mapper & VT Modifier Hygiene
- **Owns:** `crates/kylver-compositor/src/xkb_state.rs` (new)
- **Depends on:** `WP-04-0`
- **Reference sources:**
  - `crates/kylver-compositor/src/state.rs` (`seat.add_keyboard`, `handle_key_event`, `vt_switch_target`)
  - `crates/kylver-compositor/src/backend/drm.rs` (`SessionEvent::PauseSession`, `SessionEvent::ActivateSession`)
  - RuneShell `extensions/omarchy.keyboard-layout/init.luau` (`BUILTIN_XKB_CODES`, lines 47-90 & 263-292)
- **Tasks:**
  1. Implement `XkbRuntimeState` tracking:
     - Currently active `KeyboardConfig`, parsed layout/variant slot list, cached `KeyboardLayoutSnapshot`, and `pressed_keycodes: Vec<Keycode>` (active hardware keys currently held down, capped safely to avoid unbounded growth).
  2. Implement live XKB reconfiguration & layout switching helpers operating on `KeyboardHandle<KylverState>`:
     - `apply_keyboard_config(&mut self, keyboard: &KeyboardHandle<KylverState>, cfg: &KeyboardConfig) -> anyhow::Result<KeyboardLayoutSnapshot>`:
       - Constructs `XkbConfig { rules, model, layout, variant, options }` (converting empty strings to `""` / `None` for `options`) and calls `keyboard.set_xkb_config(state, xkb_config)` so Smithay recompiles the keymap and pushes updated `wl_keyboard::keymap` to every connected client.
       - Calls `keyboard.change_repeat_info(cfg.repeat_rate, cfg.repeat_delay)` so clients (including `kylver-shell` and terminals) receive updated `wl_keyboard::repeat_info`.
       - Preserves the previous layout index if still in range, clamping to `0` otherwise.
     - `cycle_layout(&mut self, state: &mut KylverState, delta: i32) -> KeyboardLayoutSnapshot`:
       - Computes `next_index = (current + delta).rem_euclid(layout_count)` and activates it via `keyboard.with_xkb_state(state, |mut ctx| ctx.set_layout(xkb::Layout(next_index)))` (which updates XKB locked group and immediately broadcasts `wl_keyboard::modifiers` to the focused client).
     - `set_layout_index(&mut self, state: &mut KylverState, index: u32) -> Result<KeyboardLayoutSnapshot, String>` and `set_layout_by_target(&mut self, state: &mut KylverState, target: &str) -> Result<KeyboardLayoutSnapshot, String>` (matching numeric index, configured layout code like `"de"`, or case-insensitive short code / full name).
  3. Implement deterministic `short_code_for_xkb_layout(layout_name: &str, configured_code: Option<&str>) -> String`:
     - Prefer explicit configured XKB layout token (e.g. `"us"` -> `"US"`, `"de"` -> `"DE"`, `"jp"` -> `"JP"`, `"br"` -> `"BR"`), falling back to the 42-entry `BUILTIN_XKB_CODES` prefix table matching RuneShell (`"english"` -> `"EN"`, `"german"` -> `"DE"`, `"latin american"` -> `"LA"`, etc.) and finally first 2–3 uppercase ASCII letters.
  4. Implement **VT Switch Modifier Hygiene** (`record_key_transition` + `reset_pressed_keys_for_pause`):
     - Track every `KeyState::Pressed` / `KeyState::Released` raw `Keycode` in `pressed_keycodes`.
     - On `SessionEvent::PauseSession` (before `libinput.suspend()`): drain `pressed_keycodes` and synthesize `KeyState::Released` through `keyboard.input(state, code, KeyState::Released, serial, time, |_, _, _| FilterResult::Forward)` for every held key (e.g. `KEY_LEFTCTRL`, `KEY_LEFTALT`, `KEY_F2`), then explicitly zero `state.modifiers` depressed/latched fields while preserving the active XKB locked layout group (`group` / `active_index`).
     - Defensively verify on `SessionEvent::ActivateSession` that `pressed_keycodes` is empty and sync current modifiers to the focused surface so zero phantom modifiers survive a VT round-trip.
- **Done criteria:** Unit tests verify `short_code_for_xkb_layout` across all major layouts, multi-layout `"us,de,fr"` cycling wrap-around (`+1`, `-1`, by index, by code), real `xkbcommon` keymap compilation & keysym change (`KEY_Y` -> `'y'` on `us` vs. `'z'` on `de`), and simulated `Ctrl+Alt+F2` -> pause reset leaving `modifiers.ctrl == false && modifiers.alt == false` with preserved layout group.

#### `WP-04-3`: Full Wayland IME Server Stack (`zwp_text_input_v3`, `zwp_input_method_v2`, `zwp_virtual_keyboard_manager_v1`)
- **Owns:** `crates/kylver-compositor/src/ime.rs` (new)
- **Depends on:** `WP-04-0`
- **Reference sources:**
  - `crates/kylver-compositor/src/state.rs` (`SeatHandler::focus_changed`, `handle_key_event`, `surface_under_pointer`)
  - `crates/kylver-compositor/src/backend/scene.rs` (popup & layer rendering)
  - `crates/kylver-compositor/src/shell_protocol.rs` (`ShellPanelRecord` geometry)
  - `crates/kylver-compositor/src/rune_surface.rs` (`RuneSurfaceRecord`)
- **Tasks:**
  1. Define `ImeState` stored on `KylverState`:
     - Tracks active IME popup surfaces (`Vec<ImePopupEntry>` holding Smithay `PopupSurface` + computed output-local logical origin `Point<i32, Logical>`), last committed `cursor_rectangle: Rectangle<i32, Logical>` from the active `zwp_text_input_v3`, and `virtual_keyboard_dispatch_depth: u32` (re-entrancy guard preventing virtual keyboard events from feeding back into `InputMethodKeyboardGrab`).
  2. Wire Smithay 0.7 Wayland IME managers & delegate macros (implemented on `KylverState` inside `ime.rs`):
     - `TextInputManagerState::new::<KylverState>(&display_handle)` + `delegate_text_input_manager!(KylverState)`
     - `InputMethodManagerState::new::<KylverState, _>(&display_handle, |_| true)` + `delegate_input_method_manager!(KylverState)`
     - `VirtualKeyboardManagerState::new::<KylverState, _>(&display_handle, |_| true)` + `delegate_virtual_keyboard_manager!(KylverState)`
  3. Implement `InputMethodHandler for KylverState`:
     - `new_popup(&mut self, surface: PopupSurface)`: records popup, computes initial clamped placement via `compute_ime_popup_position(...)`, sends `text_input_rectangle` relative to the popup origin, and sets `self.needs_redraw = true`.
     - `popup_repositioned(&mut self, surface: PopupSurface)`: recomputes clamped position whenever the focused text field's cursor rect or popup buffer size changes.
     - `dismiss_popup(&mut self, surface: PopupSurface)`: removes popup and triggers redraw.
     - `parent_geometry(&self, parent: &WlSurface) -> Rectangle<i32, Logical>`: resolves exact output-local logical geometry for **all three** surface families in Kylver:
       1. Managed Wayland `xdg_toplevel` windows (accounting for `SsdInsets::content_rect(pose.rect)` so the candidate window aligns precisely with the client content area, not the SSD titlebar!).
       2. `kylver_shell_panel_v1` panels (StartMenu Launcher, Wi-Fi password popover, Search, Lock screen — using `panel.geometry`).
       3. `kylver_rune_surface_v1` windows (`kylver-settings` — using its managed window content rect) and `xdg_popup`s.
  4. Implement pure `compute_ime_popup_position(parent_rect, cursor_rect, popup_size, output_size) -> Point<i32, Logical>`:
     - Anchors at `(parent_rect.x + cursor_rect.x, parent_rect.y + cursor_rect.y + cursor_rect.h + 4)`.
     - If `below_y + popup_size.h > output_size.h`, flips above caret to `(parent_rect.y + cursor_rect.y - popup_size.h - 4).max(0)`.
     - Clamps X to `[0, (output_size.w - popup_size.w).max(0)]`.
  5. Implement IME focus & grab helpers:
     - `sync_text_input_focus(state: &mut KylverState, focused: Option<&FocusTarget>)`: extracts `WlSurface` (for `FocusTarget::Wayland` and `FocusTarget::ShellPanel`; `None` for X11 windows which use XIM / Fcitx5 X11 module directly) and calls `seat.text_input().set_focus(surface)` + notifies the active `InputMethodHandle` (`activate_input_method` / `deactivate_input_method`).
     - `should_bypass_ime_grab(modifiers, keysym, overview_active, dnd_active, session_locked) -> bool`: guarantees VT switch (`Ctrl+Alt+F1..F12`), Overview keys, DnD `Escape`, and compositor `Super` (`Logo`) chords ALWAYS execute even while Fcitx5/IBus holds `grab_keyboard`.
     - `route_hardware_key_with_ime(...)`: integrates cleanly with `handle_key_event` so non-bypassed keys forward to `InputMethodKeyboardGrab` when active, and fall through to normal `KeyboardHandle::input` otherwise.
     - Virtual keyboard filter: ensures `zwp_virtual_keyboard_v1` commits/keys deliver straight to the focused `FocusTarget` without re-entering `InputMethodKeyboardGrab`.
- **Done criteria:** Pure unit tests verify `compute_ime_popup_position` (normal placement, bottom-edge flip-above, right-edge clamp, narrow output clamp, SSD inset offset) and `should_bypass_ime_grab` (VT switch, `Super+Space`, `Alt+Tab`, normal CJK typing `'a'`/`'n'`/`Return`/`Space` during grab); compositor compiles with all three IME globals registered.

#### `WP-04-4`: Dynamic HiDPI `CursorThemeCache` Reload & `kylverctl input` CLI
- **Owns:** `crates/kylver-compositor/src/cursor_theme.rs`, `crates/kylverctl/src/cli.rs`
- **Depends on:** `WP-04-0`
- **Reference sources:**
  - `crates/kylver-compositor/src/cursor_theme.rs` (`CursorThemeCache`, `CursorSprite`, `parse_xcursor_best_frame`, `fallback_cursor_sprite`)
  - `crates/kylverctl/src/cli.rs` (`MonitorSubcommand`, `ThemeSubcommand`, formatting helpers)
- **Tasks:**
  1. Extend `CursorSprite` and `CursorThemeCache` (`crates/kylver-compositor/src/cursor_theme.rs`):
     - Add `logical_width: u32`, `logical_height: u32`, `logical_hotspot_x: i32`, `logical_hotspot_y: i32`, and `pixel_scale_120: u32` (or keep physical pixel dimensions in `width`/`height`/`hotspot_x`/`hotspot_y` plus explicit `scale_120: u32` so KMS hardware upload and `wgpu` software quad draw both know exact physical vs. logical extents).
     - Change internal sprite cache key from `HashMap<CursorIcon, CursorSprite>` to `HashMap<(CursorIcon, u32), CursorSprite>` keyed by `(icon, physical_nominal_px)` where `physical_nominal_px = ((target_size as f64) * (scale_120.max(60) as f64 / 120.0)).round().clamp(16.0, 128.0) as u32`.
     - Add `CursorThemeCache::get_for_scale(&mut self, icon: CursorIcon, scale_120: u32) -> &CursorSprite`:
       - Loads the closest native XCursor frame at `physical_nominal_px` (e.g. `24px` at `1.0x`, `36px` at `1.5x`, `48px` at `2.0x`) directly from multi-size XCursor binaries.
       - For built-in fallback ASCII sprites (`fallback_cursor_sprite`), applies crisp nearest-neighbor integer upscaling (`ceil(scale_120 / 120)`) with proportionally scaled hotspots so fallback cursors stay sharp on HiDPI displays.
       - Keep `get(&mut self, icon: CursorIcon) -> &CursorSprite` as a convenience wrapper calling `get_for_scale(icon, 120)`.
     - Add `CursorThemeCache::reload(&mut self, theme_name: String, target_size: u32) -> bool`:
       - Clamps `target_size` to `16..=64`; returns `false` if `(theme_name, clamped_size)` is unchanged.
       - Otherwise updates `theme_name`, `target_size`, recomputes `theme_chain`, clears `sprites`, increments `generation: u64`, and returns `true`.
     - Add `effective_cursor_config(cfg: &kylver_tokens::CursorConfig) -> (String, u32)` combining explicit `input.toml` `[cursor]` fields with `$XCURSOR_THEME` / `$XCURSOR_SIZE` env fallback.
  2. Extend `kylverctl` (`crates/kylverctl/src/cli.rs` and human-readable response printer in `kylverctl`):
     - Add `Command::Input { #[command(subcommand)] command: InputSubcommand }`:
       - `kylverctl input status` -> `InputCommand::Status`
       - `kylverctl input devices` -> `InputCommand::Devices` (formatted table: `SYSNAME | KIND | NAME | VID:PID | OUTPUT`)
       - `kylverctl input reload` -> `InputCommand::Reload`
       - `kylverctl input layout get | next | prev | set <TARGET>`
       - `kylverctl input keyboard set [--layout ...] [--variant ...] [--model ...] [--options ...] [--repeat-delay <MS>] [--repeat-rate <CPS>]`
       - `kylverctl input touchpad set [--tap <BOOL>] [--tap-button-map lrm|lmr] [--natural-scroll <BOOL>] [--click-method ...] [--scroll-method ...] [--dwt <BOOL>] [--accel-speed <F64>] [--accel-profile adaptive|flat] [--middle-emulation <BOOL>] [--left-handed <BOOL>] [--scroll-factor <F64>]`
       - `kylverctl input pointer set [--accel-speed <F64>] [--accel-profile adaptive|flat] [--natural-scroll <BOOL>] [--left-handed <BOOL>] [--middle-emulation <BOOL>] [--scroll-factor <F64>]`
       - `kylverctl input cursor set [--theme <NAME>] [--size <PX>]`
     - Validate numeric ranges at CLI parse time (`accel_speed` in `-1.0..=1.0`, `scroll_factor` in `0.1..=10.0`, `cursor.size` in `16..=64`, `repeat_delay` in `100..=2000`, `repeat_rate` in `0..=200`).
- **Done criteria:** Unit tests in `cursor_theme.rs` verify `reload()` clears cache & bumps `generation`, `get_for_scale(..., 240)` picks native 48px XCursor frames over 24px frames, and HiDPI fallback scaling scales dimensions & hotspots cleanly; unit tests in `kylverctl/src/cli.rs` verify parsing, range validation, and `ControlRequest::Input` translation for every subcommand.

---

### Wave 04-2 — Compositor Core Wiring & Backend Integration (2 Parallel Workstreams)

#### `WP-04-5`: `KylverState` Integration (`input.toml` Hot-Reload, Touch/Gestures/Tablets, IPC & XWayland Cursor)
- **Owns:**
  - `crates/kylver-compositor/src/state.rs`
  - `crates/kylver-compositor/src/shell_protocol.rs`
  - `crates/kylver-compositor/src/ipc.rs`
  - `crates/kylver-compositor/src/xwayland.rs`
- **Depends on:** `WP-04-1`, `WP-04-2`, `WP-04-3`, `WP-04-4`
- **Reference sources:**
  - `crates/kylver-compositor/src/state.rs` (lines 620–860 startup, lines 2080–2135 watcher polling, lines 3740–4060 input handling, lines 4940–4975 `SeatHandler`)
  - `crates/kylver-compositor/src/focus.rs` (`FocusTarget` already implements `TouchTarget` and `PointerTarget::gesture_*`)
  - `crates/kylver-compositor/src/xwayland.rs` (`X11Wm::set_cursor`, `sync_activation_environment`)
- **Tasks:**
  1. **Wire `InputConfigStore` + `ThemeWatcher` in `KylverState` (`state.rs`):**
     - Add fields to `KylverState`: `input_store: InputConfigStore`, `input_watcher: Option<ThemeWatcher>`, `xkb_runtime: XkbRuntimeState`, `ime: ImeState`, `touch: TouchHandle<Self>`, `pointer_gestures_state: PointerGesturesState`, `tablet_manager_state: TabletManagerState`, `device_summaries: Vec<InputDeviceSummary>`, `pending_device_reconfig: bool`, `cursor_generation: u64`, `active_touch_points: HashMap<TouchSlot, FocusTarget>`, `active_gesture_owner: Option<ActiveGestureOwner>`.
     - Initialize `InputConfigStore::load_default()` (or explicit path in `new_with_config_paths`), construct `input_watcher` watching `[system_path, user_path]`, and pass the resolved `KeyboardConfig` directly into `seat.add_keyboard(...)` at startup so user XKB layouts and repeat settings apply from frame 0!
     - Register globals: `TextInputManagerState`, `InputMethodManagerState`, `VirtualKeyboardManagerState`, `PointerGesturesState` (`delegate_pointer_gestures!(KylverState)`), `TabletManagerState` (`delegate_tablet_manager!(KylverState)`), and `let touch = seat.add_touch();`.
     - Poll `self.input_watcher.poll_changed()` inside `KylverState::poll_config_reloads()` alongside `theme_watcher` and `keybinds_watcher`, invoking `self.reload_input_config()`.
  2. **Implement `KylverState::apply_input_config(&mut self)`:**
     - Re-apply XKB config + repeat info via `xkb_runtime.apply_keyboard_config(...)` if `[keyboard]` changed.
     - Set `self.pending_device_reconfig = true` so `drm.rs` re-applies `libinput` device settings on the next loop tick.
     - If effective `(cursor_theme, cursor_size)` changed: increment `self.cursor_generation`, update live `X11Wm::set_cursor` in `xwayland.rs` using `CursorThemeCache` at the primary output scale, and run non-blocking `sync_cursor_activation_environment(theme, size)` (`dbus-update-activation-environment --systemd XCURSOR_THEME XCURSOR_SIZE`, skipped in `headless_mode`).
     - Update `Effect::SpawnProcess` (`state.rs:2557`) and `spawn_trusted_shell` (`shell_protocol.rs:613`) to read effective `(cursor_theme, cursor_size)` from `self.effective_cursor_config()` instead of stale startup env vars.
     - Populate `CompositorSnapshot.input` in `compositor_snapshot()` and call `self.push_shell_state_snapshot()`.
  3. **Wire `Effect::CycleKeyboardLayout` / `Effect::SetKeyboardLayoutIndex`, `kylver_shell_v1`, and `ControlRequest::Input`:**
     - Handle `Effect::CycleKeyboardLayout` and `Effect::SetKeyboardLayoutIndex` in `apply_effect()`, calling `xkb_runtime` and immediately pushing `CompositorSnapshot`.
     - Handle `KylverShellManagerV1::Request::{SwitchKeyboardLayout, SetKeyboardLayoutIndex}` in `shell_protocol.rs` (bumping global registration version to `2`).
     - Handle all `ControlRequest::Input(InputCommand)` variants in `ipc.rs`: read-only queries (`Status`, `Devices`, `LayoutGet`) return structured JSON immediately; live layout changes (`LayoutNext`, `LayoutPrev`, `LayoutSet`) switch immediately; config mutations (`KeyboardSet`, `TouchpadSet`, `PointerSet`, `CursorSet`) persist atomically via `input_store.update_user_override(...)`, drain `input_watcher`, and call `apply_input_config()`.
  4. **Wire `wl_touch`, `zwp_pointer_gestures_v1`, `zwp_tablet_v2`, IME grab, and `scroll_factor` in `handle_input_event` (`state.rs`):**
     - `InputEvent::Keyboard`: record pressed/released keycode in `xkb_runtime`, route through `ime::route_hardware_key_with_ime` so IME grab works while preserving VT switch, Overview, DnD Escape, and `Super` compositor chords.
     - `InputEvent::PointerAxis`: multiply horizontal/vertical scroll amounts by the originating device's resolved `scroll_factor` (default `1.0`).
     - `InputEvent::TouchDown` / `TouchMotion` / `TouchUp` / `TouchCancel` / `TouchFrame`:
       - Map normalized touch coordinates to logical output space (respecting `mapped_output` when set, defaulting to focused/primary output).
       - On `TouchDown`: hit-test `surface_under_point(pos)` (same layer priority as pointer: Overlay/Top shell panels -> Popups -> Bar -> Managed Windows), focus the touched managed window / OnDemand shell panel, store slot target, and call `touch.down(self, under, &DownEvent { ... }, serial)`.
       - Forward `motion`, `up`, `cancel`, `frame` cleanly through `TouchHandle`.
     - `InputEvent::GestureSwipeBegin` / `Update` / `End`:
       - Arbitrate ownership at `Begin` using `config.gestures` (`workspace_swipe_fingers`, `overview_swipe_fingers`, `workspace_swipe_invert`) and pointer-lock state.
       - Compositor-owned swipes dispatch `Action::LayoutGesture` / `Action::OverviewPanCamera` / `Action::OpenOverview` / `Action::CloseOverview`; client-owned swipes forward via `PointerHandle::gesture_swipe_{begin,update,end}`.
     - `InputEvent::GesturePinchBegin` / `Update` / `End` and `InputEvent::GestureHoldBegin` / `End`:
       - When `config.gestures.pinch_to_client` is true and not in overview mode, forward directly to focused pointer surface via `PointerHandle::gesture_pinch_{begin,update,end}` and `PointerHandle::gesture_hold_{begin,end}`.
     - `InputEvent::TabletToolAxis` / `Proximity` / `Tip` / `Button`:
       - Lazily add tablet tools to `self.seat.tablet_seat().add_tool::<Self>(&self.display_handle, &tool_desc)`.
       - Map normalized stylus position to logical output coordinates (honoring `mapped_output`), update `self.pointer_location` so cursor tracks stylus, deliver `TabletHandle::{proximity_in, proximity_out, motion, tip_down, tip_up, button, pressure, tilt, distance, rotation, slider_position}` to the focused `WlSurface`, and synthesize fallback pointer motion/left-button events when the focused surface has not bound `zwp_tablet_v2`.
     - Update `SeatHandler::focus_changed` to call `ime::sync_text_input_focus(self, focused)` alongside `set_data_device_focus` and `set_primary_focus`.
     - Implement `KylverState::reset_input_state_for_session_pause(&mut self)`: runs `xkb_runtime.reset_pressed_keys_for_pause(...)`, cancels active `wl_touch` slots (`touch.cancel(self, serial)`), sends `cancelled = true` for any active client/compositor swipe or pinch gesture, and clears active DnD/pointer grabs.
- **Done criteria:** Unit & headless Wayland tests verify `ControlRequest::Input` IPC round-trip + atomic `input.toml` persistence, `switch_keyboard_layout` over `kylver_shell_v1` v2, touch hit-testing & forwarding, pinch/hold forwarding, swipe arbitration, and `reset_input_state_for_session_pause` clearing all modifiers and gestures.

#### `WP-04-6`: DRM & Nested Backends (`libinput` Hotplug, VT Hygiene, IME Popup Rendering & HiDPI Cursor)
- **Owns:**
  - `crates/kylver-compositor/src/backend/drm.rs`
  - `crates/kylver-compositor/src/backend/nested.rs`
  - `crates/kylver-compositor/src/backend/scene.rs`
- **Depends on:** `WP-04-1`, `WP-04-2`, `WP-04-3`, `WP-04-4`
- **Reference sources:**
  - `crates/kylver-compositor/src/backend/drm.rs` (`DrmRuntime`, `DrmHardwareCursor`, `SessionEvent::{PauseSession, ActivateSession}`, `handle_drm_input`)
  - `crates/kylver-compositor/src/backend/scene.rs` (`StageBSceneHost`, Layer 5–9 rendering, `ensure_software_cursor_uploaded`)
  - `crates/kylver-compositor/src/backend/nested.rs` (`winit` event loop & cursor updates)
- **Tasks:**
  1. **Bare-Metal DRM/libinput Hotplug & VT Hygiene (`backend/drm.rs`):**
     - Add `devices: DeviceRegistry` to `DrmRuntime`.
     - Inside `handle_drm_input`:
       - Match `InputEvent::DeviceAdded { mut device }`: register in `rt.devices.on_device_added(device, rt.state.input_config())`, sync summaries into `rt.state.set_input_devices(...)`, and return.
       - Match `InputEvent::DeviceRemoved { device }`: remove via `rt.devices.on_device_removed(&device)`, sync summaries into `rt.state.set_input_devices(...)`, and return.
       - Pass originating device's `scroll_factor` / `mapped_output` context to `rt.state.handle_input_event_with_device_context(...)`.
     - In the DRM event loop tick, check `if rt.state.take_pending_device_reconfig()` -> call `rt.devices.reapply_all(rt.state.input_config())` and refresh device summaries.
     - In `SessionEvent::PauseSession`: call `rt.state.reset_input_state_for_session_pause()` **before** `rt.libinput_context.suspend()`.
     - In `SessionEvent::ActivateSession`: after `rt.libinput_context.resume()`, call `rt.devices.reapply_all(rt.state.input_config())` and sync `rt.hw_cursor`.
  2. **Dynamic HiDPI Hardware Cursor (`backend/drm.rs`):**
     - Track `cursor_generation: u64` and `uploaded_scale_120: u32` on `DrmHardwareCursor`.
     - In `DrmHardwareCursor::sync_for_state`: if `state.cursor_generation() != self.cursor_generation`, reload `self.cursor_theme.reload(theme, size)`, clear `uploaded_icon`, and update `self.cursor_generation`.
     - Upload named cursors via `self.cursor_theme.get_for_scale(icon, state.output_info.scale_120)`; compute cursor plane placement using physical hotspot & scaled coordinates (`(pointer_x * scale - hotspot_x, pointer_y * scale - hotspot_y)`). If physical cursor sprite exceeds `self.caps.max_width`/`max_height`, cleanly return `HardwareCursorPlan::FallbackSoftware` so `StageBSceneHost` draws it without clipping.
  3. **IME Popup Surface Compositing & HiDPI Software Cursor (`backend/scene.rs`):**
     - Add `sync_ime_popup_surfaces` to `StageBSceneHost` buffer sync pass so `zwp_input_method_v2` `PopupSurface` buffers (`wl_shm` or DMA-BUF) are uploaded into `ShmTextureCache` / `DmabufImportCache` just like `xdg_popup`s.
     - Composite active IME popups at **Layer 8.5** (after `PanelLayer::Overlay`, before `dnd_icon` and `SoftwareCursor`) using their compositor-computed output-local origin from `state.ime.visible_popups()`.
     - Include active IME popups in `OverlayBlocker` list fed to `evaluate_direct_scanout` so a visible candidate window immediately drops out of Direct Scanout cleanly.
     - In `ensure_software_cursor_uploaded`: track `cursor_generation` and `output_scale_120`; reload `self.cursor_theme` on generation mismatch, fetch `self.cursor_theme.get_for_scale(icon, scale_120)`, and draw the software cursor quad at logical dimensions `(sprite.width / scale, sprite.height / scale)` with logical hotspot offset `(sprite.hotspot_x / scale, sprite.hotspot_y / scale)` — guaranteeing crisp native-DPI rendering at 1.0x, 1.25x, 1.5x, and 2.0x!
  4. **Nested `winit` Backend Touch, Pinch & Cursor Reload (`backend/nested.rs`):**
     - Map `winit::event::WindowEvent::Touch` and `WindowEvent::PinchGesture` into `KylverState` touch/pinch entry points so developers can test touchscreens and pinch-to-zoom inside `mise run dev`.
     - Sync `StageBSceneHost` software cursor / host `winit` cursor when `state.cursor_generation()` changes.
- **Done criteria:** `drm.rs` handles `DeviceAdded`/`DeviceRemoved` and VT pause modifier reset with zero `unsafe` blocks; headless `llvmpipe` pixel test verifies IME popup surface composites above `PanelLayer::Overlay` at the expected cursor-anchored coordinates and HiDPI software cursor updates pixels after `cursor_generation` bump.

---

### Wave 04-3 — Out-of-Process Shell & Settings Integration (2 Parallel Workstreams)

#### `WP-04-7`: Client `zwp_text_input_v3` & `wl_touch` Support in `kylver-shell-core` and `kylver-settings`
- **Owns:**
  - `crates/kylver-shell-core/Cargo.toml`
  - `crates/kylver-shell-core/src/wayland.rs`
  - `crates/kylver-shell-core/src/host.rs`
  - `crates/kylver-shell-core/src/panel_runtime.rs`
  - `crates/kylver-shell-core/src/surface.rs`
  - `crates/kylver-settings/src/wayland_app.rs`
- **Depends on:** `WP-04-5`
- **Reference sources:**
  - `crates/kylver-shell-core/src/wayland.rs` (`WaylandShellState`, `wl_seat`, `wl_keyboard`)
  - `crates/kylver-shell-core/src/panel_runtime.rs` (`CpuPanelRuntime`, `key_event`, `set_keyboard_focus`)
  - `crates/kylver-shell-ui/src/start_menu/view.rs` (`text_input(&state.query, ...)`)
  - `crates/kylver-settings/src/wayland_app.rs` (standalone `kylver_rune_surface_v1` client)
  - Rune `Runtime::ime(&mut self, ev: rune::Ime)`, `Runtime::finish_composition()`, `Runtime::has_secure_focus()`, `Runtime::touch(id, phase, x, y, time)`
- **Tasks:**
  1. Add `wayland-protocols.workspace = true` to `crates/kylver-shell-core/Cargo.toml` (already in workspace & `deny.toml`-compliant for Layer 3).
  2. **Implement `zwp_text_input_v3` client state machine in `kylver-shell-core/src/wayland.rs`:**
     - Bind `zwp_text_input_manager_v3` (`wayland_protocols::wp::text_input::zv3::client`) in `wl_registry` dispatch; create `zwp_text_input_v3` once `wl_seat` is bound.
     - Implement `Dispatch<ZwpTextInputV3, ()>` buffering pending `preedit_string { text, cursor_begin, cursor_end }`, `commit_string`, and `delete_surrounding_text { before_length, after_length }` until `Event::Done { serial }` arrives, then emitting `WaylandEvent::ImePreedit`, `WaylandEvent::ImeCommit`, `WaylandEvent::ImeDeleteSurrounding`, and `WaylandEvent::ImeFocus { surface_id, entered }`.
     - Add `WaylandShellState::sync_text_input(&mut self, enabled: bool, secure: bool, cursor_rect: Option<[i32; 4]>)` with change-detection so it sends `enable` / `disable`, `set_content_type` (`ContentPurpose::Password` + `ContentHint::SensitiveData` when `secure == true` for Wi-Fi password dialogs and Lock screen; `ContentPurpose::Normal` otherwise), `set_cursor_rectangle(x, y, w, h)`, and `commit()` only when state changes.
  3. **Wire IME + Touch into `CpuPanelRuntime`, `PanelDriver`, and `HostRuntime` (`panel_runtime.rs`, `surface.rs`, `host.rs`):**
     - Add `on_ime_preedit`, `on_ime_commit`, `on_ime_delete_surrounding`, `ime_state(&self) -> PanelImeState { enabled, secure, cursor_rect }`, and `on_touch(id, phase, x, y, time)` methods on `PanelDriver` (with safe no-op defaults) and implement them on `CpuPanelRuntime` calling `self.runtime.ime(rune::Ime::...)`, `self.runtime.finish_composition()`, `self.runtime.has_focus()`, `self.runtime.has_secure_focus()`, and `self.runtime.touch(id, phase, x, y, time)`.
     - After each `HostRuntime` frame step for the keyboard-focused panel (StartMenu Launcher search, Wi-Fi password popover, Search modals, Lock screen), call `self.wayland.sync_text_input(...)` with the focused text field's caret rectangle so Fcitx5/IBus candidate windows track the caret smoothly as the user types!
     - Bind `wl_touch` in `WaylandShellState` when `wl_seat::Capability::Touch` is advertised and emit `WaylandEvent::Touch { surface_id, id, phase, x, y, time_ms }` -> `panel.driver.on_touch(...)`.
  4. **Mirror `zwp_text_input_v3` & `wl_touch` in `crates/kylver-settings/src/wayland_app.rs`:**
     - Bind `zwp_text_input_manager_v3` and `wl_touch` on `kylver-settings`'s `wl_seat` so all `kylver-settings` text inputs (keybind search, custom theme name, font filter, future Input/Network fields) support full CJK/dead-key IME composition and touch input identically to `kylver-shell`.
- **Done criteria:** Unit tests verify `zwp_text_input_v3` double-buffered `done` commit semantics, password field `ContentPurpose::Password` suppression, `CpuPanelRuntime` receiving `Ime::Preedit` -> `Ime::Commit` into `StartMenu`'s search `TextEdit` (`text_input`), and `wl_touch` tap/scroll forwarding into `Rune`.

#### `WP-04-8`: `kylver-shell` Luau Bridge & Fcitx5 Event Harmonization
- **Owns:**
  - `crates/kylver-shell-core/src/luau_host.rs`
  - `crates/kylver-services/src/fcitx5.rs`
- **Depends on:** `WP-04-0`, `WP-04-5`
- **Reference sources:**
  - `crates/kylver-shell-core/src/luau_host.rs` (`handle_compositor_call`, `handle_fcitx5_call`, `ServiceSlice::Fcitx5`)
  - `crates/kylver-services/src/fcitx5.rs` (`Fcitx5Service`, `Fcitx5Snapshot`)
  - RuneShell `extensions/omarchy.keyboard-layout/init.luau`
- **Tasks:**
  1. **Extend `RealHostBridge` compositor methods (`luau_host.rs`):**
     - Wire `"switch_keyboard_layout"` (accepting optional `delta: i32`, default `+1`) -> `ShellAction::SwitchKeyboardLayout(delta)` -> `WaylandShellState::switch_keyboard_layout(delta)` (sending `kylver_shell_manager_v1.switch_keyboard_layout` when bound at v2).
     - Wire `"set_keyboard_layout"` (accepting `index: u32`) -> `ShellAction::SetKeyboardLayoutIndex(index)` -> `WaylandShellState::set_keyboard_layout_index(index)`.
     - Wire `"input_snapshot"` returning serialized `CompositorSnapshot.input`.
     - Whenever an incoming `CompositorSnapshot` changes `snapshot.input.keyboard` (`active_index`, `active_name`, or `layouts`), emit the `"compositor.keyboard_layout_changed"` Luau event topic with `KeyboardLayoutSnapshot` JSON so `kylver.keyboard-layout` (C08) and `kylver.osd` (C07) react in `< 5 ms` with zero polling!
  2. **Enhance `Fcitx5Service` (`crates/kylver-services/src/fcitx5.rs`):**
     - Expose `"toggle"` and `"set_current_im"` alongside `"cycle"` and `"status"` in `handle_fcitx5_call` (`luau_host.rs`).
     - In `Fcitx5Service::start`, subscribe to D-Bus `org.freedesktop.DBus.Properties.PropertiesChanged` / Fcitx5 state signals (or `org.fcitx.Fcitx.Controller1` change notifications) with automatic fallback to the existing 2-second poll so IME toggle via `Ctrl+Space` updates the status bar chip immediately rather than waiting up to 2 seconds.
     - Keep `Fcitx5Service::offline()` and `with_profile_path(...)` 100% isolated from host D-Bus for deterministic tests.
- **Done criteria:** Unit tests in `luau_host.rs` verify `shell.compositor.switch_keyboard_layout()` emits the expected `ShellAction`, `compositor.keyboard_layout_changed` fires only when XKB layout actually changes (slice-revision discipline), and `service.fcitx5.{status,cycle,toggle,set_current_im}` work offline in sandbox tests.

---

### Wave 04-4 — End-to-End Integration Verification (Sequential Gate)

#### `WP-04-9`: End-to-End Headless Wayland Input, IME, Touch, Gesture & Cursor Integration Test Suite
- **Owns:**
  - `crates/kylver-compositor/tests/input_ime_gestures.rs` (new)
  - `crates/kylver-shell-core/tests/text_input_v3.rs` (new)
- **Depends on:** `WP-04-6`, `WP-04-7`, `WP-04-8`
- **Reference sources:**
  - `crates/kylver-compositor/tests/headless_wayland.rs`
  - `crates/kylver-compositor/tests/two_process_e2e.rs`
- **Tasks:**
  1. Author `crates/kylver-compositor/tests/input_ime_gestures.rs` exercising a live headless `KylverState` Wayland display + real `wayland-client` protocol clients:
     - **IME Round-Trip & Hotkey Priority:** Client A binds `zwp_text_input_manager_v3`; Mock-IME binds `zwp_input_method_manager_v2` + `zwp_virtual_keyboard_manager_v1`. Verify: focus enters Client A -> `enable()` + `set_cursor_rectangle(100, 200, 2, 18)` + `commit()` -> Mock-IME receives `activate` + `done` -> Mock-IME calls `grab_keyboard` and creates `popup_surface` -> hardware key `'n'` reaches Mock-IME (NOT Client A) -> Mock-IME sends `preedit_string("ん")` + `commit_string("日本")` + `commit()` -> Client A receives preedit and commit -> IME popup surface renders above `PanelLayer::Overlay` within clamped output bounds -> hardware `Super+Space` STILL fires `Effect::ToggleLauncher` despite active IME grab -> Mock-IME synthesizing a key via `zwp_virtual_keyboard_v1` reaches Client A without recursing back to Mock-IME.
     - **Runtime XKB Switching & IPC:** Load temp `input.toml` with `layout = "us,de"`; verify `CompositorSnapshot.input.keyboard` starts at `("US", index 0)`; send `ControlRequest::Input(InputCommand::LayoutNext)` over IPC socket; assert `active_index == 1`, `active_short_code == "DE"`, client receives `wl_keyboard::modifiers(group = 1)`, and `KEY_Y` resolves to German `'z'`.
     - **VT Switch Modifier Hygiene:** Press `KEY_LEFTCTRL`, `KEY_LEFTALT`, `KEY_F2`; verify `pending_vt_switch == Some(2)`; call `reset_input_state_for_session_pause()`; assert `state.modifiers.ctrl == false && state.modifiers.alt == false`; press `KEY_SPACE` and verify normal `' '` delivery (no phantom `Ctrl+Alt+Space`).
     - **Gesture Arbitration & Touch:** Dispatch 3-finger swipe -> asserts `Action::LayoutGesture` fires and focused client receives zero `zwp_pointer_gesture_swipe_v1` events; dispatch 2-finger pinch -> focused client receives `zwp_pointer_gesture_pinch_v1::{begin,update,end}`; dispatch 4-finger swipe up -> opens Overview; dispatch `TouchDown`/`TouchMotion`/`TouchUp` -> focused `wl_touch` client receives matching surface-local coordinates.
     - **Dynamic Cursor Reload:** Mutate temp `input.toml` `[cursor] theme = "MyTheme", size = 32`; poll `input_watcher`; assert `cursor_generation` increments and `CursorThemeCache::get_for_scale(CursorIcon::Default, 240)` resolves the native 64px frame.
  2. Author `crates/kylver-shell-core/tests/text_input_v3.rs` verifying two-process (or in-process Wayland) `kylver-shell` `StartMenu` search box and password input receiving `zwp_text_input_v3` preedit/commit events and emitting `ContentPurpose::Password` when `has_secure_focus()` is true.
- **Done criteria:** Full `mise run check` (`fmt`, `clippy -D warnings`, `doc -D warnings`, `test`, `deny`, `typos`, `luau-check`) passes with zero warnings and zero skipped/flaky tests.

---

## Performance Targets & Verification Matrix

### Target Latency & Resource Budgets

| Metric | Target | Notes |
| --- | --- | --- |
| Hardware key / pointer / touch dispatch overhead | **`< 50 µs`** | Zero heap allocations on steady-state pointer motion, axis, touch motion, and key events |
| `input.toml` live reload -> `libinput` + XKB + cursor apply | **`< 15 ms`** | Triggered asynchronously by `notify` watcher; zero blocking D-Bus waits on the compositor loop |
| XKB layout switch -> `kylver-shell` bar chip update | **`< 5 ms`** | Direct `kylver_shell_v1.state_snapshot` push -> `compositor.keyboard_layout_changed` topic |
| IME popup position calculation | **`< 10 µs`** | Pure integer rect clamping with zero allocation |
| `kylver-shell` GPU memory | **`0 MiB`** | Unchanged; `zwp_text_input_v3` & `wl_touch` are 100% CPU-side `wayland-client` |
| New `unsafe` blocks across Component 04 | **`0`** | Entire stack implemented in safe Rust under `unsafe_code = "deny"` |

### Environment & Hardware Validation Matrix

- **Headless CI (`mise run test`):**
  - All `kylver-tokens` `input.toml` schema, clamping, glob-matching, and atomic-store unit tests.
  - All `kylver-compositor` pure unit tests (`DeviceRegistry` resolution, `XkbRuntimeState` short codes & multi-layout `xkbcommon` keysyms, `compute_ime_popup_position`, `CursorThemeCache` HiDPI scale & reload).
  - `kylverctl` CLI parse & JSON/table formatting tests.
  - Full headless Wayland integration suite (`input_ime_gestures.rs` and `text_input_v3.rs`).
- **Nested Dev (`mise run dev` on Wayland/X11 host):**
  - Live `kylverctl input layout next` switching between `us` and `de` in a terminal (`foot`/`ghostty`).
  - Live `kylverctl input cursor set --size 36` reloading cursor sprite without restarting compositor or shell.
  - Fcitx5 typing Japanese (Mozc) / Chinese (Pinyin) inside Chromium, terminal, `kylver-shell` Start Menu search, and `kylver-settings` search, verifying candidate popup appears directly beneath the text caret and never clips off the bottom edge.
  - Touchscreen / trackpad pinch-to-zoom inside nested `winit` window.
- **Bare-Metal TTY (`mise run vt:release`):**
  - Laptop touchpad: tap-to-click, natural scrolling, clickfinger right-click, disable-while-typing (DWT), 3-finger scroll/workspace swipe, 4-finger overview swipe, 2-finger pinch-to-zoom in Firefox/Chromium.
  - USB mouse hotplug (`DeviceAdded` / `DeviceRemoved`): per-device `[[device]]` `accel_profile = "flat"` and custom `scroll_factor` applied immediately on plug-in; `kylverctl input devices` updates live.
  - `Ctrl+Alt+F2` -> `Ctrl+Alt+F1` VT round-trip: zero stuck `Ctrl`/`Alt` modifiers in compositor or running clients.
  - Graphics tablet (Wacom / Huion) & touchscreen: `zwp_tablet_v2` pressure/tilt in Krita/Inkscape, `wl_touch` multi-touch on `kylver-shell` bar & Launcher.
  - HiDPI output (`scale_120 = 180` / `240`): crisp native 36px/48px cursor on both KMS hardware cursor plane and `wgpu` software cursor fallback, plus synced XWayland root cursor in Steam/X11 apps.

---

## Key Technical Risks & Mitigations

| Risk | Impact | Mitigation |
| --- | --- | --- |
| **IME `grab_keyboard` locking out compositor shortcuts or lockscreen** | User trapped if Fcitx5/IBus crashes, stalls, or intercepts `Super` / `Ctrl+Alt+Fn` | Always run VT switch (`Ctrl+Alt+F1..F12`), session-lock guard (`C02`), Overview mode, and `Super` (`Logo`) keybinds **before** forwarding to `InputMethodKeyboardGrab`; auto-release grab cleanly on IME client disconnect. |
| **Virtual keyboard <-> IME infinite key feedback loop** | Runaway key repeat or compositor freeze when Fcitx5 commits keys via `zwp_virtual_keyboard_v1` | Guard `VirtualKeyboard` dispatch with an explicit re-entrancy/source flag so virtual keys bypass `InputMethodKeyboardGrab` and global keybind interception and route directly to the focused `FocusTarget`. |
| **Stuck modifiers or stuck touches across `Ctrl+Alt+Fn` VT switches** | Broken keyboard shortcuts or stuck mouse/touch drags after returning from another TTY | Track pressed hardware keycodes explicitly in `XkbRuntimeState` and run `reset_input_state_for_session_pause()` on `SessionEvent::PauseSession` before `libinput.suspend()`, releasing all keys, cancelling active touches/gestures, and preserving only the locked XKB layout group. |
| **3-finger compositor swipe fighting client gestures (browsers / editors)** | Unwanted workspace/layout swipes inside apps or broken pinch-to-zoom | Lock gesture ownership cleanly at `GestureSwipeBegin` using configurable `[gestures]` finger counts; always forward `GesturePinch*` and `GestureHold*` to clients (`zwp_pointer_gestures_v1`) and respect active pointer lock (`zwp_pointer_constraints_v1`). |
| **HiDPI cursor exceeding KMS hardware cursor plane limits (e.g. 64×64 max on some GPUs)** | Invisible or clipped hardware cursor at `size = 48` + `2.0x` scale (`96px`) | `DrmHardwareCursor` checks resolved physical sprite `(w, h)` against `HardwareCursorCaps::{max_width, max_height}` and automatically yields `HardwareCursorPlan::FallbackSoftware`, letting `StageBSceneHost` composite the crisp scaled sprite in the single `wgpu` pass. |
| **`libinput` `ConfigStatus::Unsupported` errors on heterogeneous devices** | Crashes or noisy log spam when touchpad knobs are attempted on mice or virtual keyboards | Gate every `input::Device::config_*` call on its capability query (`config_tap_finger_count() > 0`, `config_dwt_is_available()`, etc.) and log unsupported combinations only at `tracing::debug!`. |
| **`kylver-shell` password fields triggering IME candidate popups** | Passwords leaked into IME history or candidate dictionary on Wi-Fi / Lock screen | Check `rune::Runtime::has_secure_focus()` in `CpuPanelRuntime::ime_state()` and set `zwp_text_input_v3::set_content_type(ContentHint::SensitiveData, ContentPurpose::Password)` (and suppress IME preedit/popups on lock surfaces per `C02`). |

---

## Global Definition of Done (Every Work Package)

Every work package (`WP-04-0` through `WP-04-9`) MUST satisfy before merge:
1. `mise run fmt` (`cargo fmt --all --check`) — zero formatting diffs.
2. `mise run clippy` (`cargo clippy --workspace --all-targets --all-features -- -D warnings`) — zero warnings, honoring `allow_attributes = "deny"` and `unwrap_used = "warn"`.
3. `mise run doc` (`RUSTDOCFLAGS='-D warnings'`) — all new public types, fields, and methods documented cleanly.
4. `mise run test` — all existing and new isolated unit + headless Wayland integration tests pass deterministically without host D-Bus or hardware `/dev/input` dependencies.
5. `mise run deny` — strict 5-layer crate DAG (`deny.toml`) and license/advisory checks pass.
6. `mise run typos` & `mise run luau-check` — all `.luau` files and `types/*.d.luau` type-check cleanly under `--!strict`.
7. Zero new `unsafe` blocks, zero regressions to Stage B Direct Scanout (`0` GPU passes when unobstructed), and `kylver-shell` remains at `0 MiB` GPU memory.
