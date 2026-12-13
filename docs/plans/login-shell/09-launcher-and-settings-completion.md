# Component 09: Launcher Enhancements & Daily-Driver Settings Completion

This plan specifies **Component 09** of `kylver-de`'s full Linux Wayland login shell roadmap ([`README.md`](./README.md)): upgrading the GPU-free native Rune Start Menu launcher (`kylver-services::launcher` + `kylver-shell-ui::start_menu`) with a pluggable `SearchProvider` architecture, inline calculator, `>` command runner with `$PATH` completion & history, unified modal routes, and safe session/power dispatch — and expanding the standalone GPU-free **Kylver Settings** app (`kylver-settings`, over `kylver_rune_surface_v1`) from 8 personalization/shell pages to a complete **15-page daily-driver Control Center** covering **Input**, **Displays & Color**, **Network & VPN**, **Bluetooth**, **Audio**, **Power & Lock**, **Startup Apps**, and refined **System & Integrations**.

Component 09 operates strictly within **Layer 1** (`kylver-kit`), **Layer 3** (`kylver-services`, `kylver-shell-core`, `kylver-shell-ui`), and **Layer 4** (`kylver-settings`). Both `kylver-shell` and `kylver-settings` remain **100% GPU-free** (`FontSmoothing::Off`, `0 MiB` client VRAM) with **zero duplicate D-Bus or PipeWire daemons** in `kylver-settings` and **zero `unsafe` code**.

---

## Current State vs. Target State

| Capability Area | Current State in `kylver-de` | Target State (End of Component 09) |
| --- | --- | --- |
| **Launcher Search Architecture** | Hardcoded monolithic `build_search_rows` in `crates/kylver-services/src/launcher/search.rs` handling `MenuTree`, `OpenWindowEntry`, and `RecentFile` inline | Clean `SearchProvider` trait + `ProviderRegistry` (`provider.rs`) separating built-in & future Luau providers without bloating `search.rs`; supports exclusive prefix modes and unified rank merging |
| **Inline Calculator** | Absent; typing `2 + 2` or `0xff in dec` shows `"No matching apps, open windows, files, or actions"` | Pure-Rust, zero-`unsafe` safe expression evaluator (`calculator.rs`) supporting `+ - * / ^ % ()`, trig/`sqrt`/`log`, hex/bin/oct literals, and unit/percentage conversions; dedicated `IconName::Calculator` hero result card with `Enter` / `Ctrl+C` copy-to-clipboard |
| **Command Runner (`>` Prefix)** | Absent; launching arbitrary desktop CLI commands requires opening a terminal | Exclusive `>` prefix provider (`command_runner.rs`) with cached `$PATH` executable completion (`Tab`), quoted argv parsing, `Shift+Enter` terminal wrapping, persistent MRU history in `$XDG_STATE_HOME/kylver/command-history.json`, and clean compositor-env detached spawning |
| **Unified Modal Routes** | Only `appearance.wallpapers` (`kylver.wallpaper-picker`) is wired; no launcher routes for Clipboard, Emoji, or Theme Picker carousel | `ResolvedRoute::ModalRedirect { modal_id, args }` + first-class menu items & aliases for `kylver.clipboard`, `kylver.emojis`, `kylver.theme-picker`, and `kylver.wallpaper-picker` |
| **Session & Power Actions** | `PowerActionKind::Logout` (`crates/kylver-shell-ui/src/start_menu/state.rs:1747`) emits `ShellAction::Quit`, killing only `kylver-shell` while leaving `kylver` compositor running; Reboot/Shutdown fire `systemctl` immediately without confirmation | `PowerActionKind::Logout` emits `ShellAction::QuitSession` (`kylver_shell_manager_v1::quit_session`, C01); `Lock` invokes C02 native lock (`ShellAction::LockSession`); destructive actions (`Logout`, `Reboot`, `Shutdown`) route through C07's confirmation dialog (`ShellAction::OpenConfirmDialog`) |
| **Settings Navigation & Scope** | Flat 8-item left rail (`Appearance`, `Bar`, `Launcher`, `Notifications`, `Keybinds`, `Extensions`, `System`, `About`); `docs/architecture/settings-app.md` leaves hardware/connectivity out | Cleanly grouped 4-section scrollable left rail (`Personalization`, `Workspace`, `Devices & Connectivity`, `System`) spanning 15 daily-driver pages with live cross-page search & `"Match"` badges |
| **Input Settings** | None in GUI (`input.toml` / `libinput` / XKB absent from Settings) | `pages/input.rs`: XKB layout list (add/remove/reorder/variant/options + repeat delay/rate), Mouse (accel speed/profile, natural scroll, left-handed), Touchpad (tap-to-click, natural scroll, click/scroll method, DWT), Cursor theme & size — backed live by C04 `input.toml` + compositor IPC |
| **Displays, Brightness & Night Light** | Excluded from Settings; `MonitorCommand::Set` exists in `kylver-protocol` but has no visual arrangement canvas or Night Light UI | `pages/displays.rs`: Interactive 2D monitor arrangement canvas with snap-to-edge positioning, mode/Hz/fractional scale/rotation/mirror with 15s revert safety banner, per-display sysfs + DDC/CI brightness sliders, and Night Light schedule + Kelvin slider (C03) |
| **Network, Bluetooth & Audio** | Live `NetworkService`, `BluetoothService`, and `PipeWireService` run in `kylver-services` with zero Settings UI | `pages/network.rs` (wired/Wi-Fi/saved/VPN/link details), `pages/bluetooth.rs` (adapter power/discoverable/scan + paired/nearby cards with battery %), and `pages/audio.rs` (default sink/source, live `MicPeakSnapshot` meter, per-app stream mixer, system/notification sound toggles) |
| **Power, Lock & Startup Apps** | `pages/system.rs` only exposes Stay Awake + 2 unwired timeouts (`screensaver_secs`, `lock_secs`); zero XDG Autostart management | Dedicated `pages/power_lock.rs` (power profiles, battery health & charge limit, lid/power-button actions, live 4-stage Idle pipeline `Dim -> DPMS Off -> Lock -> Suspend` wired to C02, lock screen appearance) + `pages/startup.rs` (XDG Autostart `/etc/xdg/autostart` + `~/.config/autostart` manager) + focused `pages/system.rs` |
| **Offline Headless Test Coverage** | `crates/kylver-settings/tests/headless_settings_ui.rs` covers 8 pages | Extended headless coverage mounting, stepping (`CpuPanelRuntime`), searching, and mutating all 15 pages offline (zero D-Bus, zero Wayland display) + unit tests for calculator, command runner, providers, and autostart `.desktop` shadowing |

---

## Locked Architectural Decisions

1. **Strict 5-Layer Crate DAG & Zero-GPU Client Invariant (`deny.toml`):**
   - `kylver-services` (Layer 3) owns pure launcher providers (`provider.rs`, `calculator.rs`, `command_runner.rs`), XDG Autostart parsing/shadowing (`autostart.rs`), and service snapshot models — zero Rune, Smithay, or GPU dependencies.
   - `kylver-settings` (Layer 4) continues rendering 100% CPU-side via `CpuPanelRuntime<SettingsState>` over unprivileged `kylver_rune_surface_v1` (`FontSmoothing::Off`, zero `wgpu`/`ash`/`smithay`/`winit`).
   - Workspace lints (`unsafe_code = "deny"`, `allow_attributes = "deny"`, `RUSTDOCFLAGS='-D warnings'`) hold with **zero** new `unsafe` blocks across the entire component.
2. **Zero Duplicate D-Bus / PipeWire Daemons in `kylver-settings`:**
   - `kylver-settings` MUST NOT start a `tokio` runtime or open redundant NetworkManager, BlueZ, UPower, or PipeWire connections.
   - All live desktop-service queries and mutations (Network/VPN, Bluetooth, Audio, Power Profiles, Battery/Charge Limit, Idle/Stay-Awake, Notifications) flow through the existing `LiveSettingsHost::dispatch_shell_settings` bridge (`ControlRequest::ShellDispatch { target: "settings", action, args }` -> `kylver` Unix IPC -> `kylver_shell_v1` -> `ShellHost::handle_settings_command` -> `ServiceHub`).
   - Compositor-owned hardware state (Monitors, Night Light CTM, Input `libinput`/XKB/Cursor) flows directly over `ControlRequest::{Monitor, Input}` + atomic config files (`~/.config/kylver/{input.toml, monitors.toml, shell.toml}`) watched by `ConfigWatcher`.
   - `KylverSettingsHost` remains the sole abstraction boundary so `InMemorySettingsHost` drives deterministic offline tests with zero live sockets or D-Bus.
3. **Adaptive Low-Overhead Live Polling in `kylver-settings`:**
   - Dynamic hardware pages (`Audio` live mic peak meter, `Bluetooth` active discovery scan, `Network` live RX/TX stats & scan, `PowerLock` battery telemetry) poll `host` on an adaptive timer inside `crates/kylver-settings/src/wayland_app.rs` **only when the window is focused/active and that specific page is mounted** (`100 ms` on `Audio` when a mic capture stream is active; `1 s` on `Bluetooth` while discovering; `2 s` on `Network`/`PowerLock`; `0 Hz` idle on all static pages).
4. **RuneShell Strata Visual & Accessibility Fidelity (`wmfeht/runeshell`):**
   - Preserve exact styling from `crates/kylver-kit/src/{look.rs,panel_ui.rs}` and `crates/kylver-settings/src/controls.rs` (matching RuneShell's `startmenu-style/src/look.rs` & `runeshell-components/src/panel_ui.rs`):
     - Spacing ramp (`xxs=2`, `xs=4`, `sm=6`, `md=8`, `lg=12`, `xl=16`, `xxl=24`), row padding (`pl/pr: 18`, `py: 15`, indented `pl: 28` with `12px` `CornerDownRight`), group cards (`radius: look.round(10.0)`, `1px panel_border`, `card_surface(look)`), `250px` left rail with `ScrollBar` (`edge: 2.0`, `ends: 4.0`).
     - Enforce WCAG `>= 3.0:1` non-text & interactive contrast via `readable_accent_ink` / `readable_checked_toggle_colors` across all built-in dark and light themes (`kylver-dark`, `kylver-light`, `tokyo-night`, `everforest`, `catppuccin`, `nord`).
     - Respect parametric `roundness` (`0–200%`), `font_scale`, `transparency` (`PanelGlassSpec`), and `motion.animations_enabled` live without restart.
5. **Safe Pure-Rust Execution & Immutable System Defaults:**
   - Calculator evaluation uses a bounded recursive-descent parser (no shell `bc`/`python`, no `eval`, bounded AST depth & input length).
   - Command runner uses `parse_exec_argv` + `spawn_detached_tracked` (`WAYLAND_SOCKET` stripped, `WAYLAND_DISPLAY`/`DISPLAY`/`XDG_ACTIVATION_TOKEN` preserved, zombie reaping via `reap_exited_children`).
   - XDG Autostart never mutates `/etc/xdg/autostart/`; disabling a system autostart entry writes an atomic sparse override (`Hidden=true`) to `$XDG_CONFIG_HOME/autostart/<id>.desktop`.
6. **Cross-Component Integration Contracts (C01, C02, C03, C04, C07, C08):**
   - **C01:** `ShellAction::QuitSession` invokes `kylver_shell_manager_v1::quit_session`.
   - **C02:** `ShellAction::LockSession` invokes native `ext-session-lock-v1` locker; `IdleConfig` (`dim_secs`, `dpms_off_secs`, `lock_secs`, `suspend_secs`) and `LockConfig` sync with Component 02's idle pipeline & PAM locker.
   - **C03:** `pages/displays.rs` binds to `OutputSummary`, `MonitorCommand::Set`, Night Light CTM IPC, and `kylver-services::monitor` (sysfs + DDC/CI brightness).
   - **C04:** `pages/input.rs` binds to `~/.config/kylver/input.toml` and `ControlRequest::Input`.
   - **C07:** Destructive launcher power actions (`Logout`, `Reboot`, `Shutdown`) invoke `ShellAction::OpenConfirmDialog` (Component 07's `kylver.confirm-dialog` / confirmation modal).
   - **C08:** Unified launcher modal routes open `kylver.clipboard`, `kylver.emojis`, `kylver.theme-picker`, and `kylver.wallpaper-picker`; `pages/network.rs` consumes Component 08's VPN `NetworkService` APIs; `pages/power_lock.rs` consumes Component 08's `PowerService` charge-limit APIs.

---

## Parallel Execution Schedule & Dependency DAG

Work packages within the same **Wave** own strictly disjoint modules and files so they can execute concurrently across git worktrees or agents with zero merge conflicts.

```mermaid
flowchart TD
    WP090["Wave 09-0: WP-09-0 Shared Contracts, SearchProvider Trait, Config Schemas & Icons"]

    subgraph Wave1["Wave 09-1 — Launcher Providers, Autostart & Settings IPC Bridge (4 Parallel)"]
        WP091["WP-09-1: Inline Calculator Provider (calculator.rs)"]
        WP092["WP-09-2: Command Runner Provider & History (command_runner.rs)"]
        WP093["WP-09-3: Unified Modal Routes, Provider Registry & XDG Autostart"]
        WP094["WP-09-4: Shell Settings IPC Bridge & KylverSettingsHost Expansion"]
    end

    subgraph Wave2["Wave 09-2 — StartMenu UI & Settings Navigation Scaffold (2 Parallel)"]
        WP095["WP-09-5: StartMenu Calc Card, Run Mode, Modals & Session Confirm"]
        WP096["WP-09-6: Grouped Scrollable Rail, Controls & Adaptive Polling"]
    end

    subgraph Wave3["Wave 09-3 — Daily-Driver Settings Pages (6 Parallel)"]
        WP097["WP-09-7: Input Page (pages/input.rs)"]
        WP098["WP-09-8: Displays & Color Page (pages/displays.rs)"]
        WP099["WP-09-9: Network & VPN Page (pages/network.rs)"]
        WP0910["WP-09-10: Bluetooth Page (pages/bluetooth.rs)"]
        WP0911["WP-09-11: Audio Mixer Page (pages/audio.rs)"]
        WP0912["WP-09-12: Power/Lock, Startup Apps & Refined System/Launcher"]
    end

    WP0913["Wave 09-4: WP-09-13 Headless UI Suite, Provider/Autostart Tests & Docs"]

    WP090 --> WP091
    WP090 --> WP092
    WP090 --> WP093
    WP090 --> WP094

    WP091 --> WP095
    WP092 --> WP095
    WP093 --> WP095
    WP094 --> WP095

    WP093 --> WP096
    WP094 --> WP096

    WP096 --> WP097
    WP096 --> WP098
    WP096 --> WP099
    WP096 --> WP0910
    WP096 --> WP0911
    WP096 --> WP0912

    WP095 --> WP0913
    WP097 --> WP0913
    WP098 --> WP0913
    WP099 --> WP0913
    WP0910 --> WP0913
    WP0911 --> WP0913
    WP0912 --> WP0913
```

### Workstream Summary

| Workstream | Focus Area | Work Packages |
| --- | --- | --- |
| **WS-Contracts** | `SearchProvider` trait, `LauncherActionKind` / `ShellAction` extensions, `ShellConfig` schemas, Lucide icons | `WP-09-0` |
| **WS-Launcher** | Inline calculator, `>` command runner & history, modal routes, StartMenu UI & power confirm fix | (`WP-09-1` ∥ `WP-09-2` ∥ `WP-09-3`) → `WP-09-5` |
| **WS-Settings-Core** | `kylver-shell` `"settings"` IPC handlers, `KylverSettingsHost` + `InMemorySettingsHost`, grouped rail, canvas/meter controls, adaptive polling | `WP-09-4` → `WP-09-6` |
| **WS-Settings-Pages** | 6 daily-driver domains (`Input`, `Displays`, `Network`, `Bluetooth`, `Audio`, `Power & Lock` / `Startup` / `System`) | `WP-09-7` ∥ `WP-09-8` ∥ `WP-09-9` ∥ `WP-09-10` ∥ `WP-09-11` ∥ `WP-09-12` |
| **WS-Verification** | Offline `CpuPanelRuntime` headless tests across all 15 pages, provider/autostart unit suites, doc refresh | `WP-09-13` |

---

## Detailed Work Packages (Waves 09-0 – 09-4)

### Wave 09-0 — Core Contracts, Traits, Config Schemas & Icons (Sequential Gate)

#### `WP-09-0`: Shared Launcher Model, `SearchProvider` Trait, Config Extensions & Icons
- **Owns:** `crates/kylver-services/src/launcher/{model.rs,provider.rs}`, `crates/kylver-services/src/config.rs`, `crates/kylver-kit/src/icons.rs`, `crates/kylver-shell-core/src/surface.rs`
- **Depends on:** Component 01 (`quit_session`), Component 02 (idle stages), Component 04 (`input.toml` schema), Component 07 (confirmation modal)
- **Reference sources:** `crates/kylver-services/src/launcher/model.rs`, `crates/kylver-services/src/config.rs`, `crates/kylver-kit/src/icons.rs`, `crates/kylver-shell-core/src/surface.rs`
- **Tasks:**
  1. **Extend `crates/kylver-services/src/launcher/model.rs`:**
     - Add `MenuKind::{Calculator, Command}` and `RowSection::{Calculator, Command, Extension}` variants.
     - Add `LauncherActionKind` variants:
       ```rust
       /// Copy computed text (e.g. inline calculator answer) to the Wayland clipboard.
       CopyText {
           /// Exact text placed on the clipboard.
           value: String,
           /// Short toast/footer confirmation label (e.g. `"Copied 42"`).
           feedback: String,
       },
       /// Execute an arbitrary desktop command from the `>` command runner and record history.
       RunCommand {
           /// Full command line string to tokenize & execute.
           command: String,
           /// When `true`, wrap inside the detected terminal emulator.
           terminal: bool,
       },
       ```
     - Add `CalculatorResultMeta` (optional structured payload carried on `DisplayRow` or matched via `item_id` prefix `"calc."` + `label`/`detail`/`path` so existing `DisplayRow` remains compact and `Eq`):
       - `label`: formatted primary value (`"42"`, `"0xFF"`, `"62.137 mi"`)
       - `detail`: normalized input expression (`"6 * 7"`)
       - `path`: alternate representations (`"HEX 0x2A · BIN 0b101010"`)
  2. **Create `crates/kylver-services/src/launcher/provider.rs`:**
     - Define the clean pluggable provider abstraction so future native or Luau providers contribute ranked rows without modifying `search.rs`:
       ```rust
       /// Read-only context supplied to every registered [`SearchProvider`].
       pub struct SearchContext<'a> {
           pub snapshot: &'a LauncherSnapshot,
           pub active_menu: &'a str,
           pub raw_query: &'a str,
           pub trimmed_query: &'a str,
           pub show_open_windows: bool,
           pub enable_calculator: bool,
           pub enable_command_runner: bool,
       }

       /// Pluggable launcher search provider producing ranked [`DisplayRow`] items.
       pub trait SearchProvider: Send + Sync {
           /// Stable provider identifier (e.g. `"kylver.calculator"`, `"kylver.command-runner"`).
           fn id(&self) -> &str;

           /// Static tie-breaking priority (lower runs earlier; built-ins use `0..=100`,
           /// external/Luau providers default to `200`).
           fn priority(&self) -> u16 { 100 }

           /// Fast pre-filter avoiding work when this provider does not apply to `ctx`.
           fn handles_query(&self, ctx: &SearchContext<'_>) -> bool;

           /// When `true` (e.g. `>` command runner), suppresses lower-priority providers so the
           /// launcher renders a focused mode list.
           fn is_exclusive(&self, _ctx: &SearchContext<'_>) -> bool { false }

           /// Evaluates `ctx` and returns ranked [`DisplayRow`] results (lower `score` = higher rank).
           fn query(&self, ctx: &SearchContext<'_>) -> Vec<DisplayRow>;
       }

       /// Ordered registry merging built-in and dynamic/Luau [`SearchProvider`] implementations.
       pub struct ProviderRegistry {
           providers: Vec<Arc<dyn SearchProvider>>,
       }
       ```
     - Provide `ProviderRegistry::with_defaults()`, `register(Arc<dyn SearchProvider>)`, `unregister(id)`, and `search(&SearchContext<'_>) -> Vec<DisplayRow>` (honoring the highest-priority exclusive provider if any matches, otherwise merging and deterministically sorting by `(row.score, provider.priority(), row.label.to_lowercase(), row.item_id)`).
  3. **Extend `crates/kylver-services/src/config.rs` (`#[serde(default)]` backwards-compatible fields):**
     - `LauncherConfig`: add `enable_calculator: bool` (default `true`), `enable_command_runner: bool` (default `true`), `confirm_power_actions: bool` (default `true`).
     - `IdleConfig`: extend with full 4-stage pipeline matching Component 02:
       - `dim_secs: u64` (alias `"screensaver_secs"`, default `150`)
       - `dpms_off_secs: u64` (default `240`)
       - `lock_secs: u64` (default `300`)
       - `suspend_secs: u64` (default `900`, `0` disables)
       - Keep `screensaver_secs` getter/compatibility shim so existing `shell.toml` files migrate losslessly.
     - Add `PowerPolicyConfig` (`[power]`): `lid_close_battery: PowerTriggerAction` (`Suspend`), `lid_close_ac: PowerTriggerAction` (`Lock`), `power_button: PowerTriggerAction` (`Ask`), `charge_limit_enabled: bool`, `charge_limit_pct: u8` (`80`, clamped `50..=100`).
     - Add `LockScreenConfig` (`[lock]`): `show_clock: bool` (`true`), `show_media: bool` (`true`), `blur_wallpaper: bool` (`true`), `lock_before_suspend: bool` (`true`).
     - Add `AudioPreferencesConfig` (`[audio]`): `system_bell_mode: SystemBellMode` (`Sound` | `Visual` | `Both` | `Off`, default `Sound`).
  4. **Extend `crates/kylver-kit/src/icons.rs`:**
     - Verify existing icons (`Calculator`, `Clipboard`, `Monitor`, `Keyboard`, `Wifi`, `WifiOff`, `Ethernet`, `Bluetooth`, `BluetoothOff`, `Volume`, `VolumeLow`, `VolumeMute`, `Mic`, `MicOff`, `Battery`, `BatteryCharging`, `BatteryLow`, `Lock`, `Unlock`, `Moon`, `Power`, `Terminal`, `Sliders`, `Palette`, `Settings`, `Info`, `Trash`, `Plus`, `Refresh`, `Check`, `Close`, `ChevronUp`, `ChevronDown`).
     - Add missing daily-driver Lucide SVG variants inside `define_icons!`: `Sun` (`"sun"`, brightness & Night Light), `Shield` (`"shield"`, VPN & security), `Mouse` (`"mouse"`, pointer/mouse), `Touchpad` (`"touchpad"`, touchpad settings), `Headphones` (`"headphones"`, audio/BT output), `Zap` (`"zap"`, power profiles), `Rocket` (`"rocket"`, startup apps), `Smile` (`"smile"`, emoji picker route), `SwatchBook` (`"swatch-book"`, theme presets — fixing `"swatch-book"` string already referenced in `routes.rs:192`).
  5. **Extend `crates/kylver-shell-core/src/surface.rs` (`ShellAction`):**
     - Add:
       - `QuitSession` (requests compositor session termination via `kylver_shell_manager_v1::quit_session`, distinct from `Quit` which only stops `kylver-shell`)
       - `LockSession` (invokes Component 02 native session lock)
       - `CopyToClipboard { text: String, feedback: String }`
       - `OpenConfirmDialog { action: PowerActionKind, title: String, message: String, confirm_label: String, danger: bool }` (routes to Component 07 confirmation modal)
       - `RunCommand { command: String, terminal: bool }` (executes & persists to `command-history.json`)
- **Done criteria:** `cargo check --workspace --all-targets --all-features` and `cargo deny check` pass; unit tests validate `ShellConfig` TOML round-trip backwards compatibility with old `screensaver_secs` files, `IconName::from_id` for all new icons, and `ProviderRegistry` ordering + exclusive-mode suppression.

---

### Wave 09-1 — Launcher Providers, Autostart Backend & Settings IPC Bridge (4 Parallel Workstreams)

#### `WP-09-1`: Inline Calculator Provider (`calculator.rs`)
- **Owns:** `crates/kylver-services/src/launcher/calculator.rs`
- **Depends on:** `WP-09-0`
- **Reference sources:** `crates/kylver-services/src/launcher/{model.rs,provider.rs}`
- **Tasks:**
  1. **Tokenizer & Safe Recursive-Descent Parser (zero `unsafe`, zero regex, zero external process):**
     - Input guards: trim query, optional leading `=` (`= 2 + 2` forces evaluation even for single-literal conversions like `= 0xff`); reject queries longer than `256` bytes; cap recursion depth at `MAX_DEPTH = 64` to prevent stack overflow on pathological `((((...))))`.
     - Numeric literals: decimal (`3.14`, `1_000_000`, `1e-4`), hexadecimal (`0xFF`), binary (`0b1010_0101`), octal (`0o755`), trailing percentage (`15%` -> `0.15`, plus natural phrasing `25% of 400`).
     - Operators & precedence (lowest to highest):
       1. `+`, `-` (left-associative)
       2. `*`, `/`, `%` (left-associative, plus safe implicit multiplication for `2pi`, `2(3+4)`, `(1+2)(3+4)`)
       3. Unary `+`, `-`
       4. `^` (right-associative exponentiation, e.g. `2^3^2 == 512`)
       5. Parentheses `(...)` and function calls `fn(a)` / `fn(a, b)`
     - Built-in constants: `pi` (`π`), `e`, `tau`.
     - Built-in functions: `sin`, `cos`, `tan`, `asin`, `acos`, `atan`, `sqrt`, `cbrt`, `abs`, `ln`, `log10`, `log2`, `exp`, `floor`, `ceil`, `round`, `min(a,b)`, `max(a,b)`, `deg(rad)`, `rad(deg)`.
     - Lightweight base & unit conversions (`<expr> in <target>` or `<expr> to <target>`):
       - Bases: `hex`, `bin`, `oct`, `dec` (integers within `i64` range).
       - Length: `mm`, `cm`, `m`, `km`, `in`, `ft`, `yd`, `mi`.
       - Mass: `g`, `kg`, `oz`, `lb`.
       - Temperature: `c`, `f`, `k`.
       - Data sizes: `b`, `kb`, `mb`, `gb`, `tb`, `kib`, `mib`, `gib`, `tib`.
  2. **Strict Activation Guard (Zero False Positives on App Search):**
     - Require `has_math_signal == true`: at least one binary operator, function call, base prefix (`0x`/`0b`/`0o`), unit/base conversion clause, or leading `=`. Bare numbers (`"2025"`), version strings, or identifiers (`"firefox"`, `"e"`, `"pi"` without `=`) return `None` so normal app/file search is never polluted.
     - Reject `NaN` and `±Infinity` results cleanly (return `None` rather than crashing or showing garbage).
  3. **Smart Result Formatting & `SearchProvider` Implementation (`CalculatorProvider`):**
     - Strip floating-point noise (e.g. `0.1 + 0.2` formats cleanly as `"0.3"` using 12-significant-digit normalization; integers format cleanly without `.0`).
     - For integer results (`-2^53..=2^53`), populate `path` with compact alternate encodings (e.g. `"HEX 0x2A · BIN 0b101010"`).
     - Emit a single top-ranked `DisplayRow` with `item_id: "calc.result"`, `kind: MenuKind::Calculator`, `icon: "calculator"`, `section: RowSection::Calculator`, `score: -100_000` (pinned above normal fuzzy matches), and `action_kind: LauncherActionKind::CopyText { value: formatted, feedback: format!("Copied {formatted}") }`.
- **Done criteria:** Comprehensive unit tests in `calculator.rs` verify operator precedence, right-associative `^`, implicit multiplication, trig/sqrt/log, hex/bin/oct parsing & formatting, unit conversions (`100 km to mi`, `32 f to c`, `1024 mib to gib`, `25% of 400`), floating-point noise normalization, recursion-depth guard, division-by-zero rejection, and non-triggering on app queries (`"1password"`, `"firefox"`, `"e"`, `"3d"`).

#### `WP-09-2`: Command Runner Provider (`>` Prefix) & Persistent History (`command_runner.rs`)
- **Owns:** `crates/kylver-services/src/launcher/command_runner.rs`, `crates/kylver-services/src/launcher/actions.rs`
- **Depends on:** `WP-09-0`
- **Reference sources:** `crates/kylver-services/src/launcher/actions.rs`, `crates/kylver-services/src/config.rs` (`kylver_state_dir`, `write_file_atomic`)
- **Tasks:**
  1. **Command History Store (`CommandHistoryStore`):**
     - Default path: `default_command_history_path()` -> `$XDG_STATE_HOME/kylver/command-history.json` (`kylver_state_dir().map(|d| d.join("command-history.json"))`).
     - Schema:
       ```rust
       #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
       pub struct CommandHistoryEntry {
           pub command: String,
           pub terminal: bool,
           pub run_count: u32,
           pub last_used_unix: u64,
       }

       #[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
       pub struct CommandHistoryStore {
           pub entries: Vec<CommandHistoryEntry>,
       }
       ```
     - Bounded MRU cap (`MAX_COMMAND_HISTORY = 100`): `record(command, terminal, now_unix)` deduplicates by trimmed command, increments `run_count`, promotes to front, truncates to `100`, and persists via `write_file_atomic`.
     - Corrupt or missing JSON gracefully falls back to an empty store (never panics).
  2. **`$PATH` Executable Index (`PathExecutableIndex`):**
     - Scans `std::env::split_paths(path_var)` cleanly in pure Rust (checking `metadata.is_file()` and Unix mode bits `mode & 0o111 != 0`), deduplicating executable basenames sorted alphabetically.
     - Provide `scan_path_executables_from(dirs: &[PathBuf]) -> Vec<String>` for deterministic unit tests isolated from host `$PATH`.
     - Lazy/refreshable cache attached to `LauncherSnapshot` (re-scanned on launcher refresh, never on every keystroke).
  3. **`CommandRunnerProvider` (`impl SearchProvider`):**
     - Activates when `ctx.enable_command_runner && ctx.trimmed_query.starts_with('>')`.
     - `is_exclusive() == true`: switches launcher results into focused command-runner mode.
     - Query parsing (`parse_command_runner_query(raw: &str) -> Option<&str>`): strips leading `>` and optional leading whitespace.
     - Result generation:
       - If body is empty (`">"`): list MRU `CommandHistoryStore` entries (up to 15) with `IconName::Terminal`, detail showing `"Recent command · Run <N>×"` (or `"Run in terminal"` badge when `terminal == true`).
       - If body is non-empty (`"> htop"`, `"> notify-send 'hi'"`):
         1. Always emit primary direct-run row (`score: -90_000`, `label: format!("Run `{body}`")`, `detail: "Enter to run · Shift+Enter to run in terminal"`, `action_kind: LauncherActionKind::RunCommand { command: body, terminal: false }`).
         2. Emit matching history rows (prefix/substring/fuzzy match on `entry.command`, boosted by recency + `run_count`).
         3. When `body` is a single token (no spaces yet), emit top 12 `$PATH` executable completions (prefix first, then fuzzy subsequence via `fuzzy_subsequence_score`) with `detail: "Executable in $PATH · Tab to complete"`.
  4. **Clean Compositor-Environment Execution (`actions.rs`):**
     - Add `spawn_command_line_with_env(command: &str, terminal: bool, activation_token: Option<&str>, wayland_display: Option<&str>, xwayland_display: Option<&str>) -> Result<(), ServiceError>`:
       - Parses `command` via `parse_exec_argv` (no implicit `bash -c` injection; users who explicitly want shell pipes can run `sh -c "..."`), strips `WAYLAND_SOCKET`, injects `WAYLAND_DISPLAY`, `DISPLAY`, and `XDG_ACTIVATION_TOKEN`, wraps in `detect_terminal_command()` when `terminal == true`, and spawns via `spawn_detached_tracked` so children are reaped non-blockingly.
- **Done criteria:** Unit tests verify `>` prefix parsing, `$PATH` scanning with executable vs non-executable files in `TempDir`, completion ranking, `CommandHistoryStore` MRU deduplication/capping/atomic JSON round-trip, and `build_exec_command` environment hygiene (`WAYLAND_SOCKET` removed, `WAYLAND_DISPLAY` & `XDG_ACTIVATION_TOKEN` set).

#### `WP-09-3`: Unified Modal Routes, Provider Registry Integration & XDG Autostart Manager
- **Owns:** `crates/kylver-services/src/launcher/{routes.rs,search.rs,mod.rs}`, `crates/kylver-services/src/autostart.rs`, `crates/kylver-services/src/lib.rs`
- **Depends on:** `WP-09-0`, `WP-09-1`, `WP-09-2` (can start immediately on `routes.rs` & `autostart.rs`, finalizing `mod.rs`/`search.rs` once trait impls compile)
- **Reference sources:** `crates/kylver-services/src/launcher/{routes.rs,search.rs,mod.rs}`, RuneShell `startmenu-omarchy/src/routes.rs`
- **Tasks:**
  1. **Unified Modal Routes & Menu Tree Entries (`routes.rs`):**
     - Add `ResolvedRoute::ModalRedirect { modal_id: String, args: Value }` (mirroring RuneShell's `ResolvedMenuRoute::ModalRedirect`) with `canonical_route_key()` returning `format!("modal:{modal_id}")`.
     - Add top-level/appearance modal entries into `build_kylver_menu_tree`:
       - `appearance.theme-picker`: `label: "Theme Picker"`, `icon: "palette"`, `action_kind: LauncherActionKind::OpenModal { modal_id: "kylver.theme-picker" }`, aliases: `["theme-picker", "themes-carousel", "kylver.theme-picker"]`.
       - `utilities` submenu (or top-level actions under `root` for 1-click access):
         - `utilities.clipboard`: `label: "Clipboard History"`, `icon: "clipboard"`, `action_kind: LauncherActionKind::OpenModal { modal_id: "kylver.clipboard" }`, aliases: `["clipboard", "clipboard-history", "clip", "kylver.clipboard"]`.
         - `utilities.emojis`: `label: "Emoji Picker"`, `icon: "smile"`, `action_kind: LauncherActionKind::OpenModal { modal_id: "kylver.emojis" }`, aliases: `["emoji", "emojis", "symbols", "kylver.emojis"]`.
     - Wire direct modal redirect resolution in `resolve_route()` for tokens `"clipboard"`, `"clipboard-history"`, `"kylver.clipboard"`, `"emoji"`, `"emojis"`, `"kylver.emojis"`, `"theme-picker"`, `"kylver.theme-picker"`, `"wallpaper"`, `"wallpapers"`, `"kylver.wallpaper-picker"` while keeping `"themes"` / `"appearance.themes"` opening the inline themes submenu (backwards-compatible with existing `routes.rs` tests).
  2. **Refactor `search.rs` onto `ProviderRegistry`:**
     - Wrap existing MenuTree, OpenWindows, and RecentFiles search blocks as `MenuTreeProvider`, `OpenWindowProvider`, and `RecentFileProvider` implementing `SearchProvider`.
     - Keep `build_display_rows(...)` and `search_launcher(...)` public signatures 100% backwards-compatible, adding `LauncherSnapshot::search_with_registry(&self, registry: &ProviderRegistry, active_menu: &str, query: &str, cfg: &LauncherConfig) -> Vec<DisplayRow>` and storing `command_history: CommandHistoryStore` + `path_executables: Vec<String>` on `LauncherSnapshot`.
  3. **Pure-Rust XDG Autostart Manager (`crates/kylver-services/src/autostart.rs`):**
     - Implement Freedesktop Desktop Application Autostart Specification with zero external processes:
       ```rust
       #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
       #[serde(rename_all = "kebab-case")]
       pub enum AutostartSource {
           /// Defined only in `~/.config/autostart/`.
           User,
           /// Defined in `/etc/xdg/autostart/` with no user override.
           System,
           /// System entry shadowed by a user override in `~/.config/autostart/`.
           SystemOverridden,
       }

       #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
       pub struct AutostartEntry {
           pub id: String,              // filename stem, e.g. "nm-applet"
           pub name: String,
           pub comment: String,
           pub exec: String,
           pub icon: String,
           pub enabled: bool,           // !hidden && x_gnome_autostart_enabled
           pub terminal: bool,
           pub source: AutostartSource,
           pub desktop_path: PathBuf,
           pub only_show_in: Vec<String>,
           pub not_show_in: Vec<String>,
       }
       ```
     - Core deterministic operations (taking explicit `user_dir: &Path, system_dirs: &[PathBuf]` for isolated tests + default helpers using `kylver_config_dir()/../autostart` / `$XDG_CONFIG_HOME/autostart` and `$XDG_CONFIG_DIRS` `/etc/xdg/autostart`):
       - `list_autostart_entries_in(user_dir, system_dirs) -> Vec<AutostartEntry>`: merges entries by `<id>.desktop` stem (user overrides system), evaluates `Hidden=true` and `X-GNOME-Autostart-enabled=false`, filters `NotShowIn` containing `"Kylver"` (or flags them clearly).
       - `set_autostart_enabled_in(user_dir, system_dirs, id, enabled) -> Result<AutostartEntry, ServiceError>`:
         - For `System` entries being disabled: writes atomic `~/.config/autostart/<id>.desktop` copying essential fields + `Hidden=true\nX-GNOME-Autostart-enabled=false\n`.
         - For `SystemOverridden` entries being re-enabled: if the user file only toggled `Hidden`/`X-GNOME-Autostart-enabled`, deletes the shadow file (or rewrites `Hidden=false` / `X-GNOME-Autostart-enabled=true` if user customized `Exec`/`Name`).
         - For `User` entries: updates `Hidden=` and `X-GNOME-Autostart-enabled=` in-place atomically while preserving unrelated keys.
       - `create_autostart_entry_in(user_dir, spec: &NewAutostartSpec) -> Result<AutostartEntry, ServiceError>`: validates non-empty `name` and `exec`, slugifies a collision-free `<id>.desktop`, writes valid `[Desktop Entry]` atomically.
       - `remove_autostart_entry_in(user_dir, system_dirs, id) -> Result<(), ServiceError>`: deletes user-owned `~/.config/autostart/<id>.desktop` (refuses to delete pure `System` entries with a clear error directing callers to disable instead).
- **Done criteria:** Unit tests cover all new modal routes & backwards-compatible `"themes"`/`"power"` routes, `ProviderRegistry` merging with a mock custom provider, and `autostart.rs` full lifecycle (system/user merge, disabling system entry via `Hidden=true` shadow, re-enabling, adding custom app, rejecting deletion of system file) inside `TempDir`.

#### `WP-09-4`: `kylver-shell` Settings IPC Bridge & `KylverSettingsHost` Expansion
- **Owns:** `crates/kylver-shell-core/src/host.rs`, `crates/kylver-services/src/bluetooth.rs`, `crates/kylver-settings/src/{host.rs,watcher.rs}`
- **Depends on:** `WP-09-0`, Component 01 (`quit_session`), Component 02 (lock/idle), Component 03 (Night Light / DDC), Component 04 (`input.toml` / `ControlRequest::Input`), Component 07 (confirmation modal), Component 08 (VPN + charge limit)
- **Reference sources:** `crates/kylver-shell-core/src/host.rs:1801-2158`, `crates/kylver-settings/src/host.rs`, `crates/kylver-settings/src/watcher.rs`
- **Tasks:**
  1. **Extend `BluetoothService` (`crates/kylver-services/src/bluetooth.rs`):**
     - Add `pub async fn set_discoverable(&self, discoverable: bool) -> Result<(), ServiceError>` setting `org.bluez.Adapter1.Discoverable` via `org.freedesktop.DBus.Properties.Set` (mirroring existing `set_powered`), updating local snapshot optimistically in offline mode.
  2. **Wire new `ShellAction` variants in `crates/kylver-shell-core/src/host.rs`:**
     - `ShellAction::QuitSession` -> invokes `self.wayland.quit_session()` (Component 01 protocol request to cleanly terminate the compositor session).
     - `ShellAction::LockSession` -> triggers Component 02's lock session path (never raw `loginctl` fallback unless running outside native lock).
     - `ShellAction::CopyToClipboard { text, feedback }` -> writes UTF-8 text via `kylver-services::clipboard_history` / Wayland data device (`wl_data_source` / `ext-data-control-v1` from C05) and optionally emits subtle status feedback.
     - `ShellAction::OpenConfirmDialog { action, title, message, confirm_label, danger }` -> opens Component 07's confirmation dialog modal bound to the concrete post-confirm callback (`QuitSession`, `systemctl reboot`, `systemctl poweroff`, `systemctl suspend`).
     - `ShellAction::RunCommand { command, terminal }` -> spawns via `spawn_command_line_with_env` using compositor `WAYLAND_DISPLAY`/`DISPLAY` and records into `CommandHistoryStore` (`command-history.json`), refreshing the `Launcher` slice.
  3. **Expand `ShellHost::handle_settings_command` (`target == "settings"` in `crates/kylver-shell-core/src/host.rs`):**
     - Expose live read/write JSON actions over the existing `ControlRequest::ShellDispatch` bridge so `kylver-settings` accesses `ServiceHub` with zero duplicate daemons:
       - **Network:** `network-status` (returns `NetworkSnapshot` + saved profiles + VPN list), `network-set-wifi [bool]`, `network-scan`, `network-connect [ssid, passphrase?]`, `network-disconnect [iface?]`, `network-forget [ssid]`, `network-set-autoconnect [uuid, bool]`, `network-vpn-toggle [uuid, bool]`.
       - **Bluetooth:** `bluetooth-status` (returns `BluetoothSnapshot`), `bluetooth-set-powered [bool]`, `bluetooth-set-discoverable [bool]`, `bluetooth-set-discovery [bool]`, `bluetooth-connect [addr]`, `bluetooth-disconnect [addr]`, `bluetooth-pair [addr]`, `bluetooth-trust [addr, bool]`, `bluetooth-remove [addr]`.
       - **Audio:** `audio-status` (returns `PipeWireSnapshot` including `mic_peak`), `audio-set-default-sink [id]`, `audio-set-default-source [id]`, `audio-set-volume [id, vol_f64]`, `audio-set-muted [id, bool]`, `audio-set-stream-volume [id, vol_f64]`, `audio-set-stream-muted [id, bool]`, `audio-test-sound`.
       - **Power & Idle:** `power-status` (returns `PowerSnapshot` + charge limit support/threshold + active `IdleMonitorStatus`), `power-set-profile [profile]`, `power-set-charge-limit [enabled, pct]`.
       - **Launcher:** `clear-command-history`.
  4. **Expand `KylverSettingsHost` (`crates/kylver-settings/src/host.rs`):**
     - Define clean, serializable host DTOs (reusing `kylver-services` types directly wherever possible: `NetworkSnapshot`, `BluetoothSnapshot`, `PipeWireSnapshot`, `PowerSnapshot`, `BacklightStatus`, `AutostartEntry`, `OutputSummary`):
       - `InputConfigSnapshot` (re-exporting/wrapping C04's `InputConfig`: keyboard layouts/variants/options/repeat, mouse accel/profile/natural_scroll/left_handed/middle_emulation, touchpad tap/drag/natural_scroll/click_method/scroll_method/dwt/speed, cursor theme/size + discovered cursor themes list).
       - `DisplaysSnapshot` (`outputs: Vec<OutputSummary>`, `night_light: NightLightSettings`, `backlight: BacklightStatus`, `ddc_brightness: BTreeMap<String, u32>`).
       - `NetworkSettingsSnapshot` (`snapshot: NetworkSnapshot`, `saved_profiles: Vec<SavedNetworkProfile>`, `vpn_profiles: Vec<VpnProfileSummary>`, `dns_servers: Vec<String>`, `mac_address: Option<String>`).
       - `PowerLockSnapshot` (`power: PowerSnapshot`, `charge_limit_supported: bool`, `charge_limit_enabled: bool`, `charge_limit_pct: u8`, `active_inhibitors: Vec<AppInhibitor>`).
     - Add corresponding trait methods on `KylverSettingsHost` with complete implementations in both `LiveSettingsHost` (wired to compositor IPC + `"settings"` shell IPC + `autostart.rs` + `input.toml`) and `InMemorySettingsHost` (rich realistic deterministic fixtures for offline headless tests: 2 outputs `eDP-1` + `DP-1`, 2 XKB layouts `us` + `de`, wired + 3 Wi-Fi APs + 1 WireGuard VPN, 1 BT adapter + 2 paired + 1 nearby device, 2 sinks + 2 sources + 2 playback streams + active mic peak, laptop battery at 78% + 92% health + charge limit, 3 autostart entries covering `System`, `SystemOverridden`, `User`).
  5. **Extend `ConfigWatcher` (`crates/kylver-settings/src/watcher.rs`):**
     - Add `ConfigChange::{Input, Monitors, Autostart}` watching `input.toml`, `monitors.toml`, and `$XDG_CONFIG_HOME/autostart/` so external CLI/editor changes refresh Settings live.
- **Done criteria:** Unit tests verify `ShellHost::handle_settings_command` dispatch for all new `"settings"` actions against offline `ServiceHub`, `InMemorySettingsHost` state mutations round-trip deterministically, and `ConfigWatcher::classify_path` classifies `input.toml`, `monitors.toml`, and `autostart/*.desktop`.

---

### Wave 09-2 — StartMenu UI & Settings Navigation Scaffold (2 Parallel Workstreams)

#### `WP-09-5`: StartMenu Calculator Card, `>` Command Runner UI, Modal Routes & Session Confirm Fix
- **Owns:** `crates/kylver-shell-ui/src/start_menu/{state.rs,view.rs,mod.rs}`
- **Depends on:** `WP-09-1`, `WP-09-2`, `WP-09-3`, `WP-09-4`
- **Reference sources:** `crates/kylver-shell-ui/src/start_menu/{state.rs,view.rs}`, RuneShell `startmenu-app/src/{state.rs,view.rs}`
- **Tasks:**
  1. **Wire `ProviderRegistry` into `StartMenuState` (`state.rs`):**
     - Add `SearchSection::{Calculator, Command}` (rendered at the very top above `Pinned`/`Apps` with headings `"CALCULATOR"` and `"RUN COMMAND"`).
     - Update `rebuild_search_rows()` to query `LauncherSnapshot::search_with_registry(...)`, respecting `self.config.enable_calculator` and `self.config.enable_command_runner`.
     - Add keyboard ergonomics in `on_key_event`:
       - When top/selected row is `MenuKind::Calculator`: `Enter` or `Ctrl+C` emits `ShellAction::CopyToClipboard { text, feedback }`, sets `self.status_hint = Some(feedback)`, and dismisses (or keeps open on `Ctrl+C` so user can chain calculations).
       - When in `>` command runner mode:
         - `Tab` completes the currently highlighted `$PATH` executable or history item into `self.query` (e.g. `> fir` + `Tab` -> `> firefox `).
         - `Shift+Enter` dispatches `ShellAction::RunCommand { command, terminal: true }`.
         - `Enter` dispatches `ShellAction::RunCommand { command, terminal: row_terminal }`.
  2. **Dedicated Inline Calculator Result Card (`view.rs`):**
     - When `row.kind == MenuKind::Calculator`, render a high-clarity elevated card (`min_h: 72px`, `px: 16`, `py: 12`, `radius: look.round(8.0)`, fill `kit.alpha(c.bg_accent, 0.12)` when active else `c.layer_01`, border `1px` `border_accent` when selected):
       - Left: `40×40` rounded accent icon tile (`look.icon_el(IconName::Calculator, 20.0, readable_accent_ink(...))`).
       - Center: primary answer in bold `20pt` (`c.text_strong`) + muted expression echo (`"6 * 7 ="`) + optional monospace alternate base strip (`"HEX 0x2A · BIN 0b101010"`).
       - Right: subtle `"Enter to copy"` keycap pill (`IconName::Copy` + `kit.ty.small`).
     - Update header search bar adornment when query starts with `>`: swap search icon to `IconName::Terminal` (`c.icon_accent`) and show `"Run Command"` mode pill on the right.
     - Update search placeholder to `"Search apps, windows, files, math, or > command..."`.
  3. **Handle Unified `ResolvedRoute::ModalRedirect` (`state.rs`):**
     - In `open_route()`, when `self.launcher.resolve_route(route)` returns `ResolvedRoute::ModalRedirect { modal_id, .. }`, immediately emit `ShellAction::OpenModal(modal_id)` and dismiss/avoid flashing the Start Menu panel.
  4. **Fix `PowerActionKind::Logout` & Destructive Action Confirmation (`state.rs:1745-1784`):**
     - Replace the broken `PowerActionKind::Logout => ShellAction::Quit` with:
       - `PowerActionKind::Lock` -> `ShellAction::LockSession` + `self.dismiss(tx)` (never requires confirmation).
       - `PowerActionKind::Suspend` -> if `self.config.confirm_power_actions` is false, suspend immediately; else optional confirm or immediate suspend (default immediate for Suspend, confirm for Logout/Reboot/Shutdown).
       - `PowerActionKind::Logout` -> when `confirm_power_actions == true`, emit `ShellAction::OpenConfirmDialog { action: PowerActionKind::Logout, title: "Log Out of Kylver?", message: "All open applications will be closed and you will return to the login screen.", confirm_label: "Log Out", danger: false }`; when `false`, emit `ShellAction::QuitSession`.
       - `PowerActionKind::Reboot` / `PowerActionKind::Shutdown` -> route through `ShellAction::OpenConfirmDialog { danger: true, ... }` when `confirm_power_actions == true`.
       - Dismiss Start Menu cleanly before presenting the confirmation modal so focus transfers deterministically to Component 07's modal.
- **Done criteria:** Unit tests in `kylver-shell-ui` verify: (a) typing `"2^10 + 24"` produces a top-ranked `SearchSection::Calculator` card and `Enter` emits `ShellAction::CopyToClipboard { text: "1048", .. }`, (b) typing `"> foot"` enters exclusive command mode, `Tab` completes executable, `Enter` emits `ShellAction::RunCommand { terminal: false }` and `Shift+Enter` emits `terminal: true`, (c) `open_route("clipboard")` / `"emojis"` / `"theme-picker"` emits `ShellAction::OpenModal`, and (d) `trigger_power_action(PowerActionKind::Logout)` never emits `ShellAction::Quit` (emits `OpenConfirmDialog` or `QuitSession`).

#### `WP-09-6`: Grouped Scrollable Left Rail, Shared Hardware Controls & Adaptive Polling
- **Owns:** `crates/kylver-settings/src/{state.rs,view.rs,controls.rs,wayland_app.rs,main.rs,lib.rs,pages/mod.rs}`
- **Depends on:** `WP-09-3`, `WP-09-4`
- **Reference sources:** `crates/kylver-settings/src/{state.rs,view.rs,controls.rs,wayland_app.rs}`, `docs/architecture/settings-app.md`
- **Tasks:**
  1. **Expand `SettingsPage` & Grouped Sidebar Navigation (`state.rs`, `view.rs`, `main.rs`):**
     - Expand `SettingsPage` enum to 15 variants in 4 `NavSection` groups:
       - **`PERSONALIZATION`:** `Appearance`, `Bar`, `Launcher`, `Notifications`
       - **`WORKSPACE`:** `Keybinds`, `Extensions`
       - **`DEVICES & CONNECTIVITY`:** `Displays`, `Input`, `Audio`, `Network`, `Bluetooth`
       - **`SYSTEM`:** `PowerLock`, `Startup`, `System`, `About`
     - Add `NavSection` enum (`Personalization`, `Workspace`, `Devices`, `System`) and `NAV_GROUPS: &[NavGroup]` table with exact icons & subtitles:
       - `Displays`: `"Displays & Color"`, `"Arrangement, scale, Night Light"`, `IconName::Monitor`
       - `Input`: `"Input"`, `"Keyboard, mouse, touchpad, cursor"`, `IconName::Keyboard`
       - `Audio`: `"Audio"`, `"Output, mic meter, app mixer"`, `IconName::Volume`
       - `Network`: `"Network"`, `"Ethernet, Wi-Fi, saved, VPN"`, `IconName::Wifi`
       - `Bluetooth`: `"Bluetooth"`, `"Adapter, paired & nearby devices"`, `IconName::Bluetooth`
       - `PowerLock`: `"Power & Lock"`, `"Profiles, battery, idle, locker"`, `IconName::Lock`
       - `Startup`: `"Startup Apps"`, `"XDG autostart applications"`, `IconName::Rocket`
       - `System`: `"System"`, `"Editor, IPC socket, portal"`, `IconName::Sliders`
     - Update `SettingsPage::parse` with comprehensive CLI/IPC slug aliases (`"displays"|"display"|"monitors"|"monitor"|"night-light"`, `"input"|"keyboard"|"mouse"|"touchpad"|"cursor"`, `"audio"|"sound"|"volume"|"mic"|"pipewire"`, `"network"|"wifi"|"ethernet"|"vpn"`, `"bluetooth"|"bt"`, `"power-lock"|"power"|"battery"|"idle"|"lock"|"lockscreen"`, `"startup"|"autostart"`).
     - Wrap the left-rail nav list (`build_rail` in `view.rs`) inside a vertical `bounded_scroll_with_bar` viewport (`rail_bar: ScrollBar` on `SettingsState`, `settings-rail-scroll`) with compact uppercase section headers (`10pt`, `weight: 700`, `tracking: 1.4`, `c.text_muted`, `pt: 12`, `pb: 4`, `px: 11`) and `min_h: 40.0` nav rows so all 15 pages fit effortlessly and scroll cleanly at `720px` height.
  2. **Extend `SettingsState` (`state.rs`):**
     - Add cached snapshots (`input_config`, `displays`, `network`, `bluetooth`, `audio`, `power_lock`, `autostart_entries`) + transient UI state (selected display connector, pending display-change revert countdown `Option<DisplayRevertPending>`, Wi-Fi passphrase draft per SSID, new autostart form state, Bluetooth remove confirm target, selected XKB layout picker choice).
     - Add clean state mutation methods delegating to `self.host`, updating cached snapshots, surfacing `save_error` / `status_banner`, and handling `ConfigChange::{Input, Monitors, Autostart}` in `reload_for_change`.
     - Wire cross-page search (`page_matches_search`) across all 15 pages (forwarding to each `pages::<mod>::matches_search`).
  3. **Add Reusable Hardware UI Primitives (`controls.rs`):**
     - `level_meter_bar(look, key, normalized: f32, active: bool) -> El`: `160px × 8px` rounded track (`fill.muted`, `1px control_border`) with live width-filled level indicator smoothly transitioning from `c.icon_accent` (`0–70%`) → `warning` (`70–90%`) → `danger` (`90–100%`).
     - `monitor_arrangement_canvas(state, look, outputs, selected_name, on_select, on_drag_end) -> El`: `w_full`, `h: 210px` rounded dark canvas (`c.bg_base`, `1px panel_border`) computing bounding-box scale transform from logical monitor rects `(x, y, w/scale, h/scale)` into pixel tiles, supporting click-to-select and drag-to-reposition with pure `snap_monitor_position(dragged, others)` edge-snapping (within `24` logical px) and non-overlapping validation.
     - `signal_badge(look, strength_pct: u8, secured: bool) -> El` & `battery_pill(look, pct: u8, charging: bool) -> El` maintaining `>= 3.0:1` WCAG contrast via `readable_accent_ink`.
  4. **Adaptive Dynamic Polling (`wayland_app.rs`):**
     - Add lightweight page-aware poll cadence in the `calloop` timer callback:
       - `Audio` active & focused -> `100 ms` refresh of `audio` snapshot (driving live `MicPeakSnapshot` meter).
       - `Bluetooth` active & discovering -> `1000 ms` refresh of `bluetooth` snapshot.
       - `Network` / `PowerLock` / `Displays` (or active 15s display-revert countdown) -> `1000–2000 ms` refresh / 1s countdown tick (auto-reverting unconfirmed monitor modes at `0s`).
       - All other pages or unfocused window -> `0` hardware polls (preserves idle CPU/battery).
- **Done criteria:** `kylver-settings` compiles cleanly with stubbed page modules; unit tests verify `SettingsPage::parse` for all 15 pages & aliases, `snap_monitor_position` edge snapping & overlap prevention, and adaptive poll interval selection.

---

### Wave 09-3 — Daily-Driver Settings Pages (6 Parallel Workstreams)

Every page module strictly follows the existing `pages/<name>.rs` contract (`pub const SEARCH_KEYWORDS`, `pub fn matches_search(&SettingsState, &str) -> bool`, `pub fn build(&SettingsState, ...) -> Vec<El>`), derives 100% of styling from `KylverLook`, and supports global cross-page search filtering.

#### `WP-09-7`: Input Settings Page (`pages/input.rs`)
- **Owns:** `crates/kylver-settings/src/pages/input.rs`
- **Depends on:** `WP-09-6`, Component 04 (`input.toml` + `ControlRequest::Input`)
- **Reference sources:** `crates/kylver-settings/src/pages/{keybinds.rs,launcher.rs}`, `crates/kylver-settings/src/controls.rs`
- **Tasks:**
  1. **KEYBOARD LAYOUTS & REPEAT section:**
     - Ordered XKB layout list card: each layout row displays layout code + human name (`"us — English (US)"`), optional variant badge (`"intl"`, `"dvorak"`), Move Up / Move Down `icon_button`s (`ChevronUp`/`ChevronDown`), Variant `choice_menu`, and Remove button (disabled when only 1 layout remains).
     - `"+ Add Keyboard Layout"` `choice_menu` over common XKB layouts (`us`, `gb`, `de`, `fr`, `es`, `it`, `pt`, `pl`, `ru`, `jp`, `kr`, `se`, `no`, `dk`, `fi`, `nl`, `ch`, `ca`, `br`, `in`, `tr`, `ua`, `cz`, `gr`).
     - Common XKB Options card rows: `Caps Lock Behavior` `choice_menu` (`Default`, `Escape` -> `caps:escape`, `Ctrl` -> `ctrl:nocaps`, `Swap Ctrl & Caps` -> `ctrl:swapcaps`), `Layout Switch Shortcut` `choice_menu` (`None`, `Alt+Shift` -> `grp:alt_shift_toggle`, `Super+Space` -> `grp:win_space_toggle`, `Caps Lock` -> `grp:caps_toggle`), `Compose Key` `choice_menu` (`None`, `Right Alt`, `Right Ctrl`, `Menu`).
     - Repeat Delay (`keyed_slider_control` + `72px` field: `150–1000 ms`, step `25 ms`, default `250 ms`) and Repeat Rate (`5–80 Hz`, step `1 Hz`, default `35 Hz`).
  2. **MOUSE section:**
     - Pointer Acceleration Speed (`-1.00..=1.00`, step `0.05`, snap `0.0`), Acceleration Profile (`segmented_toggles`: `Adaptive` / `Flat`), Natural Scrolling (`switch_row`), Left-Handed Mode (`switch_row`), Middle Click Emulation (`switch_row`).
  3. **TOUCHPAD section:**
     - Tap-to-Click (`switch_row`), Tap-and-Drag (indented `switch_row`), Natural Scrolling (`switch_row`), Click Method (`segmented_toggles`: `Clickfinger` / `Button Areas`), Scroll Method (`segmented_toggles`: `Two-Finger` / `Edge`), Disable While Typing (`switch_row`), Touchpad Speed (`-1.00..=1.00`, step `0.05`, snap `0.0`).
  4. **CURSOR section:**
     - Cursor Theme (`choice_menu` populated from discovered icon themes containing `cursors/` dirs) + Cursor Size (`segmented_toggles`: `16`, `20`, `24`, `32`, `48` px).
  5. **Footer:** `"Reset Input Defaults"` button + `"Edit input.toml"` editor handoff button.
- **Done criteria:** Every control mutates `state.input_config` through `KylverSettingsHost`, persists live to `input.toml` + triggers compositor reload, and filters accurately on search keywords (`xkb`, `repeat`, `flat`, `tap`, `dwt`, `cursor`).

#### `WP-09-8`: Displays & Color Page (`pages/displays.rs`)
- **Owns:** `crates/kylver-settings/src/pages/displays.rs`
- **Depends on:** `WP-09-6`, Component 03 (Multi-Monitor DRM, `MonitorCommand`, Night Light CTM, DDC/CI)
- **Reference sources:** `crates/kylver-protocol/src/ipc.rs` (`OutputSummary`, `MonitorCommand`), `crates/kylver-services/src/monitor.rs`
- **Tasks:**
  1. **ARRANGEMENT section:**
     - Embed `monitor_arrangement_canvas` showing all connected outputs (`OutputSummary`) with live drag-to-arrange + edge snapping, primary/focused indicator, and quick alignment buttons (`Snap Left`, `Snap Right`, `Align Top`, `Center Vertically`) + accessible `X` / `Y` `keyed_number_stepper` controls for keyboard-only arrangement.
     - **15-Second Revert Safety Banner:** Whenever resolution, refresh rate, scale, or rotation is applied, display an accent confirmation banner (`"Keep these display settings? Reverting in 14s…"` with `"Keep Changes"` and `"Revert Now"` buttons) so an unsupported mode never leaves the user stranded.
  2. **SELECTED DISPLAY (`<connector>`) section:**
     - Resolution & Refresh Rate `choice_menu` built from `OutputSummary.available_modes` (grouped cleanly, e.g. `"2560 × 1440 @ 144.0 Hz"`).
     - Display Scale: quick `segmented_toggles` (`100%`, `125%`, `150%`, `175%`, `200%`) + fine-grained `scale_120` slider (`0.75×..=3.00×`, step `0.05×`, snap `1.0×`).
     - Rotation (`segmented_toggles`: `0°`, `90°`, `180°`, `270°` mapping to `transform: 0..=3`).
     - Mirror Display (`choice_menu`: `Off` + other connected output names -> `mirror_of`).
     - `"Apply Display Changes"` primary `action_button` (enabled when draft differs from live `OutputSummary`).
  3. **BRIGHTNESS section:**
     - For internal outputs (`output.internal == true`) when `BacklightStatus.available`: slider `1–100%` backed by `kylver-services::monitor::set_backlight_percent`.
     - For external outputs with DDC/CI support (Component 03): per-output brightness slider `0–100%`; otherwise muted informational badge (`"DDC/CI unavailable on this display"`).
  4. **NIGHT LIGHT & COLOR TEMPERATURE section:**
     - Night Light (`switch_row`), Schedule (`segmented_toggles`: `Manual` / `Sunset–Sunrise` / `Custom`, indented when enabled), Custom Start / End hour pickers (indented when `Custom`), Color Temperature slider (`2500 K – 6500 K`, step `100 K`, snap `4000 K`) with live warm-amber swatch preview — wired to Component 03's `DrmCtmController`.
- **Done criteria:** Selecting outputs, dragging/nudging positions, staging mode/scale/rotation changes, applying with revert banner, reverting, and adjusting brightness & Night Light Kelvin all work cleanly through `KylverSettingsHost`.

#### `WP-09-9`: Network & VPN Page (`pages/network.rs`)
- **Owns:** `crates/kylver-settings/src/pages/network.rs`
- **Depends on:** `WP-09-6`, Component 08 (VPN `NetworkService` APIs)
- **Reference sources:** `crates/kylver-services/src/network.rs` (`NetworkSnapshot`, `NetworkDeviceInfo`, `WifiAccessPoint`, `ConnectivityState`)
- **Tasks:**
  1. **ACTIVE CONNECTION & LINK DETAILS section:**
     - Summary hero row with `ConnectivityState` badge (`Connected` / `Limited` / `Captive Portal` / `Offline`), active interface + transport icon (`Ethernet` or `Wifi`), live throughput (`RX / TX` from `NetworkStats`), and read-only monospace details row (`IPv4`, `Gateway`, `DNS`, `MAC`, negotiated speed / Wi-Fi band).
     - Wired Ethernet device rows (`NetworkKind::Ethernet`): interface name, link speed pill (`1000 Mbps`), IPv4 address, Connect/Disconnect button.
  2. **WI-FI section:**
     - Wi-Fi Radio master `switch_row` + `"Scan"` `icon_button` (`IconName::Refresh`).
     - Available Networks list (`WifiAccessPoint` sorted active-first, then signal strength): SSID, band badge (`5 GHz` / `6 GHz`), signal strength pill, lock icon (`secured`), `"Connected"` badge + `"Disconnect"` button OR `"Connect"` button.
     - Clicking `"Connect"` on a secured unsaved SSID expands an inline passphrase row (`keyed_draft_text_field_submit` with masked/password styling + `"Connect"` & `"Cancel"` buttons) calling `host.wifi_connect(ssid, Some(passphrase))`.
  3. **SAVED NETWORKS section:**
     - Persisted NetworkManager profiles (`saved_profiles`) showing SSID/name, type badge (`Wi-Fi` / `Ethernet`), `Auto-connect` switch, and `"Forget"` `icon_button` (`IconName::Trash`, calling `host.wifi_forget`).
  4. **VPN CONNECTIONS section:**
     - Configured VPN / WireGuard profiles (from Component 08) with `IconName::Shield`, protocol badge (`WireGuard` / `OpenVPN`), active IP pill when up, and per-profile Connect/Disconnect `switch_control`.
  5. **Unavailable State:** Graceful card when `!network.available` (`"NetworkManager service is unavailable"`).
- **Done criteria:** Full Wi-Fi toggle, scan, open/secured connect flow, disconnect, saved-network auto-connect & forget, and VPN toggle render cleanly and update state via `KylverSettingsHost`.

#### `WP-09-10`: Bluetooth Page (`pages/bluetooth.rs`)
- **Owns:** `crates/kylver-settings/src/pages/bluetooth.rs`
- **Depends on:** `WP-09-6`
- **Reference sources:** `crates/kylver-services/src/bluetooth.rs` (`BluetoothSnapshot`, `BluetoothAdapter`, `BluetoothDevice`)
- **Tasks:**
  1. **ADAPTER section:**
     - Bluetooth Power `switch_row` (`adapter.powered`, calling `host.bluetooth_set_powered`).
     - Discoverable `switch_row` (indented, disabled when `!powered`, calling `host.bluetooth_set_discoverable`).
     - Discovery Scan row: status description (`"Scanning for nearby devices…"` when `adapter.discovering`) + `"Start Scan"` / `"Stop Scan"` `action_button`.
  2. **PAIRED DEVICES section:**
     - Filtered `devices.iter().filter(|d| d.paired || d.trusted)` cards:
       - Device icon resolved from `device.icon` (`audio-headphones` -> `Headphones`, `input-keyboard` -> `Keyboard`, `input-mouse` -> `Mouse`, fallback `Bluetooth`), `device.display_name()`, MAC address subtitle (`mono_font`).
       - Live battery pill (`battery_pill` when `device.battery_pct` is `Some(pct)`), `"Connected"` accent badge when `connected`.
       - Controls: `"Connect"` / `"Disconnect"` button, `"Trust"` toggle pill/switch (`set_trusted`), and `"Remove"` `icon_button` (`IconName::Trash` with inline two-step confirm so paired headphones aren't accidentally dropped).
  3. **NEARBY DEVICES section:**
     - Filtered `devices.iter().filter(|d| !d.paired && !d.trusted && !d.blocked)` rows showing name/address, RSSI badge (`-58 dBm`), and `"Pair"` `action_button`.
  4. **Empty / Unavailable States:** Clean cards when `!bluetooth.available` (`"BlueZ daemon unavailable"`), when adapter is powered off (`"Turn on Bluetooth to manage devices"`), or when no nearby devices found.
- **Done criteria:** Adapter toggles, scan toggle, paired connect/disconnect/trust/two-step-remove, battery badge rendering, and nearby pairing all function cleanly offline via `InMemorySettingsHost`.

#### `WP-09-11`: Audio Mixer Page (`pages/audio.rs`)
- **Owns:** `crates/kylver-settings/src/pages/audio.rs`
- **Depends on:** `WP-09-6`
- **Reference sources:** `crates/kylver-services/src/pipewire.rs` (`PipeWireSnapshot`, `AudioDevice`, `AudioStream`, `AudioStreamDirection`, `MicPeakSnapshot`)
- **Tasks:**
  1. **OUTPUT DEVICE section:**
     - Default Output `choice_menu` over `audio.sinks` (showing `description` + active `port`/`profile` subtitle).
     - Master Output Volume row: Mute toggle `icon_button` (`Volume` / `VolumeLow` / `VolumeMute`) + `keyed_slider_control` (`0–150%`, step `1%`, snap `100%`, matching `VOLUME_MAX = 1.5`) + `72px` percentage field.
     - `"Test Sound"` `action_button` (`IconName::Play`) triggering `host.audio_test_sound()`.
  2. **INPUT DEVICE & LIVE METER section:**
     - Default Input `choice_menu` over `audio.sources`.
     - Input Volume / Gain row: Mic Mute toggle `icon_button` (`Mic` / `MicOff`) + slider (`0–150%`, snap `100%`).
     - **Live Input Level Meter row:** embeds `level_meter_bar(look, "audio-mic-meter", audio.mic_peak.normalized as f32, audio.mic_peak.active)` paired with live dBFS / recorder-app badge (`"OBS Studio · -24 dB"` or `"Idle"`), driven at `100 ms` while the Audio page is active.
  3. **APPLICATION MIXER section:**
     - Active playback streams (`audio.playback_streams()`) and capture streams (`audio.record_streams()`) rendered as per-app rows:
       - App name (`stream.app_name` falling back to `stream.description`), stream title subtitle, direction pill (`Playback` / `Recording`), per-stream Mute `icon_button`, and volume slider (`0–150%`, snap `100%`) calling `host.audio_set_stream_volume` / `audio_set_stream_muted`.
     - Empty-state row (`"No applications are currently playing or recording audio."`) when `streams.is_empty()`.
  4. **SYSTEM & NOTIFICATION SOUNDS section:**
     - Notification chime sound (`switch_row` synced to `shell.toml` `[notifications] sound_enabled`).
     - System bell behavior (`segmented_toggles`: `Sound` / `Visual` / `Both` / `Off`, persisted to `shell.toml` `[audio] system_bell_mode`, integrated with `xdg_system_bell_v1` from Component 05).
- **Done criteria:** Default sink/source selection, master & per-stream volume/mute mutations, live `MicPeakSnapshot` meter rendering, and sound preference persistence work cleanly through `KylverSettingsHost`.

#### `WP-09-12`: Power & Lock, Startup Apps, Refined System & Launcher Pages
- **Owns:** `crates/kylver-settings/src/pages/{power_lock.rs,startup.rs,system.rs,launcher.rs}`
- **Depends on:** `WP-09-6`, Component 02 (Idle pipeline & PAM locker), Component 08 (charge-limit backend)
- **Reference sources:** `crates/kylver-settings/src/pages/{system.rs,launcher.rs}`, `crates/kylver-services/src/{power.rs,idle.rs,autostart.rs}`
- **Tasks:**
  1. **`pages/power_lock.rs` (`Power & Lock`):**
     - **POWER PROFILE section:** `segmented_toggles_owned` over `power_profiles.profiles` (`Power Saver`, `Balanced`, `Performance`), disabled gracefully when `!power_profiles.available`.
     - **BATTERY & HEALTH section** (when `battery.is_present`): live status row (percentage pill, `BatteryState`, power draw `energy_rate` W, time remaining), Battery Health readout (`capacity`% = `energy_full / energy_full_design Wh`), plus Charge Limit `switch_row` & indented `50–100%` slider (shown when `charge_limit_supported`, wired to Component 08).
     - **POWER BUTTON & LID ACTIONS section:** Lid Close on Battery `choice_menu`, Lid Close on AC `choice_menu` (`Suspend` / `Lock` / `Do Nothing` / `Shutdown`), Power Button `choice_menu` (`Ask` / `Lock` / `Suspend` / `Shutdown` / `Do Nothing`) -> `shell.toml` `[power]`.
     - **IDLE PIPELINE section** (wired to Component 02):
       - Stay Awake (`switch_row`, showing active inhibitor count badge from `active_inhibitors`).
       - Visual progression summary pill bar (`Dim 2m 30s → Display Off 4m → Lock 5m → Suspend 15m`, graying out any `0 = Disabled` stage).
       - 4 live timeout sliders/steppers (`shell.toml` `[idle]`):
         1. Dim Screen (`dim_secs`: `0–3600 s`, step `15 s`)
         2. Display Power Off / DPMS (`dpms_off_secs`: `0–3600 s`, step `15 s`)
         3. Lock Screen (`lock_secs`: `0–7200 s`, step `30 s`)
         4. Auto-Suspend (`suspend_secs`: `0–14400 s`, step `60 s`)
       - Inline gentle warning badge if `dpms_off_secs` or `lock_secs` is configured shorter than `dim_secs` (non-blocking).
     - **LOCK SCREEN APPEARANCE section** (wired to Component 02 PAM locker): Show Clock (`switch_row`), Show Media Controls (`switch_row`), Blur Wallpaper (`switch_row`), Lock Before Suspend (`switch_row`) -> `shell.toml` `[lock]`.
  2. **`pages/startup.rs` (`Startup Apps`):**
     - Header toolbar row with `"+ Add Startup App"` `action_button` toggling an inline creation card (`Name`, `Command`, optional `Comment`, or `"Pick Installed App…"` `choice_menu`, `"Add"` & `"Cancel"` buttons).
     - Autostart Applications card listing `state.autostart_entries`:
       - App icon, `entry.name`, `entry.exec` (`mono_font` truncated), source pill (`User` / `System` / `Overridden`), Enable/Disable `switch_control` (`host.set_autostart_enabled`), and Delete `icon_button` (`IconName::Trash`, shown only for `AutostartSource::User`).
  3. **Refine `pages/system.rs` (`System & Integrations`):**
     - Remove the legacy 2-slider `IDLE & POWER` section (now comprehensively owned by `pages/power_lock.rs`) while adding a compact `"Quick Jump"` links row (`"Open Power & Lock"`, `"Manage Startup Apps"`) for discoverability.
     - Retain Preferred Text Editor (with detected badge + clear), Compositor IPC Socket status, XDG Desktop Portal sync, and add a read-only Session Environment diagnostic row (`XDG_CURRENT_DESKTOP`, `WAYLAND_DISPLAY`).
  4. **Update `pages/launcher.rs` (`Launcher`):**
     - Add an **ENHANCED PROVIDERS & SAFETY** card exposing switches for `Inline Calculator` (`enable_calculator`), `Command Runner (> prefix)` (`enable_command_runner`), `Confirm Destructive Power Actions` (`confirm_power_actions`), and a `"Clear Command History"` `action_button`.
- **Done criteria:** All 4 pages compile cleanly, persist settings atomically, handle empty/desktop-without-battery states gracefully, and pass cross-page search matching.

---

### Wave 09-4 — Headless Test Suite, Integration Tests & Documentation Refresh (Sequential Gate)

#### `WP-09-13`: Complete Offline Headless UI Tests, Provider Tests & Docs Refresh
- **Owns:** `crates/kylver-settings/tests/headless_settings_ui.rs`, `crates/kylver-shell-ui/src/start_menu/` (unit tests), `docs/architecture/settings-app.md`, `data/kylver-settings.desktop`
- **Depends on:** `WP-09-5`, `WP-09-7`, `WP-09-8`, `WP-09-9`, `WP-09-10`, `WP-09-11`, `WP-09-12`
- **Reference sources:** `crates/kylver-settings/tests/headless_settings_ui.rs`, `docs/architecture/settings-app.md`, `data/kylver-settings.desktop`
- **Tasks:**
  1. **Extend `crates/kylver-settings/tests/headless_settings_ui.rs` (zero D-Bus, zero Wayland display):**
     - Update `renders_pages_one_through_four_cpu_only_with_instances_and_r8_atlas` (or add `renders_all_fifteen_pages_cpu_only_with_instances_and_r8_atlas`) to iterate every `SettingsPage::ALL` (all 15 pages), verifying `FontSmoothing::Off`, `commit.instance_count > 10`, and `rt.max_seen_atlas_row() > 0` across both dark (`kylver-dark`) and light (`kylver-light`) presets and `roundness = 0.0` vs `1.0`.
     - Add cross-page search test cases verifying matches on every new page: `"touchpad"` -> `Input`, `"night light"` -> `Displays`, `"wireguard"` -> `Network`, `"headset"` -> `Bluetooth`, `"microphone"` -> `Audio`, `"charge limit"` / `"dpms"` -> `PowerLock`, `"autostart"` -> `Startup`.
     - Add interactive mutation tests per new domain against `InMemorySettingsHost`:
       - **Input:** add/reorder/remove XKB layout, toggle flat mouse profile & touchpad DWT, change cursor size -> verify host state & dirty redraw.
       - **Displays:** select second output, snap position, stage scale `150%` + rotation `90°`, apply -> verify 15s revert banner mounts -> test both `"Revert Now"` and `"Keep Changes"`; adjust Night Light Kelvin (`3800 K`) and backlight brightness (`65%`).
       - **Network:** toggle Wi-Fi radio, connect to secured AP with passphrase, forget saved network, toggle WireGuard VPN.
       - **Bluetooth:** toggle adapter power & discoverable, start scan, connect/trust paired device, two-step remove, pair nearby device.
       - **Audio:** switch default sink/source, set output volume `125%`, toggle mute, adjust per-app stream volume, verify `MicPeakSnapshot` meter updates frame output.
       - **Power & Lock:** switch power profile (`performance`), set charge limit (`80%`), update 4-stage idle pipeline (`dim=120`, `dpms=180`, `lock=240`, `suspend=600`), toggle lock screen appearance flags.
       - **Startup Apps:** toggle `System` autostart off (becomes `SystemOverridden`, `enabled == false`), re-enable, add custom startup app, delete user startup app.
  2. **End-to-End Launcher Provider & StartMenu Tests:**
     - Verify `StartMenuState` + `CpuPanelRuntime` renders the Calculator hero card and `>` Command Runner list with non-empty Rune instances and R8 glyph atlas rows, handles `Enter` (copy), `Tab` (complete), `Shift+Enter` (terminal run), modal redirects (`clipboard`, `emojis`, `theme-picker`), and safe `Logout` / `Reboot` / `Shutdown` confirmation dispatch.
  3. **Update Documentation & Desktop Entry:**
     - Update `docs/architecture/settings-app.md` (Section 1 Non-Goals & Section 4 Page Table) to reflect the expanded 15-page Control Center and live `"settings"` IPC architecture.
     - Expand `Keywords=` in `data/kylver-settings.desktop` (`display;monitor;night light;input;keyboard;mouse;touchpad;network;wifi;vpn;bluetooth;audio;sound;volume;power;battery;lock;startup;autostart;`) so launcher search finds Settings directly for every hardware domain.
- **Done criteria:** Full `mise run check` (`fmt`, `clippy`, `doc`, `test`, `deny`, `typos`, `luau-check`) passes with zero warnings and zero skipped headless tests.

---

## Performance Targets & Verification Matrix

### Runtime & Memory Budgets

| Metric | Component 09 Target | Notes |
| --- | --- | --- |
| `kylver-settings` GPU VRAM | **`0 MiB`** | 100% CPU-side `CpuPanelRuntime` over `kylver_rune_surface_v1` |
| `kylver-settings` startup time | **`< 20 ms`** | Zero duplicate `tokio` / D-Bus / PipeWire daemon initialization |
| Calculator evaluation latency | **`< 100 µs`** | Pure-Rust bounded recursive descent; zero allocations in tokenizer hot path |
| `>` Command Runner `$PATH` lookup | **`< 1 ms`** per keystroke | Pre-indexed executable list refreshed asynchronously on launcher refresh |
| Idle CPU on static Settings pages | **`0%`** | Adaptive poll timer suspends completely on static pages or unfocused windows |
| Audio live mic meter frame budget | **`< 1.5 ms`** CPU raster | `10 Hz` (`100 ms`) incremental redraw only while `Audio` page is visible & focused |
| Interactive WCAG contrast ratio | **`>= 3.0:1`** | Verified across all bundled dark and light presets via `KylverLook` contrast helpers |

### Environment Validation Matrix

- **Headless CI (`mise run test` — zero display, zero D-Bus, zero GPU):**
  - `crates/kylver-services`: unit tests for `calculator.rs`, `command_runner.rs`, `provider.rs`, `routes.rs`, `search.rs`, `autostart.rs`, `config.rs`, `bluetooth.rs`.
  - `crates/kylver-shell-ui`: `StartMenuState` + `CpuPanelRuntime` rendering & key-handling tests for calculator card, `>` command runner, modal redirects, and `PowerActionKind::Logout` confirmation/quit dispatch.
  - `crates/kylver-shell-core`: `ShellHost::handle_settings_command` IPC contract tests against offline `ServiceHub`.
  - `crates/kylver-settings/tests/headless_settings_ui.rs`: all 15 pages mounted, stepped, searched, and mutated offline via `InMemorySettingsHost`.
- **Nested Dev (`mise run dev`):**
  - Open Start Menu (`Mod+Space`): verify `2^10 + 48` calculator card (`Enter` copies `"1072"`), `> foot` command runner + `Tab` completion + history persistence across restarts, `clipboard`/`emojis`/`theme-picker` modal routes, and `Log Out` confirmation modal.
  - Open `kylver-settings` (`Mod+Comma` and `kylverctl settings <slug>` for every new slug): verify grouped scrollable left rail, cross-page search `"Match"` pills, light/dark live theme switch, `0%` vs `100%` roundness, and live IPC sync for Audio/Network/Bluetooth/Input/Displays/Power/Autostart.
- **Bare-Metal TTY (`mise run vt:release`):**
  - Multi-monitor drag arrangement + 15-second mode revert safety check, Night Light CTM slider visual shift, laptop sysfs / external DDC brightness slider, `PowerActionKind::Logout` cleanly exiting session back to DM/TTY without orphaned compositor.

---

## Key Technical Risks & Mitigations

| Risk | Impact | Mitigation |
| --- | --- | --- |
| **Calculator false positives polluting normal app/file search** | Typing `"1password"`, `"3d"`, `"e"`, or `"2026"` unexpectedly hijacks the top Enter slot | Enforce strict `has_math_signal` guard (requiring an operator, function call, base prefix, conversion clause, or leading `=`), plus comprehensive negative unit tests for common app names and filenames. |
| **Arbitrary command injection or shell quoting bugs in `>` Command Runner** | Unexpected subshell expansion, zombie processes, or `WAYLAND_SOCKET` `EBADF` errors in launched apps | Tokenize directly via `parse_exec_argv` (no implicit `sh -c`), strip `WAYLAND_SOCKET`, preserve `WAYLAND_DISPLAY`/`DISPLAY`/`XDG_ACTIVATION_TOKEN`, and track/reap children through `spawn_detached_tracked`. |
| **Blocking `kylver-settings` UI thread during slow D-Bus / `nmcli` / `pw-dump` calls** | Window stalls when scanning Wi-Fi/Bluetooth or toggling VPN | Keep `kylver-shell`'s `ServiceHub` as the single async owner of D-Bus/PipeWire I/O; execute slow mutations (`wifi-connect`, `bluetooth-pair`, `network-scan`) asynchronously on `ServiceHub`'s runtime returning immediate status/error replies, with bounded IPC socket timeouts in `LiveSettingsHost`. |
| **Display mode/scale misconfiguration locking user out of readable screen** | Black or unusable monitor after applying bad mode/Hz | Mandatory 15-second auto-revert safety timer (`DisplayRevertPending`) whenever `MonitorCommand::Set` changes resolution, refresh rate, scale, or transform; auto-restores previous `OutputSummary` if unconfirmed. |
| **Left rail crowding with 15 pages on compact `760×520` windows** | Bottom pages (`System`, `About`) clipped or unreachable | Place grouped nav entries inside a dedicated vertical `bounded_scroll_with_bar` viewport (`rail_bar`) with compact `40px` nav rows and uppercase group headings, verified in headless layout tests at both `960×720` and `760×520`. |
| **Corrupting system `/etc/xdg/autostart/*.desktop` or breaking non-Kylver desktops** | Permission errors or broken autostart entries in other DEs | Never write to `/etc/xdg/autostart/`; always write atomic sparse user shadow files in `$XDG_CONFIG_HOME/autostart/` with `Hidden=true` / `X-GNOME-Autostart-enabled=false` and preserve user-authored keys on toggle. |
| **Cross-component drift with C02/C03/C04/C07/C08** | Mismatched IPC JSON fields or config keys | Pin exact DTOs (`IdleConfig`, `OutputSummary`, `MonitorCommand`, `NetworkSnapshot`, `BluetoothSnapshot`, `PipeWireSnapshot`, `PowerSnapshot`, `ShellAction`) behind `#[serde(default)]` schemas and test all `"settings"` JSON contracts in `kylver-shell-core` + `kylver-settings`. |

---

## Global Definition of Done (Every Work Package)

Every work package (`WP-09-0` through `WP-09-13`) MUST satisfy:
1. `mise run fmt` (`cargo fmt --all --check` — zero formatting diffs).
2. `mise run clippy` (`cargo clippy --workspace --all-targets --all-features -- -D warnings` — zero warnings).
3. `mise run doc` (`RUSTDOCFLAGS='-D warnings'` — complete rustdoc on every new public item).
4. `mise run test` (isolated headless workspace unit + integration tests; zero D-Bus, zero display, zero `$HOME` side effects).
5. `mise run deny` (strict 5-layer crate DAG, license & advisory checks — zero GPU/Smithay leakage into `kylver-shell` or `kylver-settings`).
6. `mise run typos` & `mise run luau-check`.
7. Zero new `unsafe` blocks, `0 MiB` client GPU memory in `kylver-shell` and `kylver-settings`, and WCAG `>= 3.0:1` interactive contrast across dark and light presets.
