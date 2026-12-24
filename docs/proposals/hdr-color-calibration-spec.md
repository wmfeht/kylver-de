# Technical Specification: HDR Color Accuracy, 3D LUT Calibration & Profiling

- **Status:** Proposed (Design Draft)
- **Scope:** `kylver-tokens`, `kylver-protocol`, `kylver-core`, `kylver-gpu`, `kylver-compositor`, `kylver-services`, `kylver-settings`, `kylverctl`
- **Related:** [Implementation Plan](../plans/hdr-color-accuracy-and-calibration.md), [HDR Color Accuracy & Calibration Architecture](./hdr-color-accuracy-and-calibration.md), [Compositor, Elm Core & GPU Pipeline](../architecture/compositor-and-rendering.md#5-color-management-hdr--capture-kylver-corehdr-kylver-compositor), [Workspace & Crate Layering](../architecture/workspace.md), [Multi-Monitor Identity & Topology](./multi-monitor-identity-and-topology.md)

---

## 1. Purpose & Normative Conventions

This specification defines the exact colorimetric equations, GPU shader/bind-group contracts, `.cube` 3D LUT and ICC ingestion rules, raw calibration patch protocol, ArgyllCMS orchestration interface, persistence schema, and verification criteria for color-accurate HDR and wide-gamut SDR output in `kylver-de`.

All file paths and symbols reflect `master` (`ce703ef7`). Key words **MUST**, **MUST NOT**, **SHOULD**, and **MAY** denote normative requirements.

---

## 2. Colorimetric & Shader Contracts (`kylver-core::hdr`, `kylver-gpu`)

### 2.1 Explicit vs. Untagged SDR EOTF Resolution

Currently, `surface_tf_to_sdr_eotf` (`crates/kylver-compositor/src/backend/scene/hdr_helpers.rs:444-457`) collapses both `SurfaceTransferFunction::SrgbPiecewise` and `SurfaceTransferFunction::CompoundPower24` to `default_eotf`. On HDR outputs (`crates/kylver-compositor/src/backend/scene/hdr_resolve.rs:452-454`), `default_eotf` is `sdr_cfg.eotf`, which defaults to `SdrEotfMode::Gamma22` (`crates/kylver-tokens/src/hdr/types.rs:263`). As a result, color-managed Wayland clients that explicitly attach `srgb` (v1) or `compound_power_2_4` (v2+) are decoded with pure gamma 2.2 instead of IEC 61966-2-1 piecewise sRGB.

Normative resolution rules for `resolve_hdr_scene_uniforms` and `resolve_sdr_output_uniforms`:

| Incoming Surface Tag | Output Type | Effective Decode EOTF | Rationale |
| --- | --- | --- | --- |
| `None` (untagged `wl_surface`) | HDR | `sdr_cfg.eotf` (default `Gamma22`) | Preserves expected contrast on OLEDs for legacy untagged SDR apps. |
| `None` (untagged `wl_surface`) | SDR | `SdrFast` (`scene.wgsl`, target-format default) | Zero-overhead fast path. |
| `SurfaceTransferFunction::SrgbPiecewise` (v1) | HDR or SDR | `SdrEotfMode::SrgbPiecewise` | Explicit protocol contract; **MUST NOT** be overridden by `default_eotf`. |
| `SurfaceTransferFunction::CompoundPower24` (v2+) | HDR or SDR | `SdrEotfMode::SrgbPiecewise` | Matches IEC 61966-2-1 piecewise encoding curve advertised in `manager.rs:105`. |
| `SurfaceTransferFunction::Gamma22` | HDR or SDR | `SdrEotfMode::Gamma22` | Explicit pure power 2.2. |
| `SurfaceTransferFunction::Bt1886` | HDR or SDR | `SdrEotfMode::Bt1886 { min_lum, max_lum }` | Full ITU-R BT.1886 EOTF with black-level lift (Section 2.2). |
| `SurfaceTransferFunction::Power(g)` | HDR or SDR | `SdrEotfMode::Custom { gamma: g }` | Signed mirrored power curve (`1.0 <= g <= 10.0`; note protocol `Power(g)` bypasses TOML `sanitize.rs:159,266-268` clamping of `1.8..=2.8`, matching `hdr_uniforms.rs:191` and `color.rs:415`). |

Notes:
- Users who intentionally want to override a color-managed window's declared transfer function MUST do so via an explicit per-window rule (`SurfaceColorOverride` or explicit EOTF override field), never silently via `default_sdr.eotf`.
- `QuadColorUniforms::sdr_eotf_mode` (`crates/kylver-gpu/src/compositor/hdr_uniforms.rs`) allocates `SDR_EOTF_BT1886 = 4u` for BT.1886 while preserving `0u..=3u` backwards compatibility.
- On `INPUT_KIND_DESKTOP_CHROME_SDR` (compositor shell panels, Rune SSD, clear color), `default_sdr.eotf` remains authoritative so desktop UI maintains unified contrast.
- If `SdrEotfMode::Bt1886 { min_lum, max_lum }` is ever permitted as a user-selectable `default_sdr.eotf` (beyond client surface tags), extend `QuadColorUniforms::sdr_eotf_params`, `compute_hdr_global_hash`, and `CursorHdrUploadKey` (`cursor_sync.rs:88`) to carry both `min_lum` and `max_lum` instead of a single `f32`.

### 2.2 ITU-R BT.1886 EOTF with Black-Level Lift

Replace the pure `Gamma24` approximation (`hdr_helpers.rs:450`) with the exact ITU-R BT.1886 equation using the surface's `min_lum_nits` ($L_B$) and `max_lum_nits` ($L_W$, falling back to `reference_lum_nits` or `100.0` cd/m² when $L_W \le L_B$):

$$\gamma = 2.4$$

$$a = \left( L_W^{1/\gamma} - L_B^{1/\gamma} \right)^{\gamma}, \qquad b = \frac{L_B^{1/\gamma}}{L_W^{1/\gamma} - L_B^{1/\gamma}}$$

$$L(V) = a \cdot \left(\max(V + b, 0)\right)^{\gamma}$$

Equivalently, dividing by $L_W$ and substituting $k = (L_B / L_W)^{1/\gamma} \in [0, 1)$ gives the algebraically identical, cancellation-free single-parameter normalized form:

$$L_{\text{norm}}(V) = \frac{L(V)}{L_W} = \left(\max\!\left((1 - k) \cdot V + k,\ 0\right)\right)^{2.4}$$

Normalization & packing rules:
- When $L_B \le 0$ (ideal zero-black display), $k = 0$ ($b = 0$, $a = L_W$), collapsing cleanly to pure $V^{2.4}$.
- Clamp $L_B = \max(L_B, 0.0)$; when $L_W \le L_B + 10^{-4}$, fall back to pure `Gamma24` ($k = 0$).
- **Zero-collision uniform packing:** Store the single scalar $k \in [0, 1)$ in reserved `QuadColorUniforms.params_c.w` (leaving `params_b.x` exclusively for `black_level_offset` on `INPUT_KIND_SDR`). When `sdr_eotf_mode == 4u`, `decode_sdr_eotf` evaluates `safe_pow_vec3(max((1.0 - k) * rgb + vec3(k), vec3(0.0)), vec3(2.4))`.
- Extend `SdrEotfMode` (`crates/kylver-tokens/src/hdr/types.rs:190`) with `Bt1886 { min_lum: f32, max_lum: f32 }` (internally tagged kebab-case matching existing variants) and add validation/sanitization in `sanitize.rs`.
- **Path B black-floor uniform packing:** Repurpose the reserved `_pad_color: [f32; 4]` slot inside the existing 128-byte `QuadColorUniforms` block as `black_params = [source_min_nits, target_min_nits, hlg_beta, 0.0]` (zero struct growth; update `hash_quad_color_uniforms` and `mix_backdrop_color_uniforms` in `hdr_helpers.rs` to mix `black_params` so damage tracking invalidates on changes).

### 2.3 ITU-R BT.2390-10 EETF with `minLum` Black-Floor Mapping

Currently, `bt2390_eetf_rgb` (`crates/kylver-gpu/src/shaders/hdr_common.wgsl:105-131`) and `bt2390_eetf_nits` (`crates/kylver-core/src/hdr/color.rs:369-393`) anchor black at `0.0` cd/m² and never consume `min_luminance_nits` / `target_min_lum_nits`.

Add black-floor parameters `(source_min_nits, source_max_nits, target_min_nits, target_max_nits)`:

1. Convert boundaries with unclamped ST 2084 inverse EOTF ($\text{PQ}^{-1}(L / 10000)$):
   - $e_{LB} = \text{PQ}^{-1}(\max(L_{B,\text{src}}, 0) / 10000)$
   - $e_{LW} = \max(\text{PQ}^{-1}(L_{W,\text{src}} / 10000), e_{LB} + 10^{-5})$
   - $e_{\min} = \text{PQ}^{-1}(\max(L_{\min,\text{tgt}}, 0) / 10000)$
   - $e_{\max} = \text{PQ}^{-1}(\max(L_{\max,\text{tgt}}, L_{\min,\text{tgt}} + 10^{-3}) / 10000)$
2. Normalized target range:
   $$\text{minLum} = \text{clamp}\!\left(\frac{e_{\min} - e_{LB}}{e_{LW} - e_{LB}}, 0.0, 0.25\right)$$
   $$\text{maxLum} = \text{clamp}\!\left(\frac{e_{\max} - e_{LB}}{e_{LW} - e_{LB}}, \max(\text{minLum} + 0.05, 0.05), 0.9999\right)$$
   *(Capping `minLum` at `0.25` is mathematically required for monotonicity of `E3`: $dE_3 / dE_2 = 1 - 4b(1 - E_2)^3 \ge 0$ for all $E_2 \in [0, 1]$ iff $b \le 0.25$. Higher values invert dark shadows.)*
3. Knee start and Hermite spline (exact BT.2390-10):
   $$KS = \max(1.5 \cdot \text{maxLum} - 0.5, 0.0)$$
   $$m_0 = \min(1.0 - KS, 3.0 \cdot (\text{maxLum} - KS))$$
   For input luminance $L_{\text{metric}} = \max(R, G, B)$:
   $$E_1 = \text{clamp}\!\left(\frac{\text{PQ}^{-1}(L_{\text{metric}} / 10000) - e_{LB}}{e_{LW} - e_{LB}}, 0.0, 1.0\right)$$
   $$E_2 = \begin{cases} E_1 & E_1 \le KS \\ (2t^3 - 3t^2 + 1) KS + (t^3 - 2t^2 + t) m_0 + (-2t^3 + 3t^2)\,\text{maxLum} & E_1 > KS \end{cases}, \quad t = \frac{E_1 - KS}{\max(1.0 - KS, 10^{-5})}$$
4. Black-floor shadow roll-off (`E3`):
   $$b = \min(\text{minLum}, 0.25), \qquad E_3 = E_2 + b \cdot (1.0 - E_2)^4$$
5. Convert back to linear luminance:
   $$L_{\text{out}} = \text{PQ}\!\left(E_3 \cdot (e_{LW} - e_{LB}) + e_{LB}\right) \cdot 10000$$
6. **True-black bypass & zero-input continuity:**
   - When $L_{W,\text{src}} \le L_{\max,\text{tgt}}$ **and** $L_{\min,\text{tgt}} \le 0.0005$ (e.g., OLED true black), bypass strictly as identity so dark values remain untouched.
   - When $L_{\min,\text{tgt}} > 0.0005$ (LCD/Mini-LED black floor), apply `E3` even if $L_{W,\text{src}} \le L_{\max,\text{tgt}}$ (with $E_2 = E_1$).
   - Replace the existing early return `vec3(0.0)` at `hdr_common.wgsl:110-112` when `l_metric <= 1e-6`: when $L_{\min,\text{tgt}} > 0.0005$ or $L_{B,\text{src}} > 0.0005$, return `vec3(pq_to_linear(minLum * (e_LW - e_LB) + e_LB) * 10000)` (equals `max(L_min_tgt, L_B_src)` when unclamped and stays continuous even when `minLum` clamps to `0.25`); return `vec3(0.0)` only when both are `<= 0.0005`.
7. **HLG BT.2100-2 OOTF black-level lift (pre-$\text{OETF}^{-1}$):**
   - Per ITU-R BT.2100-2 Table 5, black-level lift applies to the **electrical** HLG signal $E'$ *before* `hlg_inverse_oetf_vec3`, using the **output display's** black luminance $L_B =$ `calibration.min_luminance_nits` (NOT the content's `target_min_lum_nits`) and display peak $L_W =$ `target_peak_nits`:
     $$\gamma = 1.2 + 0.42 \cdot \log_{10}\!\left(\frac{\max(L_W, 50.0)}{1000.0}\right), \qquad \beta = \sqrt{3 \cdot \left(\frac{\max(L_B, 0.0)}{L_W}\right)^{1/\gamma}}$$
     $$E_{\text{lifted}} = \max((1 - \beta) \cdot E' + \beta,\ 0.0)$$
     Precompute `hlg_beta` on CPU into `_pad_color.z`, pass $E_{\text{lifted}}$ into `hlg_inverse_oetf_vec3` inside `decode_eotf_stage` (`scene_hdr.wgsl:346`), then run the linear-light OOTF $F_D = L_W \cdot Y_s^{\gamma - 1} \cdot E_{\text{linear}}$ in `map_path_b_linear` (`scene_hdr.wgsl:257-266`). Note that for $E' = 0$, this yields exactly $L_W \cdot (\beta^2 / 3)^\gamma = L_B$ (whereas lifting *after* `hlg_inverse_oetf_vec3` would erroneously produce $L_W \cdot \beta^\gamma \gg L_B$). When $L_B = 0$, $\beta = 0$ and the curve reduces cleanly to the unlifted form.
   - **No double black-floor lift:** Because HLG pre-$\text{OETF}^{-1}$ lift already anchors $E' = 0$ to display $L_B$, Step B3 `bt2390_eetf_rgb` **MUST** bypass `E3` black-floor mapping for `INPUT_KIND_HLG` (or pass `source_min_nits = max(L_B, target_min_nits)` so `minLum == 0.0`).
   - *(Note: `scene_hdr.wgsl:260` currently uses `1.2 * pow(1.111, log2(max(l_w, 50.0) / 1000.0))`. Because WGSL has no `log10()` built-in, replace with `1.2 + 0.42 * log2(max(l_w, 50.0) / 1000.0) * 0.3010299956639812` for exact BT.2100-2 Note 5f compliance.)*

### 2.4 Negative Out-of-Gamut Channel Preservation & Path B Step B4 Guard

Fixes directly identified on `master`:
- **`scene_hdr.wgsl:209-212` (`map_path_a_linear`) and `scene_hdr.wgsl:252-255` (`map_path_b_linear`):** Do **not** hard-clip negative channels produced by `primaries_row0..2` to `0.0` before gamut mapping or HLG/tone mapping. For `INPUT_KIND_EXT_LINEAR` (scRGB), negative Rec.709 components represent valid P3/BT.2020 colors; negative BT.2020 components produced by wide-gamut custom primaries or ICC profiles MUST flow into the perceptual gamut compressor (Section 2.5).
- **Ordering with Path B Steps B3–B5:** Run perceptual gamut compression (Section 2.5) *before* Step B4 PQ black/midtone trim (`scene_hdr.wgsl:286-303`) and Step B5 saturation (`max(mix(...), 0.0)`), or preserve luminance ratio cleanly through `bt2390_eetf_rgb` (which uses `l_metric = max(R, G, B)` and therefore leaves negative channels untouched until gamut mapping).
- **`scene_hdr.wgsl:286-303` (Path B Step B4):** Guard the denominator `1.0 + black_off / target_peak_pq` with `max(1.0 + black_off / target_peak_pq, 1e-4)` and clamp `black_off` in uniform packing to `(-0.5 * target_peak_pq)..=0.05` so curve inversion cannot occur. Apply the midtone gamma factor as a uniform scalar gain on `maxRGB` PQ (rather than per-channel `pq_rgb <= vec3(target_peak_pq)`) so highlights straddling `target_peak_pq` do not hue-twist.

### 2.5 Perceptual Gamut Mapping & `render_intent` Semantics

Replace linear `(Y, Y, Y)` desaturation in `bt2020_to_rec709_clamped` (`hdr_common.wgsl:133-156`, `capture/hdr_png.rs:312-345`) with **Oklab perceptual gamut compression** (used identically in `scene_hdr.wgsl`, `hdr_output.wgsl`, `capture_blit.wgsl`, and CPU `hdr_png.rs`):

1. **Working space:** Convert linear BT.2020 (normalized by `Y_ref = 1.0` for SDR output, or `Y_ref = target_peak_nits` for HDR output) → CIE XYZ (D65) → LMS (Ottosson $M_1$) → **signed cube-root** (WGSL has no `cbrt()`, and `pow(x, 1.0 / 3.0)` is NaN/undefined for negative LMS values produced by wide-gamut negative RGB channels):
   ```wgsl
   fn signed_cbrt(x: f32) -> f32 {
       let ax = abs(x);
       return select(0.0, select(-1.0, 1.0, x >= 0.0) * pow(max(ax, 1e-30), 1.0 / 3.0), ax > 0.0);
   }
   ```
   → Oklab `(L, a, b)` (Ottosson $M_2$).
2. **In-gamut & unclipped HDR passthrough checks:**
   - Transform to the destination linear RGB space (Rec.709 for SDR outputs/captures, or measured/EDID panel primaries for uncalibrated HDR outputs when `calibration_enabled == false` and panel gamut is narrower than BT.2020).
   - If all destination channels satisfy `c >= 0.0 && c <= 1.0`, return immediately (zero alteration to in-gamut colors).
   - For unclipped HDR `Passthrough` pixels whose luminance exceeds `target_peak_nits` (`max(R, G, B) > 1.0` after normalization), normalize temporarily by `max_rgb = max(R, G, B)` for gamut-boundary testing so wide-gamut highlights are **not** falsely desaturated solely because they exceed `target_peak_nits`, then multiply back by `max_rgb`.
3. **Projection onto destination gamut boundary (arbitrary primaries, hue-preserving):**
   - Guard achromatic inputs where chroma $C = \sqrt{a^2 + b^2} \le 10^{-6}$ (return neutral gray directly; never call `atan2(0.0, 0.0)`).
   - Preserve exact Oklab hue direction $(\cos h, \sin h) = (a / C, b / C)$ (eliminates Abney blue→purple and red→orange shifts caused by linear RGB `(Y, Y, Y)` mixing).
   - Choose anchor lightness $L_0$ (always clamped to `[0.0, 1.0]` so the `t = 0` ray origin `(L_0, 0, 0)` is guaranteed in gamut even when `L < 0` or `L > 1`):
     - For `Relative` / `RelativeBpc`: $L_0 = \text{clamp}(L, 0.0, 1.0)$ (constant-lightness boundary clip).
     - For `Perceptual`: $L_0 = \text{clamp}(\text{mix}(L, 0.5, w_C), 0.0, 1.0)$ blending smoothly toward mid-lightness `0.5` proportionally to chroma excess $w_C$ (do **not** hardcode Ottosson's sRGB-only analytic cusp polynomial when the destination is arbitrary EDID/measured panel primaries).
   - Execute **12-iteration binary search** for $t \in [0, 1]$ along the ray $(L_0, 0, 0) + t \cdot (L - L_0, a, b)$, transforming back via $M_2^{-1} \to (\cdot)^3 \to M_1^{-1} \to \text{XYZ} \to \text{dst RGB}$ and testing `min_c >= 0.0 && max_c <= 1.0`. This is branchless-friendly, NaN-free, works for **any** valid destination RGB matrix, and converges to `< 2.5e-4` accuracy.
4. **`SurfaceColorRenderIntent` semantics** (currently stored in `color_management/manager.rs:391` and hardcoded to `Perceptual` in `frog.rs:260` — fix `frog.rs:129` `SetRenderIntent` as well):

| `SurfaceColorRenderIntent` | Gamut Mapping | Black Point Compensation (BPC) | Diffuse White / Luminance |
| --- | --- | --- | --- |
| `Perceptual` | Soft Oklab shoulder compression toward gamut boundary (smooth roll-off inside boundary). | Enabled (maps source `min_lum_nits` → target `min_luminance_nits` via BT.2390 `E3`). | Applies `reference_lum_nits` adaptation for relative `ext_linear` / `windows_scrgb` surfaces. |
| `Relative` | Hard Oklab boundary clip preserving hue `h` and lightness `L` (in-gamut 1:1 untouched). | Disabled (anchors exact media black without lifting unless output clips below floor). | Media-relative white anchored to target diffuse white / `sdr_white_nits`. |
| `RelativeBpc` | Hard Oklab boundary clip preserving hue `h` and lightness `L` (in-gamut 1:1 untouched). | Enabled (linear XYZ / BT.2390 `E3` black point compensation). | Media-relative white anchored to target diffuse white / `sdr_white_nits`. |

5. **`reference_lum_nits` and `target_primaries` handling:**
   - For `wp_color_management_v1` `ext_linear` / `windows_scrgb` surfaces (`image_desc.rs:596-613`), under `Perceptual` intent scale linear values by `desktop_sdr_white_nits / reference_lum_nits` (when `reference_lum_nits > 1.0`); under `Relative` / `RelativeBpc` preserve exact absolute `1.0 = 80 cd/m²` when `source_max_nits` fits within output headroom. **`reference_lum_nits` scaling MUST NOT alter absolute ST 2084 PQ code values.**
   - Use incoming surface `target_primaries` (when narrower than container primaries, e.g., Display-P3 mastered content carried inside a BT.2020 PQ container) as the default `source_gamut_hint` for perceptual gamut mapping to narrower SDR outputs, avoiding unnecessary desaturation of P3 colors inside a BT.2020 container.

### 2.6 Output Color Description (`output_color_description`) & EDID Primaries

Currently, `KylverState::output_color_description` (`crates/kylver-compositor/src/color_management/mod.rs:277-304`) hardcodes `BT2020_PRIMARIES` for HDR outputs and returns `default_sdr` (Rec.709) for SDR outputs, and `edid_calibration_from_summary` (`mod.rs:435-448`) omits `EdidChromaticity`.

Normative updates:
1. Carry optional `edid_primaries: Option<[[f32; 2]; 4]>` (red, green, blue, white CIE 1931 xy from `crates/kylver-compositor/src/edid.rs:106`) through compositor-internal `ManagedOutput` state (or `OutputSummary`) into `output_color_description`.
2. Priority order for `target_primaries` advertised in `wp_color_management_output_v1` / `wp_color_management_surface_feedback_v1`:
   1. Measured panel primaries from the active calibration profile (Section 4.3), when `calibration_enabled == true`.
   2. `edid_hdr_caps.chromaticity` (when present, valid, non-degenerate triangle with positive area, and `hdr_metadata_mode == HdrMetadataMode::AutoEdid`).
   3. `BT2020_PRIMARIES` (HDR fallback) or `REC709_PRIMARIES` (SDR fallback).
3. On SDR outputs with wide-gamut EDID or measured primaries (e.g., Display-P3 / AdobeRGB), advertise actual `target_primaries` and `min_lum_nits` / `max_lum_nits` when `calibration_enabled == true` or EDID chromaticity is valid so Wayland clients know the true display volume.
4. Keep `primaries` (container encoding) strictly `BT2020` for HDR PQ scanout (`output_hdr_pq`) and `Rec709` (or calibrated target space) for SDR outputs — never conflate container primaries with mastering/panel `target_primaries`.

### 2.7 Output 3D LUT + 1D Shaper Specification (`hdr_output.wgsl`)

#### A. Supported `.cube` File Format & Parser (`crates/kylver-core/src/hdr/lut.rs`)

Pure safe Rust, zero new crate dependencies, zero `unsafe`:

- **Keywords supported:** `TITLE`, `LUT_1D_SIZE`, `LUT_3D_SIZE`, `DOMAIN_MIN`, `DOMAIN_MAX`. Comments starting with `#` and blank lines are ignored.
  - *Extension note:* The Adobe Cube LUT Specification 1.0 forbids `LUT_1D_SIZE` and `LUT_3D_SIZE` in the same file. As an explicit parser extension, accept a combined 1D pre-shaper + 3D LUT in the same file when the 1D table precedes the 3D table; when combined, `DOMAIN_MIN`/`DOMAIN_MAX` apply to the **1D shaper input** (whose output feeds `[0, 1]^3` into the 3D LUT).
- **Size limits:**
  - `LUT_3D_SIZE N`: integer `N` in `17..=65` for production profiles (`33` default, `65` max); internal unit-test constructors MAY accept `2..=65`. Total entries MUST equal $N^3$.
  - Optional `LUT_1D_SIZE M` (pre-shaper): integer `M` in `2..=4096`. Total entries MUST equal $M$.
  - Hard file-size cap: `16 MiB` (`16 * 1024 * 1024` bytes) before parsing to prevent OOM on malformed files.
- **Ordering:** Standard IRIDAS/Adobe `.cube` order: **red varies fastest**, then green, then blue (`index = (b * N + g) * N + r`).
- **Domain defaults:** `DOMAIN_MIN = [0.0, 0.0, 0.0]`, `DOMAIN_MAX = [1.0, 1.0, 1.0]`. Reject any axis where `!min.is_finite() || !max.is_finite() || max <= min + 1e-6`.
- **Sanitization & fail-closed validation:**
  - Reject files containing `NaN`, `±Inf`, truncated data, trailing non-comment garbage, or mismatched entry counts.
  - Clamp output values to `[0.0, 1.0]` for display-encoded PQ/SDR LUTs (allow configurable finite upper bound only for linear HDR LUTs).
  - On any parse, I/O, or validation error, **fail closed**: keep the previous valid LUT (if reloading) or bypass to identity (`calibration_active = false`), log a warning with path and error reason, and surface the error in `HdrCommand::CalibrationStatus` and Settings UI.
- **Packing format for GPU upload:**
  - 3D LUT texture: `wgpu::TextureFormat::Rgba16Float` (guaranteed filterable across all Vulkan devices without requiring `FLOAT32_FILTERABLE`), alpha channel fixed to `1.0`, dimensions `(N, N, N)` (`33³ ≈ 281 KiB`, `65³ ≈ 2.1 MiB`).
  - Precision: binary16 provides `1/2048` step in `[0.5, 1.0)`, `1/4096` in `[0.25, 0.5)`, and `1/16384` in `[0.0625, 0.125)` — strictly finer than 10-bit PQ (`1/1023`) across the displayable range. If a device supports `wgpu::Features::FLOAT32_FILTERABLE`, `Rgba32Float` MAY be used optionally; otherwise `Rgba16Float` is mandatory baseline.
  - Optional 1D pre-shaper texture: `wgpu::TextureDimension::D2` with dimensions `(M, 1)` (height-1 2D texture sampled at `v = 0.5`), format `Rgba16Float`, avoiding `texture_1d` driver quirks across Vulkan implementations.

#### B. Domain Shaper Mapping & Half-Texel Sampling Formula

Input values into `hdr_output.wgsl` depend on the active pipeline mode:
- **HDR scene (`Rgba16Float` linear BT.2020):** `l_nits` is absolute luminance in `cd/m²` (`1.0 = 1.0 cd/m²`).
- **Calibrated SDR scene (`Rgba16Float` intermediate when SDR calibration LUT is active):**
  - `scene_hdr.wgsl` writes **linear BT.2020 `[0.0, 1.0]`** (`1.0 = diffuse white`, **NOT** `cd/m²`), skipping the SDR output tail's `bt2020_to_rec709_clamped` and `encode_sdr_oetf` (`scene_hdr.wgsl:538-547`) so Night Light still operates in linear BT.2020 and no double conversion or double OETF occurs.
  - `hdr_output.wgsl` skips both `bt2390_eetf_rgb` and `/ sdr_white` (`hdr_output.wgsl:149-150`), applies Night Light in linear BT.2020, and then runs the single `BT.2020 -> Rec.709` gamut compression + SDR input OETF inside `lut_shaper_mode == 2u`.
  - Uncalibrated SDR outputs continue using the zero-overhead `SdrFast` (`scene.wgsl`) or existing `SdrWithHdrTonemap` single-pass path without invoking `hdr_output.wgsl`.

Before sampling the 3D LUT, map the input into normalized domain `[0, 1]^3` according to `lut_shaper_mode` (packed in `params_u.y` bits `7..=8`):

1. **`lut_shaper_mode == 0u` (`Linear`):**
   $$u_0 = \text{clamp}(\text{input}, 0.0, 1.0)$$
   *(Used for linear-domain LUTs or normalized `[0, 1]` passthrough.)*
2. **`lut_shaper_mode == 1u` (`Pq`, default for HDR10 calibration):**
   $$u_0 = \text{clamp}\!\left(\text{linear\_to\_pq\_vec3}\!\left(\frac{\max(L_{\text{nits}}, 0)}{10000}\right), 0.0, 1.0\right)$$
   *(Maps 0–10 cd/m² across ~30% of the LUT grid — `PQ⁻¹(10/10000) = 0.2997` — preventing shadow starvation.)*
3. **`lut_shaper_mode == 2u` (`SdrElectrical`, default for calibrated wide-gamut SDR):**
   Convert linear **BT.2020 → Rec.709** (`bt2020_to_rec709_clamped` or Oklab gamut compression from Section 2.5) **before** encoding with the calibration's declared SDR input curve (e.g., `encode_sdr_oetf(lin_709, oetf_mode, oetf_gamma)`) so a `.cube` generated from `sRGB.icm` / `Rec709_Gamma22.icm` receives Rec.709 electrical input, never raw BT.2020 primaries.
4. **Optional 1D pre-shaper:**
   If `shaper_size > 0` ($M$), evaluate with half-texel coordinates:
   $$s_{\text{coord}} = \frac{(M - 1) \cdot \text{clamp}\!\left(\frac{u_0 - d_{\min}}{d_{\max} - d_{\min}}, 0.0, 1.0\right) + 0.5}{M}$$
   $$u_1 = \left(\text{sample2D}(S, (s_{\text{coord}}.r, 0.5)).r,\ \text{sample2D}(S, (s_{\text{coord}}.g, 0.5)).g,\ \text{sample2D}(S, (s_{\text{coord}}.b, 0.5)).b\right)$$
   Otherwise $u_1 = \text{clamp}\!\left(\frac{u_0 - d_{\min}}{d_{\max} - d_{\min}}, 0.0, 1.0\right)$.
5. **Exact half-texel 3D LUT coordinate scaling:**
   For LUT size $N$:
   $$t = \frac{(N - 1) \cdot \text{clamp}(u_1, 0.0, 1.0) + 0.5}{N}$$
   Guarantees `u_1 == 0.0` hits texel center `0` (`0.5 / N`) and `u_1 == 1.0` hits texel center `N - 1` (`(N - 0.5) / N`).
6. **Interpolation contract:**
   - **Baseline:** Hardware trilinear via `textureSampleLevel(cal_lut_3d, cal_lut_sampler, t, 0.0)` with `FilterMode::Linear` and `AddressMode::ClampToEdge`, executed unconditionally outside divergent control flow (required for `naga` uniformity validation, matching `hdr_output.wgsl:105-106`).
   - **Optional tetrahedral interpolation (`FLAG_LUT_TETRAHEDRAL`):** Compute `p = clamp(u_1, 0.0, 1.0) * f32(N - 1u)`, `i0 = vec3<i32>(floor(p))`, `i1 = min(i0 + vec3<i32>(1), vec3<i32>(i32(N) - 1))` (the `min(..., N - 1)` clamp prevents out-of-bounds `(0, 0, 0, 0)` reads at `u_1 == 1.0` on Vulkan), and `f = p - vec3<f32>(i0)`. Fetch `c000 = load(i0)` and `c111 = load(i1)`, then branch on the 6 orderings of `(f.r, f.g, f.b)`:
     - `r >= g >= b`: `c000 + f.r*(load(i1.x,i0.y,i0.z)-c000) + f.g*(load(i1.x,i1.y,i0.z)-load(i1.x,i0.y,i0.z)) + f.b*(c111-load(i1.x,i1.y,i0.z))`
     - `r >= b >= g`: `c000 + f.r*(load(i1.x,i0.y,i0.z)-c000) + f.b*(load(i1.x,i0.y,i1.z)-load(i1.x,i0.y,i0.z)) + f.g*(c111-load(i1.x,i0.y,i1.z))`
     - `b >= r >= g`: `c000 + f.b*(load(i0.x,i0.y,i1.z)-c000) + f.r*(load(i1.x,i0.y,i1.z)-load(i0.x,i0.y,i1.z)) + f.g*(c111-load(i1.x,i0.y,i1.z))`
     - `g >= r >= b`: `c000 + f.g*(load(i0.x,i1.y,i0.z)-c000) + f.r*(load(i1.x,i1.y,i0.z)-load(i0.x,i1.y,i0.z)) + f.b*(c111-load(i1.x,i1.y,i0.z))`
     - `g >= b >= r`: `c000 + f.g*(load(i0.x,i1.y,i0.z)-c000) + f.b*(load(i0.x,i1.y,i1.z)-load(i0.x,i1.y,i0.z)) + f.r*(c111-load(i0.x,i1.y,i1.z))`
     - `b >= g >= r`: `c000 + f.b*(load(i0.x,i0.y,i1.z)-c000) + f.g*(load(i0.x,i1.y,i1.z)-load(i0.x,i0.y,i1.z)) + f.r*(c111-load(i0.x,i1.y,i1.z))`
   - **Output interpretation & `*Srgb` compensation:** When `FLAG_LUT_OUTPUT_IS_ENCODED` is set, skip redundant `linear_to_pq_vec3` (HDR) or `encode_sdr_oetf` (SDR). On `*Srgb` SDR render targets (`FLAG_TARGET_IS_SRGB != 0u`), apply `decode_srgb_piecewise_scalar` so hardware sRGB encoding on write does not double-encode the LUT output.

#### C. Processing Order inside `hdr_output.wgsl`

Normal display scanout order (when `FLAG_RAW_PATCH_BYPASS` is clear):
1. Sample `scene_tex` unconditionally (`textureSampleLevel`, LOD `0.0`), sanitize non-finite values.
2. Apply global software HDR dimmer (`0.25..=1.00`, skipped when `is_offscreen_capture` or raw patch).
3. Apply white-normalized linear BT.2020 Night Light matrix (identity at `>= 6500 K`, skipped when `is_offscreen_capture` or raw patch).
4. Clamp to `[0.0, effective_peak_nits]` (HDR, strict `0.0` floor) or `[0.0, 1.0]` (SDR).
5. **Apply calibration LUT** (when `FLAG_CALIBRATION_LUT_ACTIVE` is set and `!is_offscreen_capture`):
   - `Night Light` and `dimmer` sit **before** the LUT so dimmed/warmed neutral grays still track the panel's calibrated neutral axis.
6. If `!FLAG_LUT_OUTPUT_IS_ENCODED`, encode `linear_to_pq_vec3(l_nits / 10000.0)` (HDR) or `ENCODE_MODE_SDR_SRGB` tail (SDR). If `FLAG_LUT_OUTPUT_IS_ENCODED` and SDR `*Srgb` target, compensate with `decode_srgb_piecewise_scalar`.
7. Apply black-safe purely spatial TPDF dither preserving exact `0.0` and `1.0` endpoints:
   - **`1.0 / 1023.0`** for 10-bit PQ scanout (`ENCODE_MODE_HDR_PQ` on `Rgb10a2Unorm`).
   - **`1.0 / 255.0`** for 8-bit SDR scanout (`ENCODE_MODE_SDR_SRGB` on `Bgra8Unorm` / `Rgba8Unorm`).
8. Apply `FLAG_SWAP_RB` for `XR30`/`AR30` scanout targets.

#### D. GPU Bind-Group & Uniform Layout (`pipelines.rs`, `hdr_output.rs`)

Current `PipelineBindings` (`crates/kylver-gpu/src/compositor/pipelines.rs:64-154`) hardcodes 2 bind groups (`@group(0)` dynamic uniform slab, `@group(1)` `texture_2d<f32>` + `sampler`) for `SCENE`, `COLOR_MATRIX`, and `HDR_OUTPUT`.

Normative extension:
- Extend `ShaderSpec` / `PipelineBindings` with an optional `@group(2)` layout **only** for `HDR_OUTPUT` (leaving `SCENE` and `COLOR_MATRIX` untouched):
  - `@group(2) @binding(0) var cal_lut_3d: texture_3d<f32>;` (`Float { filterable: true }`, `TextureViewDimension::D3`)
  - `@group(2) @binding(1) var cal_shaper_1d: texture_2d<f32>;` (`Float { filterable: true }`, `TextureViewDimension::D2`, dimensions `(M, 1)`)
  - `@group(2) @binding(2) var cal_lut_sampler: sampler;` (`FilterMode::Linear`, `ClampToEdge`)
- Always bind a persistent 1×1×1 dummy `Rgba16Float` 3D texture and 1×1 dummy `Rgba16Float` 2D texture when no LUT is loaded so the pipeline requires zero shader permutations.
- Cache the `@group(2)` `wgpu::BindGroup` keyed by `(output_id, lut_generation: u64)` inside `HdrOutputEncodePass`.
- Extend `HdrOutputUniforms` (`crates/kylver-gpu/src/compositor/hdr_output.rs:71-86`, currently 112 bytes; typical Vulkan `min_uniform_buffer_offset_alignment` is 256 bytes, so adding 80 bytes consumes **zero** extra VRAM per slot):
  - `lut_domain_min: [f32; 4]` — `[dmin_r, dmin_g, dmin_b, lut_size_f32]`
  - `lut_domain_span: [f32; 4]` — `[dmax_r - dmin_r, dmax_g - dmin_g, dmax_b - dmin_b, shaper_size_f32]`
  - `patch_rect_px: [f32; 4]` — `[x, y, width, height]` in physical output pixels (post-transform)
  - `patch_rgb: [f32; 4]` — `[r, g, b, surround_r]` (encoded value when `FLAG_RAW_PATCH_BYPASS` is set)
  - `patch_surround: [f32; 4]` — `[surround_g, surround_b, patch_encoding_f32, 0.0]`
    - `patch_encoding_f32`: `0.0` = `PqBt2020`, `1.0` = `LinearBt2020Nits`, `2.0` = `SdrRgb`.
  - Total: `112 + 80 = 192` bytes (multiple of 16, compile-time asserted `size_of::<HdrOutputUniforms>() == 192`).
- `params_u.y` (`flags`) bit layout:
  - Bits `0..=2` (existing): `FLAG_TARGET_IS_SRGB = 1u << 0`, `FLAG_SWAP_RB = 1u << 1`, `FLAG_HAS_LETTERBOX = 1u << 2`.
  - Bit `3`: `FLAG_CALIBRATION_LUT_ACTIVE = 1u << 3`.
  - Bit `4`: `FLAG_LUT_OUTPUT_IS_ENCODED = 1u << 4`.
  - Bit `5`: `FLAG_LUT_TETRAHEDRAL = 1u << 5`.
  - Bit `6`: `FLAG_RAW_PATCH_BYPASS = 1u << 6`.
  - Bits `7..=8`: `LUT_SHAPER_MODE_SHIFT = 7u`, `LUT_SHAPER_MODE_MASK = 0b11u << 7` (`0u` = `Linear`, `1u` = `Pq`, `2u` = `SdrElectrical`).
- **`compute_hdr_global_hash`** (`crates/kylver-compositor/src/backend/scene/hdr_helpers.rs:470-505`): MUST mix `(lut_active, lut_generation, raw_patch_active, patch_revision, patch_rect_px, patch_rgb, patch_surround)` so damage tracking and cached frames invalidate immediately on any LUT reload or patch update.
- **`resolve_scissors`** (`hdr_output.rs:394-407`): Force full-output redraw (disable `LoadOp::Load` damage scissoring) whenever entering/exiting raw patch mode, changing `lut_generation`, or changing `patch_rect_px`, `patch_rgb`, or `patch_surround`.

### 2.8 Input ICC Profile Ingestion (`wp_image_description_creator_icc_v1`)

Currently, `CreateIccCreator` posts `ManagerError::UnsupportedFeature` (`crates/kylver-compositor/src/color_management/manager.rs:203-209`) and `WpImageDescriptionCreatorIccV1` fails with `ImageDescCause::Unsupported` (`crates/kylver-compositor/src/color_management/image_desc.rs:451-461`).

Normative design using **`moxcms`** (pure Rust, dual-licensed `BSD-3-Clause OR Apache-2.0`, both permitted by `deny.toml:18-30`; `moxcms 0.8.1` is already locked transitively in `Cargo.lock:2306` via `image`, so pin `[workspace.dependencies] moxcms` to match `0.8` to avoid `multiple-versions` warnings):

1. **Crate placement:** Add `moxcms` to `crates/kylver-core/Cargo.toml` behind an **opt-in Cargo feature** (`icc = ["dep:moxcms"]`). Enable `icc` in `kylver-compositor` (and optionally `kylver-services`). Do **not** add `moxcms` to `kylver-tokens`, `kylver-protocol`, or `kylverctl` so the CLI and protocol crates stay minimal.
2. **Protocol compliance & error enums (`color-management-v1.xml`):**
   - `wp_image_description_v1::cause` defines ONLY `LowVersion`, `Unsupported`, `OperatingSystem`, and `NoOutput`.
   - `set_icc_file(fd, offset, length)`:
     - Enforce `AlreadySet` if called twice; `IncompleteSet` on `create` before `set_icc_file`.
     - Enforce `BadFd` if `fd` is not seekable/readable (e.g., pipe/FIFO).
     - Enforce `BadSize` strictly per spec: `length == 0 || length > 32 MiB` (`32 * 1024 * 1024`). Do **not** raise protocol error `BadSize` at `4 MiB` (which would disconnect compliant clients); profiles in `(4 MiB, 32 MiB]` return `failed(ImageDescCause::Unsupported, ...)` on `create`.
     - Enforce `OutOfFile` strictly when `offset.checked_add(length) > file_size` (or overflow).
     - On OS read failures during `pread` / bounded read, return `failed(ImageDescCause::OperatingSystem, ...)`.
   - Always set `allow_info: false` on client-created ICC image descriptions (`wp_image_description_v1::get_information` is forbidden for client-created descriptions).
   - Accept **ICC v2 and v4** profiles of class **`mntr` (Display)** or **`spac` (ColorSpace)** with data color space **`RGB `**. Reject CMYK, Gray, Lab, DeviceLink, Abstract, malformed, or non-finite profiles with `failed(ImageDescCause::Unsupported, ...)`.
3. **Compilation to GPU-executable form (in `kylver-core` behind `feature = "icc"`):**
   - **Fast path (matrix + TRC display profiles):** Per ICC.1:2022, `rXYZ`/`gXYZ`/`bXYZ` tags are **already** chromatically adapted to the **D50 PCS** (NOT media white `wtpt`). For media-relative/perceptual transforms, apply `bradford_adapt_xyz_matrix(D50_XYZ, D65_XYZ)` → `XYZ_D65_to_BT2020` directly (using `wtpt`/`chad` only if un-adapting for ICC-absolute colorimetric intent). Compile 3-channel 1D TRC tables (1024 entries `f32`, or exact parametric/gamma representation when matched within `< 1e-4`).
   - **General path (A2B/LUT ICC v2/v4 profiles):** Sample the `moxcms` float/16-bit transform from profile RGB → D50 PCS → Bradford D65 → linear BT.2020 onto a bounded `33×33×33` `Rgba16Float` 3D LUT (`33³ × 8 B = 287,496 B ≈ 281 KiB` each; max `16` active ICC LUTs ≈ `4.4 MiB` total LRU cache in `kylver-gpu`, keyed by a precomputed SHA-256 digest passed from `kylver-core` / `kylver-compositor` via `sha2.workspace = true`).
4. **Protocol advertising:** Once implemented, advertise `Feature::IccV2V4` in `advertise_manager_capabilities` (`color_management/manager.rs:84-117`).

### 2.9 Direct Scanout, Hardware Cursor & Capture Bypass Rules

| Condition | Direct Scanout | Hardware Cursor | Offscreen Captures / Recordings |
| --- | --- | --- | --- |
| Output calibration LUT active (HDR) | **Blocked** (`ColorTransformRequiresComposite` via `output_hdr_shader_override_active` in `backend/drm/runtime.rs:438-460`) | **Disabled → software cursor** (so cursor receives LUT + matches desktop white/gamma) | **LUT bypassed** (`!is_offscreen_capture && !is_linear_target`) |
| Output calibration LUT active (SDR) | **Blocked** (`has_ctm_color_override = true` in `render.rs:232` OR remove `caps.hdr_enabled &&` gate in `crates/kylver-gpu/src/direct_scanout.rs:381` and `backend/drm/runtime.rs:439`) | **Disabled → software cursor** (when 3D LUT active; optional 1D `GAMMA_LUT` remains hardware-compatible) | **LUT bypassed** (captures remain monitor-independent) |
| Raw calibration patch mode active | **Blocked** unconditionally on target output | **Hidden / suppressed** on target output (cursor must never cross sensor aperture) | **Patch excluded** (when `exclude_capture_ui == true` or `is_offscreen_capture == true`, patch is never emitted; active recordings receive clean desktop or pause/notify) |
| Uncalibrated HDR output | Unchanged (existing gating; note `scanout_eval.rs:519` also checks `!input.caps.hdr_enabled`) | Existing CPU PQ cursor (`cursor_sync.rs:213-275`); note future follow-up to upgrade cursor plane from 8-bit PQ to 10-bit/software option | Unchanged (`capture_blit.wgsl` bypasses `hdr_output.wgsl`) |

Important implementation note on `cursor_sync.rs:479-556`: invoke `sync_all_hw_cursors` on patch enter/exit; when a calibration LUT forces software cursor compositing (or patch mode hides the cursor), `plan_output_cursor_motion_commit` MUST NOT attempt cursor-plane-only atomic moves on that output (it falls back to redraw for software cursor, or `NoOp` while patch hides the cursor).

Important implementation note on **SDR companion PNG OETF** (`capture/hdr_png.rs:349-392`):
- When encoding an HDR→SDR companion PNG or SDR capture via `encode_rgba8_png`, prefer `SdrEotfMode::SrgbPiecewise` (and/or write an explicit PNG `sRGB` / `gAMA` chunk matching the encoding curve: `45455` for `Gamma22`, `41667` for `Gamma24`, `sRGB` intent 0 for `SrgbPiecewise`). Today `encode_rgba8_png` writes no `gAMA` or `sRGB` chunk while `tonemap_f16_to_sdr_rgba8` uses `default_sdr.eotf` (`Gamma22`), lifting shadows slightly in standard sRGB viewers.

---

## 3. Compositor Raw Calibration Patch Protocol (`kylver-protocol`, `kylver-compositor`)

### 3.1 IPC Variants (`crates/kylver-protocol/src/ipc/hdr.rs`)

Add calibration subcommands under `HdrCommand` (dispatched in `crates/kylver-compositor/src/ipc/monitors.rs:170-233`):

```rust
// Additions to HdrCommand in crates/kylver-protocol/src/ipc/hdr.rs
CalibrationStatus {
    output: Option<String>,
},
CalibrationReload {
    output: Option<String>,
},
CalibrationPatchSet {
    output: String,
    session_id: u64,
    encoding: CalibrationPatchEncoding,
    /// Normalized code value in `[0.0, 1.0]` for PQ/SDR, or linear cd/m² in `[0.0, 10000.0]` for LinearBt2020Nits.
    rgb: [f32; 3],
    /// Surround color in the same encoding (default `[0.0, 0.0, 0.0]`).
    surround_rgb: [f32; 3],
    /// Centered square patch area fraction of output area (default `0.10` = 10% window, clamped `0.02..=1.0`).
    window_area_fraction: f32,
    /// When `false` (profiling), bypass output calibration LUT; when `true` (verification), apply active LUT.
    apply_calibration_lut: bool,
    /// Lease TTL in seconds (clamped `1..=60`, renewed by subsequent `CalibrationPatchSet` or heartbeat).
    ttl_secs: u32,
},
CalibrationPatchClear {
    output: String,
    session_id: u64,
},
```

```rust
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CalibrationPatchEncoding {
    /// Raw 10-bit ST 2084 PQ BT.2020 electrical code values `[0.0, 1.0]` (`1.0` = 10,000 nits).
    PqBt2020,
    /// Linear optical BT.2020 luminance `[0.0, 10000.0]` cd/m² (encoded to PQ or clamped cleanly).
    LinearBt2020Nits,
    /// Raw SDR electrical RGB `[0.0, 1.0]` (full range, no EOTF/gamma/CTM).
    SdrRgb,
}
```

### 3.2 Patch Geometry, Polarity Guards & Encoding Rules

- **Polarity validation:** Reject `CalibrationPatchSet` with `ControlResponse::err(...)` when `encoding` mismatches the output's active polarity:
  - On HDR outputs (`hdr_enabled == true`), reject `SdrRgb`.
  - On SDR outputs (`hdr_enabled == false`), reject `PqBt2020` and `LinearBt2020Nits`.
  - When `apply_calibration_lut == true`, require that an active calibration LUT exists for the matching polarity and that its `lut_shaper_mode` matches `encoding` (`Pq` for `PqBt2020`/`LinearBt2020Nits`, `SdrElectrical` for `SdrRgb`).
- Centered square window preserving aspect-neutral area fraction `f = window_area_fraction.clamp(0.02, 1.0)`:
  - Let `(W, H)` be the physical output pixel dimensions (post-transform).
  - Side length in physical pixels: `s = ((W * H) * f).sqrt().round().clamp(64.0, min(W, H))`.
  - Origin: `x = ((W - s) * 0.5).round()`, `y = ((H - s) * 0.5).round()`.
  - Default `f = 0.10` matches standard 10% APL OLED/Mini-LED calibration windows (keeps OLED ABL deterministic and avoids overheating).
- **Encoding inside `hdr_output.wgsl` when `FLAG_RAW_PATCH_BYPASS` is set:**
  - Bypass `dimmer`, `night_light_matrix`, `effective_peak_nits` clamp, and `spatial_tpdf` dither (`dither_scale = 0.0`).
  - `PqBt2020` (`patch_encoding_f32 == 0.0`): emit exact `rgb` (or `surround_rgb` outside `patch_rect_px`) directly in `[0.0, 1.0]`. When `apply_calibration_lut == true`, feed `rgb` directly into the optional 1D shaper + 3D LUT **without** running `linear_to_pq_vec3` (preventing double PQ encoding).
  - `LinearBt2020Nits` (`patch_encoding_f32 == 1.0`): compute `linear_to_pq_vec3(clamp(rgb, 0.0, 10000.0) / 10000.0)` before output (or before the PQ-domain 3D LUT when `apply_calibration_lut == true`).
  - `SdrRgb` (`patch_encoding_f32 == 2.0`): emit exact `rgb` in `[0.0, 1.0]` directly (passing through the SDR 3D LUT if `apply_calibration_lut == true`, and compensating with `decode_srgb_piecewise_scalar` if the render target format itself is `*Srgb`).
  - **ALWAYS apply `FLAG_SWAP_RB`** on `XR30`/`AR30` scanout targets whenever `FLAG_RAW_PATCH_BYPASS` is set — update `hdr_output.rs:187-189` (currently gated strictly on `encode_mode == ENCODE_MODE_HDR_PQ`) so `SdrRgb` raw patches on 10-bit targets are never R/B-inverted either.

### 3.3 Mandatory Safety & Teardown Guarantees

A single active `OutputCalibrationPatchState` lease per physical output is enforced by `kylver-compositor`:
1. **Exclusive ownership:** While a lease is active with `session_id`, requests from another `session_id` return `ControlResponse::err(...)` until cleared or expired.
2. **Session lock (`enforce_lock_entry_lockdown`, `session_lock/input.rs:72-75`):** Immediately clears all active patch leases and forces redraw. Reject all `CalibrationPatchSet` requests while `core.is_locked()` (`ipc/dispatch.rs:39`).
3. **VT switch / session pause (`backend/drm/session_events.rs:214-243`, `handle_session_pause`):** Unconditionally clears all active patch leases and restores normal desktop rendering on resume (`handle_session_activate`).
4. **Output hotplug / disable / mirror / rename / HDR polarity drop:**
   - `KylverState::remove_output` (`state/outputs.rs:159-203`),
   - `cleanup_reconfigured_output_state` (`state/outputs.rs:235-259`) when `!reconf.is_independent || reconf.name_changed`,
   - `dropped_hdr_to_sdr` (`backend/drm/outputs_reconcile.rs:1128-1138`),
   - DPMS power-off:
   All clear the affected output's patch lease immediately.
5. **TTL expiry & disconnect semantics:** Compositor checks lease expiry (`Instant::now() >= lease.expires_at`) on event-loop ticks and clears stale leases automatically, guaranteeing a crashed or killed CLI/Settings process can **never** leave a monitor stuck showing a patch. Because one-shot `kylverctl` commands open short-lived IPC sockets, leases are bounded by `ttl_secs` across sequential CLI commands rather than cleared on socket EOF; persistent Settings wizard sessions explicitly send `CalibrationPatchClear` on cancel, close, or drop.
6. **Emergency user cancel:** Pressing `Escape` (or closing the Settings wizard) clears the patch immediately via `CalibrationPatchClear`; the compositor also binds a fallback compositor-level `Super+Shift+Escape` (or existing cancel hook) if a patch is active and the wizard is unfocused.
7. **Frame settle guarantee:** `CalibrationPatchSet` replies with the committed `frame_seq` / presentation timestamp (or after one VBlank settles when requested), so ArgyllCMS `spotread` waits at least 1–2 display refresh cycles + configurable panel settle delay (default `150 ms` for OLED, `250 ms` for LCD/Mini-LED) before triggering the colorimeter read.

---

## 4. ArgyllCMS Orchestration & Profile Persistence

### 4.1 Crate Layering & Placement

Respecting `deny.toml` (`kylver-compositor`, `kylver`, and `kylverctl` MUST NOT depend on `kylver-services`; `kylverctl` stays free of `tokio`, `zbus`, `kylver-core`, and GPU crates):

| Responsibility | Crate / Path | Dependencies Added | Rationale |
| --- | --- | --- | --- |
| Schema (`OutputHdrConfig` fields, patch structs, `sanitize.rs`) | `crates/kylver-tokens/src/hdr/` | None | Shared across every layer. |
| Shared calibration patch-list presets | `crates/kylver-tokens/src/hdr/calibration.rs` | None | Single source of truth for CLI & Settings sweeps. |
| IPC contract (`CalibrationPatchSet`, `CalibrationStatus`, etc.) | `crates/kylver-protocol/src/ipc/hdr.rs` | None | Minimal serde wire types. |
| Pure `.cube` 1D/3D LUT parser, validator & $\Delta E_{2000}$ / $\Delta E_{ITP}$ math | `crates/kylver-core/src/hdr/lut.rs` | None | Shared by `kylver-gpu`, `kylver-compositor`, `kylver-services`. |
| Pure-Rust ICC v2/v4 parser & LUT compiler | `crates/kylver-core/src/hdr/icc.rs` (`feature = "icc"`) | `moxcms` (`0.8`, opt-in), `sha2` (opt-in) | Reuses `moxcms 0.8.1` already in `Cargo.lock`; keeps `kylver-tokens`, `kylver-protocol`, `kylverctl` minimal. |
| GPU 3D LUT + shaper + raw patch bypass | `crates/kylver-gpu/src/compositor/hdr_output.rs`, `pipelines.rs`, `shaders/hdr_output.wgsl` | None (precomputed SHA-256 digest passed in; or `sha2.workspace = true`) | Single-pass scanout encode. |
| Patch lease manager, LUT reload, atomic persistence | `crates/kylver-compositor/src/hdr_store/`, `ipc/monitors.rs`, `backend/drm/` | None (enables `kylver-core/icc`) | Authoritative runtime state. |
| Async ArgyllCMS subprocess runner & transport | `crates/kylver-services/src/calibration/` | None (`tokio::process`) | Mirrors `monitor/transport.rs`; avoids `io_host`'s 30 s cap. |
| Guided calibration wizard UI | `crates/kylver-settings/src/pages/displays/hdr_calibration.rs`, `state/hdr.rs`, `host/` | None | Thin Elm UI over `kylver-services` + IPC. |
| Thin sync CLI (`status`, `patch`, `reload`, optional sync `calibrate`/`verify`) | `crates/kylverctl/src/cli/hdr/` | None | Uses `std::process::Command` + compositor IPC only; zero `tokio`/`kylver-services`. |

### 4.2 Profile Persistence & Monitor Identity Binding

Currently, `hdr_store` (`crates/kylver-compositor/src/hdr_store/mod.rs:790-831`) matches outputs only by `name` + `serial` — it does not yet use `MonitorIdentity` / `MonitorKey` (which already exist at `crates/kylver-tokens/src/monitor.rs:84-104, 159` and are populated by DRM connectors at `crates/kylver-compositor/src/backend/drm/connectors.rs:507-525`).

Normative schema additions to `OutputHdrConfig` (`crates/kylver-tokens/src/hdr/types.rs:413-462`, mirrored in `OutputHdrPatch` and `sanitize.rs`):

```toml
# ~/.config/kylver/hdr.toml
[[outputs]]
name = "DP-1"
serial = "ABC123456"
# Optional calibration fields (all default cleanly when absent)
calibration_enabled = true
calibration_profile = "profiles/DEL-U2723QE-ABC123456-hdr.cube"
calibration_sdr_profile = "profiles/DEL-U2723QE-ABC123456-sdr.cube"
calibration_ccss = "OLED_QD_Samsung.ccss"
calibration_tetrahedral = false
calibration_peak_nits = 987.4       # Measured peak luminance from last run
calibration_min_nits = 0.0002       # Measured black floor from last run
calibration_avg_de2000 = 0.62       # Last verification average ΔE2000
calibration_max_de2000 = 1.84       # Last verification max ΔE2000
calibration_updated_at = "2026-12-22T15:00:00Z"
```

Path safety & storage rules:
- Profiles live under `$XDG_CONFIG_HOME/kylver/profiles/` (default `~/.config/kylver/profiles/`).
- `calibration_profile` / `calibration_sdr_profile` **MUST** resolve canonically inside `$XDG_CONFIG_HOME/kylver/profiles/` (reject `..` traversal, symlinks escaping the profile directory, or non-regular files).
- Atomic writes follow `hdr_store`'s temp-file + rename pattern (`write_atomic`, `hdr_store/mod.rs:833-855`).
- Migrate `hdr_store` output matching to adopt `MonitorIdentity` / `MonitorKey` (per [Multi-Monitor Identity & Topology](./multi-monitor-identity-and-topology.md)) so identical serial-less displays do not collide on a shared calibration profile. Until that migration lands, key default filenames by `<make>-<model>-<serial-or-edid-hash>-<hdr|sdr>.cube` and fall back strictly to exact `serial` match (never attach a calibration profile from another physical panel by connector name alone if a different serial is connected).
- Store companion metadata alongside each `.cube` (`<stem>.meta.json` containing measured `primaries_xy`, `white_point_xy`, `peak_nits`, `min_nits`, `avg_de2000`, `max_de2000`, `ccss`, `argyll_version`, `patch_count`, `timestamp`) so `output_color_description` (Section 2.6) can advertise exact measured panel primaries.

### 4.3 ArgyllCMS Subprocess Contract (`crates/kylver-services/src/calibration/`)

Follow the exact trait + mock pattern of `crates/kylver-services/src/monitor/transport.rs` (`DdcTransport` / `DdcutilTransport` / `InMemoryDdcTransport`):

- Trait: `CalibrationTransport` with `probe_tools()`, `probe_sensor()`, `list_ccss()`, `measure_spot(...)`, `run_colprof(...)`, `run_collink(...)`.
- Implementations: `ArgyllTransport` (`tokio::process::Command` with `kill_on_drop(true)`, dedicated cancellation token, streaming stdout/stderr line parser — **not** `io_host::process`, whose `MAX_PROCESS_TIMEOUT_MS` is `30_000` ms) and `InMemoryCalibrationTransport` (deterministic unit/UI test mock).
- Required host binaries discovered on `PATH`: `spotread`, `colprof`, `collink` (ArgyllCMS >= 3.0 recommended for Calibrite Display Pro HL / Plus HL support). Optional: `oeminst` / system CCSS directories (`/usr/share/color/argyll/ref/`, `/usr/share/DisplayCAL/corrections/`, `~/.local/share/DisplayCAL/corrections/`).

Verified CLI invocation contract:

1. **Sensor spot measurement (`spotread`):**
   ```text
   Persistent session: spotread -e -x [-y <display_type>] [-X <correction.ccss>]
   One-shot / probe:   spotread -e -O -x [-y <display_type>] [-X <correction.ccss>]
   ```
   - `-e`: emissive display measurement mode (absolute XYZ in cd/m²).
   - `-O`: streamlined single calibration/measurement mode that exits after one reading (use for one-shot/probe invocations, **omit** for persistent newline-triggered sessions).
   - `-x`: emit `Yxy:` coordinates alongside `Result is XYZ:`.
   - `-X <file.ccss>`: apply spectral correction matching panel technology (WOLED, QD-OLED, Mini-LED quantum dot, WLED, PFS phosphor).
   - **Persistent session vs. one-shot `-N`:** Prefer keeping a single interactive `spotread` process alive across a full patch sweep (omitting `-O` and sending trigger newlines to stdin after each patch settles) to avoid USB reopen overhead (~0.5–1.5 s per patch, or 3–5 min per 200-patch sweep). If falling back to one-shot invocations, pass `-O` and add `-N` only after the initial calibration reading on instruments that retain dark calibration across processes (such as i1Display Pro / Calibrite HL, which use an internal shutter rather than a manual cap).
   - Machine parsing: parse `Result is XYZ:\s+([\d.eE+-]+)\s+([\d.eE+-]+)\s+([\d.eE+-]+)` (and optional `Yxy:` line); enforce finite values, bounded per-reading timeout (`15 s`, allowing OLED ultra-low-light adaptive integration), and clean stderr classification (no instrument, USB permission/udev rule missing, calibration cap/shutter error, timeout).
   - Note: `spotread -e` writes absolute `Y` in `cd/m²`.

2. **Profile generation (`colprof`):**
   Write measured patches to a standard CGATS `.ti3` text file with required headers (`CTI3`, `DESCRIPTOR`, `ORIGINATOR`, `DEVICE_CLASS "DISPLAY"`, `COLOR_REP "RGB_XYZ"`, `LUMINANCE_XYZ_CDM2`, `NUMBER_OF_FIELDS 7`, `NUMBER_OF_SETS <count>`) and all 7 fields:
   ```text
   SAMPLE_ID RGB_R RGB_G RGB_B XYZ_X XYZ_Y XYZ_Z
   ```
   (`RGB_*` normalized `0.0..=100.0` matching ArgyllCMS `.ti3` convention). Invoke:
   ```text
   # Default for HDR10 PQ & non-additive OLED/Mini-LED responses (XYZ cLUT + real fallback matrix):
   colprof -v -qh -aX <out_base>
   # Alternative for diagnostic strict-cLUT testing (XYZ cLUT + dummy swapped R/G fallback matrix):
   colprof -v -qh -ax <out_base>
   # Alternative for well-behaved additive SDR displays (independent shaper + matrix):
   colprof -v -qh -as <out_base>
   ```
   - `-qh`: high quality (`-qu` is explicitly discouraged by ArgyllCMS docs for negligible gain vs massive CPU time).
   - **Never** pass `-am` (linear gamma-1.0 matrix only, intended for RAW cameras) or `-bn` (omits the B2A table required by `collink` and standard ICC CMMs).
   - Always pass `-O <out_base>.icm` explicitly (on Linux, `colprof` defaults to writing `.icc` instead of `.icm` when `-O` is omitted).
   - Produces `<out_base>.icm` (ICC display profile with both A2B and B2A tables).
   - **Profiling sweep requirements for non-additive OLED/WRGB panels:**
     - The `.ti3` dataset **MUST** include exact `[0, 0, 0]` black and `[100, 100, 100]` (`100%`) white plus the 8 RGB cube corners (`colprof` rejects datasets without a white patch).
     - Use a uniform electrical PQ 3D grid (e.g. `6×6×6` at `[0.0, 0.20, 0.40, 0.60, 0.80, 1.0]`) plus near-neutral off-axis perturbations (`±3%` around `R = G = B`) to capture WOLED white-subpixel handoff slopes without spline ringing.
     - Interleave dark and bright patches during capture (alternating low/high APL) so OLED thermal/ABL state stays uniform across the sweep, and discard 1 initial warmup `spotread` reading before recording patch 1 so startup/shutter transients never lift OLED black.

3. **3D `.cube` LUT generation (`collink`):**
   Synthesize a clean ideal source ICC profile inside the calibration workspace (or bundle reference ICC profiles under `/usr/share/kylver/profiles/`):
   - **`Rec2020_ST2084_PQ.icm` (HDR10):** D50-adapted BT.2020 `rXYZ/gXYZ/bXYZ`, **unadapted D65 `wtpt`** (`0.950455, 1.0, 1.089050` — using D50 in `wtpt` shifts `collink -ia` white toward 5000 K), `bkpt = 0`, 4096-entry ST 2084 PQ `curv` scaled to the measured `(100%, 100%, 100%)` white patch luminance, and `lumi` matching that exact white-patch luminance (matching `colprof`'s normalized display `lumi`).
   - **`sRGB.icm` / `Rec709_Gamma22.icm` (SDR):** Standard Rec.709 primaries adapted to D50 PCS with D65 `wtpt`, `bkpt = 0`, and IEC sRGB or pure gamma 2.2 TRC.
   Invoke:
   ```text
   # HDR10 PQ calibration (absolute colorimetric preserves PQ luminance scale; note `-G` before another flag, never directly before src.icm):
   collink -v -qh -3c -G -ia -r <33|65> <src_profile.icm> <display_profile.icm> <devlink.icm>
   # SDR calibration (relative colorimetric with optional BT.1886 black-point mapping `-B` ONLY for SDR BT.1886):
   collink -v -qh -3c -G -ir -r <33|65> [-B] <src_profile.icm> <display_profile.icm> <devlink.icm>
   ```
   - `-3c`: IRIDAS `.cube` 3D LUT format (NOT `-3m` madVR or `-3e` eeColor). Emits a sidecar `.cube` file alongside `<devlink.icm>` (the exact sidecar filename MUST be verified against the installed ArgyllCMS version during implementation and moved atomically into `~/.config/kylver/profiles/`).
   - `-G`: inverse-A2B gamut mapping from source container volume into the measured display gamut. **Place `-G` before another flag** (such as `-ia` / `-ir`), never immediately before `<src_profile.icm>`, because `-G [src.gam]` takes an optional filename argument.
   - **Never** pass `-ir` from a 10,000-nit source ICC to a 1,000-nit display profile without matched-peak scaling — relative colorimetric scales all absolute PQ luminances down by 10× (~3.3 stops). Use `-ia` (absolute colorimetric) or a matched-peak source ICC for HDR10 PQ.
   - **Never** pass `-B` for HDR10 PQ LUTs (ArgyllCMS `-B` applies SDR BT.1886 gamma 2.4 black-point handling).
   - `-r 33` (fast default, ~15 s compute, `~281 KiB` GPU `Rgba16Float`) or `-r 65` (precision mode, `~2.1 MiB` GPU `Rgba16Float`).
   - Post-process / validate output `.cube` through `kylver-core::hdr::lut::parse_cube` before atomic install into `~/.config/kylver/profiles/`.

4. **Verification Sweep & $\Delta E_{2000}$ / $\Delta E_{ITP}$ Math:**
   Re-measure an independent verification patch set (never identical to the profiling grid — e.g., 24–48 patches spanning grayscale ramp 0–100%, BT.2020/P3/Rec.709 primaries, secondaries, skin tones, and low-luminance shadow checks) with `apply_calibration_lut: true`.
   - **Shared reference white $(X_n, Y_n, Z_n)$:** Both target and measured XYZ (from `spotread -e` in `cd/m²`) MUST be converted to CIELAB $L^*a^*b^*$ using the **same** D65 reference white $(X_n, Y_n, Z_n)$:
     - For SDR verification: $Y_n =$ target/measured diffuse peak white (`cd/m²`, e.g., `203.0`).
     - For relative HDR verification: $Y_n =$ measured display peak luminance (`cd/m²`, same value for both target and measured; **never** mix adapted target XYZ with unadapted measured XYZ, and **never** use $Y_n = 100$ on a 1000-nit panel or $Y_n = 10000$ for SDR ranges).
   - Compute CIE **$\Delta E_{2000}$** (CIEDE2000) in `kylver-core::hdr::lut` (and optionally ITU-R BT.2124 **$\Delta E_{ITP}$** for HDR absolute perceptual uniformity across dark shadows to peak highlights).
   - Record **PQ EOTF tracking error** ($\Delta L_{\%}$ and absolute cd/m² error across 0.1, 1, 10, 50, 100, 203, 400, 600, 1000 nits up to measured peak) and **correlated color temperature (CCT)** error along the neutral ramp.
   - Emit structured summary: `{ avg_de2000, max_de2000, p95_de2000, avg_de_itp, max_de_itp, white_point_cct_k, white_point_de2000, peak_nits, min_nits, eotf_max_error_pct, patches: [...] }`.

---

## 5. Settings UI State Machine & Acceptance Criteria

### 5.1 Pure Elm Calibration Wizard State (`kylver-settings`)

New submodule `crates/kylver-settings/src/pages/displays/hdr_calibration.rs` integrated into `pages/displays.rs` under `HDR OUTPUT & CALIBRATION`, backed by state in `crates/kylver-settings/src/state/hdr.rs` and trait methods in `crates/kylver-settings/src/host/trait_def.rs` (implemented for both `InMemorySettingsHost` and `LiveSettingsHost`).

Wizard states:

```text
Idle
  -> PreflightCheck     (probe ArgyllCMS binaries, USB sensor, udev access, active output HDR state)
  -> SelectCorrection   (panel tech / CCSS file picker, patch window size 5%/10%/18%, LUT size 33/65, target mode HDR/SDR)
  -> HardwareAdjust     (live repeating spotread on 100%/white patch: show RGB gain balance, CCT, cd/m², peak check & DTM warning)
  -> Measuring          (automated patch sweep with progress bar, ETA, live measured vs target preview, Cancel button)
  -> Computing          (colprof + collink -3c + .cube parse validation)
  -> Verifying          (independent verification sweep with apply_calibration_lut: true -> ΔE2000 report)
  -> ReviewAndActivate  (compare Before/After ΔE2000, Activate Profile / Discard / Re-run)
  -> Error { reason, recoverable }
```

Invariants:
- Transitions are pure functions over `(CalibrationWizardState, CalibrationEvent)` so every transition and cancel path is unit-testable with `InMemorySettingsHost` and `InMemoryCalibrationTransport`.
- Any transition to `Idle`, `Error`, window close, or output disconnect unconditionally sends `CalibrationPatchClear`.
- While `Measuring` / `Verifying` is active, disable sleep/idle DPMS and block conflicting HDR popover mutations for the target output (and show a clear warning banner if the output's HDR mode or resolution changes mid-run, aborting cleanly).
- **Wizard UX & duration transparency:**
  - Surface upfront duration estimates before capture and on the `33³` vs. `65³` LUT selector (265-patch OLED capture ~5–8 min; `colprof` ~1 min; `collink` `33³` ~15–20 s vs. `65³` ~2–3 min), with live patch progress/ETA during `Measuring` and explicit `colprof` / `collink` sub-stage status during `Computing`.
  - When preflight detects a USB/HID permission error, present an actionable `udev` hint covering both `SUBSYSTEM=="usb"` and `SUBSYSTEM=="hidraw"` with `TAG+="uaccess"`, and scan `/usr/share/argyllcms/ref` alongside `/usr/share/color/argyll/ref` and DisplayCAL correction dirs.
  - On `ReviewAndActivate`, display both in-gamut/in-peak and full-container $\Delta E_{2000}$, and offer to align `peak_luminance_nits`, `min_luminance_nits`, and neutral SDR/HDR defaults (`accurate-rec709`, `saturation = 1.0`, `contrast = 1.0`, `inverse_tone_map = "off"`) when activating the profile.
  - Expose an outside-the-wizard Enable/Disable calibration LUT switch and tetrahedral toggle on the Displays HDR card whenever a `.cube` profile is configured.

### 5.2 Acceptance Criteria & Test Matrix

| Layer | Test Type | Verification Criteria |
| --- | --- | --- |
| `kylver-core::hdr::lut` | Unit tests | Parses valid 1D+3D / 3D-only `.cube` (17, 33, 65); verifies red-fastest indexing, `DOMAIN_MIN`/`DOMAIN_MAX`; rejects `NaN`/`Inf`, size `<17` or `>65` (for prod loader), `>16 MiB`, truncated files, non-monotonic domain; CIEDE2000 matches Sharma/Wu/Dalal reference test vectors to `< 1e-4`. |
| `kylver-core::hdr::color` | Unit tests | BT.1886 black-lift exact match vs ITU reference table (including $L_B = 0$ collapse to `Gamma24`); BT.2390-10 `minLum` clamp `<= 0.25`, `E3` monotonicity, zero-input continuity (`L_min_tgt` when `> 0.0005`), and true-black bypass; HLG pre-$\text{OETF}^{-1}$ black lift gives exactly $L_B$ at $E' = 0$; Oklab gamut compression preserves hue angle $h$ within `< 0.5°`, handles negative LMS via signed `cbrt`, and keeps in-gamut colors `< 1e-4` untouched. |
| `kylver-core::hdr::icc` | Unit tests (`--features icc`) | Parses valid ICC v2/v4 matrix-TRC (D50 PCS → D65 adaptation) and LUT display profiles; rejects CMYK/DeviceLink/corrupt/oversized (`>4 MiB` via `ImageDescCause::Unsupported`, `>32 MiB` via `BadSize`) profiles cleanly; sets `allow_info: false`. |
| `kylver-gpu` | Headless GPU shader tests | `hdr_output.wgsl` tests verifying half-texel boundary exactness (`0.0 -> texel 0`, `1.0 -> texel N-1`), PQ shaper round-trip, SDR `OUTPUT_IS_SDR` unit & `BT.2020 -> Rec.709` pre-shaper order + `1/255` dither + `*Srgb` compensation, tetrahedral vs trilinear neutral ramp smoothness (including `u_1 == 1.0` bounds clamp), raw patch bypass ignoring dimmer/Night Light/LUT/double-PQ while preserving `FLAG_SWAP_RB` on **both** `PqBt2020` and `SdrRgb`, and `scene_hdr.wgsl` explicit `SrgbPiecewise`/`CompoundPower24` vs untagged `Gamma22` differentiation. |
| `kylver-compositor` | Headless integration tests | Patch lease exclusivity, polarity mismatch rejection, TTL expiry auto-clear, clear on session lock / VT pause / output remove / disable / mirror / HDR drop; direct-scanout blocked on active LUT (both HDR and SDR) and active patch; hardware cursor disabled/hidden when LUT or patch active (`sync_all_hw_cursors` invoked on enter/exit); offscreen capture/recording excludes both LUT and patch; `output_color_description` advertises EDID/measured primaries. |
| `kylver-services` & `kylver-settings` | Mocked E2E tests | `InMemoryCalibrationTransport` drives full wizard state machine (`PreflightCheck` → `ReviewAndActivate`), cancel mid-sweep clears patch, malformed `spotread` stdout surfaces clean error, missing `udev`/sensor handled gracefully, `.cube` traversal path rejected. |
| Hardware (colorimeter) | Physical panel verification | On a deterministic HDR10 display (DTM off, matching CCSS): calibrated **average $\Delta E_{2000} < 1.0$**, **max $\Delta E_{2000} < 2.5$**, grayscale CCT within **±100 K** of D65, PQ EOTF tracking within **±3%** from 10 nits to panel knee. |
