# Architecture: Unified Window Rules (`rules/*.toml`), Dialog Floating & Window Transparency

- **Status:** Proposed (Design Finalized)
- **Scope:** `kylver-tokens`, `kylver-core`, `kylver-protocol`, `kylver-gpu`, `kylver-compositor`, `kylver-services`, `kylver-settings`, `kylverctl`, `xtask`, `rules/`
- **Related:** [Workspace Architecture](../architecture/workspace.md), [Shell & Protocols](../architecture/shell-and-protocols.md#5-standalone-settings-app-kylver-settings), [Theming & Plugins](../architecture/theming-and-plugins.md#4-external-theme--settings-sync-kylver-sync), [Multi-Monitor Identity & Topology](./multi-monitor-identity-and-topology.md), [#301](https://github.com/wmfeht/kylver-de/issues/301), [#279](https://github.com/wmfeht/kylver-de/issues/279), [#280](https://github.com/wmfeht/kylver-de/issues/280)

---

## 1. Summary & Motivation

Window-level overrides in `kylver-de` currently live in domain-specific silos (such as `[[window_rules]]` inside `hdr.toml`), while external system dialogs (`#279`), screenshot annotators (`#280`), and per-window transparency/blur (`#301`) each need consistent matching, floating/centering placement, and live reload.

This document establishes one unified, composable **`rules/*.toml`** directory (one TOML file per rule) alongside finalized designs for:

- **Explicit opt-in window transparency and two-tier safe `wgpu`/WGSL blur (`#301`),**
- **Protocol-first auto-floating for external/portal dialogs (`#279`),** and
- **Omarchy-style screenshot annotation workflow with Satty (`#280`).**

### Design Goals

1. **One Rule, One File:** Each rule lives in its own `.toml` file under `rules/`, composable across `[match]`, `[placement]`, `[transparency]`, and `[hdr]` sections with zero monolithic array rewrites.
2. **Independent Per-Domain Resolution:** Reuse the existing 6-tier `MatchPattern` specificity matcher (`crates/kylver-core/src/hdr/matcher.rs`) independently per section so a bundled floating rule never shadows a user's transparency or HDR rule for the same window.
3. **Explicit Opt-In Transparency:** Never apply compositor opacity or backdrop blur to arbitrary client windows unless an explicit `[transparency]` rule matches that window.
4. **Zero Double-Transparency & Zero Scanout Regression:** Detect natively translucent surfaces across three layers, keep fullscreen windows exempt by default, and keep all blur inside safe `wgpu`/WGSL decoupled from Rune's upstream Vulkan migration (`#271`).
5. **Protocol-First Dialog Floating:** Prefer Wayland dialog/parent protocols over brittle `app_id` lists, backed by bundled default rules for clients that omit protocol hints.

### Non-Goals

- Global compositor opacity forced onto unruled client windows.
- Coupling `#301` window blur to Rune's direct Vulkan backend migration (`#271`, upstream-gated on `anomalyco/rune`).
- Building a custom built-in screenshot annotation editor (`#280` delegates to Satty or a user-configured command template).

---

## 2. Layered `rules/*.toml` Directory & Composable Schema

### 2.1 Discovery Layers & Live Reload

Rules use the same layered override convention as `themes/`, `layouts/`, `decorations/`, `workflows/`, `extensions/`, and `sync/`:

1. **System defaults (immutable):** `/usr/share/kylver/rules/*.toml` (staged from top-level repo `rules/` by `xtask`).
2. **User overrides:** `~/.config/kylver/rules/*.toml` (`$XDG_CONFIG_HOME/kylver/rules/`).

A user file with the **same filename** overrides the bundled system rule (setting `enabled = false` disables a bundled rule without touching `/usr/share/kylver/`). Live hot-reload uses non-recursive `notify` directory watching, reusing the `ThemeWatcher` pattern in `crates/kylver-compositor/src/theme_watch.rs`.

### 2.2 Single-File Composable Rule Schema

```toml
# ~/.config/kylver/rules/foot-glass.toml
[rule]
id = "foot-glass"          # defaults to filename stem when omitted
label = "Foot Terminal"
enabled = true             # defaults to true
priority = 0               # integer tie-breaker (default 0)

[match]
app_id = { mode = "exact", value = "foot" }
# Optional:
# title = { mode = "glob", value = "*nvim*" }
# output = "dell-u2723qe-a1b2"   # shared Layer-0 MonitorSelector
# dialog = true
# modal = true

[placement]
floating = false
centered = false
# workspace = 2
# output = "dell-u2723qe-a1b2"
# initial_size = [960, 720]

[transparency]
mode = "compositor"        # "compositor" | "native"
opacity = 0.88             # active opacity in (0.0, 1.0]
unfocused_multiplier = 0.92
blur = true
fullscreen_exempt = true   # default true (preserves Direct Scanout / VRR / async flip)

[hdr]
# Sparse SdrToHdrPatch and HdrContentPatch tables superseding hdr.toml [[window_rules]]
# [hdr.sdr]
# [hdr.hdr]
```

Existing `hdr.toml` `[[window_rules]]` entries migrate cleanly (or serve as a one-time import fallback) into `[hdr]` sections under `~/.config/kylver/rules/`.

```mermaid
flowchart LR
    Sys["/usr/share/kylver/rules/*.toml\n(bundled defaults via xtask)"] --> Merge["Layered Rule Store\n(kylver-tokens)"]
    Usr["~/.config/kylver/rules/*.toml\n(user overrides & custom rules)"] --> Merge
    Watch["Non-recursive notify watch\n(ThemeWatcher pattern)"] --> Merge
    Merge --> Match["6-Tier Domain Matcher\n(kylver-core)"]
    Match --> P["[placement] -> Window placement"]
    Match --> T["[transparency] -> Opacity & 2-tier blur"]
    Match --> H["[hdr] -> SDR/HDR tone-mapping patch"]
```

---

## 3. Independent Per-Domain Resolution & Precedence

Rule matching generalizes the existing Unicode-aware, non-recursive `MatchPattern` matcher in `crates/kylver-core/src/hdr/matcher.rs`:

| Tier | `app_id` | `title` |
| --- | --- | --- |
| `6` | Exact | Exact |
| `5` | Exact | Glob |
| `4` | Exact | *(omitted)* |
| `3` | Glob | Exact |
| `2` | Glob | Glob |
| `1` | Glob | *(omitted)* |

For every enabled matching rule, rank order is the tuple:

```text
(tier DESC, output_scoped DESC, priority DESC, filename DESC)
```

where `output_scoped` is `true` when `[match].output` matched via the shared Layer-0 `MonitorSelector` from [Multi-Monitor Identity & Topology](./multi-monitor-identity-and-topology.md).

**Independent per-domain resolution:** The compositor resolves **`placement`**, **`transparency`**, and **`hdr`** independently across enabled matching rules that define each section. For example, a bundled `/usr/share/kylver/rules/satty.toml` defining only `[placement]` never shadows a user rule defining `[transparency]` or `[hdr]` for Satty.

---

## 4. Feature-Organized Settings UI & Single-File Lifecycle

Settings pages stay organized by user task rather than forcing one giant raw rules table:

- **Appearance → Transparency:** edits `[transparency]` sections.
- **Displays & Color → HDR Rules:** edits `[hdr]` sections.
- **Workspace / Placement Rules:** edits `[placement]` sections.

All pages read and write the **same single `.toml` file per rule**:

1. **Create / Update:** Atomically patch only the editing page's domain section in `~/.config/kylver/rules/<id>.toml`, preserving `[rule]`, `[match]`, and all unrelated domain sections.
2. **Delete from a domain page:** Clear **only that page's domain section**.
   - If other domain sections still exist in the file, write the updated file back intact.
   - If no domain sections remain in a user-only rule, remove the `.toml` file.
   - If overriding a bundled `/usr/share/kylver/rules/<id>.toml` rule, persist `enabled = false` (or an empty override disabling that section) in `~/.config/kylver/rules/<id>.toml` so the system default stays suppressed cleanly.

---

## 5. Explicit Per-Window Transparency & Two-Tier GPU Blur ([`#301`](https://github.com/wmfeht/kylver-de/issues/301))

### 5.1 Strict Opt-In Invariant

Compositor-level opacity and backdrop blur are **never** applied to client windows unless an enabled `[transparency]` rule explicitly matches the window. Any unruled client window renders at `opacity = 1.0` with zero backdrop blur passes.

### 5.2 Three-Layer Native Transparency Detection

To avoid double-multiplying alpha on apps that already control their own background opacity, the compositor checks three layers in order:

1. **Kylver Rune surfaces:** Windows backed by `kylver_rune_surface_v1` or `kylver_shell_v1` (`kylver-shell`, `kylver-settings`) already render theme-native translucency and `PanelGlassSpec`.
2. **Active `kylver-sync` opacity plugins:** Apps with an active external sync target mirroring theme opacity—`kylver.foot`, `kylver.ghostty`, `kylver.kitty`, `kylver.alacritty` (`sync_opacity`), and `kylver.strata` (its transparency sync setting)—are flagged as natively translucent while that sync target is active.
3. **Rule-declared `mode = "native"`:** Explicit user opt-out in `[transparency]` telling the compositor not to multiply surface alpha while still allowing optional opt-in backdrop blur (`blur = true`).

When a window is detected as natively translucent, compositor opacity multiplication is skipped unless the user explicitly overrides it with `mode = "compositor"`.

### 5.3 Fullscreen Exemption & Fast Paths

`fullscreen_exempt = true` is the default on `[transparency]`. Fullscreen windows bypass opacity multiplication and blur so Direct Scanout (`evaluate_direct_scanout` in `crates/kylver-gpu/src/direct_scanout.rs`), VRR, and async page-flip paths stay intact.

### 5.4 Two-Tier Safe `wgpu` / WGSL Blur Pipeline

All window blur remains **100% inside safe `wgpu` / WGSL** with zero new `ash` or `wgpu-hal` coupling, completely decoupled from Rune's upstream Vulkan migration ([`#271`](https://github.com/wmfeht/kylver-de/issues/271)):

| Tier | Window Class | Mechanism | Per-Window GPU Cost |
| --- | --- | --- | --- |
| **Tier 1** | Rule-enabled **tiled** windows | Sample a single cached blurred-wallpaper texture per output (regenerated only on wallpaper change or crossfade). | **0 extra blur passes per window** |
| **Tier 2** | Rule-enabled **floating** windows | Reuse the existing interleaved `BackdropBlurPipeline` (`crates/kylver-gpu/src/backdrop_blur.rs`) and `PlannedPanelBackdrop` (`crates/kylver-compositor/src/backend/scene/backdrop.rs`), clipped to `xdg_surface.window_geometry` + SSD corner radius. | Scoped only to opted-in floating bounds |

---

## 6. Protocol-First Dialog Auto-Floating ([`#279`](https://github.com/wmfeht/kylver-de/issues/279)) & Screenshot Annotation ([`#280`](https://github.com/wmfeht/kylver-de/issues/280))

### 6.1 External & Portal Dialog Auto-Floating (`#279`)

Before placing a new toplevel into a tiling layout, evaluate protocol signals ahead of `app_id` fallback rules:

1. **`xdg-foreign` v2 (`zxdg_exporter_v2` / `zxdg_importer_v2`):** Resolve exported/imported handles across separate processes (such as XDG Desktop Portal file choosers opened on behalf of a browser or editor).
2. **Cross-client parent linkage:** Treat windows parented across client boundaries the same as same-client `xdg_toplevel::set_parent` children.
3. **`xdg_dialog_v1` modal / dialog role hints.**
4. **Fixed-size geometry hints:** `min_size == max_size` (with non-zero bounds).

Matching dialogs open **floating and centered over the requesting parent window** without reflowing the tiled layout. Bundled rules under `/usr/share/kylver/rules/` provide a clean fallback for known portal and file-chooser `app_id`s when a client omits those protocol hints.

### 6.2 Screenshot Annotation Workflow (`#280`)

- **Default editor:** **Satty** (`satty`), launched through a configurable command template in user config so users can swap tools (e.g., Swappy) without code changes.
- **Trigger (Omarchy pattern):** Add an **"Annotate"** action button (`NotificationAction` in `crates/kylver-services/src/notifications/store.rs`) directly on the `ScreenshotSaved` notification toast produced by `capture_toast` (`crates/kylver-services/src/hub/capture.rs`) and rendered by `crates/kylver-shell-ui/src/notifications_overlay/card.rs`.
- **Non-destructive save:** Annotated output saves to a **new file** (e.g., `<stem>-annotated.png`), preserving the original captured screenshot untouched.
- **Window placement:** Bundled `/usr/share/kylver/rules/satty.toml` ensures Satty opens floating and centered:

```toml
[rule]
id = "satty"
label = "Satty Screenshot Annotator"

[match]
app_id = { mode = "exact", value = "com.gabm.satty" }

[placement]
floating = true
centered = true
```

---

## 7. Layering, IPC & Verification Strategy

- **Layer 0 (`unsafe_code = "deny"`):** Composable rule TOML schema and layered directory discovery live in `kylver-tokens`; generalized 6-tier matching, independent per-domain resolution, and single-file patch/clear helpers live in `kylver-core`.
- **IPC / CLI (`kylver-protocol`, `kylverctl`):** Expose read/write rule inspection and per-domain mutation commands for `kylverctl` and `kylver-settings` without pulling `mlua` or `tokio` into `kylverctl`.
- **Packaging (`xtask`):** Stage top-level `rules/*.toml` into `/usr/share/kylver/rules/` alongside existing bundled asset directories.
- **Headless verification:**
  1. Unit tests for layered override precedence, `enabled = false` suppression of bundled rules, 6-tier ranking with `(output_scoped, priority, filename)`, and independent per-domain resolution.
  2. Single-file Settings lifecycle tests confirming patching/clearing one domain never drops unrelated sections and deletes the file only when empty.
  3. 3-layer native transparency detection tests (Rune surface, active `kylver-sync` opacity plugin, `mode = "native"`) and strict unruled-window opacity `1.0` invariant tests.
  4. Compositor/GPU tests for Tier-1 cached blurred wallpaper reuse, Tier-2 interleaved floating backdrop clip geometry, and fullscreen Direct Scanout preservation.
  5. Headless Wayland protocol tests for `xdg-foreign` v2 cross-client parenting, `xdg_dialog_v1`, fixed-size dialog auto-floating, and `ScreenshotSaved` `"Annotate"` toast action wiring.
