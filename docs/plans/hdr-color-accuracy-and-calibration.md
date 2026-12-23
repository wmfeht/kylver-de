# Implementation Plan: HDR Color Accuracy, 3D LUT Calibration & Profiling

**Goal:** Close the color-accuracy gaps identified on `master` (`ce703ef7`), add a compositor-native `.cube` 3D LUT + shaper pass and raw calibration patch mode, support pure-Rust `moxcms` input ICC ingestion, and ship both a thin synchronous `kylverctl` workflow and a guided `kylver-settings` Displays → HDR calibration wizard backed by ArgyllCMS.

- **Design:** [HDR Color Accuracy & Calibration Architecture](../proposals/hdr-color-accuracy-and-calibration.md)
- **Normative Spec:** [Technical Specification: HDR Color Calibration](../proposals/hdr-color-calibration-spec.md)
- **Recommended Integration Branch:** `feat/hdr-color-accuracy-and-calibration` (branched from `master`)

---

## Orchestration Contract (`worktree-orchestrate`)

Execute this plan with one integration worktree (`feat/hdr-color-accuracy-and-calibration`) and one isolated sibling task worktree per ready work item under `../kylver-de-worktrees/<slug>`.

Each task runs a `coder` → `reviewer` loop (maximum 3 fix rounds before escalating to the operator), merges into the integration branch with `--no-ff`, and removes its task worktree and merged branch immediately after merge.

### Mandatory Per-Task Rules

- **Isolated worktree:** Run all edits, reads, tests, and commits inside the assigned sibling worktree path; never modify other worktrees or push branches.
- **Test & lint commands:** Always run tests with `mise run test` (never bare `cargo test`, keeping tests headless and isolated from host Wayland/D-Bus). Run `mise run check` before marking the task ready.
- **CodeScene Code Health:** Target Code Health `10.0` (run `code_health_review` after editing `.rs` files and `pre_commit_code_health_safeguard` before committing).
- **License headers & comments:** Include `SPDX-License-Identifier: MIT` at the top of every new `.rs` file. Keep comments minimal (file headers, required `// SAFETY:` comments, and brief explanations of non-obvious choices).
- **Layering invariants:** Keep `kylver-compositor`, `kylver`, and `kylverctl` free of `kylver-services`; keep `kylverctl` free of `tokio`, `zbus`, `kylver-core`, and GPU crates; keep `moxcms` and `sha2` behind the opt-in `icc` feature on `kylver-core`.
- **No `gh` CLI:** Use `git` and local tooling only unless the operator explicitly requests `gh`.

### Shared-File Serialization Rules

Do **not** run concurrent sibling tasks that modify the same file. Serialize merges for these shared files:

| Shared File | Owning Work Items (merge in listed order) |
| --- | --- |
| `crates/kylver-core/src/hdr/mod.rs` | `hdr/cube-lut-and-delta-e` → `hdr/core-icc-moxcms` |
| `crates/kylver-gpu/src/shaders/scene_hdr.wgsl` | `hdr/scene-shader-colorimetry` → `hdr/wayland-input-icc` |
| `crates/kylver-gpu/src/shaders/hdr_common.wgsl` | `hdr/scene-shader-colorimetry` (exclusive) |
| `crates/kylver-gpu/src/shaders/hdr_output.wgsl` | `hdr/gpu-output-lut-and-patch` (exclusive) |
| `crates/kylver-compositor/src/backend/scene/hdr_resolve.rs` | `hdr/compositor-color-accuracy` → `hdr/compositor-lut-and-patch-lease` |

---

## Dependency & Fan-Out Graph

```mermaid
flowchart TD
    Lut["Cube 3D LUT parser\nand delta-E math"]
    ColorMath["Core BT.1886, BT.2390\nminLum, and Oklab math"]
    TokensIpc["Calibration tokens, patch\npresets, and IPC contract"]
    CoreIcc["Opt-in moxcms ICC\nparser and LUT compiler"]

    SceneShader["Scene shader colorimetry\nand Oklab gamut compression"]
    OutputLut["Output 3D LUT, 1D shaper,\nand raw patch pass"]

    CompAccuracy["Compositor explicit sRGB,\nrender intents, EDID, PNG"]
    CompLease["Compositor LUT lifecycle,\npatch lease, and teardown"]
    WaylandIcc["Wayland input ICC\ningestion"]

    ServicesArgyll["ArgyllCMS async\ncalibration service"]
    CliCal["Thin synchronous CLI\ncalibration runner"]
    SettingsWiz["Settings Displays HDR\ncalibration wizard"]
    HwVerify["Physical colorimeter\nverification and tuning"]

    Lut --> CoreIcc
    Lut --> OutputLut
    Lut --> ServicesArgyll
    ColorMath --> SceneShader
    TokensIpc --> SceneShader
    TokensIpc --> ServicesArgyll
    TokensIpc --> CliCal
    SceneShader --> OutputLut
    SceneShader --> CompAccuracy
    OutputLut --> CompLease
    CompAccuracy --> CompLease
    CompAccuracy --> WaylandIcc
    CoreIcc --> WaylandIcc
    CompLease --> CliCal
    ServicesArgyll --> SettingsWiz
    CompLease --> SettingsWiz
    CliCal --> HwVerify
    SettingsWiz -.->|"re-verify after wizard"| HwVerify
```

---

## Foundation: Pure Math, Parsers & Wire Contracts

These items live strictly in Layer 0 (`kylver-tokens`, `kylver-protocol`, `kylver-core`) and form the initial parallel fan-out.

- [x] **Cube 3D LUT parser and perceptual delta-E math**
  - **Branch:** `hdr/cube-lut-and-delta-e`
  - **Depends on:** None
  - **Parallelizable with:** `hdr/core-colorimetry-math`, `hdr/calibration-tokens-and-ipc`
  - **Owned files:**
    - `crates/kylver-core/src/hdr/lut.rs` *(new, with inline `#[cfg(test)] mod tests` to avoid colliding with `tests.rs`)*
    - `crates/kylver-core/src/hdr/mod.rs`
  - **Scope:** Spec §2.7.A, §4.3.4. Implement pure safe `.cube` 1D pre-shaper + 3D LUT parsing/validation (`LUT_1D_SIZE` `2..=4096`, `LUT_3D_SIZE` `17..=65` prod / `2..=65` test constructor, red-fastest ordering, `DOMAIN_MIN`/`DOMAIN_MAX`, `16 MiB` cap, rejection of `NaN`/`±Inf`/truncated/non-monotonic domains, GPU `Rgba16Float` packing helper) plus CIEDE2000 ($\Delta E_{2000}$) with shared D65 $(X_n, Y_n, Z_n)$ reference white and optional ITU-R BT.2124 $\Delta E_{ITP}$.
  - **Acceptance criteria:**
    - Parses valid 3D-only and combined 1D+3D `.cube` files (`17`, `33`, `65`) and verifies red-fastest indexing.
    - Rejects `NaN`/`±Inf`, size `< 17` or `> 65` in production loader, `> 16 MiB`, trailing garbage, and non-monotonic `DOMAIN_MIN`/`DOMAIN_MAX`.
    - CIEDE2000 matches Sharma/Wu/Dalal reference vectors within `< 1e-4`.
  - **Verification:** `mise run test -- hdr::lut` and `mise run check`.

- [x] **Core BT.1886, BT.2390 minLum, and Oklab math**
  - **Branch:** `hdr/core-colorimetry-math`
  - **Depends on:** None
  - **Parallelizable with:** `hdr/cube-lut-and-delta-e`, `hdr/calibration-tokens-and-ipc`
  - **Owned files:**
    - `crates/kylver-core/src/hdr/color.rs`
    - `crates/kylver-core/src/hdr/tests.rs`
  - **Scope:** Spec §2.2, §2.3, §2.5. Implement single-parameter normalized ITU-R BT.1886 EOTF ($k = (L_B / L_W)^{1/2.4}$, collapsing to `Gamma24` when $L_B \le 0$ or $L_W \le L_B + 10^{-4}$), BT.2390-10 `minLum` (clamped `0.0..=0.25`) + `E3` black-floor mapping with zero-input continuity (`max(L_min_tgt, L_B_src)`) and true-black bypass, HLG BT.2100-2 pre-$\text{OETF}^{-1}$ black-lift helper (`log2` formulation), and CPU Oklab hue-preserving gamut compression (signed `cbrt`, `C <= 1e-6` guard, `L_0` clamped `[0.0, 1.0]`, 12-iteration bisection for arbitrary destination primaries).
  - **Acceptance criteria:**
    - BT.1886 matches ITU reference values and collapses cleanly to `Gamma24` at $L_B = 0$.
    - BT.2390-10 `E3` is monotonically non-decreasing across `minLum` in `[0.0, 0.25]` with zero step discontinuity at input `0.0`.
    - HLG pre-$\text{OETF}^{-1}$ lift gives exact $L_B$ at $E' = 0$.
    - Oklab compression keeps in-gamut colors within `< 1e-4`, preserves hue angle within `< 0.5°`, and handles negative LMS values without `NaN`.
  - **Verification:** `mise run test -- hdr::tests` and `mise run check`.

- [x] **Calibration tokens, patch presets, and IPC contract**
  - **Branch:** `hdr/calibration-tokens-and-ipc`
  - **Depends on:** None
  - **Parallelizable with:** `hdr/cube-lut-and-delta-e`, `hdr/core-colorimetry-math`
  - **Owned files:**
    - `crates/kylver-tokens/src/hdr/types.rs`
    - `crates/kylver-tokens/src/hdr/patches.rs`
    - `crates/kylver-tokens/src/hdr/sanitize.rs`
    - `crates/kylver-tokens/src/hdr/calibration.rs` *(new)*
    - `crates/kylver-tokens/src/hdr/mod.rs`
    - `crates/kylver-tokens/src/hdr/tests.rs`
    - `crates/kylver-protocol/src/ipc/hdr.rs`
    - `crates/kylver-protocol/src/ipc/tests/hdr.rs`
  - **Scope:** Spec §2.2, §3.1, §4.1, §4.2. Add `SdrEotfMode::Bt1886 { min_lum, max_lum }` (with sanitization), `OutputHdrConfig` / `OutputHdrPatch` calibration fields (`calibration_enabled`, `calibration_profile`, `calibration_sdr_profile`, `calibration_ccss`, `calibration_tetrahedral`, `calibration_peak_nits`, `calibration_min_nits`, `calibration_avg_de2000`, `calibration_max_de2000`, `calibration_updated_at`), shared profiling/verification patch-list presets in `calibration.rs`, and `HdrCommand` variants (`CalibrationStatus`, `CalibrationReload`, `CalibrationPatchSet`, `CalibrationPatchClear`) with `CalibrationPatchEncoding` (`PqBt2020`, `LinearBt2020Nits`, `SdrRgb`).
  - **Acceptance criteria:**
    - TOML round-trips cleanly with absent fields defaulting safely; invalid/non-finite calibration numbers sanitize deterministically.
    - Serde round-trip tests cover every new `HdrCommand` and `CalibrationPatchEncoding` variant.
    - Zero new crate dependencies added to `kylver-tokens` or `kylver-protocol`.
  - **Verification:** `mise run test -- hdr` and `mise run check`.

- [x] **Opt-in moxcms ICC profile parser and LUT compiler**
  - **Branch:** `hdr/core-icc-moxcms`
  - **Depends on:** `hdr/cube-lut-and-delta-e`
  - **Parallelizable with:** `hdr/scene-shader-colorimetry`, `hdr/services-argyll-calibration`
  - **Owned files:**
    - `Cargo.toml` *(pin `moxcms = "0.8"` matching `Cargo.lock:2306`)*
    - `crates/kylver-core/Cargo.toml` *(add `icc = ["dep:moxcms", "dep:sha2"]`)*
    - `crates/kylver-core/src/hdr/icc.rs` *(new)*
    - `crates/kylver-core/src/hdr/mod.rs`
  - **Scope:** Spec §2.8. Implement pure-Rust ICC v2/v4 RGB display (`mntr`) and color-space (`spac`) profile parsing via `moxcms`. Fast path extracts `rXYZ`/`gXYZ`/`bXYZ` (already D50 PCS adapted — do **not** adapt from `wtpt`), applies Bradford `D50 → D65` → BT.2020, and extracts 1024-entry TRC tables (or matched parametric curve). General A2B/LUT path samples `moxcms` transform into a `33×33×33` `Rgba16Float` 3D LUT keyed by SHA-256 digest.
  - **Acceptance criteria:**
    - Compiles cleanly both with and without `--features icc` (`kylver-tokens`, `kylver-protocol`, and `kylverctl` remain free of `moxcms`/`sha2`).
    - Accepts valid ICC v2/v4 matrix+TRC and LUT display profiles; rejects CMYK, Gray, Lab, DeviceLink, Abstract, malformed, and non-finite profiles.
    - Uses `moxcms` `0.8` without introducing duplicate versions in `Cargo.lock`.
  - **Verification:** `mise run test -- hdr::icc`, `cargo test -p kylver-core --no-default-features`, and `mise run check`.

---

## GPU Shaders & Output Pipeline

- [x] **Scene shader colorimetry and Oklab gamut compression**
  - **Branch:** `hdr/scene-shader-colorimetry`
  - **Depends on:** `hdr/core-colorimetry-math`, `hdr/calibration-tokens-and-ipc`
  - **Parallelizable with:** `hdr/core-icc-moxcms`, `hdr/services-argyll-calibration`
  - **Owned files:**
    - `crates/kylver-gpu/src/shaders/hdr_common.wgsl`
    - `crates/kylver-gpu/src/shaders/scene_hdr.wgsl`
    - `crates/kylver-gpu/src/shaders/capture_blit.wgsl`
    - `crates/kylver-gpu/src/compositor/hdr_uniforms.rs`
    - `crates/kylver-gpu/src/compositor/tests/hdr.rs`
    - `crates/kylver-gpu/src/compositor/tests/hdr_paths.rs`
  - **Scope:** Spec §2.1–2.5, §2.7.B. Implement `SDR_EOTF_BT1886 = 4u` using `params_c.w`, Path B `black_params` in `_pad_color` (`[source_min_nits, target_min_nits, hlg_beta, 0.0]`), BT.2390-10 `minLum`/`E3` (bypassing `E3` for `INPUT_KIND_HLG`), pre-$\text{OETF}^{-1}$ HLG black lift at `scene_hdr.wgsl:346` with WGSL `log2(...) * 0.3010299956639812` at `scene_hdr.wgsl:260`, negative wide-gamut channel preservation before gamut mapping, Step B4 denominator guard + `maxRGB` midtone gamma, Oklab hue-preserving gamut compression (signed `cbrt`, 12-iteration bisection, unclipped HDR `Passthrough` normalization, `Perceptual`/`Relative`/`RelativeBpc` handling), and calibrated SDR inter-pass output mode writing linear BT.2020 `[0.0, 1.0]` skipping the SDR output tail (`scene_hdr.wgsl:538-547`).
  - **Acceptance criteria:**
    - `QuadColorUniforms` stays exactly 128 bytes (`HdrQuadUniforms` 256 bytes).
    - Headless GPU tests verify explicit `SrgbPiecewise`/`CompoundPower24` vs untagged `Gamma22`, BT.1886 black lift, BT.2390 `minLum` monotonicity and continuity, HLG pre-$\text{OETF}^{-1}$ lift (no double lift), and Oklab gamut compression without NaN/hue twist.
    - All existing `capture_blit.wgsl` tests pass with the updated `bt2020_to_rec709_clamped`.
  - **Verification:** `mise run test -- compositor::tests::hdr` and `mise run check`.

- [x] **Output 3D LUT, 1D shaper, and raw patch pass**
  - **Branch:** `hdr/gpu-output-lut-and-patch`
  - **Depends on:** `hdr/cube-lut-and-delta-e`, `hdr/scene-shader-colorimetry`
  - **Parallelizable with:** `hdr/compositor-color-accuracy`, `hdr/services-argyll-calibration`
  - **Owned files:**
    - `crates/kylver-gpu/src/compositor/pipelines.rs`
    - `crates/kylver-gpu/src/compositor/hdr_output.rs`
    - `crates/kylver-gpu/src/shaders/hdr_output.wgsl`
    - `crates/kylver-gpu/src/direct_scanout.rs` *(remove `caps.hdr_enabled &&` gate at line 381)*
    - `crates/kylver-gpu/src/compositor/tests/hdr_output_lut.rs` *(new)*
  - **Scope:** Spec §2.7, §2.9, §3.2. Extend `ShaderSpec` / `PipelineBindings` with optional `@group(2)` on `HDR_OUTPUT` (`texture_3d<f32>` LUT + height-1 `texture_2d<f32>` shaper + linear `ClampToEdge` sampler) with persistent dummy fallback textures and generation-keyed bind-group caching. Grow `HdrOutputUniforms` from `112` → `192` bytes (asserted, fits inside 256 B slab alignment) with `lut_domain_min`, `lut_domain_span`, `patch_rect_px`, `patch_rgb`, `patch_surround` (`patch_encoding_f32`: `0.0` `PqBt2020`, `1.0` `LinearBt2020Nits`, `2.0` `SdrRgb`), and `params_u.y` flags (`3..=6` + `lut_shaper_mode` in bits `7..=8`). Implement half-texel coordinates, hardware trilinear + optional 6-simplex tetrahedral (`min(i0 + 1, N - 1)` clamp), calibrated SDR pre-shaper `BT.2020 → Rec.709` + OETF (`1/255` dither, `*Srgb` compensation, skipping `bt2390_eetf_rgb` and `/ sdr_white`), raw patch bypass (`dither = 0`, no double PQ on `PqBt2020`, `FLAG_SWAP_RB` enabled for both `PqBt2020` and `SdrRgb` at `hdr_output.rs:187-189`), and `resolve_scissors` full-output invalidation on LUT/patch changes.
  - **Acceptance criteria:**
    - `0.0` and `1.0` hit exact boundary texel centers `0` and `N - 1`.
    - Tetrahedral interpolation matches trilinear at vertices, stays smooth on neutral ramps, and never reads out of bounds at `u_1 == 1.0`.
    - Raw patch bypass ignores dimmer, Night Light, and peak clamp while preserving `FLAG_SWAP_RB` on `XR30`/`AR30` for all encodings.
    - Direct scanout blocks on `has_output_hdr_shader_override` on **both** HDR and SDR outputs.
  - **Verification:** `mise run test -- hdr_output` and `mise run check`.

---

## Compositor Color Management, Patch Leases & ICC

- [x] **Compositor explicit sRGB, render intents, EDID primaries, and PNG metadata**
  - **Branch:** `hdr/compositor-color-accuracy`
  - **Depends on:** `hdr/scene-shader-colorimetry`
  - **Parallelizable with:** `hdr/gpu-output-lut-and-patch`, `hdr/services-argyll-calibration`
  - **Owned files:**
    - `crates/kylver-compositor/src/backend/scene/hdr_resolve.rs`
    - `crates/kylver-compositor/src/backend/scene/hdr_helpers.rs`
    - `crates/kylver-compositor/src/backend/scene/tests/hdr.rs`
    - `crates/kylver-compositor/src/color_management/mod.rs`
    - `crates/kylver-compositor/src/color_management/frog.rs`
    - `crates/kylver-compositor/src/color_management/types.rs`
    - `crates/kylver-compositor/src/capture/hdr_png.rs`
    - `crates/kylver-compositor/src/capture/tests/hdr.rs`
  - **Scope:** Spec §2.1, §2.5, §2.6, §2.9. Keep explicit `SrgbPiecewise`/`CompoundPower24` as `SdrEotfMode::SrgbPiecewise` on HDR outputs while leaving untagged SDR and desktop chrome on `default_sdr.eotf`; wire `SurfaceTransferFunction::Bt1886`, `render_intent` (including `frog.rs:129` `SetRenderIntent`), `reference_lum_nits` (`ext_linear`/`windows_scrgb` `Perceptual` adaptation without altering PQ), and `target_primaries` hint; propagate `EdidChromaticity` (and optional measured profile primaries hook) into `output_color_description`; mix `_pad_color` (`black_params`) in `hash_quad_color_uniforms` and `mix_backdrop_color_uniforms`; emit `SrgbPiecewise` or matching `sRGB`/`gAMA` metadata on SDR companion PNGs.
  - **Acceptance criteria:**
    - Explicitly tagged `srgb` and `compound_power_2_4` surfaces decode as piecewise sRGB on HDR outputs; untagged SDR continues decoding with `default_sdr.eotf`.
    - `output_color_description` advertises EDID chromaticity when valid (and keeps container `primaries` strictly `BT2020` for HDR PQ).
    - SDR companion PNGs carry matching `sRGB`/`gAMA` metadata (or `SrgbPiecewise` encoding).
  - **Verification:** `mise run test -- backend::scene::tests::hdr` and `mise run check`.

- [x] **Compositor calibration LUT lifecycle, patch lease, and teardown**
  - **Branch:** `hdr/compositor-lut-and-patch-lease`
  - **Depends on:** `hdr/gpu-output-lut-and-patch`, `hdr/compositor-color-accuracy`
  - **Parallelizable with:** `hdr/wayland-input-icc` *(after merging `hdr/compositor-color-accuracy`)*, `hdr/services-argyll-calibration`
  - **Owned files:**
    - `crates/kylver-compositor/src/hdr_store/mod.rs`
    - `crates/kylver-compositor/src/hdr_store/save.rs`
    - `crates/kylver-compositor/src/hdr_store/tests.rs`
    - `crates/kylver-compositor/src/ipc/monitors.rs`
    - `crates/kylver-compositor/src/ipc/dispatch.rs`
    - `crates/kylver-compositor/src/backend/drm/runtime.rs`
    - `crates/kylver-compositor/src/backend/drm/render.rs`
    - `crates/kylver-compositor/src/backend/drm/scanout_eval.rs`
    - `crates/kylver-compositor/src/backend/drm/cursor_sync.rs`
    - `crates/kylver-compositor/src/backend/drm/session_events.rs`
    - `crates/kylver-compositor/src/backend/drm/outputs_reconcile.rs`
    - `crates/kylver-compositor/src/session_lock/input.rs`
    - `crates/kylver-compositor/src/state/outputs.rs`
    - `crates/kylver-compositor/src/backend/scene/hdr_resolve.rs`
  - **Scope:** Spec §2.9, §3.1–3.3, §4.2. Persist calibration fields and companion `<stem>.meta.json` under `$XDG_CONFIG_HOME/kylver/profiles/` with strict canonical path-traversal checks and atomic temp-file renames; fail closed on bad `.cube` files; feed measured profile primaries to `output_color_description` (top priority). Implement `CalibrationStatus`/`Reload`/`PatchSet`/`PatchClear` IPC handlers (`monitors.rs:170-233`), exclusive `session_id` patch leases with TTL expiry, polarity/shaper validation, unconditional teardown on session lock (`enforce_lock_entry_lockdown`), VT pause/activate, output remove/disable/mirror/rename/DPMS-off/`dropped_hdr_to_sdr`, `Super+Shift+Escape` emergency cancel, `is_offscreen_capture` / `exclude_capture_ui` exclusion of LUT & patch, `compute_hdr_global_hash` mixing, direct-scanout blocking (HDR & SDR), and `sync_all_hw_cursors` switching to software cursor (when LUT active) or hiding cursor (when patch active).
  - **Acceptance criteria:**
    - Path traversal (`..`) and symlinks escaping `profiles/` are rejected cleanly without crashing or replacing the active LUT.
    - Patch lease rejects conflicting `session_id`, rejects mismatched polarity/shaper encoding, expires cleanly on TTL, and clears unconditionally on lock, VT pause, and output transitions.
    - Offscreen captures, screenshots, and recordings never bake in calibration LUTs or patches.
    - Headless compositor tests verify direct-scanout and hardware-cursor gating on both HDR and SDR outputs.
  - **Verification:** `mise run test -- hdr_store` and `mise run check`.

- [x] **Wayland input ICC ingestion**
  - **Branch:** `hdr/wayland-input-icc`
  - **Depends on:** `hdr/core-icc-moxcms`, `hdr/compositor-color-accuracy`
  - **Parallelizable with:** `hdr/compositor-lut-and-patch-lease` *(if `scene_hdr.wgsl` is already merged)*, `hdr/services-argyll-calibration`, `hdr/cli-calibration`, `hdr/settings-calibration-wizard`
  - **Owned files:**
    - `crates/kylver-compositor/Cargo.toml` *(enable `kylver-core/icc`)*
    - `crates/kylver-compositor/src/color_management/manager.rs`
    - `crates/kylver-compositor/src/color_management/image_desc.rs`
    - `crates/kylver-compositor/src/color_management/tests.rs`
    - `crates/kylver-gpu/src/compositor/icc_cache.rs` *(new)*
    - `crates/kylver-gpu/src/shaders/scene_hdr.wgsl`
  - **Scope:** Spec §2.8. Advertise `Feature::IccV2V4` in `advertise_manager_capabilities` (`manager.rs:84-117`), implement `wp_image_description_creator_icc_v1::set_icc_file` / `create` enforcing exact protocol errors (`AlreadySet`, `IncompleteSet`, `BadFd`, `BadSize` strictly for `0` or `> 32 MiB`, `OutOfFile` for `offset + length > file_size`), graceful `failed(ImageDescCause::Unsupported)` for `(4 MiB, 32 MiB]` or unsupported profile classes, `failed(ImageDescCause::OperatingSystem)` for read failures, `allow_info: false`, and bounded 16-entry `33³` `Rgba16Float` LRU cache (`~4.4 MiB` total) in `kylver-gpu` keyed by precomputed SHA-256 digest.
  - **Acceptance criteria:**
    - Protocol error tests cover `AlreadySet`, `IncompleteSet`, `BadFd`, `BadSize` (`0` and `> 32 MiB`), `OutOfFile`, `> 4 MiB` graceful `Unsupported`, and `get_information` denial (`allow_info: false`).
    - Matrix+TRC and A2B/LUT ICC v2/v4 RGB profiles render accurately through `scene_hdr.wgsl` and hit the LRU cache on identical SHA-256 digests.
  - **Verification:** `mise run test -- color_management` and `mise run check`.

---

## ArgyllCMS Service, CLI & Settings Wizard

- [x] **ArgyllCMS async calibration service**
  - **Branch:** `hdr/services-argyll-calibration`
  - **Depends on:** `hdr/cube-lut-and-delta-e`, `hdr/calibration-tokens-and-ipc`
  - **Parallelizable with:** `hdr/core-icc-moxcms`, `hdr/scene-shader-colorimetry`, `hdr/gpu-output-lut-and-patch`, `hdr/compositor-color-accuracy`, `hdr/compositor-lut-and-patch-lease`, `hdr/wayland-input-icc`
  - **Owned files:**
    - `crates/kylver-services/src/calibration/mod.rs` *(new)*
    - `crates/kylver-services/src/calibration/transport.rs` *(new)*
    - `crates/kylver-services/src/calibration/argyll.rs` *(new)*
    - `crates/kylver-services/src/calibration/memory.rs` *(new)*
    - `crates/kylver-services/src/calibration/ti3.rs` *(new)*
    - `crates/kylver-services/src/calibration/tests.rs` *(new)*
    - `crates/kylver-services/src/lib.rs`
  - **Scope:** Spec §4.3. Mirror `crates/kylver-services/src/monitor/transport.rs` with `CalibrationTransport`, `ArgyllTransport` (dedicated cancellable long-running `tokio::process::Command` with `kill_on_drop(true)`, avoiding `io_host::process`'s `30_000` ms cap), and `InMemoryCalibrationTransport`. Implement tool/sensor/CCSS discovery, persistent `spotread -e -O -x` session (with `-N` fallback note for one-shot sensors), strict stdout XYZ/Yxy parser with `15 s` per-reading timeout and stderr error classification, 7-field CGATS `.ti3` writer (`SAMPLE_ID RGB_R RGB_G RGB_B XYZ_X XYZ_Y XYZ_Z`), synthetic `Rec2020_ST2084_PQ.icm` / `sRGB.icm` source ICC builder, `colprof -v -qh -aX` (and `-as` option for additive SDR), `collink -v -qh -3c -G -ia` (HDR10) / `-ir [-B]` (SDR), sidecar `.cube` verification via `kylver-core::hdr::lut::parse_cube`, and independent verification report summary (`avg_de2000`, `max_de2000`, `p95_de2000`, `avg_de_itp`, `max_de_itp`, `white_point_cct_k`, `peak_nits`, `min_nits`, `eotf_max_error_pct`).
  - **Acceptance criteria:**
    - Mocked tests cover happy path, malformed `spotread` stdout, missing instrument / `udev` permission failure, cancellation killing subprocess cleanly, and `.ti3` formatting.
    - Never passes `-am`, `-bn`, `-qu`, `-G` immediately before `<src_profile.icm>`, or `-ir`/`-B` for mismatched HDR10 PQ targets.
  - **Verification:** `mise run test -- calibration` and `mise run check`.

- [x] **Thin synchronous CLI calibration runner**
  - **Branch:** `hdr/cli-calibration`
  - **Depends on:** `hdr/calibration-tokens-and-ipc`, `hdr/compositor-lut-and-patch-lease`
  - **Parallelizable with:** `hdr/settings-calibration-wizard`, `hdr/wayland-input-icc`
  - **Owned files:**
    - `crates/kylverctl/src/cli/hdr.rs`
    - `crates/kylverctl/src/cli/hdr/args.rs`
    - `crates/kylverctl/src/cli/hdr/parsers.rs`
    - `crates/kylverctl/src/cli/hdr/calibrate.rs` *(new)*
    - `crates/kylverctl/src/format/hdr.rs`
  - **Scope:** Spec §3.1, §4.1, §4.3. Expose `kylverctl hdr calibration status|reload|patch|clear` over compositor IPC plus a thin synchronous `kylverctl hdr calibrate` / `verify` runner using `std::process::Command` and the shared patch presets from `kylver-tokens::hdr::calibration`, keeping `kylverctl` completely free of `tokio`, `zbus`, `kylver-services`, `kylver-core`, and GPU crates. Ensure Ctrl-C/drop sends `CalibrationPatchClear`.
  - **Acceptance criteria:**
    - `Cargo.toml` / `Cargo.lock` show zero new async/service/GPU deps in `kylverctl`.
    - CLI argument parsing, formatting, and JSON output tests pass, including polarity and TTL flag validation.
  - **Verification:** `mise run test -- cli::hdr` and `mise run check`.

- [x] **Settings Displays HDR calibration wizard**
  - **Branch:** `hdr/settings-calibration-wizard`
  - **Depends on:** `hdr/services-argyll-calibration`, `hdr/compositor-lut-and-patch-lease`
  - **Parallelizable with:** `hdr/cli-calibration`, `hdr/wayland-input-icc`
  - **Owned files:**
    - `crates/kylver-settings/src/pages/displays/hdr_calibration.rs` *(new)*
    - `crates/kylver-settings/src/pages/displays/hdr.rs`
    - `crates/kylver-settings/src/pages/displays.rs`
    - `crates/kylver-settings/src/state/hdr.rs`
    - `crates/kylver-settings/src/host/trait_def.rs`
    - `crates/kylver-settings/src/host/snapshots.rs`
    - `crates/kylver-settings/src/host/in_memory/hdr.rs`
    - `crates/kylver-settings/src/host/live/hdr.rs`
    - `crates/kylver-settings/src/pages/displays/hdr_tests.rs`
  - **Scope:** Spec §5.1–5.2. Implement the pure Elm wizard state machine (`Idle` → `PreflightCheck` → `SelectCorrection` → `HardwareAdjust` → `Measuring` → `Computing` → `Verifying` → `ReviewAndActivate` / `Error`) inside Displays → `HDR OUTPUT & CALIBRATION`, wired through `settings_host!` trait methods for both `InMemorySettingsHost` and `LiveSettingsHost`. Unconditionally emit `CalibrationPatchClear` on transition to `Idle`, `Error`, cancel, window close, or output disconnect, and block conflicting HDR mutations while `Measuring`/`Verifying` is active.
  - **Acceptance criteria:**
    - Pure reducer unit tests cover every transition, cancel mid-sweep clearing patch, error recovery, and conflicting-mutation blocking.
    - Settings remains GPU-free (`FontSmoothing::Off`) and builds cleanly with `InMemorySettingsHost` and `LiveSettingsHost`.
  - **Verification:** `mise run test -- pages::displays::hdr` and `mise run check`.

---

## Hardware Evidence & Follow-Up

- [x] **Initial physical colorimeter verification and CLI/ArgyllCMS tuning (`DP-3` WOLED)**
  - **Hardware tested:** `LG ULTRAGEAR+` (`DP-3`, `3840×2160 @ 144.05 Hz`, WOLED, OSD Brightness `100`, Peak Brightness active, HDR10 PQ) + `X-Rite i1 Display Pro` (`0765:5020`, no WOLED `.ccss` yet), ArgyllCMS `3.5.0`.
  - **Fixes driven by hardware evidence:**
    - Upgraded HDR10 profiling preset from 57 sparse patches to 265 patches (full `0%–100%` corners, uniform electrical `6×6×6` PQ grid, 18 near-neutral WOLED perturbations), cutting `colprof` self-fit error from `avg 3.23 / max 27.68` down to `avg 0.48 / max 3.20`.
    - Added dark/bright interleaved sweep ordering (cut OLED ABL peak spread across the sweep from `9%` down to `0.17%`: `572.7–573.7 nits`), white-patch `lumi` matching, D65 `wtpt` on synthetic ICCs, explicit `colprof -O <base>.icm`, 1-read `spotread` warmup discard (exact `0.000` black on patch #1), and `/usr/share/argyllcms/ref` CCSS discovery.
  - **Measured verification results (`65³` hardware trilinear, `dp3-hdr-v3-devlink.cube`):**
    - **Black floor:** `0.000 nits` (`gray-00` `0.15 nit` patch measured `0.10 nits`, $\Delta E_{2000} = 0.21$).
    - **Grayscale CCT (`> 1 nit`):** avg **`6563 K`** (`6390–6854 K`, within `+59 K` of D65 `6504 K`, vs. `~6330 K` raw and `7041 K` before near-neutral patches).
    - **PQ EOTF (`10..550 nits`):** max **`7.44%`** (`60 nits: -2.2%`, `140 nits: +3.7%`, `550 nits: +2.3%`, down from `+61%` raw panel over-brightening).
    - **$\Delta E_{2000}$ (in-panel-peak `≤ 573 nits`):** **`1.35` avg** across in-gamut grayscale/shadow/skin patches (`2.14` avg including out-of-P3-gamut pure BT.2020 primaries).

- [ ] **Settings wizard live `ArgyllTransport` runner, ergonomics polish & CCSS re-verification**
  - **Scope:** Wire the live background `ArgyllTransport` worker into `kylver-settings` so the Displays → HDR wizard drives `HardwareAdjust`, `Measuring`, `Computing`, `Verifying`, and `ReviewAndActivate` end-to-end; implement the wizard UX ergonomics documented in [HDR Color Accuracy & Calibration Architecture](../proposals/hdr-color-accuracy-and-calibration.md#wizard-ergonomics--real-hardware-setup-notes) (upfront capture/compile duration expectations, live sub-stage status, `udev` `hidraw` guidance, outside-the-wizard calibration toggle, optional reference SDR/HDR alignment on activation); and re-verify on `DP-3` with a matching WOLED `.ccss` and compare `33³` tetrahedral vs. `65³` trilinear to target `< 1.0` avg $\Delta E_{2000}$ and `±3%` EOTF.
