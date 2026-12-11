# Design Doc: Overview Filtering & Vertical Workspace Slide Animation

- **Status:** Accepted
- **Scope:** `kylver-core`, `kylver-tokens`, `kylver-luau`, `kylver-ssd`, `kylver-gpu`, `kylver-protocol`, `kylver-compositor`, `kylverctl`, `types/kylver-layout.d.luau`
- **Related:** [Workspace Architecture](./workspace.md), [ADR-001: Shell Boundary & In-Compositor SSD](./adr-001-shell-boundary-and-protocol.md)

---

## 1. Summary & Goals

This document specifies two closely related compositor features building on `kylver-de`'s global `Mod+O` overview and pure Elm + critically damped spring architecture:

1. **Native Overview Filtering (with Layout-Controlled Overview Display):** While overview mode is active, typing any printable text immediately filters the current workspace's windows by string snippet (matching window `title` and `app_id`). Filtering, matching, selection updates, and the live filter HUD are **100% native compositor functionality**; layout plugins never implement filtering and instead control only **how overview is displayed** (ordering and optional overview geometry for the already-filtered window set).
2. **Vertical Slide Animation on Workspace Swap (Normal & Overview):** Switching workspaces slides the outgoing workspace vertically off-screen while sliding the incoming workspace in from the opposite vertical edge using a critically damped spring. Switching workspaces **while in overview mode** performs the same vertical slide while keeping the user inside overview mode.

### Non-Goals

- Cross-workspace global window search inside overview (filtering is scoped to windows in the currently previewed workspace; the out-of-process Start Menu already provides global window search).
- Full IME (`text-input-v3`) pre-edit composition inside the overview filter pill in v1 (XKB layout-aware UTF-8 character input is supported natively; IME can be layered later if needed).
- Rewriting `GlesRenderer` to a full Vulkan compositor (Stage B); all new chrome uses the existing Stage A `DecorationRenderHost` + DMA-BUF/offscreen path.

### Architectural Invariants Preserved

1. **Zero Wayland Client Reflow:** Neither overview filtering nor vertical workspace sliding ever emits `xdg_toplevel::configure` size changes. All motion and scaling operate strictly on visual `WindowPose` transforms.
2. **Pure, Time-Independent `CompositorState`:** `kylver-core`'s Elm reducer (`(State, Action) -> (DesiredState, Effects[])`) holds no clocks, `dt`, or springs. All time-dependent slide and fade physics live inside `SpringReconciler`.
3. **Zero-Latency In-Compositor Overview Chrome (ADR-001):** Like per-window overview label pills, the overview filter HUD renders in-compositor via `kylver-ssd` (`rune::Runtime` + shared CPU `rune::text::Atlas`) and `kylver-gpu::DecorationRenderHost`, staying synchronized at 0-frame lag even if `kylver-shell` is restarting.
4. **Idle Power & Direct Scanout:** Once workspace slide and overview filter springs settle within epsilon, animation state tears down completely, outgoing workspaces stop rendering, and 0-FPS idle / Direct Scanout resume immediately.
5. **Strict `unsafe_code = "deny"`:** Zero new `unsafe` code is required across any crate.

---

## 2. Feature 1: Native Overview Filtering & Layout-Controlled Display

### 2.1 Responsibility Boundary: Native Core vs. Layout Plugins

A core design principle is keeping filtering native to the compositor while letting layout plugins focus solely on **spatial presentation**:

```mermaid
flowchart LR
    XKB["Smithay XKB Key Event\n(modified_sym.key_char)"] --> Actions["kylver-core Action\n(OverviewFilterAppend/Pop/Clear)"]
    Actions --> State["CompositorState.overview\n(filter_query, all_items)"]
    PluginOrder["LayoutEngine::overview_order\n(canonical workspace order)"] --> State
    State --> NativeFilter["Native Snippet Matcher\n(title + app_id -> filtered items)"]
    NativeFilter --> PluginDisplay["LayoutEngine::compute_overview\n(optional plugin display)\nOR native compute_overview_poses"]
    PluginDisplay --> Guard["kylver-core Invariant Guard\n(enforce zero-reflow + hide filtered-out)"]
    Guard --> Spring["SpringReconciler\n(smooth re-center + fade-out)"]
    Spring --> Render["render.rs + kylver-ssd\n(cards, labels, filter HUD pill)"]
```

| Responsibility | Owner | Rationale |
|---|---|---|
| Typing input, filter query state, editing (`Backspace`, `Esc`, `Ctrl+W`, `Ctrl+U`) | **Native** (`kylver-compositor` + `kylver-core`) | Consistent UX across every layout plugin (`master`, `dwindle`, `scroll`, `floating`, user plugins). |
| Snippet matching (`title` & `app_id`), match count, selection fallback, empty-state detection | **Native** (`kylver-core::overview`) | Layout plugins never duplicate string matching or Unicode logic. |
| Hiding / fading out non-matching windows | **Native** (`kylver-core` + `SpringReconciler`) | Plugins only lay out the matched subset and cannot accidentally leak filtered-out cards. |
| Rendering the filter query HUD pill & empty-state prompt | **Native** (`kylver-ssd` + `kylver-gpu` + `render.rs`) | Zero-frame-lag Rune chrome themed via `SemanticTokens`. |
| Canonical window ordering (`overview_order`) | **Layout Plugin** (optional) | Preserves layout-specific topology (e.g. `kylver.scroll` column-by-column order including background tabs). |
| Visual arrangement of matched cards (`compute_overview`) | **Layout Plugin** (optional, falls back to native horizontal strip) | Lets a layout choose horizontal strip, 2D grid, miniature workspace, or column stacks without knowing anything about filtering. |

---

### 2.2 State Model & Actions (`kylver-core`)

#### `OverviewState` Extensions (`crates/kylver-core/src/overview.rs`)

Currently `OverviewState` stores a single `items: Vec<WindowId>`. Split this into the canonical workspace list and the active filtered view:

```rust
pub const MAX_OVERVIEW_FILTER_CHARS: usize = 128;

pub struct OverviewState {
    pub active: bool,
    pub workspace: u32,
    pub origin_workspace: u32,
    pub origin_window: Option<WindowId>,
    pub selected: Option<WindowId>,
    pub hovered: Option<WindowId>,

    /// Full canonical window order for `workspace` (from `LayoutEngine::overview_order` + fallback).
    pub all_items: Vec<WindowId>,
    /// Filtered subset of `all_items` matching `filter_query` (preserves canonical order).
    /// When `filter_query.trim().is_empty()`, `items == all_items`.
    pub items: Vec<WindowId>,
    /// Current user-typed snippet filter string.
    pub filter_query: String,

    pub camera_x: f32,
    pub manual_pan: bool,
    pub zoom: f32,
    pub card_gap: f32,
    pub label_height: f32,
    pub label_gap: f32,
    pub cards: Vec<OverviewCardGeometry>,
}
```

Keeping `items` as the filtered slice means existing navigation (`OverviewSelectDelta`, `OverviewSelectIndex`, `OverviewSelectWindow`, `OverviewHoverWindow`) and `compute_overview_poses` naturally operate only on matching windows.

#### New `Action` Variants (`crates/kylver-core/src/lib.rs`)

```rust
pub enum Action {
    // ... existing actions ...

    /// Append UTF-8 text snippet to the active overview filter query.
    OverviewFilterAppend(String),
    /// Remove the last Unicode scalar value from the active overview filter query.
    OverviewFilterPop,
    /// Remove the trailing word (and adjacent whitespace) from the active overview filter query.
    OverviewFilterPopWord,
    /// Clear the active overview filter query while remaining in overview mode.
    OverviewFilterClear,
    /// Replace the active overview filter query directly (used by IPC / `kylverctl`).
    OverviewSetFilter(String),
}
```

---

### 2.3 Matching & Selection Semantics

Pure Rust in `crates/kylver-core/src/overview.rs` (zero new crate dependencies):

1. **Tokenization:** Trim `filter_query`, lowercase via Rust Unicode `to_lowercase()`, and split on whitespace into tokens `t_1, ..., t_k`. If empty, every window in `all_items` matches.
2. **Search Haystack per Window:**
   - `title_lower = win.title.to_lowercase()`
   - `app_id_lower = win.app_id.to_lowercase()`
   - `app_tokens = normalize_delimiters(&app_id_lower)` (replaces `.`, `-`, `_`, `/` with spaces, mirroring `kylver_services::launcher::search::searchable_token`, so `"firefox"` matches `org.mozilla.firefox` and `"code oss"` matches `code-oss`).
3. **Match Predicate (Multi-Token AND Substring):**
   - A window matches iff **every** token `t_i` is a substring of `title_lower`, `app_id_lower`, or `app_tokens`.
   - Substring matching ("string snippet") is deterministic, fast ($O(N \cdot L)$ for typical workspace sizes), and avoids surprising fuzzy false positives on 2–3 character queries.
4. **Canonical Order Preservation + Smart Selection:**
   - `items` preserves the exact spatial order of `all_items` so cards never violently swap left/right on each keystroke.
   - **Selection rule** whenever `apply_overview_filter` runs:
     - If `selected` is `Some(id)` and `items.contains(&id)`: **keep `selected` unchanged** (prevents selection jitter while continuing to type a refining prefix).
     - Otherwise, if `items` is non-empty: pick the **best-scoring match** in `items` using a simple tie-broken rank:
       1. Exact match on `app_id` leaf or `title`
       2. Word-prefix match in `title` or `app_tokens`
       3. Substring match in `title`
       4. Substring match in `app_id`
       (ties broken by earliest position in `items`).
     - If `items` is empty: `selected = None`, `hovered = None`.
   - Reset `manual_pan = false` on filter query mutations so the strip automatically centers on the surviving selection.
5. **Critical Auto-Close Guard (`WindowRemoved`):**
   - Today, `crates/kylver-core/src/lib.rs` auto-exits overview when `state.overview.items.is_empty()`.
   - With filtering, this check **must** inspect `state.overview.all_items.is_empty()` instead:
     - Typing a non-matching query leaves `all_items` non-empty and keeps overview open (showing the empty-state prompt).
     - Closing the last *matching* window via middle-click or `Mod+W` while other windows remain on the workspace keeps overview open (showing 0 matches until the user clears/edits the filter).
     - Closing the last window on the workspace (`all_items.is_empty()`) continues to exit overview cleanly.
6. **Dynamic Metadata Updates (`WindowMetadataChanged`):**
   - If a window's `title` or `app_id` changes while overview is active on that window's workspace and `!filter_query.is_empty()`, re-run `apply_overview_filter` and set `layout_dirty = true` if `items` changed.

---

### 2.4 Layout Plugin Display Contract (`LayoutEngine::compute_overview`)

To let layout plugins control *how overview is displayed* without touching filtering:

#### Rust Trait Extension (`crates/kylver-core/src/lib.rs` & `overview.rs`)

```rust
/// Read-only snapshot of a single *already-filtered* window passed to `LayoutEngine::compute_overview`.
#[derive(Debug, Clone, PartialEq)]
pub struct OverviewWindow {
    pub id: WindowId,
    /// Preserved logical width (must not be resized; scale via `WindowPose::scale`).
    pub width: f32,
    /// Preserved logical height (must not be resized; scale via `WindowPose::scale`).
    pub height: f32,
    pub selected: bool,
    pub hovered: bool,
    pub floating: bool,
    pub app_id: String,
    pub title: String,
}

/// Pure input provided to a layout plugin's optional `compute_overview` hook.
#[derive(Debug, Clone, PartialEq)]
pub struct OverviewLayoutInput {
    pub workspace: u32,
    pub layout_id: String,
    pub output_size: Size,
    pub top_inset: i32,
    /// Extra top inset reserved for the native overview filter HUD when visible (`0.0` when hidden).
    pub top_hud_inset: f32,
    /// Already-filtered windows in canonical overview order.
    pub items: Vec<OverviewWindow>,
    pub camera_x: f32,
    pub manual_pan: bool,
    pub zoom: f32,
    pub card_gap: f32,
    pub label_height: f32,
    pub label_gap: f32,
}

pub trait LayoutEngine {
    // ... existing methods (compute, on_event, on_command, overview_order, drop_workspace_state) ...

    /// Optionally computes custom zero-reflow overview poses for the already-filtered `input.items`.
    /// Returning `Ok(None)` uses the built-in horizontal strip (`compute_overview_poses`).
    fn compute_overview(
        &mut self,
        _workspace: u32,
        _input: &OverviewLayoutInput,
    ) -> Result<Option<OverviewLayout>, String> {
        Ok(None)
    }
}
```

#### Luau Contract (`types/kylver-layout.d.luau` & `crates/kylver-luau/src/layout.rs`)

```luau
export type OverviewWindow = {
	id: number,
	width: number,
	height: number,
	selected: boolean,
	hovered: boolean,
	floating: boolean,
	app_id: string,
	title: string,
}

export type OverviewContext = {
	workspace: number,
	output: { width: number, height: number },
	top_inset: number,
	top_hud_inset: number,
	items: { OverviewWindow },
	camera_x: number,
	manual_pan: boolean,
	zoom: number,
	card_gap: number,
	label_height: number,
	label_gap: number,
	defaults: { [string]: LayoutValue },
}

export type OverviewResult = {
	poses: { [number]: WindowPose },
	camera_x: number?,
}

export type LayoutPlugin<S = any> = {
	-- ... existing hooks ...
	overview_order: ((state: S, ctx: LayoutContext) -> { number })?,
	compute_overview: ((state: S, ctx: OverviewContext) -> OverviewResult?)?,
	compute: (ctx: LayoutContext, state: S?) -> { [number]: WindowPose },
}
```

#### Compositor-Side Invariant Enforcement (`apply_layout`)

When `engine.compute_overview(ws, &ov_input)` returns `Ok(Some(plugin_layout))`:
1. **Filtering Authority:** Discard any `WindowId` not in `state.overview.items`. If any matched `WindowId` is missing from `plugin_layout.poses`, fall back to native `compute_overview_poses` and log a warning.
2. **Zero-Reflow Enforcement:** Overwrite `pose.rect.width = orig_w` and `pose.rect.height = orig_h`, clamp `pose.scale` to `[0.15, 1.0]`, and force `pose.hover_focusable = false` and `pose.tab_strip = None`.
3. **Card/Label Geometry Derivation:** Compute `OverviewCardGeometry` (`visual_rect` and underneath `label_rect`) deterministically from each sanitized `WindowPose` so hit-testing and label pill rendering always match the plugin's exact placement.
4. **Filtered-Out Windows:** For every window `id` in `state.overview.all_items` **not** in `state.overview.items`, `kylver-core` sets a dismissed pose preserving its previous `(rect.x, rect.y, rect.width, rect.height)`:
   - `opacity = 0.0`
   - `scale = (prev_scale * 0.88).max(0.20)`
   - `z_index = -10`
   - `hidden = false` during fade-out (culled in renderer once visual `opacity <= 0.01`, and excluded immediately from `overview.items` and `overview_window_at` so it is never selectable or clickable).
5. **Backwards Compatibility:** None of the four bundled layouts (`master`, `dwindle`, `scroll`, `floating`) need changes to get filtering; they continue using `compute_overview_poses` automatically, and can opt into custom overview layouts (e.g., 2D grid for `dwindle`/`master`, scaled canvas for `floating`) independently.

---

### 2.5 Keyboard Input & Keybinding Redesign (`kylver-compositor`)

Because overview now captures printable typing for live filtering, unmodified single-letter shortcuts (`h`, `j`, `k`, `l`, `w`, `1`–`9`, `Backspace`, `Space`) can no longer conflict with text input.

#### XKB Text Extraction (`crates/kylver-compositor/src/state.rs`)

In `handle_key_event`, when `state.core.is_overview_active()` and `key_state == KeyState::Pressed`:
- Inspect `keysym_handle.modified_sym()` (for shifted/layout-aware characters and `ISO_Left_Tab`) and `keysym_handle.raw_syms().first()` (for modifier-independent command chords like `Mod+O`, `Ctrl+W`, `Ctrl+H`).
- Extract printable text via `keysym_handle.modified_sym().key_char()` when `!modifiers.ctrl && !modifiers.logo && !modifiers.alt` and `!ch.is_control()`.
- Enforce `MAX_OVERVIEW_FILTER_CHARS` (`128` Unicode scalars) in `kylver-core`.

#### Overview Keymap Table

| Key / Chord | Condition | Action / Outcome |
|---|---|---|
| Printable character (incl. digits, symbols) | `!ctrl && !mod_key` | `Action::OverviewFilterAppend(ch)` |
| `Space` | `!filter_query.is_empty()` | `Action::OverviewFilterAppend(" ")` |
| `Space` | `filter_query.is_empty()` | Swallow (avoids accidental exit if user hits Space before typing) |
| `BackSpace` | `!ctrl && !mod_key` | `Action::OverviewFilterPop` |
| `Ctrl+BackSpace` / `Ctrl+W` | `ctrl && !mod_key` | `Action::OverviewFilterPopWord` |
| `Ctrl+U` | `ctrl && !mod_key` | `Action::OverviewFilterClear` |
| `Escape` | `!filter_query.is_empty()` | `Action::OverviewFilterClear` (stays in overview) |
| `Escape` | `filter_query.is_empty()` | `Action::CloseOverview { confirm: false }` (restores origin) |
| `Return` / `KP_Enter` | `overview.selected.is_some()` | `Action::CloseOverview { confirm: true }` |
| `Return` / `KP_Enter` | `overview.selected.is_none()` (0 matches) | Swallow (stay in overview so user can edit filter) |
| `Mod+O` | any | `Action::CloseOverview { confirm: true }` |
| `Left` / `Right` | any | `Action::OverviewSelectDelta(-1)` / `(+1)` |
| `Tab` / `Shift+Tab` (`ISO_Left_Tab`) | any | `Action::OverviewSelectDelta(+1)` / `(-1)` |
| `Ctrl+H` / `Ctrl+L` / `Ctrl+P` / `Ctrl+N` | `ctrl` | `Action::OverviewSelectDelta(-1)` / `(+1)` |
| `Home` / `End` | any | `Action::OverviewSelectIndex(0)` / `(items.len() - 1)` |
| `Up` / `Page_Up` / `Ctrl+K` | any | `Action::OverviewSwitchWorkspaceDelta(-1)` |
| `Down` / `Page_Down` / `Ctrl+J` | any | `Action::OverviewSwitchWorkspaceDelta(+1)` |
| `Mod+1`..`Mod+9` | `mod_key` | `Action::SwitchWorkspace(n)` (slides in overview) |
| `Ctrl+1`..`Ctrl+9` | `ctrl` | `Action::OverviewSelectIndex(n - 1)` |
| `Mod+W` / `Delete` | `overview.selected.is_some()` | Close selected window (`OverviewKeyOutcome::CloseWindow(sel)`) |
| Unmatched keys | any | Swallow (never leaks keystrokes to underlying clients) |

> **Note on Pointer Interactions:** Clicking a matching card confirms it; middle-clicking a matching card closes it; right-drag and scroll wheel pan `camera_x`; clicking empty backdrop cancels overview (unchanged). Clicking inside the filter pill's clear button (`×`) can optionally dispatch `OverviewFilterClear`.

---

### 2.6 Visual Presentation: Filter HUD Pill & Card Transitions

#### In-Compositor Rune Filter Bar (`kylver-ssd` + `kylver-gpu`)

Mirror the exact architecture of `crates/kylver-ssd/src/label.rs`:

1. **`crates/kylver-ssd/src/overview_filter.rs`:**
   - `OverviewFilterBarSpec { query: String, matched_count: usize, total_count: usize, workspace: u32, max_width: u32 }`
   - Renders a sleek centered pill (height `40px`, width `320..=480px` quantized to `16px` buckets) styled from `KylverLook` tokens:
     - Left: search icon (`IconName::Search`, `look.text_accent`).
     - Center: query string in `look.text_strong` with a subtle `2px` accent caret bar at the end.
     - Right: muted match counter badge (`"2 / 7"` in `look.text_muted`, or `"0 / 7"` in `look.text_danger` when 0 matches).
   - **Empty-state pill** (when `!query.is_empty() && matched_count == 0`):
     - Centered in the overview stage: `"No windows matching \"<query>\""` + muted subtitle `"Press Esc to clear filter"`.
   - Reuses `SsdEngine`'s existing `LabelCompiler` `rune::text::Atlas` (or a sibling `Runtime<FilterBarViewState>` sharing the same font registration and `Atlas` upload pipeline).
2. **`crates/kylver-gpu/src/decoration_host.rs`:**
   - Add `DecorationSurfaceId::OverviewFilterBar` and `DecorationSurfaceId::OverviewEmptyState` (singleton bucketed surfaces, pruned automatically when overview closes or filter clears).
3. **`crates/kylver-compositor/src/backend/render.rs`:**
   - Only shown when `overview_active && !overview.filter_query.is_empty()`.
   - Anchored horizontally centered at `y = top_inset + 16px`, rendered above managed windows and below the cursor & top-layer shell overlays.
   - Because `top_hud_inset` (`56.0` px when filter bar is visible, `0.0` when hidden) is passed into `compute_overview_poses` / `OverviewLayoutInput`, tall overview cards automatically shift down slightly if needed so the filter pill never overlaps them.
   - Filtered-out windows with `visual_pose.opacity <= 0.01` skip rendering both their client surfaces and their label pills.

---

### 2.7 IPC & CLI Extensions

- **`crates/kylver-protocol/src/ipc.rs`:**
  - Extend `OverviewSnapshot` (backwards-compatible via `#[serde(default)]`):
    ```rust
    pub struct OverviewSnapshot {
        #[serde(default)]
        pub active: bool,
        #[serde(default)]
        pub workspace: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub selected_window_id: Option<u64>,
        #[serde(default)]
        pub window_ids: Vec<u64>,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        pub filter_query: String,
        #[serde(default)]
        pub total_window_count: usize,
    }
    ```
  - Extend `OverviewAction`:
    ```rust
    SetFilter { query: String },
    ```
- **`crates/kylverctl/src/cli.rs` & `format.rs`:**
  - Add `kylverctl overview filter <QUERY>` (empty string clears filter).
  - Include `filter: "<query>" (M/N)` in human-readable `kylverctl status` output when a filter is active.

---

## 3. Feature 2: Vertical Workspace Slide Animation (Normal & Overview)

### 3.1 Core Concept: Virtual Vertical Transition Strip in `SpringReconciler`

Today, when `active_workspace` changes from `A` to `B`, `SpringReconciler::reconcile` immediately drops all windows belonging to `A` (`self.windows.retain(|id, _| live_ids.contains(id))`) and spawns `B`'s windows in place with a pop-in fade. Meanwhile, `render.rs` only iterates `core.windows_back_to_front()` (which filters to `active_workspace`), so `A` vanishes on the very first frame.

To animate workspaces sliding vertically **with smooth velocity preservation across rapid switches and reversals, in both normal and overview modes**, we introduce a **virtual vertical transition strip** inside `SpringReconciler`:

```mermaid
flowchart TB
    subgraph Strip["Virtual Vertical Transition Strip (stride = output_size.height + workspace_slide_gap)"]
        S0["Slot 0: WS 1 (outgoing)\noffset_y = 0*stride - camera_y\n(0 -> -H, slides UP)"]
        S1["Slot 1: WS 2 (active target)\noffset_y = 1*stride - camera_y\n(+H -> 0, slides UP into view)"]
        S2["Slot 2: WS 3 (if queued mid-flight)\noffset_y = 2*stride - camera_y"]
    end

    Cam["camera_y: SpringScalar\n(critically damped, omega = workspace_slide_omega)\ntarget = active_slot_index * stride"] -.-> Strip
    Fixed["Stationary Layers:\nWallpaper, Overview Scrim,\nStatus Bar (PanelLayer::Bar),\nOverview Filter HUD"]
```

Why this belongs in `SpringReconciler` rather than `CompositorState`:
- `CompositorState` stays strictly pure and time-independent.
- `CompositorState` **already preserves** `desired_pose` on inactive workspaces (because `apply_layout` only mutates windows on `state.active_workspace`).
- Every window's local pose spring (`AnimatedWindow`) remains completely independent of the vertical workspace camera `camera_y`, so per-window springs (e.g., resizing, overview card zoom) never interfere with workspace slide velocity or reversals.

---

### 3.2 Data Structures & Slide Physics (`crates/kylver-core/src/spring.rs`)

#### `SpringConfig` Addition

```rust
pub struct SpringConfig {
    pub geometry_omega: f32,
    pub visual_omega: f32,
    pub overview_omega: f32,
    /// Angular frequency `omega` in rad/s for vertical workspace slide transitions.
    /// Default `26.0` rad/s (~240 ms critically damped settle, zero overshoot).
    pub workspace_slide_omega: f32,
    /// Configurable vertical gap in logical pixels inserted between adjacent workspaces during
    /// slide transitions (`stride = output_size.height + workspace_slide_gap`).
    /// Driven by `motion.workspace_slide_gap` in `theme.toml` (default `24.0`, clamped `0.0..=256.0`).
    pub workspace_slide_gap: f32,
    // ... existing epsilons ...
}
```

#### Virtual Strip Types

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TransitionSlot {
    workspace: u32,
    /// Virtual vertical slot index (increases downward; can be negative on repeated upward switches).
    slot_index: i32,
    /// Whether this workspace's windows were in overview mode when it entered/left the strip.
    /// Ensures outgoing overview cards keep their label pills even when cancelling overview
    /// back to a different `origin_workspace`.
    in_overview: bool,
}

#[derive(Debug, Clone)]
struct WorkspaceSlide {
    slots: Vec<TransitionSlot>,
    active_slot_index: i32,
    /// Current vertical camera position along the virtual strip in logical pixels.
    camera_y: SpringScalar,
    /// Vertical distance between adjacent slots (`output_size.height.max(1) as f32 + cfg.workspace_slide_gap`).
    stride: f32,
}

/// Composed render-ready window pose returned by `SpringReconciler::visible_windows`.
#[derive(Debug, Clone, PartialEq)]
pub struct ReconciledWindow {
    pub id: WindowId,
    pub workspace: u32,
    /// Live visual pose with the workspace slot's vertical slide `offset_y` already applied.
    pub pose: WindowPose,
    /// `true` when this window belongs to an outgoing workspace sliding off-screen.
    pub outgoing: bool,
    /// `true` when this window's workspace slot is rendered in overview presentation
    /// (controls overview label pill rendering per slot).
    pub in_overview: bool,
}
```

#### Stride & Direction Rules

Let `stride = state.output_size().height.max(1) as f32 + self.config.workspace_slide_gap.max(0.0)`.

`workspace_slide_gap` is exposed as a live-reloadable `[motion]` token (`motion.workspace_slide_gap`, default `24.0` px, clamped to `0.0..=256.0` in `kylver-tokens`) and synced into `SpringConfig` whenever `theme.toml` reloads (`0.0` gives a flush viewport slide; positive values insert a clean separator band between adjacent workspaces, including fullscreen ones).

When `reconcile(state, dt_secs)` detects `state.active_workspace() != self.last_active_workspace`:
- Let `old_ws = self.last_active_workspace`, `new_ws = state.active_workspace()`.
- **Direction:**
  - `new_ws > old_ws` (switching to a higher-numbered workspace, e.g., `1 -> 2` or `1 -> 5`): `step = +1`.
    - Outgoing workspace moves `0 -> -stride` (slides **UP** off the top).
    - Incoming workspace moves `+stride -> 0` (slides **UP** into view from the bottom).
  - `new_ws < old_ws` (switching to a lower-numbered workspace, e.g., `2 -> 1` or `5 -> 1`): `step = -1`.
    - Outgoing workspace moves `0 -> +stride` (slides **DOWN** off the bottom).
    - Incoming workspace moves `-stride -> 0` (slides **DOWN** into view from the top).
- **Single-viewport stride for direct jumps (`Mod+1 -> Mod+5`):**
  - Instead of placing WS 5 at `slot_index = 4` (which would rocket 4 screen-heights past empty workspaces), WS 5 is placed adjacent to the current slot (`active_slot_index + 1`). Every direct jump covers exactly one smooth viewport height!

---

### 3.3 Rapid Switching, Reversals & Settling

Trace every case cleanly:

1. **Idle -> Switch (`1 -> 2`):**
   - Initialize `WorkspaceSlide` with `slots = [(ws=1, idx=0, prev_ov), (ws=2, idx=1, now_ov)]`, `active_slot_index = 1`, `camera_y = SpringScalar::new(0.0)`, `stride = out_h`.
   - Target is `1 * stride`.
2. **Mid-Flight Continuation (`1 -> 2`, then `2 -> 3` while `camera_y = 0.4 * stride`):**
   - `ws = 3` is not in `slots`; append `(ws=3, idx = active_slot_index + 1 = 2, now_ov)`.
   - `active_slot_index = 2`; `camera_y` retains its exact current `value` and `velocity` -> continuous $C^1$ acceleration toward `2 * stride` with zero pop!
3. **Mid-Flight Reversal (`1 -> 2`, then `2 -> 1` while `camera_y = 0.4 * stride`):**
   - `ws = 1` is **already in `slots`** at `idx = 0`!
   - Update `slots[0].in_overview = now_ov` and set `active_slot_index = 0`.
   - Target becomes `0.0`: the critically damped spring smoothly decelerates and reverses back to WS 1 with zero jump!
4. **Mid-Flight Re-Entry of Non-Adjacent Workspace (e.g., `1 -> 2 -> 3 -> 1`):**
   - If `ws = 1` is still in `slots` and currently on-screen (`|slot_offset_y| < stride`), retarget to its existing slot. If it already slid completely off-screen, relocate it adjacent (`active_slot_index - 1`) so it enters smoothly from above in one viewport height.
5. **Incoming Window Spawn Behavior (Crucial!):**
   - Windows belonging to the newly entered `new_ws` are **inserted snapped** (`AnimatedWindow::snapped(target)`) rather than `AnimatedWindow::spawn(target)`!
   - Why: `AnimatedWindow::spawn` starts at `scale = 0.94, opacity = 0.0` (meant for newly opened apps). During a workspace slide, incoming workspace windows must arrive at **full opacity and full target scale** as a cohesive rigid workspace plane.
   - Windows that were already tracked on an outgoing workspace keep their exact current `AnimatedWindow` pose and stop receiving new target updates (or settle smoothly in place while sliding off-screen).
6. **Output Resize Mid-Slide:**
   - If `output_size.height` changes while a slide is active, snap the transition to settled (`workspace_slide = None`) to avoid stale pixel strides.
7. **Reduced Motion (`!animations_enabled`):**
   - Pass `animations_enabled: bool` (from `SemanticTokens.motion.animations_enabled`) into `SpringReconciler` (via `SpringConfig` or `reconcile_with_options`). When `false`, skip creating `WorkspaceSlide` and snap immediately.
8. **Settling & Teardown:**
   - Step `camera_y.step(target_y, cfg.workspace_slide_omega, clamped_dt, cfg.position_epsilon, cfg.velocity_epsilon)`.
   - While animating, cull any slot where `|slot_offset_y| >= stride + 64.0` from rendering; if `slots.len() > 4`, prune furthest off-screen non-active slots.
   - When `camera_y` settles to rest (`still_going == false`), drop `workspace_slide = None` and prune all `self.windows` not belonging to `state.active_workspace()`.
   - When `workspace_slide` is `None`, `SpringReconciler` behaves identically to today with zero extra allocations or window iterations.

---

### 3.4 Overview Mode Parity ("Slide While Staying in Overview")

Let's verify every overview workspace-swap path:

1. **Switching Workspaces Inside Overview:**
   - Triggered by `Action::OverviewSwitchWorkspaceDelta(±1)` (`Up`/`Down`/`PageUp`/`PageDown`/`Ctrl+K`/`Ctrl+J`), `Action::SwitchWorkspace(n)` (bar click, `Mod+1..9`, `kylverctl workspace n`), `Action::FocusWorkspaceDelta(±1)`, `Action::FocusWorkspacePrevious`, or 3-finger vertical touchpad swipe.
   - `switch_workspace_internal` in `crates/kylver-core/src/lib.rs` already keeps `state.overview.active == true`, updates `state.overview.workspace = target_ws`, and runs `apply_layout` to compute overview poses for `target_ws` — while leaving `old_ws`'s windows untouched at their overview poses!
   - In `SpringReconciler`:
     - Outgoing `old_ws` slot has `in_overview = true`, keeping its overview card scale (`~0.52`), horizontal strip positions, and underneath label pills as it slides vertically off-screen.
     - Incoming `new_ws` slot has `in_overview = true`, with its cards snapped to their freshly computed overview poses (`scale ~ 0.52`, full opacity) as they slide in from below/above!
     - Because the overview card strip + label pill height is `~60%` of screen height centered vertically, a `stride = output_size.height` slide cleanly shows both workspaces' overview strips gliding vertically past each other mid-flight, and pushes the outgoing strip completely off-screen by `100%` settle!
2. **Stationary Overview Backdrop & HUD:**
   - The dark overview scrim (`render.rs` Step 5g) and the top-center overview filter HUD stay fixed while workspace strips glide across them — zero backdrop flash!
3. **Cancelling Overview Back to `origin_workspace` (`Esc` on WS 2 when opened from WS 1):**
   - `close_overview_internal(confirm: false)` sets `overview.active = false` and calls `switch_workspace_internal(origin_workspace = 1)`.
   - `SpringReconciler` records `old_ws = 2` with `in_overview = true` and `new_ws = 1` with `in_overview = false`.
   - WS 2's overview cards (with labels) slide smoothly downward off-screen while WS 1's normal full-scale desktop slides down into view from above!
4. **Switching to an Empty Workspace in Overview:**
   - Outgoing workspace's overview cards slide smoothly off-screen, leaving the overview backdrop scrim active on the empty target workspace (stays in overview so the user can keep pressing `Up`/`Down` to pass through empty workspaces).
   - Render a subtle centered empty-workspace indicator pill (`"Workspace N — Empty"`) via `kylver-ssd` / `DecorationSurfaceId::OverviewEmptyState` whenever `overview_active && all_items.is_empty()` so the user clearly sees they are still in overview on an empty workspace.
5. **Touchpad Gestures in Overview:**
   - In `crates/kylver-compositor/src/state.rs`:
     - Keep 3-finger horizontal swipe panning `OverviewPanCamera`.
     - Add axis-locked 3-finger vertical swipe in overview: when vertical movement dominates and exceeds a threshold (e.g., `|accum_dy| > 40.0` on swipe end), dispatch `Action::OverviewSwitchWorkspaceDelta(±1)` — triggering the same smooth vertical slide!
     - *(Future Phase)* The virtual strip's `camera_y` also supports direct 1:1 vertical gesture scrubbing (`snap` during `GestureSwipeUpdate`, spring release with `vy` velocity on `GestureSwipeEnd`) with minimal extra code.

---

### 3.5 Compositor Rendering, Decorations, Hit-Testing & XWayland Integration

1. **Unified Visible Window Query (`KylverState::render_windows_front_to_back`):**
   - Replace direct `state.core.windows_back_to_front()` calls in:
     - `crates/kylver-compositor/src/state.rs` (`update_window_decorations`)
     - `crates/kylver-compositor/src/backend/render.rs` (`sync_window_decorations` and `render_scene`)
   - With `state.reconciler.visible_windows(&state.core)` which yields `Vec<ReconciledWindow>` covering all on-screen slots (outgoing slots ordered behind the active slot, sorted by `(outgoing_rank, pose.z_index, id)`).
   - For each `ReconciledWindow`:
     - `pose` already has `pose.rect.y += slot_offset_y`.
     - Overview label pill rendering in `sync_window_decorations` and `render_scene` checks `entry.in_overview` (per-slot!) rather than only global `overview_active`, and positions `label_y = y + vis_h + OVERVIEW_LABEL_GAP` from the live sliding `pose` -> **0-frame lockstep motion**!
     - `tab_badge_cache` in `KylverState` already retains cached `"Tab N/M"` badges for inactive workspaces, so outgoing overview cards preserve their exact badges while sliding away.
     - `tab_indicator` renders when `!entry.in_overview` (normal mode), sliding in lockstep with normal-mode windows.
2. **Viewport Clipping Below Status Bar (`top_inset`):**
   - When `workspace_slide` is active and `top_inset > 0` and `!has_fullscreen`:
     - Intersect each sliding window's `clip_rect` (and its SSD decoration / label / tab indicator rects) with the workspace viewport `Rect(0, top_inset, out_w, out_h - top_inset)`.
     - This prevents sliding windows and drop shadows from bleeding behind a translucent or floating top bar.
   - Skip rendering completely off-screen windows (`vis_y + vis_h + label_margin < 0 || vis_y > out_h`).
3. **Hit-Testing Isolation:**
   - `SpringReconciler::window_at(px, py)` and `KylverState::overview_window_at(px, py)` and `tab_indicator_window_at(px, py)` **strictly ignore `outgoing == true` windows**.
   - Users can never accidentally click, focus, or close a window on a workspace that is sliding away; clicking an incoming window on the active workspace hits its exact live visual coordinates.
4. **Popups & XWayland Override-Redirect Windows:**
   - Suppress `xdg_popup` and X11 override-redirect rendering for outgoing workspace windows during a slide (or only render popups for `active_workspace` windows).
   - `sync_x11_geometries()` continues reading `core.window(id).desired_pose` (not the sliding visual pose) so XWayland never gets spammed with transient off-screen `ConfigureNotify` events.
5. **Dispatch Frame Timing:**
   - `KylverState::dispatch` calls `self.reconciler.reconcile(&self.core, 0.0)` right after reducing an action. When `SwitchWorkspace` / `OverviewSwitchWorkspaceDelta` fires, `reconcile(..., 0.0)` initializes `WorkspaceSlide` at `camera_y = 0.0` with `animating = true` and sets `needs_redraw = true`. On the very next VBlank, `tick_animations()` advances `dt` cleanly before `render_*_frame`.

---

## 4. Cross-Feature Interactions

| Scenario | Defined Behavior |
|---|---|
| **Switch workspace in overview while filter is active** | **Clears `filter_query`** on workspace switch so the incoming workspace slides in showing all of its windows (avoids unexpected empty slides when browsing workspaces). Outgoing workspace's filtered-out windows remain hidden as it slides off-screen. |
| **Filter yields 0 matches, then user presses `Down`** | Workspace slides down to WS `N+1` in overview, clears filter, and shows WS `N+1`'s windows cleanly. |
| **Cancel overview (`Esc`) with non-empty filter** | First `Esc` clears `filter_query` (cards fade/spring back in, stays in overview). Second `Esc` cancels overview and slides back to `origin_workspace` if different. |
| **Window closes on outgoing workspace mid-slide** | `SpringReconciler` checks `state.window(id)` each frame; destroyed windows are immediately pruned with no dangling textures or decoration leaks. |
| **Window moves to another workspace (`MoveFocusedToWorkspace`) + immediate switch** | Because every `WindowId` belongs strictly to its current `win.workspace`, the moved window renders only in the incoming workspace's slot (never duplicated in the outgoing slot). |
| **Filter active on layout with custom `compute_overview`** | `kylver-core` filters `all_items -> items` first, passes only `items` plus `top_hud_inset` to `compute_overview`, and applies filtered-out fade poses to `all_items \ items`. Plugin code remains completely filter-agnostic. |

---

## 5. Crate-by-Crate File Touchpoints

| Crate / Path | Changes |
|---|---|
| `crates/kylver-core/src/overview.rs` | Add `all_items`, `filter_query`, `MAX_OVERVIEW_FILTER_CHARS`, `OverviewWindow`, `OverviewLayoutInput`, snippet matcher & ranker (`filter_overview_items`), `top_hud_inset` support in `compute_overview_poses`. |
| `crates/kylver-core/src/lib.rs` | Add `Action::OverviewFilter*` / `OverviewSetFilter`; add `LayoutEngine::compute_overview`; enforce zero-reflow & filtering authority in `apply_layout`; fix `WindowRemoved` auto-close to check `all_items.is_empty()`; re-filter on `WindowMetadataChanged` & `WindowAdded`; reset filter on open/close/workspace switch. |
| `crates/kylver-core/src/spring.rs` | Add `SpringConfig::{workspace_slide_omega, workspace_slide_gap}`; implement `WorkspaceSlide` virtual transition strip, `TransitionSlot`, `ReconciledWindow`, `SpringReconciler::visible_windows`, incoming-slot snap spawn, active-only hit-testing, reduced-motion snap. |
| `crates/kylver-tokens/src/tokens.rs` & `data/themes/default.toml` | Add `MotionTokens::workspace_slide_gap` (`#[serde(default)]`, default `24.0`, clamped `0.0..=256.0` in `normalized()`), synced into `SpringConfig` on startup and theme hot-reload. |
| `crates/kylver-luau/src/layout.rs` | Wire optional `module.compute_overview(state, overview_ctx)` with budget enforcement & sanitization into `LuauLayoutPlugin` and `LayoutPluginRegistry`. |
| `types/kylver-layout.d.luau` | Add `OverviewWindow`, `OverviewContext`, `OverviewResult`, and optional `compute_overview` method on `LayoutPlugin<S>`. |
| `crates/kylver-ssd/src/overview_filter.rs` (new) + `lib.rs` | Add `OverviewFilterBarSpec`, `OverviewEmptyStateSpec`, Rune compiler & cache sharing `SsdEngine`'s `KylverLook` and glyph `Atlas`. |
| `crates/kylver-gpu/src/decoration_host.rs` | Add `DecorationSurfaceId::OverviewFilterBar` & `OverviewEmptyState` render methods reusing `LocalAtlasSync` and bucketed targets. |
| `crates/kylver-protocol/src/ipc.rs` | Add `filter_query` & `total_window_count` to `OverviewSnapshot`; add `OverviewAction::SetFilter`. |
| `crates/kylver-compositor/src/state.rs` | Update `handle_key_event` & `overview_key_outcome` for XKB UTF-8 type-to-filter, two-stage `Esc`, `Ctrl+HJKL`, `Mod+W`/`Delete` close; add 3-finger vertical swipe in overview; update `update_window_decorations` to iterate `reconciler.visible_windows`; keep `overview_window_at` active-workspace-only; wire `motion.animations_enabled`. |
| `crates/kylver-compositor/src/backend/render.rs` | Iterate `reconciler.visible_windows` in `sync_window_decorations` & `render_scene`; respect per-slot `in_overview`; cull `opacity <= 0.01` & off-screen windows; clip sliding workspaces below `top_inset`; sync & composite `OverviewFilterBar` / `OverviewEmptyState` pills. |
| `crates/kylver-compositor/src/ipc.rs` & `crates/kylverctl/src/{cli,format}.rs` | Handle `OverviewAction::SetFilter`, populate new `OverviewSnapshot` fields, add `kylverctl overview filter <QUERY>`. |

---

## 6. Implementation Phases & Verification Plan

The two features are cleanly decoupled and can be implemented sequentially or in parallel waves:

1. **Phase 1 — Core Overview Filtering & Display Contract (`kylver-core`, `kylver-luau`, `types/`)**
   - `OverviewState` filtering, `Action::OverviewFilter*`, `LayoutEngine::compute_overview` + Luau bridge, zero-reflow guard, `all_items` auto-close fix.
2. **Phase 2 — Overview Filter Input, Rune HUD & IPC (`kylver-ssd`, `kylver-gpu`, `kylver-protocol`, `kylver-compositor`, `kylverctl`)**
   - XKB UTF-8 typing in overview, updated overview keymap, `OverviewFilterBar` + `OverviewEmptyState` Rune surfaces, `kylverctl overview filter`.
3. **Phase 3 — Vertical Workspace Slide Spring & Multi-Slot Rendering (`kylver-core::spring`, `kylver-compositor`)**
   - `WorkspaceSlide` virtual transition strip in `SpringReconciler`, `visible_windows` API, `render.rs` + `sync_window_decorations` integration, `top_inset` clipping, overview workspace slide parity, 3-finger vertical swipe in overview.

### Verification Plan

- **Pure Unit Tests (`kylver-core`):**
  - Multi-token case-insensitive snippet matching against `title`, `app_id`, and delimiter-normalized `app_id`.
  - Selection stability when current selection remains matched; best-match fallback when filtered out; empty-match handling (`Return` no-op, `WindowRemoved` does not auto-close while `all_items` is non-empty).
  - Zero `Effect::ConfigureWindow` emitted during filter typing, clearing, or workspace slides.
  - `LayoutEngine::compute_overview` receives only filtered items; malicious/buggy plugin returning wrong dimensions or filtered-out IDs is sanitized/rejected.
  - `WorkspaceSlide` direction (`1 -> 2` moves `-Y`, `2 -> 1` moves `+Y`), single-stride jump (`1 -> 5`), mid-flight continuation (`1 -> 2 -> 3` velocity continuity), mid-flight reversal (`1 -> 2 -> 1` monotonic turnaround), overview-to-overview slide (`in_overview = true` on both slots), cancel-across-workspaces (`Esc` from WS 2 -> WS 1 has mixed `in_overview`), reduced-motion snap, and outgoing windows excluded from `window_at`.
- **Luau & SSD Unit Tests (`kylver-luau`, `kylver-ssd`):**
  - Mock Luau plugin exporting `compute_overview` runs within sandbox budget and returns custom grid poses.
  - `OverviewFilterBar` compiles cleanly with cache hits on identical query/counts and invalidates on theme revision bump.
- **Headless Compositor Integration Tests (`kylver-compositor`):**
  - End-to-end XKB typing in overview (`handle_key_event`), two-stage `Escape`, `BackSpace`, `Return` confirm focusing matched window.
  - `SwitchWorkspace` & `OverviewSwitchWorkspaceDelta` step through `tick_animations()` verifying simultaneous outgoing + incoming `visible_windows` vertical positions from `t = 0` to settled idle.
  - IPC `kylverctl overview filter` round-trip and `OverviewSnapshot` serialization.

---

## 7. Locked UX & Configuration Decisions

1. **Workspace switch while filtered in overview:** Clears `filter_query` so the incoming workspace slides in unfiltered.
2. **Empty workspace in overview:** Overview stays active and displays a centered `"Workspace N — Empty"` indicator pill so `Up`/`Down` can pass cleanly through empty workspaces.
3. **Unmodified `Space` when filter query is empty:** Ignored (swallowed) so leading whitespace cannot accidentally exit overview; `Space` appends `' '` once the query is non-empty, and `Return`/`KP_Enter` confirms.
4. **Inter-workspace slide gap:** Exposed as a live-reloadable `[motion]` config option (`motion.workspace_slide_gap`, default `24.0` px, `0.0..=256.0`), wired into `SpringConfig::workspace_slide_gap` (`stride = output_size.height + workspace_slide_gap`).
