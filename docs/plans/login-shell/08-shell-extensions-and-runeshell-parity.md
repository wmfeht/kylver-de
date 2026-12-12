# Component 08: Shell Extensions & RuneShell Parity Suite

This plan specifies **Component 08 (P2 — Parity & Polish)** of the `kylver-de` Full Login Shell Roadmap: closing the UI gap for the **5 already-running `kylver-services` daemons** that currently lack bundled Luau extensions (`Bluetooth`, `Media/MPRIS2`, `Clipboard History`, `Fcitx5/Keyboard Layout`, and `Idle/Status Indicators`), porting **2 high-value RuneShell modal workflows** (`Theme Picker` 3D coverflow carousel and searchable `Emoji Picker`), upgrading **4 existing bundled extensions** (`Clock` calendar popup, `Network` VPN management, `Power` sysfs charge-limit + session actions footer, and `Monitor` Night Light + per-monitor DDC/CI brightness), and bringing bar defaults, `--!strict` Luau definitions, and headless snapshot test coverage to 100% parity with [`wmfeht/runeshell`](https://github.com/wmfeht/runeshell).

Component 08 is strictly scoped to **Layer 1** (`kylver-luau` bindings/tests), **Layer 3** (`kylver-services`, `kylver-shell-core`, `kylver-shell-ui`), **Layer 4** (`kylver-settings`, `kylver-shell-harness`), bundled `extensions/kylver.*/`, `data/emojis/`, and `types/kylver-shell.d.luau`. It introduces **zero** GPU/Smithay/compositor dependencies into the shell stack, **zero** new `unsafe` code, and **zero** breaking changes to `kylver_shell_v1`.

---

## Current State vs. Target State

| Capability Area | Current State in `kylver-de` | Target State (End of Component 08) |
| --- | --- | --- |
| **Bundled Extension Count** | 12 extensions (`audio`, `capture`, `clock`, `monitor`, `network`, `notifications`, `osd`, `perf`, `power`, `tray`, `wallpaper-picker`, `workspaces`) | **19 bundled `--!strict` extensions** (+7 new: `bluetooth`, `media`, `clipboard`, `keyboard-layout`, `indicators`, `theme-picker`, `emojis`) |
| **Bluetooth UI (`BlueZ`)** | `BluetoothService` (`kylver-services/src/bluetooth.rs`) & `shell.bluetooth.*` (`luau_host.rs:1688–1764`) run live with **zero** UI | `extensions/kylver.bluetooth/`: bar badge (battery % / count) + 350px popup card with adapter power toggle, auto-scan spinner, Connected / Paired / Available sections, RSSI + battery badges, pair/connect/disconnect/trust/forget |
| **Media Player UI (`MPRIS2`)** | `MediaService` (`media.rs`) & `shell.media.*` (`luau_host.rs:1259–1304`) run live with **zero** UI; `MprisPlayer` lacks `position_us`/`length_us`/`can_seek`/`seek`; `kylver-shell.d.luau` has `status` vs `playback_status` mismatch | `extensions/kylver.media/`: compact auto-hiding bar marquee/pill + 320px popup card with `64×64` album art (`Image`), title/artist/album, interactive seek slider (`SetPosition`), prev/play-pause/next, multi-player source switcher |
| **Clipboard History UI** | `ClipboardHistoryService` (`clipboard_history.rs`) & `shell.clipboard.*` (`luau_host.rs:1766–1810`) run live with **zero** UI; no `pinned` state or image dimensions metadata | `extensions/kylver.clipboard/`: 680px framed card modal (`chrome = "card"`, `keys = "exclusive"`) unblocked by C05 `ext-data-control-v1`, instant fuzzy search, text + bounded LRU image thumbnails, pin/unpin, per-item delete, 2-click clear-all, copy-and-close |
| **Keyboard Layout & IME** | `Fcitx5Service` (`fcitx5.rs`) & `shell.fcitx5.{state,cycle}` run live with **zero** UI; no `set_im` bridge call | `extensions/kylver.keyboard-layout/`: compact bar badge showing XKB short code (from C04) or Fcitx5 IM glyph (`あ`/`한`/`拼`), click to cycle, secondary-click/panel for quick switcher across XKB layouts & Fcitx5 IMs |
| **Transient Status Indicators** | `IdleService` (`idle.rs`), `Notifications`, `Capture`, and C03/C04 states have **zero** unified transient indicator cluster | `extensions/kylver.indicators/`: modular transient pills (hidden when inactive; optional hover-reveal / `always_show`) for Stay Awake (`shell.idle`), DND (`shell.notifications`), Night Light (C03), Screen Recording (`shell.capture` + `shell.pipewire` mic pulse), and Caps Lock (C04) |
| **Theme Picker Carousel** | Theme switching only exists in Settings / CLI; `luau_host.rs::handle_theme_call` returns bare slug strings for `list`/`current`, ignores `slug` in `preview_colors`, and returns `Unsupported` for `remove` | `extensions/kylver.theme-picker/`: frameless 3D depth-cascade coverflow carousel (sharing `kylver.wallpaper-picker` mechanics) with palette posters/wallpaper previews, 7-swatch strip, `h/l`/arrows/`Space` live preview & revert-on-cancel, `Enter` apply, inline delete confirmation for user themes |
| **Emoji Picker Modal** | Absent | `extensions/kylver.emojis/` + `data/emojis/emojis.json`: 480px framed card modal with instant keyword search, category tabs, recents persisted atomically in `$XDG_STATE_HOME/kylver/emojis/recents.json`, and `shell.clipboard.copy` on Enter |
| **Clock Popup Calendar** | `extensions/kylver.clock/` is `kinds = ["bar"]` only — left-click cycles text format; zero calendar popup | `extensions/kylver.clock/panel.luau`: `kinds = ["bar", "panel"]` interactive 6×7 month grid, ISO week numbers (`W`), today highlight, prev/next month nav (buttons, wheel, `h/l`/`[/]`/`t`), Mon/Sun toggle, Year progress bar, optional world-clock slots via `shell.tz` |
| **Network VPN Controls** | `kylver-services/src/network.rs` tracks Wi-Fi & Ethernet only; zero VPN connection listing or toggling | `NetworkSnapshot.vpns` (`vpn` + `wireguard` connections from NetworkManager `Settings` + `ActiveConnections`), `shell.network.{vpn_list,vpn_connect,vpn_disconnect}`, active VPN shield badge on bar, and VPN section in `kylver.network/panel.luau` |
| **Power Charge Limit & Session Actions** | `kylver.power/panel.luau` unconditionally renders charge-limit toggles that silently fail with `HostError::Unsupported` at `luau_host.rs:1379`; no Lock/Suspend/Logout/Reboot/Shutdown actions | Real sysfs `/sys/class/power_supply/BAT*/charge_control_end_threshold` probing & control in `power.rs` + `luau_host.rs`, UI cleanly gated on `charge_limit.supported`, plus bottom Session Actions footer routing destructive actions through C07 confirmation modal |
| **Monitor Night Light & DDC/CI** | `kylver.monitor` only exposes single primary `/sys/class/backlight` slider; no Night Light controls or per-monitor brightness | Night Light toggle & Kelvin slider (`2500K–6500K`) wired to C03 `DrmCtmController`, plus per-monitor brightness sliders (internal sysfs backlight + external DDC/CI via C03 `monitor.rs`) |
| **Bar Defaults, Types & Tests** | `default_bar_layout()` lists 7 widgets; `types/kylver-shell.d.luau` misses `shell.capture` and has stale `MediaPlayer`/`ThemeEntry` shapes; `bundled_extensions.rs` tests 12 extensions | Updated 5-zone `default_bar_layout()`, 100% `--!strict` `types/kylver-shell.d.luau`, 19-extension `bundled_extensions.rs` integration suite, and headless `kylver-shell-harness` scenes + pixel snapshots for every new panel & modal |

---

## Locked Architectural Decisions

1. **Strict `--!strict` Luau & Minimal Least-Privilege Manifests:**
   - Every new and updated `.luau` file MUST start with `--!strict`, pass `mise run luau-check` (`luau-analyze --defs=types/kylver-shell.d.luau`) with zero warnings, and follow Kylver's canonical manifest vocabulary from [`crates/kylver-luau/src/ext_manifest.rs`](../../../crates/kylver-luau/src/ext_manifest.rs): `kinds = ["bar" | "panel" | "modal" | "hud" | "service"]` and canonical capability strings (`"media"` rather than `"mpris"`, `"compositor"` rather than `"hyprland"`).
   - **Zero shell-out regressions:** Ported RuneShell extensions MUST replace all Hyprland/Omarchy external process calls (`hyprctl`, `hyprsunset`, `omarchy-capture-screenrecording`, `xkbcli`, `o.universal_paste`, `/usr/share/omarchy/...`) with native Kylver host APIs (`shell.compositor`, `shell.capture`, `shell.fcitx5`, `shell.idle`, `shell.notifications`, `shell.clipboard`, `shell.theme`). Consequently, `kylver.indicators`, `kylver.keyboard-layout`, `kylver.clipboard`, and `kylver.emojis` MUST NOT require the `"process"` capability.
2. **State/View Separation & Zero-Idle-Polling Reactivity:**
   - Follow RuneShell's split architecture: stateful `init.luau` owns subscriptions (`shell.<domain>.on_change`, `shell.ipc.register`), normalization, fingerprinting/diffing, and action dispatch; pure `panel.luau` / `carousel.luau` / `card.luau` / `confirm.luau` build `ViewNode` trees deterministically from `(state, ctx)` with zero side effects.
   - Zero background polling timers for D-Bus services (`BlueZ`, `MPRIS2`, `NetworkManager`, `UPower`, `Fcitx5`, `Idle`, `Notifications`, `Capture`). The only permitted active timers are:
     - `kylver.clock` wall-clock aligned minute/second timer (`shell.timer.wall_clock`),
     - `kylver.media` 1-second position-interpolation tick **strictly while the media panel is open AND `playback_status == "playing"`** (cancelled immediately on pause or panel close),
     - short one-shot UI timers (thumbnail fallback `600ms`, hover-reveal collapse `120ms`, transient toast/copy feedback `1500ms`).
3. **Bounded Memory & `ScaledImagePool` Lifecycle Hygiene:**
   - `LuauModalSurface` (`crates/kylver-shell-ui/src/luau_modal.rs`) and `LuauPanelSurface` (`crates/kylver-shell-ui/src/luau_panel.rs`) use bounded 64-entry LRU `ScaledImagePool` instances.
   - Whenever a modal closes (`on_close` / active modal cleared), `LuauModalSurface` MUST call `image_pool.clear()` so decoded clipboard screenshots (`kylver.clipboard`) and theme preview posters (`kylver.theme-picker`) release 100% of RGBA pixel memory immediately upon dismissal.
   - Both `kylver.clipboard` and `kylver.theme-picker` MUST pass explicit `decode_width` / `decode_height` hints on `ui.image` (`64×64` for clipboard list rows, `<= 320px` for clipboard detail preview, `<= 960px` via `shell.theme.prefetch_thumbnails` for theme cards) and bound clipboard text scanning (`MAX_PREVIEW_SCAN_BYTES = 1024`, `MAX_SEARCH_BLOB_BYTES = 4096`) to stay well within Luau's VM interrupt budget.
4. **Native Cross-Component Integration Contracts (C02, C03, C04, C05, C07):**
   - **C03 (Display Color & DDC/CI):** Night Light state (`enabled`, `temperature_k`, `schedule_active`) and mutations (`set_night_light`, `toggle_night_light`) flow through `shell.compositor` (backed by `ControlRequest::NightLight` / `DrmCtmController`), and per-output brightness (`brightness_list`, `brightness_set { output?, percent }`) flows through `kylver-services/src/monitor.rs` + `luau_host.rs`. Extensions gracefully degrade (hide controls) when hardware reports `available = false`.
   - **C04 (XKB Layouts & Caps Lock):** `CompositorSnapshot` exposes `xkb: { layouts: Vec<XkbLayoutInfo>, active_index: usize, active_short_code: String, active_name: String, caps_lock: bool }` and `shell.compositor.{cycle_xkb_layout, set_xkb_layout}`. `kylver.keyboard-layout` merges C04 XKB state with `shell.fcitx5`, and `kylver.indicators/caps_lock.luau` reads `xkb.caps_lock`.
   - **C05 (Data Control):** `ext-data-control-v1` / `zwlr_data_control_v1` ensures `ClipboardHistoryService` captures clipboard updates live and `shell.clipboard.copy` / `copy_entry` persists across modal close.
   - **C07 (Confirmation Modal & Session Actions):** Destructive session actions in `kylver.power` (`Logout`, `Reboot`, `Shutdown`) invoke Component 07's confirmation modal (`shell.ui.open_modal("kylver.menu-dialog", { ... })` or `ShellAction::RequestSessionAction { action, confirm: true }`) — never executing immediate unconfirmed shutdown/reboot from a single accidental click. `Lock` (C02) and `Suspend` dispatch directly (with C02 pre-suspend lock inhibitor active).
5. **Auto-Hiding Bar Density & Clean 5-Zone Defaults:**
   - Default bar layout (`default_bar_layout()` in `crates/kylver-settings/src/host.rs`) includes `kylver.media` (`center_begin`), `kylver.indicators` (`center_end`), `kylver.keyboard-layout` (`right`), and `kylver.bluetooth` (`right`), **but** all transient/contextual widgets return `nil` from `render_bar` when idle:
     - `kylver.media` hides completely when no player has active track metadata.
     - `kylver.indicators` hides completely when zero indicators are active (unless `always_show = true`).
     - `kylver.keyboard-layout` hides when only 1 XKB layout is configured and Fcitx5 has `<= 1` IM (unless `always_show = true`).
     - `kylver.bluetooth` hides when no BlueZ adapter is present (`available == false` or `#adapters == 0`).
   - This guarantees a clutter-free default desktop bar while surfacing every active capability automatically.
6. **Offline/Deterministic Testability (`deny.toml` & `unsafe_code = "deny"`):**
   - All new `kylver-services` capabilities (sysfs charge threshold, VPN parsing, clipboard pinning, MPRIS seek state, theme catalog/preview) MUST accept injected paths/state or provide `offline()` / `in_memory()` constructors so `mise run test` executes deterministically without D-Bus, sysfs hardware, or user `$HOME` access.
   - Preserve RuneShell's visual tokens: WCAG `>= 3.0:1` contrast, `surface.raised` tiles, `border.muted` hairline rules, `accent` active highlights, `urgent` alert states, concentric parametric radii, and `14px` card padding via `panel_card_frame_with_effects`.

---

## Parallel Execution Schedule & Dependency DAG

Work packages inside the same **Wave** own strictly disjoint files/directories so they can execute concurrently across git worktrees or agents without merge conflicts.

```mermaid
flowchart TD
    subgraph Wave80["Wave 8.0 — kylver-services Extensions (5 Parallel)"]
        WP01["WP-08-01: Media Seek/Position\n& Duration (media.rs)"]
        WP02["WP-08-02: Clipboard Pinning &\nImage Metadata (clipboard_history.rs)"]
        WP03["WP-08-03: Theme Catalog, Live\nPreview & Remove (theme.rs)"]
        WP04["WP-08-04: NetworkManager VPN\nListing & Toggle (network.rs)"]
        WP05["WP-08-05: Sysfs Charge Limit &\nPer-Monitor Brightness (power.rs, monitor.rs)"]
    end

    WP06["Wave 8.1: WP-08-06 RealHostBridge, ext_api.rs,\nModal Image Pool Hygiene & types/kylver-shell.d.luau"]

    subgraph Wave82["Wave 8.2 — 7 New Bundled Extensions (7 Parallel)"]
        WP07["WP-08-07: extensions/kylver.bluetooth/\n(Bar + BlueZ Popup Panel)"]
        WP08["WP-08-08: extensions/kylver.media/\n(Marquee + Album Art & Seek Panel)"]
        WP09["WP-08-09: extensions/kylver.clipboard/\n(680px Card Modal + Fuzzy & Pins)"]
        WP10["WP-08-10: extensions/kylver.keyboard-layout/\n(XKB + Fcitx5 Badge & Switcher)"]
        WP11["WP-08-11: extensions/kylver.indicators/\n(Stay Awake, DND, Night Light, Rec, Caps)"]
        WP12["WP-08-12: extensions/kylver.theme-picker/\n(Frameless 3D Coverflow + Preview)"]
        WP13["WP-08-13: extensions/kylver.emojis/\n+ data/emojis/emojis.json (480px Modal)"]
    end

    subgraph Wave83["Wave 8.3 — Existing Bundled Extension Upgrades (4 Parallel)"]
        WP14["WP-08-14: extensions/kylver.clock/\n(6x7 Calendar Popup + World Clock)"]
        WP15["WP-08-15: extensions/kylver.network/\n(VPN Section & Active VPN Badge)"]
        WP16["WP-08-16: extensions/kylver.power/\n(Gated Charge Limit + Session Footer)"]
        WP17["WP-08-17: extensions/kylver.monitor/\n(Night Light + Per-Monitor Brightness)"]
    end

    WP18["Wave 8.4: WP-08-18 Bar Defaults, bundled_extensions.rs,\nkylver-shell-harness Scenes & Full CI Gate"]

    WP01 --> WP06
    WP02 --> WP06
    WP03 --> WP06
    WP04 --> WP06
    WP05 --> WP06

    WP06 --> WP07
    WP06 --> WP08
    WP06 --> WP09
    WP06 --> WP10
    WP06 --> WP11
    WP06 --> WP12
    WP06 --> WP13

    WP06 --> WP14
    WP06 --> WP15
    WP06 --> WP16
    WP06 --> WP17

    WP07 --> WP18
    WP08 --> WP18
    WP09 --> WP18
    WP10 --> WP18
    WP11 --> WP18
    WP12 --> WP18
    WP13 --> WP18
    WP14 --> WP18
    WP15 --> WP18
    WP16 --> WP18
    WP17 --> WP18
```

### Workstream Summary

| Workstream | Focus Area | Work Packages |
| --- | --- | --- |
| **WS-Services & Bridge** | Rust service extensions (`media`, `clipboard_history`, `theme`, `network` VPN, `power` sysfs, `monitor` DDC), `RealHostBridge`, `ext_api.rs`, `ScaledImagePool` cleanup, `--!strict` `.d.luau` types | (`WP-08-01` ∥ `WP-08-02` ∥ `WP-08-03` ∥ `WP-08-04` ∥ `WP-08-05`) → `WP-08-06` |
| **WS-Missing Service UIs** | 5 bundled extensions surfacing already-running `kylver-services` (`bluetooth`, `media`, `clipboard`, `keyboard-layout`, `indicators`) | `WP-08-07` ∥ `WP-08-08` ∥ `WP-08-09` ∥ `WP-08-10` ∥ `WP-08-11` |
| **WS-Parity Modals** | Frameless 3D coverflow `theme-picker` and framed searchable `emojis` modal + bundled emoji dataset | `WP-08-12` ∥ `WP-08-13` |
| **WS-Existing Upgrades** | `clock` calendar popup, `network` VPN controls, `power` sysfs charge limit & session actions, `monitor` Night Light & DDC brightness | `WP-08-14` ∥ `WP-08-15` ∥ `WP-08-16` ∥ `WP-08-17` |
| **WS-Integration & QA** | `default_bar_layout()`, 19-extension `bundled_extensions.rs`, `kylver-shell-harness` fixtures/scenes/snapshots, packaging data install | `WP-08-18` |

---

## Detailed Work Packages (Waves 8.0–8.4)

### Wave 8.0 — `kylver-services` Extensions (5 Parallel Workstreams)

#### `WP-08-01`: MPRIS2 Seek, Position & Track Duration Support
- **Owns:** `crates/kylver-services/src/media.rs`
- **Depends on:** None
- **Reference sources:** `crates/kylver-services/src/media.rs` (`MprisPlayer` lines 71–104), `omarchy.media/panel.luau`
- **Tasks:**
  1. Extend `MprisPlayer` with seek & timeline metadata (all `#[serde(default)]` for backwards compatibility):
     - `track_id: Option<String>` (parsed from `mpris:trackid` D-Bus object path / string),
     - `length_us: Option<u64>` (parsed from `mpris:length`, guarding against negative/zero `i64`/`u64` values),
     - `position_us: Option<u64>` (queried from `org.mpris.MediaPlayer2.Player.Position` on initial inspect, `Seeked` signal, `PlaybackStatus` transition, or explicit refresh),
     - `position_updated_at_ms: Option<u64>` (Unix epoch ms timestamp so the UI can interpolate live elapsed time cleanly while playing without spamming D-Bus),
     - `can_seek: bool` (parsed from `CanSeek`).
  2. Subscribe to `org.mpris.MediaPlayer2.Player::Seeked(i64)` in the existing D-Bus signal stream so external seeks update `position_us` and bump the `Media` slice revision immediately.
  3. Add async control methods on `MediaService`:
     - `pub async fn set_position(&self, position_us: i64) -> Result<(), ServiceError>`: invokes `SetPosition(track_id, position_us)` on the active player (falling back to relative `Seek(target - current)` when `track_id` is absent or player rejects `SetPosition`), clamps to `0..=length_us`, and updates cached `position_us`.
     - `pub async fn seek(&self, offset_us: i64) -> Result<(), ServiceError>`: invokes `Seek(offset_us)` on the active player.
     - `pub async fn refresh_position(&self) -> Result<Option<u64>, ServiceError>`: lightweight on-demand `Position` property read when the media popup opens.
- **Done criteria:** Unit tests verify `mpris:length`/`mpris:trackid`/`CanSeek` metadata extraction, `Seeked` signal state updates, clamping behavior, and `offline()` `set_position`/`seek` error handling with zero D-Bus I/O.

#### `WP-08-02`: Clipboard Entry Pinning & Image Metadata
- **Owns:** `crates/kylver-services/src/clipboard_history.rs`
- **Depends on:** None (integrates seamlessly with Component 05 `ext-data-control-v1` watcher)
- **Reference sources:** `crates/kylver-services/src/clipboard_history.rs` (`ClipboardEntry` lines 99–129), `runeshell.clipboard/init.luau`
- **Tasks:**
  1. Extend `ClipboardEntry` with:
     - `#[serde(default)] pub pinned: bool`,
     - `#[serde(default, skip_serializing_if = "Option::is_none")] pub width: Option<u32>`,
     - `#[serde(default, skip_serializing_if = "Option::is_none")] pub height: Option<u32>`,
     - `#[serde(default, skip_serializing_if = "Option::is_none")] pub size_bytes: Option<u64>`.
  2. Update `normalize_json_entry` to preserve `pinned`, `width`, `height`, and `size_bytes` when loading `clipboard-history.json`, and populate `size_bytes` + image header dimensions (via `image::image_dimensions` or header decode — avoiding full pixel decode) when recording new image entries.
  3. Update eviction & ordering invariants in `ClipboardHistoryService`:
     - Keep pinned entries ordered ahead of unpinned entries (preserving relative recency within each partition).
     - When trimming to `DEFAULT_MAX_ENTRIES` (`200`), evict oldest **unpinned** entries first so pinned clips are never silently dropped by FIFO overflow (enforcing a sane cap such as max `64` pinned entries).
     - Add `pub fn set_pinned(&self, id: &str, pinned: bool) -> Result<bool, ServiceError>` and `pub fn toggle_pin(&self, id: &str) -> Result<bool, ServiceError>`, persisting atomically (`0600`) and bumping the `Clipboard` slice revision.
     - Update `clear(&self)` / add `clear_with_options(&self, include_pinned: bool)`: default `clear()` preserves pinned entries while removing all unpinned entries (and orphaned image blobs); `include_pinned = true` wipes everything.
  4. Preserve the strict `x-kde-passwordManagerHint` redaction invariant unconditionally.
- **Done criteria:** Unit tests cover `pin`/`unpin`/`toggle_pin` persistence round-trip, pinned-first sorting, FIFO overflow protection for pinned items, `clear(false)` preserving pinned items vs `clear(true)` wiping all, and image dimension/size metadata capture.

#### `WP-08-03`: Rich Theme Catalog, Live Transient Preview & Safe User-Theme Removal
- **Owns:** `crates/kylver-services/src/theme.rs`, `crates/kylver-services/src/lib.rs` (hub facade methods for theme catalog/preview/remove)
- **Depends on:** None
- **Reference sources:** `crates/kylver-tokens/src/loader.rs` (`ThemeCatalogInfo`, `available_theme_catalog`), `crates/kylver-settings/src/host.rs` (`format_theme_display_name`), `types/kylver-shell.d.luau` (`ThemeEntry`, `ThemeCurrent`, `ThemePalette`), `omarchy.theme-picker/`
- **Tasks:**
  1. Define serializable `ThemeCatalogEntry` (matching `types/kylver-shell.d.luau::ThemeEntry`) and `ThemePaletteSummary` in `crates/kylver-services/src/theme.rs`:
     - `slug`, `name`, `dir`, `is_user`, `is_stock`, `deletable` (`is_user && !is_stock && !is_active`), `is_active`, `is_light`, `preview_path` (first theme-matched wallpaper if present, else `None`), `preview_file_size`, `thumbnail_path` (cached thumbnail if already generated), `background_count`, and `palette` (`background`, `dark_background`, `darker_background`, `lighter_background`, `foreground`, `accent`, `selection`, `muted`, `red`, `orange`, `yellow`, `green`, `cyan`, `blue`, `magenta` derived from `ThemeCatalogInfo.tokens`).
  2. Expose on `ThemeService` and `ServiceHub`:
     - `list_theme_entries(&self) -> Vec<ThemeCatalogEntry>` backed by `ThemeStore::available_theme_catalog()`.
     - `current_theme_info(&self) -> ThemeCurrentInfo` (`{ slug, name, is_light, background }`).
     - `preview_theme_preset(&self, slug: Option<&str>) -> Result<ThemeSnapshot, ServiceError>`:
       - When `Some(slug)`: resolves tokens for `slug` in memory and updates the live `ServiceHub` `Theme` snapshot (bumping `ServiceSlice::Theme` so bars/panels/modals repaint live) **without writing `theme.toml` to disk**.
       - When `None`: restores the persisted `ThemeSnapshot` from disk/active state cleanly (used on modal Escape/outside-click revert).
       - Committing via `apply_theme_preset(slug)` clears any active preview state and atomically persists `theme.toml`.
     - `remove_user_theme(&self, slug: &str) -> Result<(), ServiceError>`: validates `slug` is a non-active user theme strictly inside `user_themes_dir()` (canonical path containment check preventing path traversal and refusing all bundled/stock presets), removes the `.toml` file, and refreshes the catalog.
- **Done criteria:** Unit tests using `TempDir` verify: (a) `list_theme_entries()` populates full `ThemePaletteSummary` and `deletable` flags accurately, (b) `preview_theme_preset(Some(slug))` updates in-memory tokens without modifying `theme.toml` and `preview_theme_preset(None)` restores exact prior tokens, and (c) `remove_user_theme` rejects stock themes, active themes, and `../` traversal slugs while removing deletable user `.toml` files cleanly.

#### `WP-08-04`: NetworkManager VPN Connection Listing & Control
- **Owns:** `crates/kylver-services/src/network.rs`
- **Depends on:** None
- **Reference sources:** `crates/kylver-services/src/network.rs` (lines 1–250), `extensions/kylver.network/`
- **Tasks:**
  1. Add D-Bus constants for `NM_SETTINGS_PATH = "/org/freedesktop/NetworkManager/Settings"`, `NM_SETTINGS_INTERFACE = "org.freedesktop.NetworkManager.Settings"`, `NM_SETTINGS_CONNECTION_INTERFACE = "org.freedesktop.NetworkManager.Settings.Connection"`, and `NM_ACTIVE_CONNECTION_INTERFACE = "org.freedesktop.NetworkManager.Connection.Active"`.
  2. Define `VpnConnection` and extend `NetworkSnapshot` (all `#[serde(default)]` for backwards compatibility):
     ```rust
     #[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
     pub struct VpnConnection {
         pub uuid: String,
         pub name: String,
         pub vpn_type: String, // "vpn" | "wireguard"
         pub active: bool,
         pub state: u32,       // NMActiveConnectionState (0=unknown, 1=activating, 2=activated, 3=deactivating)
         #[serde(default, skip_serializing_if = "Option::is_none")]
         pub settings_path: Option<String>,
         #[serde(default, skip_serializing_if = "Option::is_none")]
         pub active_path: Option<String>,
     }
     ```
     Add `#[serde(default)] pub vpns: Vec<VpnConnection>` and `#[serde(default, skip_serializing_if = "Option::is_none")] pub active_vpn: Option<String>` to `NetworkSnapshot`.
  3. Implement pure parsing/reconciliation helpers (`reconcile_vpn_connections`) and D-Bus enumeration in `NetworkService::refresh`:
     - Query `Settings::ListConnections`, read `GetSettings()` `connection.{id,uuid,type}` filtering `type` in `{"vpn", "wireguard"}`.
     - Cross-reference `NetworkManager.ActiveConnections` (`Uuid`, `Vpn`, `Type`, `State`) to mark `active` / `state` / `active_path` and populate `active_vpn`.
     - Subscribe to `ActiveConnections` and `Settings.NewConnection`/`ConnectionRemoved` signals so VPN state updates reactively with zero polling.
  4. Implement `NetworkService` control methods:
     - `pub async fn vpn_connect(&self, uuid_or_name: &str) -> Result<(), ServiceError>`: calls `NetworkManager::ActivateConnection(settings_path, "/", "/")` via `zbus` (with `nmcli connection up uuid <uuid>` fallback if D-Bus returns `NotAuthorized`/missing path).
     - `pub async fn vpn_disconnect(&self, uuid_or_name: &str) -> Result<(), ServiceError>`: calls `NetworkManager::DeactivateConnection(active_path)` via `zbus` (with `nmcli connection down uuid <uuid>` fallback).
- **Done criteria:** Pure unit tests verify VPN connection filtering (`vpn` + `wireguard` included; `802-11-wireless`/`802-3-ethernet` excluded), active state reconciliation, deterministic sorting (active first, then alphabetical), and `offline()` error behavior.

#### `WP-08-05`: Sysfs Battery Charge Threshold & Per-Monitor Brightness Service
- **Owns:** `crates/kylver-services/src/power.rs`, `crates/kylver-services/src/monitor.rs`
- **Depends on:** Component 03 (`kylver-services/src/monitor.rs` DDC/CI contract — this WP coordinates directly with C03's DDC/CI interface and provides clean fallback if C03 lands concurrently)
- **Reference sources:** `crates/kylver-services/src/power.rs` (`PowerSnapshot` lines 254–268), `crates/kylver-services/src/monitor.rs` (lines 1–195), `extensions/kylver.power/`, `extensions/kylver.monitor/`
- **Tasks:**
  1. **Sysfs battery charge-threshold support (`power.rs`):**
     - Define `ChargeLimitSnapshot`:
       ```rust
       #[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
       pub struct ChargeLimitSnapshot {
           pub supported: bool,
           pub writable: bool,
           pub enabled: bool,
           pub percent: u8,
           pub min_percent: u8,
           pub max_percent: u8,
           pub top_up_active: bool,
           #[serde(default, skip_serializing_if = "Option::is_none")]
           pub device: Option<String>,
       }
       ```
     - Add `#[serde(default)] pub charge_limit: ChargeLimitSnapshot`, plus top-level compatibility accessors (`charge_limit_supported`, `charge_limit_enabled`, `charge_limit_percent`, `top_up_active`) serialized cleanly into `PowerSnapshot`.
     - Implement deterministic `read_charge_limit_in(power_supply_root: &Path)` and `write_charge_limit_in(power_supply_root: &Path, enabled: bool, percent: u8)` probing `/sys/class/power_supply/BAT*/charge_control_end_threshold` (falling back to Lenovo/ThinkPad `charge_stop_threshold` or ASUS `charge_control_end_threshold` conventions).
     - Track `saved_limit_percent` (default `80`, persisted under `$XDG_STATE_HOME/kylver/battery/charge-limit.json`) so toggling `enabled = false` writes `100` to sysfs, re-enabling restores the user's chosen limit (`50..=95`), and `top_up_once()` writes `100` while marking `top_up_active = true` and automatically re-arming `saved_limit_percent` once UPower transitions to `FullyCharged` or `Discharging`!
     - When sysfs write returns `PermissionDenied`, return a clear, actionable `ServiceError::PermissionDenied("charge_control_end_threshold requires udev rule or pkexec helper")` while marking `writable = false` on probe if the current UID lacks write permission (so the UI never crashes or hangs silently).
  2. **Per-monitor brightness API (`monitor.rs`):**
     - Define `MonitorBrightnessEntry { output_name: String, backend: BrightnessBackend /* SysfsBacklight | DdcCi */, available: bool, percent: u32, device: Option<String> }`.
     - Expose `read_all_monitor_brightness(outputs: &[OutputBrightnessHint]) -> Vec<MonitorBrightnessEntry>` combining internal panel `/sys/class/backlight/*` (zero-spawn sysfs) with external monitor DDC/CI VCP `0x10` lookup (via C03's DDC/CI backend or bounded async `ddcutil` fallback cached per connector EDID/bus with `250ms` write debounce so dragging a slider never blocks the shell thread).
     - Expose `set_monitor_brightness(output_name: Option<&str>, percent: u32) -> Result<MonitorBrightnessEntry, String>` preserving existing `set_backlight_percent` behavior when `output_name` is `None` or matches the internal display.
- **Done criteria:** Unit tests using `TempDir` mock sysfs trees verify: (a) charge limit detection when `charge_control_end_threshold` exists vs `supported = false` on desktops, (b) enable/disable/top-up-once state transitions and auto-rearm on `Discharging`/`FullyCharged`, (c) read-only sysfs permission reporting, and (d) per-monitor brightness dispatch mapping internal outputs to sysfs and external outputs to the mockable DDC provider.

---

### Wave 8.1 — Luau Host Bridge, Modal Cache Hygiene & Strict Type Contracts (Sequential Integration Gate)

#### `WP-08-06`: `RealHostBridge` Wiring, `ext_api.rs` Bindings, `ScaledImagePool` Eviction & `types/kylver-shell.d.luau`
- **Owns:** `crates/kylver-luau/src/ext_api.rs`, `crates/kylver-shell-core/src/luau_host.rs`, `crates/kylver-shell-core/src/surface.rs`, `crates/kylver-shell-ui/src/luau_modal.rs`, `types/kylver-shell.d.luau`
- **Depends on:** `WP-08-01`, `WP-08-02`, `WP-08-03`, `WP-08-04`, `WP-08-05`
- **Reference sources:** `crates/kylver-shell-core/src/luau_host.rs` (lines 827–2030), `crates/kylver-luau/src/ext_api.rs` (lines 496–554, 810–860, 1808–1836, 2287–2428), `crates/kylver-shell-ui/src/luau_modal.rs`, `types/kylver-shell.d.luau`
- **Tasks:**
  1. **`crates/kylver-luau/src/ext_api.rs` bindings:**
     - `build_media_table`: add `"seek"`, `"set_position"`, `"refresh_position"`.
     - `build_clipboard_table`: add `"pin"`, `"unpin"`, `"toggle_pin"`.
     - `build_network_table`: add `"vpn_list"`, `"vpn_connect"`, `"vpn_disconnect"`.
     - `build_fcitx5_table`: add `"set_im"`.
     - `build_compositor_table`: add `"night_light_status"`, `"set_night_light"`, `"toggle_night_light"`, `"brightness_list"`, `"cycle_xkb_layout"`, `"set_xkb_layout"` (aligning cleanly with C03/C04).
     - `build_power_table`: confirm `"set_charge_limit"`, `"top_up_once"` are exposed (already listed at lines 2344–2345) and add `"session_action"` (or route through `shell.ui.command("session.action", ...)` — lock a single clean contract: `shell.power.session_action(action: "lock"|"suspend"|"logout"|"reboot"|"shutdown")` dispatching `ShellAction::SessionPowerAction { action, confirm }` so C07 handles confirmation consistently).
  2. **`crates/kylver-shell-core/src/luau_host.rs` (`RealHostBridge`):**
     - `handle_media_call`: wire `"seek"`, `"set_position"`, `"refresh_position"` to `self.hub.media()`.
     - `handle_clipboard_call`: wire `"pin"`, `"unpin"`, `"toggle_pin"`, and optional `include_pinned` param on `"clear"`.
     - `handle_theme_call`:
       - `"list"` → serialize `self.hub.list_theme_entries()` (full `ThemeEntry` array matching `types/kylver-shell.d.luau`!).
       - `"current"` → serialize `self.hub.current_theme_info()` (`{ slug, name, is_light, background }`).
       - `"preview_colors"` → extract optional `slug`; call `self.hub.preview_theme_preset(slug)` and dispatch `ShellAction::RequestRedraw` (live transient preview without disk write; `nil` reverts).
       - `"remove"` → call `self.hub.remove_user_theme(slug)` with strict safety validation.
     - `handle_network_call`: wire `"vpn_list"`, `"vpn_connect"`, `"vpn_disconnect"` to `self.hub.network()`.
     - `handle_power_call` (**fixes silent `Unsupported` bug at line 1379**): wire `"set_charge_limit"` (`enabled`, `percent`), `"top_up_once"`, and `"session_action"` (`"lock"|"suspend"|"logout"|"reboot"|"shutdown"`).
     - `handle_fcitx5_call`: wire `"set_im"` to `self.hub.fcitx5().set_input_method(name)` (adding `set_input_method` to `fcitx5.rs` if missing, calling `org.fcitx.Fcitx.Controller1::SetCurrentIM`).
     - `handle_compositor_call`: extend `"brightness_get"`/`"brightness_set"` to accept optional `output` parameter, add `"brightness_list"`, wire `"night_light_status"`/`"set_night_light"`/`"toggle_night_light"` (C03), and `"cycle_xkb_layout"`/`"set_xkb_layout"` (C04).
  3. **`crates/kylver-shell-ui/src/luau_modal.rs` (`ScaledImagePool` hygiene):**
     - Ensure `image_pool.clear()` runs deterministically whenever an active modal transitions from `Some(_)` to `None` (dismissed via Escape, outside click, Apply, or IPC) so clipboard image thumbnails and theme previews never linger in RAM.
  4. **`types/kylver-shell.d.luau`:**
     - Add missing `ShellCaptureModule` (`CaptureStatus`, `CaptureRecentItem`, `status`, `recent`, `open_overlay`, `close_overlay`, `screenshot`, `record_start`, `record_stop`, `record_toggle`, `open_path`, `open_folder`, `on_event`, `on_change`) and add `capture: ShellCaptureModule` to `ShellModule`.
     - Fix `MediaPlayer` to include `playback_status: "playing" | "paused" | "stopped" | string`, `track_id: string?`, `length_us: number?`, `position_us: number?`, `position_updated_at_ms: number?`, `can_seek: boolean?`, `can_control: boolean?`, `is_proxy: boolean?`, `has_active_audio_stream: boolean?`; add `seek`, `set_position`, `refresh_position` to `ShellMediaModule`.
     - Update `ClipboardEntry` (`pinned: boolean?`, `width: number?`, `height: number?`, `size_bytes: number?`) and `ShellClipboardModule` (`pin`, `unpin`, `toggle_pin`, `clear: (include_pinned: boolean?) -> boolean`).
     - Update `NetworkSnapshot` (`vpns: { VpnConnection }?`, `active_vpn: string?`) and `ShellNetworkModule` (`vpn_list`, `vpn_connect`, `vpn_disconnect`).
     - Update `PowerSnapshot` (`charge_limit: ChargeLimitSnapshot?`, `charge_limit_supported: boolean?`, `top_up_active: boolean?`) and `ShellPowerModule` (`session_action: (action: SessionPowerAction) -> JsonValue`).
     - Update `ThemeEntry` (`preview_file_size: number?`) and `ShellThemeModule` (`text_size`, `set_text_size` — already implemented in `luau_host.rs:1098-1114`!).
     - Update `ShellFcitx5Module` (`Fcitx5Snapshot`, `Fcitx5Group`, `Fcitx5InputMethod`, `set_im: (name: string) -> JsonValue`).
     - Update `CompositorSnapshot` & `ShellCompositorModule` with C03 Night Light (`NightLightStatus`, `night_light_status`, `set_night_light`, `toggle_night_light`), per-monitor brightness (`MonitorBrightnessEntry`, `brightness_list`, `brightness_get`, `brightness_set`, `brightness_adjust`, `set_monitor`), and C04 XKB (`XkbState`, `cycle_xkb_layout`, `set_xkb_layout`).
- **Done criteria:** `cargo test -p kylver-luau -p kylver-shell-core -p kylver-shell-ui` passes; new unit tests in `luau_host.rs` cover every added handler (including `power.set_charge_limit`, `power.top_up_once`, `theme.list`, `theme.preview_colors` + revert, `network.vpn_list`, `clipboard.toggle_pin`, `media.set_position`); `luau_modal.rs` test asserts `image_pool.len() == 0` after modal close; `mise run luau-check` passes with zero errors across all 12 existing extensions.

---

### Wave 8.2 — 5 Missing Service Extensions & 2 RuneShell Parity Modals (7 Parallel Workstreams)

#### `WP-08-07`: `extensions/kylver.bluetooth/` — BlueZ Bar Badge & Popup Panel
- **Owns:** `extensions/kylver.bluetooth/{manifest.toml,init.luau,panel.luau}`
- **Depends on:** `WP-08-06` (also compatible directly with existing `shell.bluetooth.*`)
- **Reference sources:** RuneShell `extensions/runeshell.bluetooth/{manifest.toml,init.luau,panel.luau}`, `crates/kylver-services/src/bluetooth.rs`
- **Manifest spec (`extensions/kylver.bluetooth/manifest.toml`):**
  ```toml
  id = "kylver.bluetooth"
  name = "Bluetooth"
  version = "1.0.0"
  description = "BlueZ Bluetooth bar indicator and popup panel with device pairing, battery readouts, and discovery controls"
  entry = "init.luau"
  kinds = ["bar", "panel"]
  capabilities = ["bluetooth", "ui", "ipc"]

  [panel]
  kind = "popup_card"
  width = 350
  max_height = 520

  [defaults]
  section = "right"
  priority = -15
  auto_scan_on_open = true
  show_badge = true
  ```
  Plus `[[settings_schema]]` entries for `auto_scan_on_open` (`bool`) and `show_badge` (`bool`).
- **Tasks:**
  1. Port `panel.luau`:
     - Pure device categorization (`Connected`, `Paired`, `Available` — filtering out raw MAC-only/UUID-only BLE beacons via `has_human_name`), icon heuristic (`headphones`, `speakers`, `keyboard`, `mouse`, `gamepad`, `phone`, `computer`, generic), RSSI signal bars, and battery percentage pill badge.
     - Header hero (`ui.panel_hero`) with adapter alias, status subtitle (`N connected` / `Scanning…` / `Off`), and trailing power `ui.toggle`.
     - Discovery bar with live rotating/pulsing scan indicator (`loop_rotate` when `adapter.discovering and not reduce_motion`) and manual Scan/Stop toggle button.
     - Per-device rows with primary click to Connect/Disconnect/Pair, inline battery % badge, and expandable/secondary quick actions (`Trust`/`Untrust`, `Forget` with inline confirmation state).
  2. Port `init.luau`:
     - Subscribe strictly via `shell.bluetooth.on_change()` (zero idle polling); compute deterministic fingerprint to skip redundant redraws.
     - Implement owned-discovery lifecycle: when `auto_scan_on_open` is true, start discovery on panel open and call `shell.bluetooth.set_discovery(false)` on panel close (`owns_discovery` guard so externally initiated scans aren't clobbered).
     - Bar badge renders `nil` when `not available or #adapters == 0`; otherwise renders Bluetooth glyph (dimmed `0.55` when off, `accent` when connected) + optional battery % of first connected battery-reporting device (or connected count) when `show_badge == true`, supporting both horizontal and vertical bars.
     - Register IPC target `"kylver.bluetooth"` (and alias `"bluetooth"`) supporting `status`, `power [on|off|toggle]`, `scan [on|off]`, `connect <mac>`, `disconnect <mac>`, `pair <mac>`, `remove <mac>`.
- **Done criteria:** `--!strict` `luau-check` passes; extension renders cleanly in horizontal/vertical bar and popup panel for off, idle, scanning, connected-with-battery, paired, and discovered-device states; action dispatch invokes exact `shell.bluetooth.*` calls.

#### `WP-08-08`: `extensions/kylver.media/` — MPRIS2 Bar Marquee & Album-Art Seek Panel
- **Owns:** `extensions/kylver.media/{manifest.toml,init.luau,panel.luau}`
- **Depends on:** `WP-08-06`
- **Reference sources:** RuneShell `extensions/omarchy.media/{manifest.toml,init.luau,panel.luau}`, `crates/kylver-services/src/media.rs`
- **Manifest spec (`extensions/kylver.media/manifest.toml`):**
  ```toml
  id = "kylver.media"
  name = "Media Player"
  version = "1.0.0"
  description = "MPRIS2 media player bar marquee, album-art popup panel with seek slider, and multi-player switcher"
  entry = "init.luau"
  kinds = ["bar", "panel"]
  capabilities = ["media", "ui", "timer", "ipc"]

  [panel]
  kind = "popup_card"
  width = 320
  max_height = 460

  [defaults]
  section = "center-begin"
  priority = 0
  marquee_enabled = true
  max_label_width = 180
  ```
  Plus `[[settings_schema]]` for `marquee_enabled` (`bool`) and `max_label_width` (`int`, `80..=360`, `step = 10`, `unit = "px"`).
- **Tasks:**
  1. Port & enhance `panel.luau`:
     - `64×64` rounded album art (`ui.image` with `fit = "cover"`, `decode_width = 128`, `decode_height = 128`, `placeholder_bg = "surface.raised"`) + music-note fallback box when `art_url` is absent.
     - Title (`semibold`), artist (`opacity = 0.8`), album (`11px`, `opacity = 0.6`), all `ellipsize = true`.
     - **Interactive Seek Slider** (new upgrade over `omarchy.media`): rendered whenever `length_us ~= nil and length_us > 0`, displaying formatted `mm:ss` elapsed / total timestamps and `ui.slider` (`min = 0`, `max = length_s`, `step = 1`, `disabled = not can_seek`, `on_change = "seek_preview"`, `on_commit = "seek_commit"` calling `shell.media.set_position(secs * 1_000_000)`).
     - Transport row (`Previous`, primary `Play/Pause`, `Next`) gated on `can_control` / `can_go_previous` / `can_play` / `can_pause` / `can_go_next`.
     - Multi-player `Sources` section (`#players > 1`) with `ui.menu_row` listing each player's `identity`, current track subtitle, active checkmark, and Playing/Paused status.
  2. Port `init.luau`:
     - Wire strictly to `shell.media.*` (`players`, `active`, `select`, `play_pause`, `next`, `previous`, `set_position`, `refresh_position`, `on_change`) — replacing RuneShell's `shell.mpris.*`.
     - Auto-hide (`render_bar` returns `nil`) when no player has non-empty `title` or `artist`.
     - Render compact bar pill with play/pause indicator + `ui.marquee` (paused automatically on hover, vertical bar, fullscreen, hidden bar, or `reduce_motion`). Middle-click triggers `play_pause`; scroll wheel cycles players; left-click toggles popup panel.
     - Manage an optional 1s interpolation timer **only** while `panel_open and playing and length_us > 0`; call `shell.media.refresh_position()` on panel open and cancel timer immediately on pause/close/destroy.
     - Register IPC target `"kylver.media"` (and `"media"`) supporting `status`, `play-pause`, `play`, `pause`, `next`, `previous`, `select <key>`, `seek <seconds>`.
- **Done criteria:** `--!strict` `luau-check` passes; bar returns `nil` when stopped/empty, renders marquee when playing, pauses marquee on hover/`reduce_motion`; panel renders album art, seek slider with `mm:ss` formatting, transport controls, and multi-source switcher; timer is strictly cancelled when panel closes or playback pauses.

#### `WP-08-09`: `extensions/kylver.clipboard/` — 680px Framed Card Clipboard History Modal
- **Owns:** `extensions/kylver.clipboard/{manifest.toml,init.luau,view.luau}`
- **Depends on:** `WP-08-06`, Component 05 (`ext-data-control-v1` / `zwlr_data_control_v1`)
- **Reference sources:** RuneShell `extensions/runeshell.clipboard/{manifest.toml,init.luau}`, `crates/kylver-services/src/clipboard_history.rs`
- **Manifest spec (`extensions/kylver.clipboard/manifest.toml`):**
  ```toml
  id = "kylver.clipboard"
  name = "Clipboard History"
  version = "1.0.0"
  description = "Searchable clipboard history modal with text & image previews, pinning, per-item delete, and copy-and-close"
  entry = "init.luau"
  kinds = ["bar", "modal"]
  capabilities = ["clipboard", "timer", "ui", "ipc"]

  [modal]
  placement = "center"
  width = 680.0
  max_width_fraction = 0.90
  max_height_fraction = 0.85
  keys = "exclusive"
  backdrop_dim = true
  dismiss_on_outside_click = true
  dismiss_on_escape = false
  chrome = "card"
  preload_on_start = false
  commands = ["clipboard", "clipboard-history", "picker.clipboard"]

  [defaults]
  max_visible = 50
  decode_max_px = 320
  ```
  Plus `[[settings_schema]]` for `max_visible` (`int`, `10..=200`, `step = 10`) and `decode_max_px` (`int`, `128..=512`, `step = 32`). Note: **zero `"process"` capability** (no Hyprland `universal_paste` shell-out).
- **Tasks:**
  1. Split clean `view.luau` (pure `ViewNode` builder) from `init.luau` (modal lifecycle, fuzzy search, keyboard handling):
     - **Header:** Search input bar with live filter query, match counter (`N / Total`), and 2-click `Clear All` button (first click arms `"Confirm Clear?"` danger button; `Shift+Click` or explicit submenu option clears pinned items too; Escape/typing disarms).
     - **Two-pane body (`680px` framed card):**
       - Left scrollable list (`max_visible` window): pinned badge (`󰐃` accent), 2-line sanitized text preview or `44×44` rounded image thumbnail (`decode_width = 64`, `decode_height = 64`, gated to `±28` items around `selected` to stay inside the 64-entry `ScaledImagePool`), MIME/char-count metadata, relative timestamp, and hover/inline Pin + Delete icon buttons.
       - Right detail preview pane: full wrapped text preview (capped to `1200` UTF-8 chars) or scaled image preview (`decode_width = decode_max_px`, `decode_height = decode_max_px`) with dimensions (`WxH`), file size, MIME type, and action footer (`Enter` Copy, `Ctrl+P` Pin/Unpin, `Delete` Remove, `Esc` Close).
  2. Implement `init.luau`:
     - UTF-8-safe fuzzy search (`utf8_truncate`, `pop_utf8_char`, O(1) bounded `MAX_PREVIEW_SCAN_BYTES = 1024` / `MAX_SEARCH_BLOB_BYTES = 4096`), ranking pinned + prefix + contiguous substring + subsequence matches.
     - Keyboard navigation (`Up`/`Down`/`Ctrl+K`/`Ctrl+J`/`PageUp`/`PageDown`/`Home`/`End`), typing appends to filter, `Backspace` pops UTF-8 char, `Escape` clears query first (or disarms `clear_confirm`) and closes modal on second press, `Ctrl+P` toggles pin via `shell.clipboard.toggle_pin(id)`, `Delete` removes selected entry via `shell.clipboard.delete(id)`, `Enter` calls `shell.clipboard.copy_entry(id)` and closes modal (`shell.ui.close_modal("kylver.clipboard", "apply")`).
     - Refresh entries on `on_open` and `clipboard.changed` topic; release references on `on_close`.
     - Optional compact bar icon button (`render_bar`) when manually added to a bar zone via Settings (not in `default_bar_layout()` by default; primary entry is keybind `Mod+V` / launcher route / `kylverctl`).
- **Done criteria:** `--!strict` `luau-check` passes; tests verify fuzzy search ranking, pinned-first sorting, pin/unpin/delete/2-click clear-all flows, Enter copy-and-close, and Escape query-clear vs modal-close state machine.

#### `WP-08-10`: `extensions/kylver.keyboard-layout/` — XKB & Fcitx5 Indicator + Quick Switcher
- **Owns:** `extensions/kylver.keyboard-layout/{manifest.toml,init.luau,panel.luau}`
- **Depends on:** `WP-08-06`, Component 04 (XKB layout state & switching in `CompositorSnapshot` / `shell.compositor`)
- **Reference sources:** RuneShell `extensions/omarchy.keyboard-layout/{manifest.toml,init.luau}`, `crates/kylver-services/src/fcitx5.rs`
- **Manifest spec (`extensions/kylver.keyboard-layout/manifest.toml`):**
  ```toml
  id = "kylver.keyboard-layout"
  name = "Keyboard Layout"
  version = "1.0.0"
  description = "Compact XKB keyboard layout and Fcitx5 input method indicator with click cycling and quick switcher popup"
  entry = "init.luau"
  kinds = ["bar", "panel"]
  capabilities = ["compositor", "fcitx5", "ui", "ipc"]

  [panel]
  kind = "popup_card"
  width = 260
  max_height = 380

  [defaults]
  section = "right"
  priority = -18
  always_show = false
  click_action = "cycle"
  ```
  Plus `[[settings_schema]]` for `always_show` (`bool`) and `click_action` (`enum`: `"cycle"` | `"panel"`). Note: **zero `"process"` capability**.
- **Tasks:**
  1. Implement `init.luau`:
     - Subscribe to `shell.compositor.on_change()` and `shell.fcitx5.on_change()`.
     - Resolution precedence:
       1. When `fcitx5.available` and `fcitx5.is_ime_active` (e.g., `mozc` → `あ`, `hangul` → `한`, `pinyin`/`rime` → `拼`, `chewing` → `注`), show `fcitx5.short_label` highlighted with `accent` tint.
       2. Otherwise show active XKB short code from `compositor.xkb.active_short_code` (or normalized 2–3 char code from `active_name` using `BUILTIN_XKB_CODES`, e.g., `US`, `DE`, `FR`, `JP`).
     - Auto-hide (`render_bar` returns `nil`) when `not always_show` AND `#xkb_layouts <= 1` AND `(not fcitx5.available or #fcitx5.input_methods <= 1)`.
     - Left-click honors `click_action`: `"cycle"` cycles Fcitx5 IM (when `#fcitx5.input_methods > 1`) or XKB layout (`shell.compositor.cycle_xkb_layout()`); `"panel"` toggles the quick-switcher popup. Secondary-click always toggles the opposite action (opens quick switcher when primary is `"cycle"`).
     - Register IPC target `"kylver.keyboard-layout"` (`status`, `cycle`, `set_layout <index>`, `set_im <name>`).
  2. Implement `panel.luau` (quick-switcher popup):
     - `Keyboard Layouts` section listing all configured C04 XKB layouts (`ui.menu_row` with short code, full name, active checkmark, click → `shell.compositor.set_xkb_layout(idx)`).
     - `Input Methods (Fcitx5)` section (shown when `fcitx5.available and #input_methods > 0`) listing all configured Fcitx5 IMs with glyph/short code and active checkmark (click → `shell.fcitx5.set_im(name)`).
- **Done criteria:** `--!strict` `luau-check` passes; unit tests verify auto-hide on single-layout setups, XKB code display, Fcitx5 IME precedence (`あ`/`한`/`拼`), click-to-cycle routing, and quick-switcher selection.

#### `WP-08-11`: `extensions/kylver.indicators/` — Modular Transient Status Pills
- **Owns:** `extensions/kylver.indicators/{manifest.toml,init.luau,stay_awake.luau,dnd.luau,night_light.luau,screen_recording.luau,caps_lock.luau}`
- **Depends on:** `WP-08-06`, Component 03 (Night Light API), Component 04 (Caps Lock modifier state)
- **Reference sources:** RuneShell `extensions/omarchy.indicators/{manifest.toml,init.luau,dnd.luau,stay_awake.luau,night_light.luau,screen_recording.luau}`
- **Manifest spec (`extensions/kylver.indicators/manifest.toml`):**
  ```toml
  id = "kylver.indicators"
  name = "Status Indicators"
  version = "1.0.0"
  description = "Modular transient status pills for Stay Awake, Do Not Disturb, Night Light, Screen Recording, and Caps Lock"
  entry = "init.luau"
  kinds = ["bar"]
  capabilities = ["idle", "notifications", "compositor", "capture", "pipewire", "timer", "ipc"]

  [defaults]
  section = "center-end"
  priority = 0
  always_show = false
  hover_reveal = false
  items = ["screen_recording", "caps_lock", "night_light", "dnd", "stay_awake"]
  ```
  Plus `[[settings_schema]]` for `always_show` (`bool`), `hover_reveal` (`bool` — opt-in RuneShell dimmed reveal on hover), and `items` (`string_list`). Note: **zero `"process"` or `"fs"` capability**.
- **Tasks:**
  1. Implement shared `IndicatorModule` contract in `init.luau`:
     - Renders **only active pills** by default (returning `nil` from `render_bar` when zero indicators are active and `always_show == false`, consuming 0px on the bar).
     - When `hover_reveal == true` or `always_show == true`, renders inactive revealable toggles (`stay_awake`, `dnd`, `night_light`) at `0.45` opacity in a secondary block with `120ms` collapse debounce timer (`indicators.collapse`).
     - Supports horizontal (`ui.row`) and vertical (`ui.col`) bar orientations cleanly.
     - Registers IPC targets `"kylver.indicators"`, `"idle"`, and `"nightlight"` (`status`, `refresh`, `toggle`, `on`, `off`).
  2. Implement the 5 native Kylver submodules:
     - `stay_awake.luau`: wired to `shell.idle.{is_inhibited, toggle, set_inhibited, on_change}` (`idle.changed`); glyph ``; click toggles stay awake.
     - `dnd.luau`: wired to `shell.notifications.{is_dnd, toggle_dnd, on_change}` (`notifications.changed`); glyph `󰂛`; click toggles DND.
     - `night_light.luau`: wired to `shell.compositor.{night_light_status, toggle_night_light, set_night_light, on_change}` (C03); glyph `󰔎`; tooltip shows active Kelvin temperature (e.g., `"Night Light (4000K)"`); click toggles Night Light.
     - `screen_recording.luau`: wired to `shell.capture.{status, record_stop, open_overlay, on_change}` (`capture.changed`) + `shell.pipewire.{peak_level, on_change}` (`pipewire.changed`); glyph `󰻂` in `urgent` color overlaid on a live reactive mic-level pulsing `ui.dot` (`diameter = 8 + level * 10`) while recording; click stops active recording cleanly.
     - `caps_lock.luau`: wired to `shell.compositor` `xkb.caps_lock` (`compositor.changed`, C04); glyph `󰪛` / pill `"CAPS"` in `accent`/`urgent` tint, `reveal_when_inactive = false`, `clickable = false` (transient alert pill only while latched).
- **Done criteria:** `--!strict` `luau-check` passes; tests verify `render_bar` returns `nil` when all 5 indicators are inactive, renders individual active pills with accurate tooltips/colors, click actions invoke the corresponding host APIs (`idle.toggle`, `notifications.toggle_dnd`, `compositor.toggle_night_light`, `capture.record_stop`), and `screen_recording` mic pulse scales with `peak_level.normalized`.

#### `WP-08-12`: `extensions/kylver.theme-picker/` — Frameless 3D Depth-Cascade Theme Carousel
- **Owns:** `extensions/kylver.theme-picker/{manifest.toml,init.luau,carousel.luau,card.luau,confirm.luau}`
- **Depends on:** `WP-08-06`
- **Reference sources:** RuneShell `extensions/omarchy.theme-picker/{manifest.toml,init.luau,carousel.luau,card.luau,confirm.luau}`, `extensions/kylver.wallpaper-picker/{manifest.toml,init.luau,carousel.luau,card.luau}`
- **Manifest spec (`extensions/kylver.theme-picker/manifest.toml`):**
  ```toml
  id = "kylver.theme-picker"
  name = "Theme Picker"
  version = "1.0.0"
  description = "Frameless 3D depth-cascade coverflow theme picker with live color preview, mini-desktop palette swatches, and type-to-filter"
  entry = "init.luau"
  kinds = ["bar", "modal"]
  capabilities = ["theme", "ui", "ipc", "timer"]

  [modal]
  placement = "center"
  max_width_fraction = 0.94
  max_height_fraction = 0.85
  keys = "exclusive"
  backdrop_dim = true
  dismiss_on_outside_click = true
  dismiss_on_escape = false
  chrome = "frameless"
  preload_on_start = true
  commands = ["picker.theme", "theme-picker", "themes"]

  [defaults]
  diffuse_backdrop = true
  live_preview_on_navigate = true
  ```
  Plus `[[settings_schema]]` for `diffuse_backdrop` (`bool`) and `live_preview_on_navigate` (`bool`).
- **Tasks:**
  1. Port `carousel.luau` (matching `kylver.wallpaper-picker/carousel.luau` math & spring presets):
     - 3D depth cascade across `VISIBLE_RADIUS = 4` cards (`scale`: `1.0 → 0.84 → 0.72 → 0.62`, `ty`: `0 → 10 → 20 → 28`, `z_index = 100 - abs_d * 10`, horizontal `clip_fade = { 96, 0, 96, 0 }`).
     - Soft diffuse shadow backdrop halo (optional via `diffuse_backdrop`), matched active dot rail (`MAX_DOTS = 15`, `matched_id = "theme-carousel-dot"`), wheel & drag gestures, and compact floating filter pill shown only when `state.filter ~= ""`.
  2. Port `card.luau`:
     - Top `76%`: either cover-fit theme preview wallpaper (`ui.image` preferring `thumbnail_path` with `600ms` large-file fallback timer via `shell.theme.prefetch_thumbnails`) OR procedural **mini-desktop palette poster** when a theme has no bundled wallpaper (diagonal `background → lighter_background` gradient, stylized mini-window/bar chrome mockup + monogram badge in `accent`, and ANSI color bars).
     - Active theme checkmark pill in top-right corner; `Light` / `Custom` subtle tag badge.
     - Bottom `24%` frosted footer showing theme `name` and **7-swatch palette strip** (`accent`, `red`, `orange`, `yellow`, `green`, `blue`, `magenta`).
  3. Port `confirm.luau`:
     - Compact centered delete confirmation overlay (`340px`, `pop` spring) triggered only when pressing `Delete` on a `deletable` custom user theme (`Cancel` / `Delete` calling `shell.theme.remove(slug)`).
  4. Port `init.luau`:
     - Keyboard controls: `Left`/`Right`/`h`/`l` (step carousel), `Home`/`End`, `Space` (toggle live preview via `shell.theme.preview_colors(slug)` — or automatic live preview on every step when `live_preview_on_navigate == true`), `Enter` (commit `shell.theme.apply(slug)` and close), `Shift+Enter` (apply and keep open), printable text (on-demand type-to-filter), `Backspace` (pop filter char), `Delete` (open delete confirm for user themes), `Escape` (close delete confirm → clear filter → revert preview via `shell.theme.preview_colors(nil)` and close modal).
     - `on_close(state, reason)`: ALWAYS calls `shell.theme.preview_colors(nil)` if `reason ~= "apply"` and `state.preview_active == true`, guaranteeing zero stuck preview colors on outside-click, Escape, or modal replacement!
- **Done criteria:** `--!strict` `luau-check` passes; integration tests verify carousel navigation, type-to-filter, live preview + revert-on-Escape/outside-click, `Enter` commit without revert, and user-theme delete confirmation flow (refusing stock themes).

#### `WP-08-13`: `extensions/kylver.emojis/` & Bundled Dataset — 480px Framed Card Emoji Picker
- **Owns:** `extensions/kylver.emojis/{manifest.toml,init.luau,view.luau}`, `data/emojis/emojis.json`
- **Depends on:** `WP-08-06`
- **Reference sources:** RuneShell `extensions/runeshell.emojis/{manifest.toml,init.luau}`
- **Manifest spec (`extensions/kylver.emojis/manifest.toml`):**
  ```toml
  id = "kylver.emojis"
  name = "Emoji Picker"
  version = "1.0.0"
  description = "Searchable emoji picker modal with category tabs, persisted recents, and instant clipboard copy"
  entry = "init.luau"
  kinds = ["bar", "modal"]
  capabilities = ["fs", "clipboard", "ui", "ipc"]

  [modal]
  placement = "center"
  width = 480.0
  max_width_fraction = 0.90
  max_height_fraction = 0.85
  keys = "exclusive"
  backdrop_dim = true
  dismiss_on_outside_click = true
  dismiss_on_escape = false
  chrome = "card"
  preload_on_start = false
  commands = ["emojis", "emoji-picker", "picker.emoji"]

  [defaults]
  emojis_path = ""
  columns = 8
  max_recents = 32
  ```
  Plus `[[settings_schema]]` for `columns` (`int`, `4..=12`, `step = 1`) and `max_recents` (`int`, `8..=64`, `step = 4`). Note: **zero `"process"` capability**.
- **Tasks:**
  1. Ship a compact, clean Unicode CLDR-derived emoji dataset at `data/emojis/emojis.json` (~1,500 standard emojis grouped into 8 canonical categories: `Smileys & Emotion`, `People & Body`, `Animals & Nature`, `Food & Drink`, `Travel & Places`, `Activities`, `Objects`, `Symbols & Flags`, with `{ glyph, name, keywords, category }`).
  2. Resolve dataset path cleanly in `init.luau` with fallback order:
     1. Explicit `config.emojis_path` if non-empty and `shell.fs.exists(path)`,
     2. `<ctx.dir>/../../data/emojis/emojis.json` (dev workspace checkout),
     3. `/usr/share/kylver/emojis/emojis.json` and `/usr/local/share/kylver/emojis/emojis.json` (installed distro data),
     4. Built-in minimal fallback table (32 common emojis) so the picker never crashes in offline/minimal environments.
  3. Persist recents atomically to `<xdg.state_home>/kylver/emojis/recents.json` via `shell.fs.xdg_paths()` and `shell.fs.write_atomic` (using the pure-Luau RFC 8259 JSON codec with UTF-16 surrogate pair decoding ported from `runeshell.emojis`).
  4. Split `view.luau` (pure `ViewNode` builder) from `init.luau`:
     - Search input header + category tab bar (`Recent`, `All`, plus the 8 emoji categories; `Tab`/`Shift+Tab` switches categories).
     - Virtualized/windowed grid (`columns` columns × `MAX_VISIBLE_ROWS = 7` rows centered around `selected`) for fast O(1) rendering.
     - Footer bar displaying the currently focused emoji's large glyph, full CLDR name, and keywords.
     - `Enter` (or click) copies `entry.glyph` via `shell.clipboard.copy(entry.glyph)`, prepends to recents, saves atomically, and closes the modal (`shell.ui.close_modal("kylver.emojis", "apply")`).
     - Arrow keys + `Ctrl+H/J/K/L` navigate the 2D grid; typing filters immediately across all categories; `Escape` clears query first, then closes modal.
- **Done criteria:** `--!strict` `luau-check` passes; tests verify dataset loading (including fallback), keyword search, 2D grid navigation, category tab switching, recents persistence via mock `shell.fs`, and `shell.clipboard.copy` on Enter.

---

### Wave 8.3 — Existing Bundled Extension Upgrades (4 Parallel Workstreams)

#### `WP-08-14`: `extensions/kylver.clock/` — Interactive Calendar Popup & Optional World Clock
- **Owns:** `extensions/kylver.clock/{manifest.toml,init.luau,panel.luau}`
- **Depends on:** `WP-08-06`
- **Reference sources:** RuneShell `extensions/omarchy.clock/panel.luau`, existing `extensions/kylver.clock/{manifest.toml,init.luau}`, `crates/kylver-shell-core/src/luau_host.rs::tz_query`
- **Manifest updates (`extensions/kylver.clock/manifest.toml`):**
  - Upgrade `kinds = ["bar", "panel"]` and `capabilities = ["clock", "config", "timer", "tz", "ui", "ipc"]`.
  - Add `[panel]`: `kind = "popup_card"`, `width = 360`, `max_height = 540`.
  - Add defaults & `[[settings_schema]]`: `week_start_day` (`enum`: `"monday"` | `"sunday"`), `show_iso_weeks` (`bool`, default `true`), `show_year_progress` (`bool`, default `true`), `world_clocks` (`string_list`, default `[]` — e.g., `["UTC", "America/New_York", "Asia/Tokyo"]`).
- **Tasks:**
  1. Author `extensions/kylver.clock/panel.luau` ported from `omarchy.clock/panel.luau`:
     - Pure Howard Hinnant Gregorian civil-date math (`days_from_civil`, `civil_from_days`, `is_leap_year`, `days_in_year`, `iso_week_number`) with zero external dependencies.
     - Hero header (`Weekday, DD Month YYYY` + `W## · Day N of 365`, click to jump back to today).
     - Optional Year progress bar (`ui.progress` showing `%` of current year elapsed).
     - Month navigation row (`‹` prev month, clickable `Month YYYY` title jumping to today, `›` next month) supporting mouse wheel and keyboard navigation (`h`/`l`, `[`/`]`, `Left`/`Right`, `t` for today).
     - Fixed **6×7 month grid** with optional leading **ISO week number column (`W`)**: muted previous/next-month overflow days, bold `accent`-pill highlight on today, weekend subtle tint, and clickable `W` header toggling Monday/Sunday week start (`shell.config.update_self`).
     - Optional **World Clocks** section (rendered only when `#config.world_clocks > 0`): queries `shell.tz.offset({ zone = tz, unix_seconds = now })` to display city label, formatted local time, and UTC/day-delta badge (`+9h · Tomorrow`) for each configured IANA zone.
  2. Update `extensions/kylver.clock/init.luau`:
     - Left-click on bar opens/toggles the calendar popup (`ui.action("toggle_panel", { monitor = monitor_ctx.monitor_name })`); reset `view_year`/`view_month` to today whenever the panel opens.
     - Preserve format cycling & seconds toggle via secondary-click (`cycle_mode`), middle-click (`toggle_seconds`), and existing IPC actions (`refresh`, `cycle_mode`, `status`, plus new `jump_today`, `prev_month`, `next_month`).
- **Done criteria:** `--!strict` `luau-check` passes; tests verify leap-year Feb 29 calendar layout, ISO week 1/52/53 edge cases, Mon vs Sun week-start alignment, prev/next month rollover across year boundaries, world-clock slot rendering via `shell.tz`, and preservation of existing bar format cycling.

#### `WP-08-15`: `extensions/kylver.network/` — VPN Connections & Active VPN Bar Badge
- **Owns:** `extensions/kylver.network/{init.luau,panel.luau}`
- **Depends on:** `WP-08-06`
- **Reference sources:** Existing `extensions/kylver.network/{init.luau,panel.luau}`, `WP-08-04` (`VpnConnection`)
- **Tasks:**
  1. Extend `NetworkState` (`panel.luau`) and `apply_network_snapshot` (`init.luau`) to ingest `snap.vpns` (`{ VpnConnection }`) and `snap.active_vpn` (`string?`).
  2. Update `render_bar` (`init.luau`):
     - When `state.active_vpn ~= nil`, render a compact accent VPN shield badge (`󰦝`) alongside the primary Wi-Fi/Ethernet icon (supporting both horizontal and vertical bars) and append `· VPN: <name>` to the bar tooltip.
  3. Add **VPN Connections** section to `extensions/kylver.network/panel.luau` (rendered whenever `#state.vpns > 0`, placed cleanly between active link details/stats and Wi-Fi networks):
     - Section header `VPN` with active count/status pill.
     - One row per `VpnConnection` displaying name, protocol tag (`WireGuard` vs `VPN`), state (`Connected`, `Connecting…`, `Disconnected`), and toggle/Connect/Disconnect button dispatching `vpn_connect` / `vpn_disconnect` → `shell.network.vpn_connect(uuid)` / `shell.network.vpn_disconnect(uuid)`.
  4. Extend `on_ipc` with `vpn_connect <uuid_or_name>`, `vpn_disconnect <uuid_or_name>`, and include `vpns` / `active_vpn` in `status`.
- **Done criteria:** `--!strict` `luau-check` passes; tests verify VPN bar badge visibility when active vs hidden when disconnected, VPN section rendering for WireGuard & OpenVPN entries, and connect/disconnect action dispatch.

#### `WP-08-16`: `extensions/kylver.power/` — Hardware-Gated Charge Limit & Session Actions Footer
- **Owns:** `extensions/kylver.power/{manifest.toml,init.luau,panel.luau}`
- **Depends on:** `WP-08-06`, Component 02 (Lock), Component 07 (destructive confirmation modal)
- **Reference sources:** Existing `extensions/kylver.power/{manifest.toml,init.luau,panel.luau}`, `WP-08-05` (`ChargeLimitSnapshot`)
- **Tasks:**
  1. Update `PowerState` and `apply_power_snapshot`:
     - Ingest `charge_limit = { supported, writable, enabled, percent, min_percent, max_percent, top_up_active, device }` (with backwards-compatible fallback to top-level `charge_limit_enabled`/`charge_limit_percent` in mocks).
     - Track `status_message: string?` to surface permission/sysfs errors cleanly inside the panel instead of failing silently.
  2. Fix Charge Limit UI in `panel.luau`:
     - Render the `Battery Saver (80% limit)` toggle + optional threshold selector (`60% / 80% / 90%` segmented pills when enabled) and `Top up to 100% once` toggle **strictly when `state.charge_limit_supported == true`**.
     - If `state.charge_limit_supported and not state.charge_limit_writable`, disable the toggles with an informative description (`"Hardware supports charge limit; configure udev permissions to edit"`).
     - When `not state.charge_limit_supported` (desktops or laptops lacking kernel charge-control sysfs), omit the charge-limit toggles completely so the panel stays crisp and never invokes unsupported calls.
  3. Add **Session Actions** footer at the bottom of `extensions/kylver.power/panel.luau` (rendered on **both** battery laptops and AC desktops; also ensures `render_bar` stays visible on desktops without batteries or `power-profiles-daemon` so users always have a clean session/power entry point in the bar!):
     - Separator + compact 5-button icon/label action bar:
       - `Lock` (`󰌾`) → `shell.power.session_action("lock")` (immediate, closes panel)
       - `Suspend` (`󰤄`) → `shell.power.session_action("suspend")` (immediate; C02 locks pre-suspend)
       - `Logout` (`󰍃`) → `shell.power.session_action("logout")` (routed through C07 confirmation modal)
       - `Reboot` (`󰜉`) → `shell.power.session_action("reboot")` (routed through C07 confirmation modal)
       - `Shutdown` (`󰐥`, danger tint) → `shell.power.session_action("shutdown")` (routed through C07 confirmation modal)
- **Done criteria:** `--!strict` `luau-check` passes; tests verify: (a) charge limit toggles appear and invoke `shell.power.set_charge_limit` / `top_up_once` when `charge_limit_supported == true`, (b) toggles are hidden when `charge_limit_supported == false`, (c) bar icon renders on desktop systems without battery/PPD, and (d) all 5 session footer buttons emit the exact `session_action` payload and close the popup card.

#### `WP-08-17`: `extensions/kylver.monitor/` — Night Light & Per-Monitor DDC/CI Brightness
- **Owns:** `extensions/kylver.monitor/{init.luau,panel.luau}`
- **Depends on:** `WP-08-06`, Component 03 (`DrmCtmController` Night Light & DDC/CI brightness)
- **Reference sources:** Existing `extensions/kylver.monitor/{init.luau,panel.luau,layout_map.luau}`, `WP-08-05` (`MonitorBrightnessEntry`)
- **Tasks:**
  1. Extend `MonitorState` with:
     - `night_light_available: boolean`, `night_light_enabled: boolean`, `night_light_temp_k: number` (`2500..=6500`, default `4000`),
     - `brightness_by_output: { [string]: { available: boolean, percent: number, backend: string, device: string? } }`.
  2. Add **Night Light** section to `extensions/kylver.monitor/panel.luau` (shown when `night_light_available == true`):
     - `ui.toggle` (`"Night Light"`, description showing current temperature or schedule state) wired to `toggle_night_light` → `shell.compositor.toggle_night_light()`.
     - When enabled, render `ui.slider` (`min = 2500`, `max = 6500`, `step = 100`, `unit = "K"`, ticks at `3000K`, `4000K`, `5000K`, `6500K`) + quick preset pills (`Warm 3500K`, `Balanced 4500K`, `Day 6500K`) calling `shell.compositor.set_night_light({ enabled = true, temperature_k = k })`.
  3. Upgrade **Brightness** section in `extensions/kylver.monitor/panel.luau`:
     - Show per-monitor brightness slider for the currently selected monitor (reading `brightness_by_output[selected.name]` — supporting both internal `sysfs` backlight and external `ddc-ci` monitors) AND a compact multi-monitor brightness list when `>= 2` monitors report `available == true`.
     - Scroll wheel on the bar icon adjusts brightness of the currently focused monitor (`shell.compositor.brightness_adjust({ output = monitor_ctx.monitor_name, delta = step })`).
- **Done criteria:** `--!strict` `luau-check` passes; tests verify Night Light toggle + Kelvin clamping (`2500..=6500`), per-monitor brightness slider rendering for mixed internal + DDC external monitors, graceful hiding when DDC/CI is unavailable, and existing resolution/refresh/scale/rotation/layout-map behavior remains regression-free.

---

### Wave 8.4 — Bar Defaults, Harness Scenes & Full Headless Verification (Sequential Cutover Gate)

#### `WP-08-18`: Default Bar Layout, `bundled_extensions.rs`, `kylver-shell-harness` Scenes & Install Packaging
- **Owns:** `crates/kylver-settings/src/host.rs` (`default_bar_layout` + tests), `crates/kylver-luau/tests/bundled_extensions.rs`, `crates/kylver-shell-harness/src/{fixtures.rs,scenes.rs,lib.rs}`, `mise.toml` (data install check if applicable)
- **Depends on:** `WP-08-07` through `WP-08-17`
- **Reference sources:** `crates/kylver-settings/src/host.rs:718–735`, `crates/kylver-luau/tests/bundled_extensions.rs`, `crates/kylver-shell-harness/src/{fixtures.rs,scenes.rs,lib.rs}`
- **Tasks:**
  1. **Update `default_bar_layout()` (`crates/kylver-settings/src/host.rs:720`):**
     ```rust
     pub fn default_bar_layout() -> BarLayoutConfig {
         BarLayoutConfig {
             left: vec!["kylver.workspaces".to_owned()],
             center_begin: vec!["kylver.media".to_owned()],
             center: vec!["kylver.clock".to_owned()],
             center_end: vec!["kylver.indicators".to_owned()],
             right: vec![
                 "kylver.tray".to_owned(),
                 "kylver.keyboard-layout".to_owned(),
                 "kylver.bluetooth".to_owned(),
                 "kylver.audio".to_owned(),
                 "kylver.network".to_owned(),
                 "kylver.notifications".to_owned(),
                 "kylver.power".to_owned(),
             ],
         }
     }
     ```
     Update corresponding unit tests in `kylver-settings` expecting the default 5-zone layout.
  2. **Expand `crates/kylver-luau/tests/bundled_extensions.rs`:**
     - Expand `BUNDLED_EXTENSION_IDS` from 12 to all **19** bundled extensions.
     - Extend `RealisticMockHostBridge` with realistic fixtures & state mutations for:
       - `ServiceDomain::Bluetooth` (powered adapter, connected headphones with `85%` battery, paired keyboard, discovered speaker with RSSI),
       - `ServiceDomain::Media` (2 players: Spotify playing with `length_us`/`position_us`/`can_seek`/`art_url`, Firefox paused),
       - `ServiceDomain::Clipboard` (pinned text, unpinned text, PNG image with dimensions/size),
       - `ServiceDomain::Fcitx5` (`keyboard-us` + `mozc`),
       - `ServiceDomain::Idle` (`stay_awake` toggle),
       - `ServiceDomain::Theme` (rich `ThemeEntry` catalog with stock + custom deletable theme, `preview_colors`, `remove`),
       - `ServiceDomain::Network` (WireGuard + OpenVPN `vpns`),
       - `ServiceDomain::Power` (`charge_limit` supported & unsupported profiles, `session_action`),
       - `ServiceDomain::Compositor` (C03 Night Light + per-monitor brightness + C04 XKB layouts & `caps_lock`),
       - `tz_query` (`offset` for world clocks) & `fs_*` (for `kylver.emojis` dataset & recents).
     - Add dedicated test cases exercising every new extension's `render_bar`, `render_panel`, `render_modal`, `on_key`, `on_action`, `on_event`, `on_ipc`, and `destroy` lifecycle — asserting zero error badges, deterministic node counts, and strict VM budget compliance.
  3. **Expand `crates/kylver-shell-harness` headless rendering & snapshot scenes:**
     - Enrich `crates/kylver-shell-harness/src/fixtures.rs` with Bluetooth, Media, Clipboard, Fcitx5, Idle, VPN, Night Light, and Charge Limit fixture data across `Default`, `Active`, `Stress`, and `Empty` profiles.
     - Add named scenes in `crates/kylver-shell-harness/src/scenes.rs` & `lib.rs`:
       - `"panel-bluetooth"`, `"panel-media"`, `"panel-clock"`, `"panel-keyboard-layout"`,
       - `"modal-clipboard"`, `"modal-theme-picker"`, `"modal-emojis"`.
     - Verify every new scene renders end-to-end through `LuauStatusBar` / `LuauPanelSurface` / `LuauModalSurface` into Rune `Instance` streams and non-blank headless software PNG frames with zero panics or layout overflows.
  4. **Ensure packaging installs all 19 extensions + `data/emojis/emojis.json`:**
     - Verify install targets copy `extensions/kylver.*` and `data/emojis/emojis.json` into `/usr/share/kylver/` (coordinating with Component 01 packaging rules).
- **Done criteria:** Full `mise run check` passes (`fmt`, `clippy`, `doc`, `test`, `deny`, `typos`, `luau-check`); all 19 extensions pass `bundled_extensions.rs` and headless `kylver-shell-harness` scene rendering tests cleanly.

---

## Performance Targets & Verification Matrix

### Runtime & Memory Budgets

| Metric | Target | Enforcement Mechanism |
| --- | --- | --- |
| Idle background timers across all 19 extensions | **`<= 1`** (`kylver.clock` wall-clock tick only) | `bundled_extensions.rs` timer-leak assertions; media seek timer cancelled on pause/panel close |
| `kylver-shell` GPU memory | **`0 MiB`** | `deny.toml` Layer 3 isolation; CPU-only Rune layout + `FontSmoothing::Off` |
| Modal image cache memory after close | **`0` cached entries** | `LuauModalSurface` calls `ScaledImagePool::clear()` on modal dismissal (`WP-08-06`) |
| Single extension `render_*` VM execution time | **`< 2.0 ms`** (headless debug), **`< 0.4 ms`** (release) | Bounded clipboard preview scan (`1024 B`), windowed emoji grid (`7` rows), bounded carousel radius (`±4`) |
| Type safety across `extensions/**/*.luau` | **`100% --!strict`**, **`0` `luau-analyze` diagnostics** | `mise run luau-check` in CI |

### Environment Validation Matrix

| Layer | Command / Harness | Coverage |
| --- | --- | --- |
| **Luau Static Analysis** | `mise run luau-check` | Every `.luau` file across all 19 bundled extensions verified `--!strict` against `types/kylver-shell.d.luau` |
| **Rust Services Unit Tests** | `cargo test -p kylver-services` | `media.rs` seek/position, `clipboard_history.rs` pin/metadata, `theme.rs` catalog/preview/remove, `network.rs` VPN parsing, `power.rs` sysfs charge-limit mock tree, `monitor.rs` per-output brightness |
| **Bridge & Modal Lifecycle Tests** | `cargo test -p kylver-luau -p kylver-shell-core -p kylver-shell-ui` | `bundled_extensions.rs` (all 19 extensions), `RealHostBridge` handlers, `LuauModalSurface` `ScaledImagePool` clear-on-close |
| **Headless Visual Rendering** | `cargo test -p kylver-shell-harness` | All 26 harness scenes (`bar-luau-full`, `panel-{bluetooth,media,clock,keyboard-layout,network,power,monitor}`, `modal-{clipboard,theme-picker,emojis,wallpaper}`) render cleanly in `Empty`, `Default`, and `Stress` profiles |
| **Nested Dev Smoke (`mise run dev`)** | Interactive nested compositor session | Open each bar popup and modal via click & IPC (`kylverctl`), verify live theme preview + Escape revert, clipboard search + pin + copy, emoji search + recents persistence, clock calendar navigation, media seek, and power confirmation flow |
| **Bare-Metal Hardware Validation** | Laptop + external monitor TTY session | Verify real BlueZ pairing/battery, NetworkManager WireGuard/OpenVPN toggle, kernel `/sys/class/power_supply/BAT*/charge_control_end_threshold` read/write (and clean UI hide on desktop without battery), Night Light CTM warmth transition, and external DDC/CI brightness |

---

## Key Technical Risks & Mitigations

| Risk | Impact | Mitigation |
| --- | --- | --- |
| **Silent `theme.toml` corruption during live Theme Picker preview** | Cancelling `kylver.theme-picker` could overwrite the user's persisted theme or sparse overrides | `ThemeService::preview_theme_preset(Some(slug))` mutates **only** in-memory `ServiceHub` snapshot state and never touches disk; `on_close` unconditionally calls `preview_colors(nil)` for any non-`"apply"` close reason, and `RealHostBridge` also auto-reverts if the modal crashes or is replaced. |
| **High RSS from clipboard screenshots or 4K theme wallpapers** | Shell process memory bloat after browsing clipboard history or themes | Enforce `decode_width`/`decode_height` caps on `ui.image` (`64px` list thumbs, `<= 320px` clipboard preview, `<= 960px` theme thumbnails), restrict clipboard thumbnail rendering to `±28` entries around selection, and clear `LuauModalSurface.image_pool` deterministically on modal close (`WP-08-06`). |
| **Sysfs charge-threshold root permissions (`EACCES`) on laptops** | Clicking Battery Saver toggle in `kylver.power` could fail unexpectedly | Probe actual writeability during `read_charge_limit_in`; disable toggle with clear udev guidance when `supported && !writable`, hide toggles completely when `!supported`, and never panic or fall through to `HostError::Unsupported`. |
| **Stalled or uncooperative MPRIS2 players on `SetPosition` / `Position`** | Slow D-Bus calls could stall shell redraws when scrubbing the media seek slider | Execute D-Bus calls off the render loop via `tokio` with bounded timeouts; interpolate elapsed time locally in Luau while playing (1s tick only while popup is open) and only invoke `SetPosition` on slider `on_commit` (mouse release), never on every drag pixel. |
| **Bar crowding with 4 newly enabled default bar widgets** | Small laptop displays (`1280px` / `1366px`) could overflow the 5-zone bar | Enforce strict auto-hide defaults: `kylver.media`, `kylver.indicators`, `kylver.keyboard-layout` (single-layout), and `kylver.bluetooth` (no adapter) all return `nil` when idle so idle bar width stays identical to today. |
| **Component 03 / 04 / 05 / 07 landing order drift** | Extensions could error if a dependent compositor feature isn't wired yet | Guard every C03/C04/C07 bridge call with `pcall` and capability/availability flags (`night_light_available`, `xkb` fallback to `fcitx5`, fallback direct session dispatch warning), keeping all 19 extensions 100% functional and testable in isolation even before upstream components merge. |

---

## Global Definition of Done (Every Work Package)

Every work package (`WP-08-01` through `WP-08-18`) MUST satisfy:
1. `mise run fmt` (zero formatting diffs)
2. `mise run clippy` (`cargo clippy --workspace --all-targets --all-features -- -D warnings`)
3. `mise run doc` (`RUSTDOCFLAGS='-D warnings'`)
4. `mise run test` (all Rust unit/integration tests, 19-extension `bundled_extensions.rs`, and headless `kylver-shell-harness` scene tests green)
5. `mise run deny` (strict 5-layer crate DAG, license & advisory checks — zero GPU/Smithay deps in Layer 3/4 shell crates)
6. `mise run typos` & `mise run luau-check` (100% `--!strict` clean across `extensions/**/*.luau` against `types/kylver-shell.d.luau`)
7. Zero new `unsafe` code, zero idle background polling added, and zero regressions to existing bundled extensions or `kylver_shell_v1` compatibility.
