# Architecture: Multi-Monitor Identity, Contiguous Topology & Hotplug

- **Status:** Proposed (Design Finalized)
- **Scope:** `kylver-tokens`, `kylver-core`, `kylver-protocol`, `kylver-luau`, `kylver-compositor`, `kylver-shell-core`, `kylver-shell-ui`, `kylver-settings`, `kylverctl`
- **Related:** [Workspace Architecture](../architecture/workspace.md), [Compositor & Rendering](../architecture/compositor-and-rendering.md#6-global-overview-modo--window-stash-mods), [Shell & Protocols](../architecture/shell-and-protocols.md#5-standalone-settings-app-kylver-settings), [Window Rules & Transparency](./window-rules-and-transparency.md), [#292](https://github.com/wmfeht/kylver-de/issues/292), [#294](https://github.com/wmfeht/kylver-de/issues/294), [#303](https://github.com/wmfeht/kylver-de/issues/303)

---

## 1. Summary & Motivation

Multi-monitor configuration in `kylver-de` currently splits monitor matching across three separate serial/connector matchers:

- `crates/kylver-compositor/src/monitors.rs` (`SavedMonitorConfig` with `name` + optional `serial`),
- `crates/kylver-compositor/src/hdr_store/mod.rs` (HDR output matching), and
- `crates/kylver-core/src/hdr/matcher.rs` (`output_scope_matches`).

That duplication breaks down under docks, DisplayPort MST re-enumeration, identical serial-less displays, clamshell lid transitions, KVM EDID swaps, and transient DPMS/HPD glitches—and blocks multi-monitor features that need one unambiguous contract for physical vs. logical outputs (`#292` per-monitor workspaces and `#294` per-monitor/spanned wallpapers).

This document defines a single Layer-0 foundation for **monitor identity**, **physical vs. logical binding**, **contiguous topology compaction**, **saved multi-monitor setups**, and **hotplug lifecycle**.

### Design Goals

1. **One Shared Identity Model (KWin Plasma 6 Cascade):** Replace all three ad-hoc matchers with a single uniqueness-gated identity cascade and `MonitorSelector` in Layer 0 (`kylver-tokens` / `kylver-core`), shared by `monitors.toml`, `hdr.toml`, `wallpapers.toml`, `layouts.toml`, and `rules/*.toml`.
2. **Explicit Physical vs. Logical Binding:** Separate hardware output properties (applied even on mirrored panels) from desktop-space properties (applied only on independent logical outputs).
3. **Always-Contiguous Desktop Topology:** Guarantee zero overlaps, a single positive-length edge-connected component (no floating islands or 0-px corner traps), and `(0, 0)` origin normalization via one pure compactor shared by `kylver-compositor` and `kylver-settings`.
4. **Non-Destructive Hotplug & Saved Setups:** Match KWin/Mutter `[[setups]]` keyed by `(connected MonitorKey set, lid_closed)`. Auto-compacted fallback layouts are derived on the fly and **never** overwrite saved arrangements.
5. **Predictable Workspace Migration (Model A):** Merge unplugged monitor windows into the surviving monitor at the same workspace number with a return-home bookmark that clears automatically if the user moves or re-lays-out the window.

### Non-Goals

- **Backwards-compatibility shims on internal IPC snapshots:** `kylver-de` currently has a userbase of one; clean canonical schemas (`OutputSummary.workspaces`, etc.) are preferred over duplicated focus-mirrored compatibility fields.
- **Per-monitor ICC color profile loading (`#303`):** Parked as a maybe; `[[monitors]]` simply leaves clean room for an optional `icc_profile` field if revisited later.
- **Allowing disconnected floating monitor islands:** Disconnected logical monitor rectangles are explicitly forbidden.

---

## 2. Monitor Identity Cascade (KWin Plasma 6 Model)

Monitor identity lives in **Layer 0** (`kylver-tokens` / `kylver-core`) and follows KWin Plasma 6's uniqueness-gated cascade, evaluated against the **set of all currently connected outputs** whenever outputs are added, removed, or swap EDID in place.

### 2.1 Four-Tier Uniqueness-Gated Cascade

For each connected physical output, select the highest tier whose value is present **and unique among all currently connected outputs**:

1. **`edid_identifier`** — tuple `(pnp_id, product_code, serial, manufacture_week, manufacture_year)` parsed from the EDID base block (`product_code` from bytes `10..12`, `manufacture_week` from byte `16`, `manufacture_year` from byte `17`, plus existing `pnp_id` and serial string).
2. **`edid_hash`** — deterministic hash of the raw EDID bytes, disambiguating monitors with missing or generic serial strings when firmware/timing blocks differ.
3. **`mst_path`** — DRM connector `"PATH"` property (DisplayPort MST topology path), disambiguating identical displays connected to different dock ports.
4. **`connector_name`** — fallback (e.g., `"eDP-1"`, `"DP-1"`, `"headless-1"`), handling internal panels, truly indistinguishable serial-less monitors, and nested/headless virtual outputs.

### 2.2 Empty-EDID DPMS / HPD Glitch Guard

Monitors frequently report an empty or unreadable EDID blob transiently during DPMS-off, resume, or flaky DisplayPort HPD events.

- **Guard rule:** Never mint a new saved entry or overwrite an existing saved `monitors.toml` / `[[setups]]` entry when DRM reports an empty or unreadable EDID on a connector whose previous identity carried valid EDID metadata. Retain the last known identity until valid EDID bytes return or the connector transitions cleanly to disconnected.

### 2.3 Canonical Layer-0 Types & Parser Extensions

Define shared types in `kylver-tokens` (serialization) and `kylver-core` (matching/resolution):

- **`MonitorIdentity`:** Normalized hardware fingerprint collected by the backend (`pnp_id`, `product_code`, `serial`, `manufacture_week`, `manufacture_year`, `edid_hash`, `mst_path`, `connector_name`, `edid_valid`).
- **`MonitorKey`:** Resolved stable identifier produced by the 4-tier cascade for the current connected set (used as the runtime key for `[[setups]]` and Model A return-home bookmarks).
- **`MonitorSelector`:** Shared TOML selector embedded across `monitors.toml`, `hdr.toml`, `wallpapers.toml`, `layouts.toml`, and `rules/*.toml` matching against `MonitorIdentity` via the same cascade order (with optional `id` referencing a `[[monitors]]` entry).

Backend collection extensions required in `kylver-compositor`:

- Extend `crates/kylver-compositor/src/edid.rs` to parse `product_code` (`bytes[10..12]`), `manufacture_week` (`bytes[16]`), `manufacture_year` (`bytes[17]`), and compute raw `edid_hash`.
- Read the DRM connector `"PATH"` property in the DRM connector collector for `mst_path`.

---

## 3. Physical vs. Logical Output Binding Contract

Every subsystem binds strictly to one of three scopes: **Physical**, **Logical**, or **Topology**.

```mermaid
flowchart TB
    subgraph Physical["Physical Output Scope (DrmOutputSlot / MonitorIdentity)"]
        P1["Mode & Refresh Rate"]
        P2["Scale & Transform"]
        P3["VRR, Tearing & HDR"]
        P4["DDC Brightness & Night Light CTM"]
        P5["Future Optional ICC Profile (#303)"]
    end

    subgraph Topology["Topology Scope (Connected MonitorKey Set, lid_closed)"]
        T1["Logical Position (x, y)"]
        T2["enabled Flag"]
        T3["mirror_of (by Monitor ID)"]
        T4["Wallpaper Span Bounding Box"]
    end

    subgraph Logical["Logical Output Scope (enabled && mirror_of.is_none())"]
        L1["wl_output Global"]
        L2["Pointer Coordinate Space"]
        L3["Shell Bars & Panels"]
        L4["Workspaces & Layouts (#292)"]
        L5["Per-Monitor Wallpaper (#294)"]
    end

    Physical --> Topology
    Topology -->|"is_independent()"| Logical
```

| Scope | Key / Gate | Owned State | Mirror Behavior |
| --- | --- | --- | --- |
| **Physical** | `DrmOutputSlot` / `MonitorIdentity` | Resolution, refresh rate, fractional scale (`scale_120`), transform, VRR, tearing, HDR, DDC brightness, Night Light CTM/shader, future optional ICC (`#303`). | Continues applying independently to mirrored physical outputs (e.g., an external projector mirroring `eDP-1` keeps its own mode, scale, and color settings). |
| **Logical** | `is_independent()` (`enabled && mirror_of.is_none()`) | `wl_output` global, pointer coordinate space, shell bars, per-monitor workspaces & layouts (`#292`), per-monitor wallpaper (`#294`). | Mirrored outputs do **not** expose independent workspaces, bars, or wallpapers; they inherit their source logical output's content and slice. |
| **Topology** | `(BTreeSet<MonitorKey>, lid_closed)` | Logical `(x, y)` coordinates, `enabled`, `mirror_of` (referencing target monitor `id`, never raw connector name), and `span` wallpaper bounding box. | Topology determines which physical outputs are independent vs. mirrored for the current hardware + lid combination. |

---

## 4. Contiguous Topology & Saved Setups (`[[setups]]`)

### 4.1 Layout Invariants

Every active logical desktop layout (`enabled && mirror_of.is_none()`) must satisfy all three invariants:

1. **Zero overlaps:** No two independent logical output rectangles share positive interior area.
2. **Single edge-connected component:** All independent logical outputs form one connected graph where adjacency requires a **positive-length shared edge segment** (no floating islands and no 0-px corner-only traps where the pointer cannot cross).
3. **`(0, 0)` origin normalization:** Translate the entire layout so `min_x == 0` and `min_y == 0` across all independent outputs.

### 4.2 Shared Pure Layer-0 Compactor

A single pure compactor function in `kylver-core` enforces the invariants above and is shared by both:

- `kylver-compositor` (on hotplug, clamshell transitions, mode/scale/transform changes, and setup load), and
- `kylver-settings` (`crates/kylver-settings/src/controls/snapping.rs` and `monitor_arrangement_canvas` drag preview/validation).

The compactor combines:

- **Resize reflow** (updating relative positions cleanly when an output changes mode, scale, or rotation, building on PR [#293](https://github.com/wmfeht/kylver-de/pull/293)), and
- **Rigid connected-component snapping toward the anchor output** (pulling detached components together across gaps left by a removed monitor while preserving the remaining monitors' relative alignment whenever possible).

### 4.3 Saved `[[setups]]` & Ephemeral Compaction Rule

`~/.config/kylver/monitors.toml` adopts KWin/Mutter-style topology setups:

```toml
[[monitors]]
id = "dell-u2723qe-a1b2"
pnp_id = "DEL"
product_code = 0x41B5
serial = "ABC12345"
manufacture_week = 12
manufacture_year = 2024
width = 3840
height = 2160
refresh_mhz = 60000
scale_120 = 180
transform = 0
vrr = "off"
tearing = "off"
hdr = false

[[monitors]]
id = "internal-edp"
connector_name = "eDP-1"
width = 2560
height = 1600
refresh_mhz = 165000
scale_120 = 180

[[setups]]
lid_closed = false
members = ["internal-edp", "dell-u2723qe-a1b2"]

[[setups.outputs]]
id = "internal-edp"
x = 0
y = 200
enabled = true

[[setups.outputs]]
id = "dell-u2723qe-a1b2"
x = 1707
y = 0
enabled = true

[[setups]]
lid_closed = true
members = ["dell-u2723qe-a1b2"]

[[setups.outputs]]
id = "dell-u2723qe-a1b2"
x = 0
y = 0
enabled = true
```

*(Note: `mirror_of` inside `[[setups.outputs]]` references another entry's `id`, never a raw DRM connector name.)*

**Ephemeral compaction rule:** When a monitor unplugs or no exact `[[setups]]` match exists, the auto-compacted layout produced by the Layer-0 compactor is **derived on the fly and NEVER persisted**. `[[setups]]` is written **only** when the user explicitly edits arrangement, enablement, or mirroring (and confirms the 15-second revert guard in `kylver-settings`). Transient disconnects or DP link drops therefore never clobber saved multi-monitor layouts, and reconnecting restores exact relative positioning.

---

## 5. Hotplug, Clamshell, KVM & Zero-Output Lifecycle

### 5.1 Workspaces on Unplug & Reconnect (Model A)

When independent monitor `B` disconnects (or is logically disabled) while surviving independent monitor `A` remains:

1. **Same-number merge:** Every window on `(B, k)` moves to `(A, k)` — merging into the matching workspace number `k` on `A` rather than inventing overflow workspace numbers.
2. **Return-home bookmark:** Each migrated window records a bookmark:
   ```rust
   struct ReturnHomeBookmark {
       monitor: MonitorKey,
       workspace_index: u32,
       rel_floating_rect: Option<NormalizedRect>,
   }
   ```
3. **Bookmark invalidation:** If the user moves the window to a different workspace or changes its layout/floating state while `B` is disconnected, **wipe the bookmark** so the window permanently stays where the user placed it.
4. **Reconnect restoration:** When `B` reconnects, any window still carrying a matching bookmark for `MonitorKey(B)` returns to `(B, workspace_index)` (restoring its relative floating rect if floating). In Linked switching mode (`#292`), `B` immediately displays its currently linked workspace index after restoring bookmarked windows.

### 5.2 Clamshell Mode

Closing the laptop lid while at least one external monitor is connected **logically disables** the internal panel (`eDP-1`) instead of relying solely on DPMS blanking (`crates/kylver-compositor/src/backend/drm/dpms_lid.rs`).

- The compositor switches to the matching `lid_closed = true` setup (or derives an ephemeral compacted layout without `eDP-1`).
- Workspaces migrate via Model A; pointer space, shell bars, and the `span` wallpaper bounding box exclude `eDP-1`.
- Opening the lid switches back to the `lid_closed = false` setup, restoring `eDP-1`'s position and returning still-bookmarked windows.

### 5.3 In-Place KVM EDID Swaps

If an already-connected DRM connector emits a hotplug/change event whose parsed `MonitorIdentity` differs from its previous identity (e.g., a KVM switch swapped the monitor on `DP-1`), treat it as a logical identity change: re-run the 4-tier cascade, re-resolve physical settings (`monitors.toml`), HDR (`hdr.toml`), wallpaper (`wallpapers.toml`), and per-monitor layout overrides (`layouts.toml`).

### 5.4 Zero-Output Limbo

When the last active output disappears (dock unplug, DP sleep drop, or VT suspend glitch), `kylver-core` enters an explicit **zero-output limbo** state rather than collapsing or destroying window workspace ownership. Windows retain their `(MonitorKey, workspace_index)` assignments and Model A bookmarks, and reattach cleanly as soon as any output comes back online.

---

## 6. Cross-Domain Configuration Ownership

Rather than cramming every desktop domain into `monitors.toml`, each domain keeps its own file while embedding the shared Layer-0 `MonitorSelector`.

| File | Owner | Keying | Contents |
| --- | --- | --- | --- |
| `~/.config/kylver/monitors.toml` | `kylver-tokens` / `kylver-compositor` | `[[monitors]]` (`MonitorSelector`) + `[[setups]]` (`members`, `lid_closed`) | Physical display settings (mode, refresh, scale, transform, VRR, tearing, HDR, future optional `icc_profile`) and topology setups (`x`, `y`, `enabled`, `mirror_of`). |
| `~/.config/kylver/hdr.toml` | `kylver-tokens` / `kylver-compositor` | Global `[defaults]`, `[capture]`, `[[outputs]]` (`MonitorSelector`) | Global HDR defaults, capture settings, and per-monitor HDR calibration/profile overrides. (Per-window HDR rules move into `rules/*.toml`.) |
| `~/.local/state/kylver/wallpapers.toml` | `kylver-tokens` / `kylver-compositor` | `[themes.<slug>]` (per theme) with `outputs` (`MonitorSelector`) | Per-theme wallpaper mode (`"same" \| "per-monitor" \| "span"`), `span` image/fit, and per-monitor image/fit entries. Unconfigured monitors in `per-monitor` mode fall back to the theme wallpaper. |
| `~/.config/kylver/layouts.toml` | `kylver-luau` / `kylver-compositor` | Global `[workspaces]` + `[[outputs]]` (`MonitorSelector`) | Global per-workspace layout defaults plus per-monitor workspace layout overrides. |
| `~/.config/kylver/shell.toml` | `kylver-services` / `kylver-shell` | Global | Single global `workspace_count` (`1..=10`, default `5`) and `workspace_switching = "independent" \| "linked"` (default `"independent"`). |

### Compact Schema Sketches

**`~/.local/state/kylver/wallpapers.toml` (`#294`, per-theme):**

```toml
[themes.everforest]
mode = "per-monitor" # "same" | "per-monitor" | "span"
path = "/usr/share/kylver/wallpapers/everforest/forest.png"
fit = "cover"

[themes.everforest.span]
path = "/home/user/Pictures/Wallpapers/ultrawide-mist.png"
fit = "cover"

[[themes.everforest.outputs]]
monitor = "dell-u2723qe-a1b2"
path = "/home/user/Pictures/Wallpapers/4k-ridge.png"
fit = "cover"
```

**`~/.config/kylver/layouts.toml` (`#292`):**

```toml
[workspaces]
1 = "master"
2 = "dwindle"

[[outputs]]
monitor = "dell-u2723qe-a1b2"
[outputs.workspaces]
1 = "scroll"
```

---

## 7. Downstream Feature Contracts

### 7.1 Per-Monitor Workspaces ([`#292`](https://github.com/wmfeht/kylver-de/issues/292))

- **Core state:** Key workspaces by `(OutputId, index: 1..=n)` with per-output `(active_workspace, prev_workspace)` and per-`(OutputId, index)` layout IDs. Replace the global `output_displaying_workspace` pool in `crates/kylver-core/src/reducer/workspace.rs`.
- **Single global `workspace_count`:** Stored in `shell.toml` (`1..=10`, default `5`) and applied to every independent monitor so Linked mode remains 1:1 with no mismatched counts. Dynamic overflow slots still appear when a window occupies `k > workspace_count`.
- **Switching modes (`shell.toml` `workspace_switching`, default `"independent"`):**
  - *Independent:* `Mod+1..0`, wheel scroll, `prev_workspace`, and bar pill clicks act only on the focused (or clicked bar's) monitor.
  - *Linked:* Those same triggers switch **all** independent monitors to index `k` simultaneously. Enabling Linked mode snaps all monitors to the focused monitor's active index.
  - *Layout cycling:* Remains **per-monitor in both modes** (clicking the active pill on bar `X` cycles bar `X`'s workspace layout).
- **Window movement:** `MoveFocusedToWorkspace(k)` targets `(focused_output, k)`; `MoveWindowToOutput(target)` targets `(target, target.active_workspace)`. Both wipe any Model A return-home bookmark.
- **IPC, snapshot & bars (no backwards-compatibility shims):** Add `workspaces: Vec<WorkspaceSnapshot>`, `active_workspace`, and `active_layout` onto `OutputSummary` as the single source of truth, plus `workspace_switching` onto `CompositorSnapshot`. Add optional `output: Option<String>` to workspace/layout `ControlRequest` variants and `--output <name>` to `kylverctl`. Update both `extensions/kylver.workspaces/init.luau` and `build_workspace_slots` (`crates/kylver-shell-ui/src/bar/status_bar/workspaces.rs`) to render each bar's own output slice.
- **Overview (`Mod+O`):** Keep sections grouped by **workspace number** (`WORKSPACE 1`, `WORKSPACE 2`, …, `STASH`) — not grouped by monitor — placing the **current (focused) monitor's windows at the top/front of each workspace group**, followed by other monitors with per-card monitor badges (`WS k · <output>`). See [Global Overview & Window Stash](../architecture/compositor-and-rendering.md#6-global-overview-modo--window-stash-mods).

### 7.2 Multi-Monitor Wallpaper ([`#294`](https://github.com/wmfeht/kylver-de/issues/294))

- **Modes (`same` / `per-monitor` / `span`) stored per theme** in `~/.local/state/kylver/wallpapers.toml`: switching themes swaps every monitor to that theme's saved setup and switching back restores it. In `per-monitor` mode, outputs without an explicit entry fall back to the theme default wallpaper; clearing an output reverts it to fallback.
- **Crop-first `span` pipeline (fits PR [#293](https://github.com/wmfeht/kylver-de/pull/293)'s `OutputWallpapers`):** Compute each independent output's normalized crop rectangle inside the desktop logical bounding box (incorporating `span.fit`). Decode the source image **once** per span update into a shared `Arc<RgbaImage>` across output workers, crop each output's sub-region, and resample directly to that output's physical `(phys_w, phys_h)`. This avoids blowing past `WallpaperRenderer`'s `MAX_OUTPUT_EDGE = 7680` / `MAX_WALLPAPER_ALLOC_BYTES = 256 MiB` limits on triple-4K setups and avoids allocating wasted memory for L-shaped gaps. Debounce re-cropping (~150 ms) during interactive monitor dragging; a single connected output degenerates cleanly to normal rendering.
- **Lock screen parity:** Extend `session_lock` (`crates/kylver-shell-core/src/session_lock/render.rs`) to accept each output's resolved wallpaper path, fit, and optional normalized span crop rectangle while keeping its existing downscale caps for blurred/unblurred lock backdrops.
- **CLI / IPC / Picker UX:** Extend `WallpaperCommand` with optional `output` and `mode` (`kylverctl wallpaper set <path> [--output <name>|all] [--mode same|per-monitor|span] [--fit ...]`, `clear [--output <name>]`, `next|prev [--output <name>]`, `mode <...>`). Omitting `--output` targets globally in `same`/`span`, or the focused output in `per-monitor`. Add a mode switch and target-monitor selector (defaulting to the monitor where the picker opened) to the Wallpaper Picker and Settings Appearance page.

### 7.3 Per-Monitor ICC Profiles ([`#303`](https://github.com/wmfeht/kylver-de/issues/303))

- **Status:** Parked as a maybe; no pipeline changes scheduled. `[[monitors]]` in `monitors.toml` accommodates an optional `icc_profile` field cleanly if revisited later.

---

## 8. Layering & Verification Strategy

- **Layer 0 purity (`unsafe_code = "deny"`):** `MonitorIdentity`, `MonitorKey`, `MonitorSelector`, `monitors.toml` schema, `wallpapers.toml` schema, the 4-tier cascade, the contiguous layout compactor, and Model A return-home bookmark state live strictly in `kylver-tokens` and `kylver-core` with zero Smithay, DRM, or GPU dependencies.
- **Headless unit & Tear model tests:**
  1. Identity cascade uniqueness fallback (unique EDID → identical serial-less EDIDs differentiated by `edid_hash` → identical EDIDs differentiated by `mst_path` → `connector_name` fallback).
  2. Empty-EDID DPMS/HPD glitch guard preserving saved entries.
  3. Compactor invariants across random drags, removals, rotations, and scale changes: zero overlap, single positive-length edge-connected component, `(0, 0)` origin normalization, and non-persistence of ephemeral fallback layouts.
  4. Model A disconnect/reconnect lifecycle: same-number merge, bookmark preservation across reconnect, bookmark invalidation on workspace move or layout/floating toggle, and Linked-mode index display on reconnect.
  5. Clamshell lid-close logical disable/restore, KVM in-place EDID swap re-resolution, and zero-output limbo window survival.
