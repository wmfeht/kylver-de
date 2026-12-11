# Engineering Proposal: HDR, Wide Gamut & Color Management for Kylver (Stage D)

> [!NOTE]
> Grounded strictly against `origin/stage-b/integration` (`smithay 0.7.0`, `wayland-protocols 0.32.13`, `drm 0.14.1`, `wgpu 30.0.2`, `ash 0.38.0`). All crate layering, `unsafe` quarantine, `kylver-shell` 0 MiB GPU memory, `kylver-ssd` purity, and headless `llvmpipe` CI invariants from [workspace.md](../architecture/workspace.md) and [stage-b-vulkan-compositor.md](./stage-b-vulkan-compositor.md) are preserved.
>
> **Sequencing with [Stage C (Multi-Monitor, Fractional Scaling & VRR)](./stage-c-multimonitor-scaling-vrr.md):** Pure GPU/color-math and protocol waves (`WP-D1`–`WP-D5`) can run in parallel with Stage C; backend DRM integration (`WP-D6`–`WP-D7`) mounts directly onto Stage C's per-output `OutputId` / `OutputRuntime` seam so mixed SDR+HDR multi-monitor sessions work from day one without refactoring `drm.rs` twice.

---

## 1. Executive Summary & Current Stage B Baseline

Stage B replaced Kylver's legacy GLES/Smithay renderer with a unified, single-`vkQueueSubmit` Vulkan/`wgpu` compositor (`kylver-gpu` + `StageBSceneHost`), hardware cursor & multi-plane KMS overlay promotion (`WP-B12`), and hardware DRM CRTC `CTM` Night Light offload (`WP-B13`). That architecture provides an ideal foundation for true High Dynamic Range (HDR), Wide Color Gamut (WCG), and end-to-end color management without forking Smithay or compromising Kylver's single-submission frame budget.

### Audit of Existing Foundations on `origin/stage-b/integration`

| Subsystem | What Already Exists on `origin/stage-b/integration` | Concrete Gaps Blocking HDR / WCG / CM |
| --- | --- | --- |
| **Pixel Formats & DMA-BUF Probe** (`crates/kylver-gpu/src/format_table.rs`, `device.rs`, `crates/kylver-compositor/src/syncobj.rs`) | `CLIENT_FORMAT_TABLE` and `PROBED_DRM_FORMATS` already include 8-bit (`AR24`/`XR24`/`AB24`/`XB24`) **and 10-bit packed UNORM** (`AR30`/`XR30`/`AB30`/`XB30` → `vk::Format::A2R10G10B10_UNORM_PACK32` / `A2B10G10R10_UNORM_PACK32` → `wgpu::TextureFormat::Rgb10a2Unorm` with `ClientFormatInfo::swaps_red_blue()`). `build_overlay_plane_caps` in `drm.rs` already recognizes 10-bit and FP16 alpha FourCCs. | FP16 DMA-BUFs (`AB4H`/`XB4H`, `vk::Format::R16G16B16A16_SFLOAT`, `wgpu::TextureFormat::Rgba16Float`) are explicitly unmapped (`wgpu_format_to_fourcc(Rgba16Float, _)` returns `None`, asserted in unit tests). YCbCr (`NV12`, `P010`) is unmapped. `ShmPixelFormat` is 8-bit only. |
| **Scene & Blur Shaders** (`crates/kylver-gpu/src/shaders/{scene.wgsl,blur.wgsl}`, `compositor.rs`, `backdrop_blur.rs`) | `SceneCompositor` batches textured quads, solid rects, and in-compositor Rune SSD overlays in one `CommandEncoder` with lazy per-format pipeline caching. `BackdropBlurPipeline` caches per-format ping-pong scratch targets and already has a `sanitize_color_for_target(rgba, target_format.is_srgb())` helper. `StageBSceneHost` already has a `PooledRenderTarget` (`intermediate_target`) seam. | All composition, alpha blending, and frosted-glass Gaussian blur execute directly in **unmanaged, non-linear sRGB code-value space** into `Bgra8Unorm`/`Rgba8Unorm`. No per-surface EOTF decode, primaries conversion, SDR reference-white scaling, tone mapping, gamut mapping, OETF output encode, or dithering. |
| **Shell Panels & SSD** (`panel_host.rs`, `compositor.rs`, `decoration_host.rs`, `kylver-tokens/src/color.rs`) | `MemfdPanelHost`, `SsdSurfaceTarget`, and `DecorationRenderHost` render Rune `Instance` streams into `rune::render::OFFSCREEN_FORMAT` (`wgpu::TextureFormat::Rgba8Unorm`). `kylver-tokens::Rgba` defines all theme tokens as sRGB `[0.0, 1.0]`. `kylver-shell` stays strictly 0 MiB GPU. | No color metadata tags distinguish SDR Rune panels/SSD/solid-rects from HDR client surfaces when compositing onto an HDR output, nor do they apply SDR reference-white scaling or pure gamma 2.2 linearization. |
| **Wayland Protocols** (`Cargo.lock`, `crates/kylver-compositor/src/state.rs`) | **`wayland-protocols 0.32.13` is already locked in `Cargo.lock`** and ships generated bindings for both `wp::color_management::v1` and `wp::color_representation::v1` under the `staging` feature. `kylver-compositor` already registers custom Wayland globals directly via `wayland-server` `GlobalDispatch`/`Dispatch` (`shell_protocol.rs`, `rune_surface.rs`, `capture.rs`). | `smithay 0.7.0` has no upstream color-management delegate. `wp_color_manager_v1` and `wp_color_representation_manager_v1` are not advertised, and `KylverState` / `ResolvedSurfaceBuffer` track zero per-surface or per-output color descriptions. |
| **DRM/KMS Output & Night Light** (`crates/kylver-compositor/src/backend/drm.rs`, `ctm.rs`) | `DrmCtmController` implements safe, deduplicated, leak-free CRTC `"CTM"` S31.32 blob management with VT pause/shutdown `reset()`. Atomic multi-plane commits, hardware cursor planes, and `IN_FENCE_FD` explicit sync are wired in `drm.rs`. | `PREFERRED_SCANOUT_FOURCCS` is hardcoded to 8-bit (`Xrgb8888`, `Argb8888`, `Xbgr8888`, `Abgr8888`). No EDID CTA-861.3 HDR/colorimetry parsing. No KMS connector `"Colorspace"`, `"HDR_OUTPUT_METADATA"`, or `"max bpc"` programming. `DrmCtmController` is not yet wired to live Night Light state (`has_ctm_color_override: false` hardcoded) and cannot safely run on PQ-encoded scanout frames without degamma/gamma or `COLOROP`. |
| **Direct Scanout & Overlays** (`crates/kylver-gpu/src/direct_scanout.rs`, `drm.rs`) | Pure policy functions `evaluate_direct_scanout` and `evaluate_multi_plane_scanout` gate fullscreen Direct Scanout and `blur_px == 0` HUD overlay promotion. | Zero color-space / HDR metadata compatibility checks. Promoting an 8-bit sRGB Rune HUD or sRGB hardware cursor plane over a 10-bit PQ HDR fullscreen game would produce corrupted/dim colors in KMS blending. |
| **Capture & Screencopy** (`crates/kylver-gpu/src/capture_readback.rs`, `crates/kylver-compositor/src/capture.rs`, `backend/scene.rs`) | `AsyncCaptureReadback` copies composited output directly (zero re-render) or renders a capture-filtered frame into a pooled `Rgba8Unorm` target for PNG, `ffmpeg`, and `zwlr_screencopy_v1`. | `CapturePixelFormat::from_wgpu_format` rejects `Rgb10a2Unorm` and `Rgba16Float`. Raw-copying an HDR PQ/BT.2020 output into sRGB PNG / H.264 / `zwlr_screencopy` fails or yields washed-out/blown-out captures. |
| **Monitor Config & IPC** (`monitors.rs`, `kylver-protocol/src/ipc.rs`, `kylver-settings`) | `SavedMonitorConfig`, `PendingOutputChange`, and `OutputSummary` persist and expose mode, scale, transform, layout, and mirroring. | No HDR/WCG toggle, `color_mode`, `sdr_brightness_nits`, `sdr_eotf`, `max_bpc`, `icc_profile`, Night Light temperature, or EDID HDR capability reporting in `monitors.toml`, `kylver-protocol`, or `kylver-settings`. |

---

## 2. Target Architecture

### Core Pipeline Principle: Linear Working Space + Output-Boundary Encoding (with SDR Fast-Path)

When an output runs in **Color-Managed / WCG / HDR mode** (or has any surface whose color description differs from the output's native color space, or has software Night Light / ICC calibration active), `StageBSceneHost` executes inside the **exact same single `wgpu::CommandEncoder` and single `vkQueueSubmit`**:

1. **Working Buffer (`Rgba16Float`, Extended Linear Rec.2020, `1.0 = 1.0 cd/m²`)**: Every scene layer — Wayland client surfaces (8-bit, 10-bit PQ/HLG, FP16 scRGB), `kylver-shell` Rune panels, `kylver-ssd` chrome, wallpaper, and solid scrims — is converted on the fly in `scene.wgsl` into **linear Rec.2020 physical luminance (`cd/m²`)** and alpha-blended in linear light.
2. **Linear-Light Frosted-Glass Blur**: `BackdropBlurPipeline` blurs scissor-clipped regions directly in the `Rgba16Float` linear Rec.2020 working buffer, eliminating gamma-space dark fringes and PQ-space luminance distortion.
3. **Output-Boundary Color Pass (`OutputColorPass`)**: A single fullscreen triangle pass converts the `Rgba16Float` working buffer to the active scanout target (`Rgb10a2Unorm` 10-bit PQ/SDR or `Bgra8Unorm`/`Rgba8Unorm` 8-bit SDR or `Rgba16Float` FP16): applying Night Light white-point adaptation (when not offloaded), gamut mapping, HDR tone mapping, output OETF (or ICC 3D LUT), and TPDF dithering.
4. **SDR Zero-Overhead Bypass Fast-Path**: When an output is in standard unmanaged SDR mode (`sRGB`, 8-bit, no HDR/WCG surfaces, no ICC profile, and either no Night Light or hardware CRTC `CTM` active), `StageBSceneHost` bypasses the `Rgba16Float` working buffer and `OutputColorPass` entirely, preserving Stage B's exact 0-extra-pass power/bandwidth footprint on SDR laptops.

```mermaid
flowchart TD
    subgraph Inputs["Scene Inputs (Per-Surface Color Metadata)"]
        WClient["Wayland / XWayland Surface\n(wp_color_management_v1 + wp_color_representation_v1)\nAR24 / AR30 / AB30 / AB4H (FP16)"]
        ShellPanel["kylver-shell Rune Panels\n(MemfdPanelHost: Rgba8Unorm SDR, 0 MiB shell GPU)"]
        SsdChrome["kylver-ssd & Luau Decorations\n(Rgba8Unorm SDR + kylver-tokens sRGB)"]
    end

    subgraph WorkingPass["Single CommandEncoder: Linear Working Space (Rgba16Float, Linear Rec.2020, 1.0 = 1 cd/m2)"]
        SceneShader["SceneCompositor (scene.wgsl)\n1. Channel swizzle + alpha mode\n2. Per-surface EOTF decode (PQ / HLG / Gamma2.2 / sRGB / ExtLinear)\n3. Primaries -> Rec.2020 3x3 matrix\n4. Luminance scale (SDR * sdr_white_nits, scRGB * 80 * ratio)\n5. Optional per-surface tone-map to output envelope\n6. Premultiply & linear-light alpha blend"]
        BlurPass["BackdropBlurPipeline (blur.wgsl)\nScissor-clipped 2-pass Gaussian blur in linear Rec.2020\n+ linearized tint/shadow * sdr_white_nits"]
        SceneShader --> BlurPass
        BlurPass --> SceneShader
    end

    subgraph DirectPath["Zero-Copy Direct Scanout Path (0 GPU Composite Passes)"]
        DSGate["evaluate_multi_plane_scanout\nMatches BT.2020+PQ + envelope + no SW Night Light\n+ compatible overlays / PQ-encoded cursor"]
    end

    subgraph OutputBoundary["Output-Boundary Encode Pass (output_color.wgsl)"]
        OutEncode["OutputColorPass\n1. SW Night Light chromatic adaptation (if active)\n2. Gamut mapping (Rec.2020 -> Display Primaries)\n3. Display tone mapping (BT.2408 Hermite knee)\n4. OETF encode (ST.2084 PQ / HLG / Gamma2.2 / sRGB / ICC 3D LUT)\n5. 1-LSB TPDF dithering"]
        ScanoutTarget["ScanoutSwapchain (GBM DMA-BUF)\nPrimary: XRGB2101010 / XBGR2101010 (10-bit)\nFallback: XRGB8888 (SDR) or XBGR16161616F (FP16)"]
        KmsCommit["DRM/KMS Atomic Commit\nColorspace=BT2020_RGB + HDR_OUTPUT_METADATA\n+ max bpc=10 + optional COLOROP"]
        OutEncode --> ScanoutTarget --> KmsCommit
    end

    subgraph CaptureBoundary["Capture HDR-to-SDR Branch (capture_tonemap.wgsl)"]
        CapToneMap["CaptureToneMapPass\nLinear Rec.2020 -> SDR white preserved\n+ BT.2408 highlight roll-off -> sRGB gamut + OETF"]
        CapReadback["AsyncCaptureReadback (Rgba8Unorm)\nPNG / ffmpeg H.264 / zwlr_screencopy_v1"]
        CapToneMap --> CapReadback
    end

    WClient --> SceneShader
    WClient -. "Eligible fullscreen HDR10" .-> DSGate
    DSGate --> KmsCommit
    ShellPanel --> SceneShader
    SsdChrome --> SceneShader
    SceneShader --> OutEncode
    SceneShader -. "When capture due" .-> CapToneMap
```

---

## 3. Key Technical Design Decisions & Tradeoffs

### 3.1 Working Color Space: `Rgba16Float` Linear Rec.2020 (`1.0 = 1.0 cd/m²`) vs Alternatives

| Option | Dynamic Range & Precision | Wide Gamut Handling | Frosted-Glass Blur & Alpha Blending | Bandwidth / `llvmpipe` Support | Verdict |
| --- | --- | --- | --- | --- | --- |
| **`Rgba16Float` Linear Rec.2020 (`1.0 = 1.0 cd/m²`)** | Normalized FP16 spans `6.1e-5` to `65504 cd/m²`. Full 11-bit mantissa (~0.05% relative error) across the entire `0.0001..10000 nits` PQ range—**80× better dark-end precision** than scRGB (`1.0 = 80 nits`, where `0.005 nits` hits the `6.1e-5` subnormal cliff). | Rec.2020 encompasses sRGB, Display-P3, and AdobeRGB strictly in positive `[0, ∞)` coordinates; negative values only occur for imaginary/XYZ-edge colors and are preserved cleanly in signed FP16. | Physically exact optical blending and Gaussian blur; no dark fringes between saturated colors; no PQ non-linear blur distortion. | 8 B/px (4K = 66 MiB; only 1 working target + scissor-clipped blur scratch). Core WebGPU/Vulkan 1.0 filterable & renderable on RADV, ANV, NVIDIA, and `llvmpipe`. | **Recommended** |
| `Rgba16Float` Linear scRGB (`1.0 = 80 nits`, sRGB primaries) | `0.005 nits = 6.25e-5` sits right at the FP16 normal/subnormal floor; dark OLED near-black gradients lose bits. | Display-P3 and Rec.2020 saturated colors require negative RGB channels, complicating premultiplied alpha clamping and blur clamping. | Physically linear, but negative channels can produce artifacts in naive `max(c, 0.0)` filters. | Same 8 B/px as Linear Rec.2020. | Rejected as internal space (supported as client input via `ext_linear` + sRGB primaries) |
| `Rgb10a2Unorm` 10-bit PQ Intermediate | Good perceptual distribution, 4 B/px, but **non-linear**. | Positive Rec.2020 only. | **Broken** for alpha blending (only 2-bit alpha!) and **broken** for Gaussian blur (averaging PQ code values massively boosts dark halos and shifts chroma). | Half bandwidth of FP16, but forces per-pass decode/encode overhead. | Rejected as working space (**Recommended as KMS scanout target**) |

**Key implementation details:**
- **Single allocation per output**: `StageBSceneHost` reuses its existing `PooledRenderTarget` (`intermediate_target`) upgraded to `wgpu::TextureFormat::Rgba16Float` when color management/HDR is active.
- **Premultiplied optical alpha**: In `Rgba16Float` linear space, `scene.wgsl` decodes RGB to linear luminance *before* premultiplying by alpha (for straight-alpha or `premultiplied_electrical` Wayland surfaces, un-premultiply electrical RGB by `max(a, 1e-6)` before EOTF decode, then re-premultiply in linear light!). Doing EOTF directly on electrical-premultiplied pixels causes dark/bright outlines around anti-aliased Rune text and rounded corners.
- **Negative/NaN hygiene**: Clamp `NaN`/`Inf` at shader ingest (`select(0.0, c, c == c)` / finite clamp `[-65000.0, 65000.0]`) so a misbehaving FP16 client buffer can never poison the Gaussian blur accumulator across the screen.

---

### 3.2 SDR-in-HDR Brightness, Transfer Function & Unified Chrome Handling

A primary failure mode of early desktop HDR implementations (notably Windows 11 DWM and early Hyprland/KWin builds) is **washed-out SDR shadows and inconsistent UI chrome brightness**.

#### Transfer Function: Pure Power `gamma 2.2` as Default SDR EOTF
- Most desktop monitors and SDR content authored over the past 25 years target a **pure power-law `2.2` EOTF** (`L = V^2.2`), whereas the IEC 61966-2-1 **piecewise sRGB** curve has a linear toe (`V / 12.92` for `V ≤ 0.04045`).
- At code value `0.05` (typical dark-mode UI surfaces like Kylver's `#0d0f14`), piecewise sRGB emits **`~2.8×` more light** than `gamma 2.2`, visibly washing out dark themes and shadows on OLED panels.
- **Decision (matching KWin & `wp-color-management-v1` guidance)**:
  - Default unmanaged SDR EOTF to **`gamma 2.2`** (`pow(max(v, 0.0), 2.2)`).
  - Expose a per-output configurable `sdr_eotf` setting (`Gamma22` default, `SrgbPiecewise` for strict IEC compliance, `Gamma24` for dark-room BT.1886 workflows).
  - Clients that explicitly attach a `wp_image_description_v1` with `tf_named = srgb` vs `tf_named = gamma22` are honored faithfully per their declared transfer function.

#### Reference White Scaling (`sdr_reference_white_nits`)
- Follow **ITU-R BT.2408-7** (`203 cd/m²` default reference white) with a user-configurable per-output slider in `monitors.toml` / `kylver-settings` spanning **`80..=500 cd/m²`** (clamped to `≤ display_max_luminance_nits`).
- Optional **SDR Saturation / Gamut Boost** (`sdr_saturation: f32`, default `1.0`, range `0.5..=1.5` or sRGB→native interpolation) can be supported cleanly as a single 3×3 matrix blend in `scene.wgsl`, avoiding the Hyprland pitfall where SDR boost accidentally skipped decoration shaders.

#### Consistent Treatment of All Four SDR Sources in Kylver
1. **Unmanaged Wayland / XWayland clients**: Treated as sRGB primaries + output `sdr_eotf` + `sdr_reference_white_nits` + `premultiplied_electrical` alpha.
2. **Out-of-process `kylver-shell` Rune panels (`MemfdPanelHost`)**: Continue rendering into `rune::render::OFFSCREEN_FORMAT` (`Rgba8Unorm`) — **`kylver-shell` stays 100% SDR and 0 MiB GPU memory**. In `scene.wgsl`, `SceneTextureKey::ShellPanel` quads are tagged with `SurfaceColorDesc::sdr_desktop()`, un-premultiplied, decoded with `sdr_eotf`, converted sRGB → Rec.2020, scaled by `sdr_reference_white_nits`, and re-premultiplied in linear light.
3. **In-compositor `kylver-ssd` & Luau Decorations (`SsdSurfaceTarget`, `DecorationRenderHost`)**: Rendered identically into `OFFSCREEN_FORMAT` (`Rgba8Unorm`) and tagged `SurfaceColorDesc::sdr_desktop()` in `SceneCompositor` — **zero changes required in `kylver-ssd`**, preserving its Smithay/Vulkan-free invariant.
4. **Solid Rects, Clear Colors & Frosted-Glass Blur Tints/Shadows**: `SceneItem::SolidRect`, `SceneFrame::clear_color`, and `BackdropBlurRegion::{tint_rgba, shadow_color}` all originate from sRGB `kylver-tokens::Rgba`. When targeting the `Rgba16Float` linear Rec.2020 working buffer, the host converts them with the **exact same `sdr_eotf` + sRGB→Rec.2020 matrix + `sdr_reference_white_nits` scale** (replacing `backdrop_blur.rs`'s current `target_format.is_srgb()` check with an explicit `TargetColorSpace` parameter). Result: Rune panels, SSD borders, backdrop scrims, and frosted-glass tints match pixel-for-pixel in brightness and hue across SDR and HDR modes.

---

### 3.3 Wayland Protocol Integration (`wp-color-management-v1` & `wp-color-representation-v1`)

#### Zero-Fork Integration Strategy
- `Cargo.lock` already locks **`wayland-protocols 0.32.13`**, which ships server bindings for both `wayland_protocols::wp::color_management::v1::server` and `wayland_protocols::wp::color_representation::v1::server` behind `features = ["server", "staging"]`.
- Because `smithay 0.7.0` does not yet include upstream color-management delegates, `kylver-compositor` will implement both protocols directly in a dedicated, 100% safe module `crates/kylver-compositor/src/color_management.rs` (matching the exact `GlobalDispatch`/`Dispatch` pattern already proven in `shell_protocol.rs`, `rune_surface.rs`, and `capture.rs`), attaching surface color state via Smithay's `compositor::with_states` `CachedState` mechanism (double-buffered, atomically committed on `wl_surface::commit`, just like `DrmSyncobjCachedState`).
- When Smithay upstream merges PR #1143 in a future release, the internal `SurfaceColorDescription` model maps 1:1 to Smithay's types without touching `kylver-gpu`.

#### `wp_color_management_v1` Capability Profile

| Protocol Element | Phase 1 (Parametric HDR/WCG) | Phase 2 (ICC & Full Calibration) |
| --- | --- | --- |
| **Features** | `parametric`, `set_primaries`, `set_tf_power`, `set_luminances`, `set_mastering_display_primaries`, `extended_target_volume`, `windows_scrgb` | Add `icc_v2_v4` (client ICC input + output ICC profiles) |
| **Rendering Intents** | `perceptual`, `relative`, `relative_bpc`, `absolute`, `saturation` | Same (with ICC `B2A`/`A2B` intent table selection) |
| **Primaries** | `srgb`, `pal_m`, `pal`, `ntsc`, `generic_film`, `bt2020`, `cie1931_xyz`, `dci_p3`, `display_p3`, `adobe_rgb` + custom chromaticities (`set_primaries` in `1/1_000_000` units) | Same |
| **Transfer Functions** | `gamma22`, `gamma28`, `srgb`, `ext_srgb`, `ext_linear`, `st2084_pq`, `hlg`, `bt1886`, `compound_power_2_4` + custom `set_tf_power` | Same |
| **Output & Feedback** | `wp_color_management_output_v1` (emits `image_description_changed` on mode/HDR/luminance change) and `wp_color_management_surface_feedback_v1` (`preferred_changed` per surface's primary output, supplying actual EDID peak/min luminance + `sdr_reference_white_nits` so games like Proton/vkd3d-proton and `mpv` tone-map natively to the display!) | Same + `icc_file` fd export on `get_information` when output uses an ICC profile |

#### `wp_color_representation_v1` Scope
- **Alpha modes**: `premultiplied_electrical` (default for legacy Wayland), `premultiplied_optical` (critical for HDR Vulkan/OpenGL games & video players blending in linear light!), `straight` (maps cleanly to existing `FLAG_TEXTURE_IS_STRAIGHT_ALPHA`).
- **Coefficients & Range** (Phase 1 stub / Phase 2 YCbCr): Advertise `identity` + `full` immediately for RGB formats; add `bt709` / `bt2020` + `limited`/`full` when `NV12`/`P010` multi-planar DMA-BUF import is added in Wave C6.

---

### 3.4 DRM/KMS HDR Activation, EDID Parsing, Night Light & `COLOROP` Outlook

#### Pure-Rust EDID + CTA-861.3 Parser (vs `libdisplay-info`)
- **Decision**: Implement a pure-Rust, zero-`unsafe` EDID + CTA-861.3 parser (`crates/kylver-compositor/src/edid.rs`) reading the connector's `"EDID"` property blob via `drm::control::Device::get_property_blob`.
- **Rationale**:
  1. Preserves `unsafe_code = "deny"` in `kylver-compositor` (zero C FFI).
  2. Eliminates `libdisplay-info` distro ABI skew (`0.1.x` on Ubuntu 24.04 vs `0.2`/`0.3` on Fedora/Arch, which broke out-of-tree COSMIC HDR builds).
  3. Zero new external dependencies in `deny.toml`.
  4. The required CTA-861.3 binary structures are compact and well-specified (~250 LoC):
     - **Base EDID bytes `25..34`**: Native panel CIE 1931 red/green/blue/white chromaticities (10-bit fixed point), enabling accurate wide-gamut SDR clamping even on non-HDR wide-gamut laptop panels (Display-P3 OLED/IPS)!
     - **CTA-861 Extension (`0x02`) Colorimetry Data Block (Extended Tag `0x05`)**: `BT2020RGB` (`bit 7`), `BT2020YCC` (`bit 6`), `DCI-P3`.
     - **CTA-861.3 HDR Static Metadata Data Block (Extended Tag `0x06`)**: Supported EOTFs (`SDR`, `HDR`, `SMPTE ST 2084`, `HLG`), Static Metadata Type 1 flag, `desired_content_max_luminance = 50 * 2^(CV / 32)`, `desired_content_max_frame_avg = 50 * 2^(CV / 32)`, and `desired_content_min_luminance = max_lum * (CV / 255)^2 / 100`.
     - Sanity fallbacks when monitor EDID reports `CV == 0` (common on budget HDR400 monitors): default `max_luminance = 400 cd/m²`, `min_luminance = 0.05 cd/m²`, overridable in `monitors.toml`.

#### KMS Connector Signaling & Atomic Commit Safety
To activate HDR on a DRM connector (`crates/kylver-compositor/src/hdr_drm.rs`):
1. **Probe connector properties** at connector init: `"Colorspace"`, `"HDR_OUTPUT_METADATA"`, `"max bpc"`, `"EDID"`.
2. **Select scanout format**: Extend `PREFERRED_SCANOUT_FOURCCS` in `drm.rs` to be mode-driven:
   - **HDR / 10-bit WCG mode**: `[Fourcc::Xrgb2101010, Fourcc::Xbgr2101010, Fourcc::Argb2101010, Fourcc::Abgr2101010]` (and optional `Xbgr16161616f` fallback if 10-bit is absent on the primary plane). Note that `XRGB2101010` maps to `vk::Format::A2R10G10B10_UNORM_PACK32` which `wgpu` writes as `Rgb10a2Unorm` (`A2B10G10R10`) — so `OutputColorPass` sets `FLAG_OUT_SWAP_RB` when rendering into `XRGB2101010`/`ARGB2101010` (avoiding any red/blue swap bug on Intel/AMD primary planes that prefer `XR30` over `XB30`!).
   - **Standard SDR mode**: Keep existing 8-bit preference `[Xrgb8888, Argb8888, Xbgr8888, Abgr8888]` (or 10-bit when user opts into `bit_depth = 10` for banding-free SDR).
3. **Serialize `HDR_OUTPUT_METADATA` blob** in pure safe Rust (`#[repr(C)]` exact layout matching `struct hdr_output_metadata` / `struct hdr_metadata_infoframe` from Linux UAPI `drm_mode.h`, 32 bytes total, `metadata_type = 0` = `HDMI_STATIC_METADATA_TYPE1`, `eotf = 2` = `SMPTE_ST2084`, primaries in `1/50000` units, max mastering luminance in `1 cd/m²`, min in `1/10000 cd/m²`, `max_cll`, `max_fall`).
4. **Atomic `TEST_ONLY` + Rollback**:
   - Set `"max bpc"` to `min(requested_bpc, prop_max)` (skip cleanly if the connector doesn't expose `"max bpc"`, e.g. NVIDIA DisplayPort connectors).
   - Set `"Colorspace"` to `"BT2020_RGB"` (for HDR/BT.2020) or `"Default"` (for SDR).
   - Set `"HDR_OUTPUT_METADATA"` to the created blob ID (for HDR) or `0` (for SDR).
   - Run an atomic **`TEST_ONLY | ALLOW_MODESET`** commit (via `drm::control::Device::atomic_commit` or Smithay's `DrmSurface` modeset commit) with the new 10-bit GBM swapchain framebuffer. If `TEST_ONLY` fails (e.g., DP 1.2 link bandwidth exceeded without DSC, or driver rejects `Colorspace`), immediately destroy the blob, restore `"Colorspace" = "Default"` / `"HDR_OUTPUT_METADATA" = 0`, fall back to 8-bit SDR swapchain, and report a structured `HdrTransitionRejected(reason)` in `OutputSummary` so `kylver-settings` explains why HDR could not engage.
   - **VT Pause / Shutdown**: Mirror `DrmCtmController::reset()` — reset `"HDR_OUTPUT_METADATA"` to `0`, `"Colorspace"` to `"Default"`, and destroy all owned metadata blobs on VT switch pause and compositor exit so the TTY console is never left stuck in BT.2020 PQ mode.

#### Night Light (`DrmCtmController`) Interaction in HDR
- **In SDR**: `DrmCtmController` continues offloading the 3×3 S31.32 Night Light matrix to CRTC hardware (`has_ctm_color_override = false`), keeping Direct Scanout active (`0` GPU passes). Note: `ColorTransformMatrix::from_kelvin` in `ctm.rs` currently computes Tanner Helland sRGB-like gains; we should upgrade its math to compute linear-light Bradford/white-point gains for linear working space while keeping `from_kelvin` deterministic.
- **In HDR (without `COLOROP`)**: Legacy DRM CRTC `"CTM"` is **unsafe on PQ-encoded scanout buffers** because multiplying PQ code values by a 3×3 matrix shifts hue nonlinearly and lifts shadows, and legacy 1D `DEGAMMA_LUT`/`GAMMA_LUT` tables lack precision for PQ's steep near-black slope.
  - **Policy**: Whenever an output is in HDR mode and Night Light is active (`kelvin != 6500`), Kylver calls `ctm.reset(&drm, crtc)` (clearing CRTC `"CTM"` to bypass `0`), applies Night Light as a **linear-light white-point transform inside `OutputColorPass`** (reducing effective peak luminance proportionally to the warmest channel gain so highlights never clip or hue-shift, matching KWin's design), and sets `OutputScanoutCaps::has_ctm_color_override = true` so Direct Scanout cleanly disengages while Night Light is active.
- **Linux 6.19+/7.0 DRM Color Pipeline API (`COLOROP`) Outlook**:
  - The upstream **DRM Color Pipeline API** (`DRM_CLIENT_CAP_PLANE_COLOR_PIPELINE`, per-plane `COLOR_PIPELINE` enum property walking chained `drm_colorop` objects: enumerated EOTF/OETF curves, 1D LUTs, 3×3/3×4 matrices, 17³ 3D LUTs) landed in Linux 6.19/7.0 (`amdgpu` / `vkms` first, Intel/NVIDIA following).
  - By keeping color pipeline selection behind a small `DrmColorOffload` trait in `crates/kylver-compositor/src/hdr_drm.rs`, Wave C6 can dynamically discover `COLOR_PIPELINE` chains on kernels ≥ 6.19/7.0 to offload:
    1. Per-plane SDR→HDR (`gamma2.2 → 3×3 matrix + SDR white scale → PQ`) so SDR Rune HUD overlays scan out directly over fullscreen HDR games with `0` GPU compositing passes.
    2. Hardware Night Light / tone-mapping LUTs on the primary plane during fullscreen HDR Direct Scanout.

---

### 3.5 Direct Scanout, Multi-Plane Overlays & Hardware Cursor in HDR

Extending `crates/kylver-gpu/src/direct_scanout.rs` (100% pure, Smithay-free policy) with explicit color descriptors prevents subtle corruption bugs:

1. **Fullscreen HDR Primary-Plane Direct Scanout (`0` GPU passes)**:
   - Add `OutputColorCaps` (active primaries, transfer function, `max_luminance_nits`, `min_luminance_nits`, `requires_compositor_color_pass: bool`) to `OutputScanoutCaps`, and `SurfaceColorMeta` (primaries, transfer function, `max_cll`, `max_fall`, `alpha_mode`) to `ScanoutCandidateSurface`.
   - Add `DirectScanoutFallbackReason::ColorSpaceMismatch` and `DirectScanoutFallbackReason::ToneMappingRequired`.
   - **Eligibility**: A fullscreen HDR10 game/video (`BT.2020` + `ST.2084 PQ`, `XRGB2101010`/`XBGR2101010`/`ARGB2101010`/`ABGR2101010`) scans out directly at `0` GPU composite passes when:
     - Output is active in `BT.2020` + `ST.2084 PQ`,
     - No software-only post-processing is active (`!has_ctm_color_override`, no software ICC 3D LUT),
     - Client's `max_cll` (if set) fits within the display's peak luminance tolerance (or `prefer_client_tonemapping` is enabled when the client already received our display's `preferred_image_description`).
   - **Flicker-free metadata strategy**: Prefer keeping `HDR_OUTPUT_METADATA` stable at the display's EDID capabilities (advertised via `wp_color_management_surface_feedback_v1::preferred_changed`) rather than mutating `HDR_OUTPUT_METADATA` on every window focus change, avoiding HDMI/DP black-screen modeset renegotiation flickers on alt-tab.
   - **FP16 scRGB clients (`R16G16B16A16_SFLOAT` + `ext_linear`)**: Cannot scan out directly to a `BT2020_RGB + PQ` link without `COLOROP`; rejected cleanly with `ColorSpaceMismatch` and routed through our 1-submit `SceneCompositor` → `OutputColorPass` (`< 1 ms`).
2. **SDR Rune HUD / Toast Overlay Promotion Over Fullscreen HDR**:
   - KMS blends hardware overlay planes directly in framebuffer code-value space. Scanning out an 8-bit sRGB `MemfdPanelHost` HUD over a 10-bit PQ HDR game would corrupt HUD brightness and colors.
   - **Phase 1 (Safe Default)**: `evaluate_multi_plane_scanout` requires `overlay.color_space == output.wire_color_space` (unless hardware `COLOROP` is active on that overlay plane). When an SDR Rune OSD/toast appears over an HDR game, `evaluate_multi_plane_scanout` falls back cleanly to the single-`vkQueueSubmit` GPU composite path for the duration of the toast, then returns to 0-pass HDR Direct Scanout the instant the toast hides.
   - **Phase 2 (Optional Zero-Composite HDR HUD Overlay)**: For persistent non-blurred HUDs (FPS counter), `MemfdPanelHost` can optionally run a tiny scissor-sized `OutputColorPass` into a 10-bit PQ overlay target (or use `COLOROP` on kernel ≥ 6.19/7.0), restoring 0-scene-composite multi-plane scanout even in HDR.
3. **Hardware Cursor Plane (`DrmHardwareCursor`) in HDR**:
   - Scanning out an sRGB `ARGB8888` cursor bitmap directly on `DRM_PLANE_TYPE_CURSOR` over a PQ HDR output makes the cursor appear overly dim/grey with incorrect primaries.
   - **Fix**: When the output is in HDR mode, `DrmHardwareCursor` pre-encodes the cursor sprite (both Kylver's default arrow and client `wl_surface` cursors) on CPU (64×64 = 4096 pixels, `< 30 µs` on cursor-shape change only!) from sRGB → linear Rec.2020 × `sdr_reference_white_nits` → ST.2084 PQ (preferring `ARGB2101010` cursor plane if supported, or TPDF-dithered PQ `ARGB8888` otherwise — falling back to composited cursor if cursor plane format causes visible quantization).

---

### 3.6 Screenshot, Screen Recording & `zwlr_screencopy_v1` HDR→SDR Tone Mapping

Current `StageBSceneHost::capture_region_sync_for_state` (`backend/scene.rs:2507`) reuses `rendered_output` directly via `AsyncCaptureReadback`, which only supports `Rgba8Unorm`/`Bgra8Unorm`. On an HDR output, raw-copying `Rgb10a2Unorm` (PQ/BT.2020) would both fail format validation and yield unusable washed-out captures.

**Design**:
1. **Disable raw scanout reuse in HDR mode**: `can_reuse_rendered_output` returns `false` whenever `output_color_mode != SdrUnmanaged` (forcing capture through the tone-mapped branch).
2. **Reuse the `Rgba16Float` Linear Working Buffer (Zero Redundant Scene Re-Render)**:
   - On composited HDR frames where `exclude_capture_ui` is satisfied and cursor inclusion matches, `StageBSceneHost` already has the fully composited **linear Rec.2020 `Rgba16Float`** working buffer right before `OutputColorPass`!
   - When a screenshot, `zwlr_screencopy_v1`, or due video recording frame is active, encode a single lightweight **`CaptureToneMapPass`** (`capture_tonemap.wgsl`) from the `Rgba16Float` working buffer into a pooled `Rgba8Unorm` capture texture inside the **same `CommandEncoder`**, followed immediately by `AsyncCaptureReadback::encode_copy` (non-blocking double-buffered staging for 60 fps recording!).
   - During **HDR Direct Scanout** (where no `Rgba16Float` working buffer was rendered), `capture_region_sync_for_state` renders the fullscreen client surface into the `Rgba16Float` working buffer (or directly runs `CaptureToneMapPass` sampling the client's PQ/BT.2020 DMA-BUF), then reads back `Rgba8Unorm`.
3. **SDR-Faithful Tone-Mapping Curve (`capture_tonemap.wgsl`)**:
   - Normalize linear Rec.2020 luminance by `sdr_reference_white_nits` (`Y_rel = Y / sdr_white_nits`).
   - Preserve `[0.0, 0.85]` (or `[0.0, 1.0]` when no pixels exceed SDR white / based on content `max_cll`) linearly so **SDR desktop windows, Rune bars, and text have identical RGB pixel values in HDR screenshots as in SDR screenshots**.
   - Smoothly roll off HDR highlights (`Y_rel > knee`, e.g. `BT.2408` Hermite EETF spline in luminance/maxRGB with gentle highlight desaturation) into `[knee, 1.0]`, convert Rec.2020 → sRGB with chroma-preserving soft gamut clipping, and encode standard sRGB OETF into `Rgba8Unorm`.
4. **Future HDR-Native Capture Seam**: Structure capture output behind `enum CaptureColorTarget { SdrSrgb8, /* Future: HdrPq10 { max_cll, max_fall } */ }` so future 10-bit HEVC/AV1 HDR recordings (`ffmpeg -pix_fmt p010le -color_primaries bt2020 -color_trc smpte2084`) and HDR PNGs (`cICP` chunk) plug straight into the same pipeline.

---

## 4. Phased Work Packages & Dependency DAG

All Work Packages preserve every invariant in [workspace.md](../architecture/workspace.md) and `deny.toml`:
- `kylver-core` stays pure (zero Smithay/Vulkan/Rune).
- `kylver-shell` stays 0 MiB GPU memory (`FontSmoothing::Off`, no `kylver-gpu` dep).
- `kylver-ssd` stays 100% safe, Smithay/Vulkan-free.
- `unsafe_code = "deny"` everywhere except existing quarantined GPU FFI submodules in `kylver-gpu`.
- Every WP compiles and passes full headless `llvmpipe` tests (`mise run test`).

```mermaid
flowchart LR
    D1["WP-D1\nColor Math & Format Table\n(kylver-gpu)"]
    D2["WP-D2\nLinear Working Space &\nScene/Blur Shaders (kylver-gpu)"]
    D3["WP-D3\nOutputColorPass &\nCaptureToneMapPass (kylver-gpu)"]
    D4["WP-D4\nPure-Rust EDID CTA-861.3\n& KMS HDR Controller (compositor)"]
    D5["WP-D5\nWayland wp-color-management-v1\n& color-representation-v1 (compositor)"]
    D6["WP-D6\nStageBSceneHost & DRM/Nested\nEnd-to-End Wiring (compositor)"]
    D7["WP-D7\nHDR Direct Scanout, Overlays,\nCursor & Night Light (gpu + comp)"]
    D8["WP-D8\nMonitor Config, IPC &\nkylver-settings HDR UI"]
    D9["WP-D9\nICC v2/v4 Profiles & 3D LUT\nSupport (P2)"]
    D10["WP-D10\nDRM COLOROP Offload &\nYCbCr P010/NV12 (P2)"]

    D1 --> D2
    D1 --> D3
    D2 --> D3
    D1 --> D4
    D1 --> D5
    D3 --> D6
    D4 --> D6
    D5 --> D6
    D6 --> D7
    D6 --> D8
    D6 --> D9
    D7 --> D10
```

### Wave D1 — Color Foundations & Formats (Parallelizable Core)

#### `WP-D1`: Color Primitives, Math Kernel & FP16 Format Support
- **Owns:** `crates/kylver-gpu/src/color.rs` (new, 100% safe), `crates/kylver-gpu/src/format_table.rs`, `crates/kylver-gpu/src/device.rs`, `crates/kylver-gpu/src/scanout_target.rs`
- **Depends on:** Stage B (`origin/stage-b/integration`)
- **Tasks:**
  1. Add `DRM_FORMAT_ABGR16161616F` (`AB4H`) and `DRM_FORMAT_XBGR16161616F` (`XB4H`) → `vk::Format::R16G16B16A16_SFLOAT` → `wgpu::TextureFormat::Rgba16Float` (`bytes_per_pixel: 8`) to `CLIENT_FORMAT_TABLE`, `PROBED_DRM_FORMATS`, and reverse lookups in `format_table.rs` and `device.rs`. Ensure `scanout_target.rs` validates 10-bit (`AR30`/`XR30`/`AB30`/`XB30`) and FP16 (`AB4H`/`XB4H`) scanout slots cleanly.
  2. Define backend-agnostic, 100% safe color IR in `crates/kylver-gpu/src/color.rs`:
     - `ColorPrimaries` (`Srgb`, `DisplayP3`, `Bt2020`, `AdobeRgb`, `CieXyz`, `Custom { r, g, b, w }`) + exact CIE 1931 xy → 3×3 RGB↔XYZ↔Rec.2020 matrices (with Bradford chromatic adaptation when white point != D65).
     - `TransferFunction` (`Gamma22`, `Gamma28`, `SrgbPiecewise`, `ExtSrgb`, `ExtLinear`, `St2084Pq`, `Hlg`, `Bt1886`, `Power(f32)`).
     - `SurfaceColorDesc` (primaries, transfer function, `min_luminance`, `max_luminance`, `reference_white`, `max_cll`, `max_fall`, `AlphaEncoding::{PremultipliedElectrical, PremultipliedOptical, Straight}`, `RenderingIntent`).
     - `OutputColorConfig` (wire primaries, wire TF, display `min_luminance`/`max_luminance`, `sdr_reference_white_nits`, `sdr_eotf`, `sdr_saturation`, `night_light_kelvin`, `ColorMode::{SdrUnmanaged, SdrColorManaged, WideColorGamut, HdrPq}`).
     - CPU reference functions for ST.2084 PQ EOTF/OETF, HLG, sRGB/Gamma2.2, BT.2408 Hermite EETF, and Night Light linear white-point matrices (used both for host uniform precomputation and golden shader validation).
- **Done criteria:** Zero `unsafe` added; `format_table` tests updated for 10 formats (8-bit + 10-bit + FP16); `color.rs` unit tests verify matrix inversions (`< 1e-6`), PQ roundtrip (`< 1e-5`), and Bradford white-point preservation.

### Wave D2 — Linear GPU Pipeline & Shaders (`kylver-gpu`)

#### `WP-D2`: Linear Rec.2020 `SceneCompositor` & `BackdropBlurPipeline`
- **Owns:** `crates/kylver-gpu/src/shaders/{scene.wgsl,blur.wgsl}`, `crates/kylver-gpu/src/compositor.rs`, `crates/kylver-gpu/src/backdrop_blur.rs`
- **Depends on:** `WP-D1`
- **Tasks:**
  1. Extend `QuadUniforms` (keep 16-byte aligned, pre-allocated slab) with per-quad color transform payload (`color_matrix: mat3x3<f32>` packed into 3×`vec4<f32>`, `tf_id: u32`, `alpha_mode: u32`, `luminance_scale: f32`, `min_lum: f32`, `max_lum: f32`, `tf_power: f32`) and a fast-path `FLAG_COLOR_BYPASS` bit so unmanaged SDR frames incur zero EOTF/matrix ALU cost.
  2. Update `scene.wgsl` fragment shader:
     - When `FLAG_COLOR_BYPASS` is unset: sanitize non-finite values → un-premultiply if `PremultipliedElectrical` → apply EOTF (`Gamma22`, `SrgbPiecewise`, `St2084Pq`, `Hlg`, `ExtLinear`, `Power`) → multiply by `primaries_to_rec2020` 3×3 matrix → scale to linear `cd/m²` → re-premultiply optical alpha before linear blending into `Rgba16Float`.
     - Apply identical linearization + `sdr_reference_white_nits` scaling to `SceneItem::SolidRect` and `SceneFrame::clear_color` when `SceneFrame::target_color_space` is `LinearRec2020`.
  3. Update `BackdropBlurPipeline` (`backdrop_blur.rs`, `blur.wgsl`):
     - Accept `TargetColorSpace` (`SdrGamma`, `SdrSrgbHardware`, `LinearRec2020 { sdr_white_nits, sdr_eotf }`).
     - In `LinearRec2020` mode, allocate ping-pong scratch targets as `Rgba16Float`, linearize `tint_rgba` and `shadow_color` into Rec.2020 `cd/m²` (no clamping at `1.0`!), and run the existing scissor-clipped 2-pass Gaussian blur directly in linear light.
- **Done criteria:** Existing SDR pixel tests remain bit-identical (`FLAG_COLOR_BYPASS`); new `llvmpipe` pixel tests verify linear-light blur energy conservation (e.g., 50/50 blur of `0.0` and `203.0 cd/m²` = `101.5 cd/m²`, not gamma-darkened `~45 cd/m²`) and exact EOTF/matrix accuracy for PQ, scRGB FP16, Display-P3, and sRGB Rune panels.

#### `WP-D3`: `OutputColorPass` & `CaptureToneMapPass`
- **Owns:** `crates/kylver-gpu/src/output_color.rs` (new, 100% safe), `crates/kylver-gpu/src/shaders/{output_color.wgsl,capture_tonemap.wgsl}` (new), `crates/kylver-gpu/src/capture_readback.rs`
- **Depends on:** `WP-D1`, `WP-D2`
- **Tasks:**
  1. Implement `OutputColorPass` in `kylver-gpu`: single fullscreen-triangle pass encoding into the caller's existing `wgpu::CommandEncoder` (still `1` `vkQueueSubmit` total!):
     - Reads `Rgba16Float` linear Rec.2020 working buffer.
     - Applies optional software Night Light 3×3 matrix (with highlight headroom scaling).
     - Applies display gamut mapping (Rec.2020 → output primaries with soft chroma compression for out-of-gamut colors) and BT.2408 Hermite luminance tone-mapping (when content exceeds `display_max_luminance_nits`).
     - Encodes output OETF (`St2084Pq`, `Hlg`, `Gamma22`, `SrgbPiecewise`, `ExtLinear`), optional `FLAG_OUT_SWAP_RB` (for `XRGB2101010`/`ARGB2101010` written via `wgpu::TextureFormat::Rgb10a2Unorm`), and 1-LSB interleaved gradient noise / TPDF dithering calibrated to target bit depth (8-bit or 10-bit).
  2. Implement `CaptureToneMapPass`: single fullscreen-triangle pass converting the `Rgba16Float` working buffer (or a direct PQ/BT.2020 client DMA-BUF) into an SDR-faithful `Rgba8Unorm` capture buffer, preserving SDR reference white while rolling off HDR highlights cleanly.
  3. Keep `AsyncCaptureReadback` strictly 8-bit `Rgba8Unorm`/`Bgra8Unorm` for SDR outputs (zero extra allocation), while exposing an optional `CaptureColorTarget` enum for future 10-bit HDR recording.
- **Done criteria:** `llvmpipe` golden pixel tests verify ST.2084 PQ encode against ITU-R BT.2100 reference code values (`±1` 10-bit LSB), `XR30` R/B swap, Night Light warmth without clipping `1000 nit` highlights, and HDR→SDR capture tone-mapping preserving SDR UI brightness while compressing `1000 nit` highlights cleanly without hard clipping.

### Wave D3 — Protocols & DRM/KMS Infrastructure (`kylver-compositor`)

#### `WP-D4`: Pure-Rust EDID CTA-861.3 Parser & DRM/KMS HDR Output Controller
- **Owns:** `crates/kylver-compositor/src/edid.rs` (new), `crates/kylver-compositor/src/hdr_drm.rs` (new)
- **Depends on:** `WP-D1`
- **Tasks:**
  1. Implement `EdidColorInfo::parse(bytes: &[u8])` in pure safe Rust: parse base EDID 1.3/1.4 chromaticities, CTA-861 extension Colorimetry Data Block (`BT2020_RGB`, `DCI-P3`), and CTA-861.3 HDR Static Metadata Data Block (`ST2084`, `HLG`, `max_luminance`, `max_fall`, `min_luminance`), with safe bounds checking on untrusted EDID blobs.
  2. Implement `DrmHdrController` (mirroring `DrmCtmController`'s leak-free blob ownership, dedup caching, and VT-pause/shutdown `reset()`):
     - Probe `"Colorspace"`, `"HDR_OUTPUT_METADATA"`, `"max bpc"`, and `"EDID"` on a connector.
     - Serialize 32-byte `struct hdr_output_metadata` (CTA-861.3 Type 1) in pure safe Rust.
     - Provide atomic `TEST_ONLY` validation + safe SDR fallback helper and `DrmColorOffload` trait seam for future `COLOROP`.
- **Done criteria:** Pure unit tests against a corpus of real-world EDID byte fixtures (SDR sRGB laptop, Display-P3 OLED, HDR400 monitor with zero luminance fields, HDR1000 QD-OLED, corrupted/truncated EDIDs) and mock `ControlDevice` tests for `DrmHdrController` blob lifecycle, error cleanup, and VT reset.

#### `WP-D5`: Wayland `wp-color-management-v1` & `wp-color-representation-v1` Server Implementation
- **Owns:** `crates/kylver-compositor/src/color_management.rs` (new), `crates/kylver-compositor/Cargo.toml`, `crates/kylver-compositor/src/state.rs`
- **Depends on:** `WP-D1`
- **Tasks:**
  1. Add `wayland-protocols = { workspace = true, features = ["server", "staging"] }` to `crates/kylver-compositor/Cargo.toml` (already locked in `Cargo.lock`, zero new crates).
  2. Implement `ColorManagementState` (`GlobalDispatch`/`Dispatch` for `WpColorManagerV1`, `WpColorManagementOutputV1`, `WpColorManagementSurfaceV1`, `WpColorManagementSurfaceFeedbackV1`, `WpImageDescriptionV1`, `WpImageDescriptionCreatorParamsV1`, `WpImageDescriptionInfoV1`) and `ColorRepresentationState` (`WpColorRepresentationManagerV1`, `WpColorRepresentationSurfaceV1`).
  3. Store committed surface color description & alpha representation in double-buffered `CachedState` on each `wl_surface` (atomically latched on `wl_surface::commit`, validated for protocol errors such as `already_set`, `unsupported_feature`, `invalid_luminance`).
  4. Broadcast `image_description_changed` / `preferred_changed` whenever an output's active `OutputColorConfig` changes or a surface moves to a different output.
- **Done criteria:** Headless Wayland client/server integration tests in `crates/kylver-compositor/tests/color_management_protocol.rs` covering parametric PQ/BT.2020, Display-P3, Windows scRGB (`ext_linear`), invalid-parameter protocol errors, `preferred_changed` updates on HDR toggle, and `wp_color_representation_v1` alpha modes.

### Wave D4 — End-to-End Backend Integration & Hardware Policy

#### `WP-D6`: `StageBSceneHost`, `drm.rs`, `nested.rs`, and `capture.rs` End-to-End Integration
- **Owns:** `crates/kylver-compositor/src/backend/{scene.rs,drm.rs,nested.rs}`, `crates/kylver-compositor/src/capture.rs`
- **Depends on:** `WP-D3`, `WP-D4`, `WP-D5`
- **Tasks:**
  1. Populate `ResolvedSurfaceBuffer::color_desc` in `StageBSceneHost::sync_surface_buffers` from `wp_color_management_v1` + `wp_color_representation_v1` surface state (defaulting to SDR sRGB + `sdr_eotf` + `PremultipliedElectrical`).
  2. Wire the dual-path compositor flow in `StageBSceneHost::render_frame_into_view`:
     - **SDR fast-path**: bypass `Rgba16Float` working buffer & `OutputColorPass` when output is `SdrUnmanaged` and all visible surfaces are unmanaged SDR.
     - **Color-managed / HDR path**: render into pooled `Rgba16Float` linear Rec.2020 working buffer (including linear-light `BackdropBlurPipeline`), then run `OutputColorPass` into the scanout view (`Rgb10a2Unorm` 10-bit or `Bgra8Unorm` 8-bit) inside the **same `CommandEncoder`**.
  3. Update `drm.rs` `negotiate_scanout_format` to negotiate 10-bit (`XR30`/`XB30`/`AR30`/`AB30`) swapchains when HDR or 10-bit WCG is active, integrate `DrmHdrController` on modeset / VT pause / resume / shutdown, and update `nested.rs` to preview color-managed WCG/HDR→SDR tone-mapped output cleanly on SDR host compositors (and 10-bit/FP16 when host Wayland surface supports it).
  4. Wire `CaptureToneMapPass` into `StageBSceneHost::capture_region_sync_for_state` and `CaptureManager::process_wgpu_captures` so screenshots, `ffmpeg` recordings, and `zwlr_screencopy_v1` are automatically tone-mapped to sRGB in HDR mode with zero redundant full-scene re-renders.
- **Done criteria:** Full headless `stage_b_e2e` + `capture_integration` suites pass; new E2E test renders mixed HDR10 (1000 nit) + SDR Rune panel + frosted-glass blur + SSD frame, verifies both 10-bit PQ scanout output AND tone-mapped SDR screenshot/screencopy readback in a single `vkQueueSubmit`.

#### `WP-D7`: HDR Direct Scanout, Multi-Plane Overlay Gating, Hardware Cursor & Night Light Wiring
- **Owns:** `crates/kylver-gpu/src/direct_scanout.rs`, `crates/kylver-compositor/src/backend/drm.rs`, `crates/kylver-compositor/src/ctm.rs`, `crates/kylver-compositor/src/state.rs`
- **Depends on:** `WP-D6`
- **Tasks:**
  1. Extend `OutputScanoutCaps`, `ScanoutCandidateSurface`, `OverlayPromotionCandidate`, and `DirectScanoutFallbackReason` in `direct_scanout.rs` with color-space compatibility rules (`ColorSpaceMismatch`, `ToneMappingRequired`) and safe SDR-overlay gating in HDR mode.
  2. Implement PQ/Rec.2020 CPU pre-encoding for `DrmHardwareCursor` in `drm.rs` when HDR is active (with clean software-cursor fallback if cursor plane lacks acceptable precision).
  3. Wire live Night Light (`night_light_kelvin`) end-to-end: use hardware `DrmCtmController` in SDR (preserving Direct Scanout), and seamlessly switch to `OutputColorPass` linear white-point adaptation + `ctm.reset()` + `has_ctm_color_override = true` in HDR.
- **Done criteria:** Exhaustive unit tests in `direct_scanout.rs` covering HDR10 fullscreen Direct Scanout engage, FP16 scRGB fallback, SDR Rune HUD overlay fallback over HDR primary, Night Light SDR-vs-HDR behavior, and PQ cursor encoding.

#### `WP-D8`: Monitor Persistence, IPC & `kylver-settings` Display Color UI
- **Owns:** `crates/kylver-protocol/src/ipc.rs`, `crates/kylver-compositor/src/monitors.rs`, `crates/kylver-compositor/src/ipc.rs`, `crates/kylver-settings/src/pages/` (Display/System page), `crates/kylverctl`
- **Depends on:** `WP-D6`
- **Tasks:**
  1. Extend `SavedMonitorConfig`, `PendingOutputChange`, and `OutputSummary` with optional backward-compatible fields (`#[serde(default)]`): `color_mode` (`sdr` / `wide` / `hdr`), `hdr_supported`, `hdr_active`, `hdr_rejection_reason`, `edid_max_luminance_nits`, `edid_min_luminance_nits`, `sdr_brightness_nits` (default `203`), `sdr_eotf` (`gamma22` / `srgb` / `gamma24`), `sdr_saturation`, `max_bpc`, and session-level `night_light_kelvin`.
  2. Expose CLI control via `kylverctl output set <name> --hdr on|off --sdr-nits 203 --sdr-eotf gamma22` and `kylverctl night-light <kelvin>`.
  3. Add Display HDR toggle, SDR brightness slider (nits), SDR curve selector, and EDID HDR capability readout in `kylver-settings` (keeping `kylver-settings` completely decoupled from `kylver-gpu`).
- **Done criteria:** Serde round-trip tests in `kylver-protocol` verify backward compatibility with existing `monitors.toml`; `kylver-settings` headless UI test verifies HDR controls; `cargo deny check` confirms zero layering violations.

### Wave D5 — P2 Color Management Polish (Post-MVP, Independent)

#### `WP-D9`: ICC v2/v4 Profiles & 3D LUT Support
- **Owns:** `crates/kylver-gpu/src/icc_lut.rs` (new), `crates/kylver-gpu/src/shaders/output_color.wgsl`, `crates/kylver-compositor/src/color_management.rs`
- **Depends on:** `WP-D6`
- **Tasks:**
  1. Integrate a `deny.toml`-compliant pure-Rust ICC parser (`moxcms` — MIT/Apache-2.0/BSD-3-Clause, zero `unsafe` C FFI) to parse client `wp_image_description_creator_icc_v1` FDs (bounded size cap, e.g. 4 MiB, validated on a non-blocking helper) and user-configured output `.icc` monitor profiles.
  2. Bake ICC transforms into a 1D shaper LUT + `33×33×33` `Rgba16Float` 3D LUT texture sampled in `OutputColorPass` (and per-surface when a client attaches a custom ICC profile).
  3. Advertise `wp_color_manager_v1::Feature::IccV2V4`.

#### `WP-D10`: Linux 6.19+/7.0 DRM `COLOROP` Hardware Offload & YCbCr (`NV12`/`P010`) Import
- **Owns:** `crates/kylver-compositor/src/hdr_drm.rs`, `crates/kylver-gpu/src/{format_table.rs,client_import.rs,shaders/scene.wgsl}`
- **Depends on:** `WP-D7`
- **Tasks:**
  1. Opt into `DRM_CLIENT_CAP_PLANE_COLOR_PIPELINE` when supported by the running kernel, implement dynamic `COLOR_PIPELINE` discovery (walking `NEXT` `drm_colorop` chains per kernel docs — never hardcoding enum strings), and offload Night Light and SDR-over-HDR overlay plane conversion to display hardware.
  2. Add multi-planar `NV12` (8-bit 4:2:0) and `P010` (10-bit 4:2:0 HDR video) Vulkan `VkSamplerYcbcrConversion` import in `kylver-gpu` (quarantined `unsafe`) wired to `wp_color_representation_v1` coefficients & range for zero-copy hardware-decoded HDR video playback.

---

## 5. Testing & Verification Plan

### 5.1 Automated Headless CI Suite (`llvmpipe`, `mise run test`)

Because `llvmpipe` supports `Rgba16Float` and `Rgb10a2Unorm` natively in Vulkan/`wgpu`, **100% of the color math, shaders, protocol state machines, EDID parsing, and Direct Scanout gating run deterministically in CI**:

| Test Category | Specific Automated Assertions |
| --- | --- |
| **Transfer Functions & Matrices** (`kylver-gpu` unit + WGSL readback) | ST.2084 PQ EOTF/OETF roundtrip `< 1e-5`; HLG OOTF reference points; `gamma 2.2` vs `sRGB` near-black shadow test at code value `0.05` (`0.05^2.2 ≈ 0.00137` vs piecewise `0.00387`, asserting `~2.8×` difference matches CPU reference); sRGB ↔ Display-P3 ↔ Rec.2020 3×3 matrix roundtrip `< 1e-6`. |
| **Linear-Light Frosted-Glass Blur** (`kylver-gpu` pixel test) | Blur a sharp boundary of `0 cd/m²` and `203 cd/m²` in `Rgba16Float` linear Rec.2020; assert midpoint equals `101.5 ± 1.0 cd/m²` (energy conserved) and verify Rune panel tint + shadow linearize identically to `SceneItem::SolidRect`. |
| **Mixed SDR + HDR Composition** (`kylver-gpu` + `stage_b_e2e`) | Composite an HDR10 PQ quad (`1000 nit` sun + `203 nit` paper white), an FP16 scRGB quad (`12.5` linear = `1000 nits`), an SDR Rune panel (`Rgba8Unorm`), and `kylver-ssd` chrome in one `CommandEncoder`; assert `vkQueueSubmit == 1`, verify 10-bit PQ scanout codes match expected ST.2084 values (`±1` LSB), and verify `XR30` R/B swizzle. |
| **HDR Night Light** (`kylver-gpu` + `ctm.rs`) | Apply `3400 K` Night Light to a `1000 nit` white pixel in `OutputColorPass`; assert warm white shift (`R > G > B`), zero channel clipping above `display_max_luminance`, and assert `DrmCtmController` resets CRTC `"CTM"` to `0` when entering HDR. |
| **HDR→SDR Capture Tone Mapping** (`capture_integration.rs`) | Capture the mixed `1000 nit` HDR + SDR Rune desktop via PNG screenshot and `zwlr_screencopy_v1`; assert SDR Rune panel pixels remain within `±2/255` of their true SDR sRGB values while `1000 nit` highlights compress monotonically into `[220..255]` without flat clipping or desaturation inversion. |
| **Wayland Protocol & EDID** (`color_management_protocol.rs`, `edid.rs`) | Real Wayland client tests for `wp_color_management_v1` & `wp_color_representation_v1` (parametric creators, luminance bounds, protocol error enforcement, `preferred_changed` on HDR toggle); EDID CTA-861.3 corpus tests including malformed/truncated blocks. |
| **Direct Scanout Policy Matrix** (`direct_scanout.rs`) | Fullscreen HDR10 PQ match → `DirectScanout`; FP16 scRGB → `ColorSpaceMismatch`; SDR Rune HUD over HDR primary → `ObstructedByOverlay` (falls back cleanly); Night Light active in HDR → `ColorTransformRequiresComposite`; Night Light active in SDR with HW CTM → `DirectScanout`. |

### 5.2 Bare-Metal Hardware Validation Checklist (`mise run vt:release`)

- **GPU / Driver Matrix**:
  - **AMD RADV / DCN**: DP 1.4 & HDMI 2.1 HDR activation, `max bpc=10`, `HDR_OUTPUT_METADATA` confirmed via monitor OSD ("HDR10" / "BT.2020"), zero-copy HDR Direct Scanout on fullscreen game + OSD toggle, VT switch (`Ctrl+Alt+F2` → back) cleanly resets and restores HDR without TTY color corruption.
  - **Intel ANV / `xe` / `i915`**: Integrated OLED eDP HDR + Display-P3 wide-gamut SDR clamping, `XRGB2101010` (`XR30`) channel order verification (no red/blue swap!).
  - **NVIDIA Proprietary (565+/610+)**: Explicit sync + 10-bit `AB30`/`XR30` scanout, graceful handling when `"max bpc"` is absent on DP connectors, atomic `TEST_ONLY` fallback verification if driver rejects `Colorspace`.
- **Real Client Suite**:
  - **Gaming**: Proton/vkd3d-proton game with `DXVK_HDR=1` / `PROTON_ENABLE_WAYLAND=1` (both `HDR10_ST2084` and `EXTENDED_SRGB_LINEAR` FP16 scRGB paths).
  - **Video**: `mpv --vo=gpu-next --target-colorspace-hint` playing BT.2020 PQ and HLG test clips.
  - **Desktop & Capture**: Side-by-side SDR browser + Kylver Rune top bar + frosted-glass launcher over HDR video; verify dark-mode shadows match SDR mode (no near-black washout); take `grim` (`zwlr_screencopy_v1`) and Kylver native PNG/MP4 captures and inspect on an SDR display.

---

## 6. Risks & Open Questions

| Risk / Question | Impact | Mitigation / Proposed Resolution |
| --- | --- | --- |
| **`HDR_OUTPUT_METADATA` modeset flicker on HDMI/DP sinks** | Dynamically changing `HDR_OUTPUT_METADATA` per focused HDR app causes a 1–2 s black-screen resync on many TVs/monitors. | Keep `HDR_OUTPUT_METADATA` pinned to the display's EDID capabilities while HDR mode is enabled, and advertise that exact mastering envelope via `wp_color_management_surface_feedback_v1::preferred_changed` so apps adapt without KMS modesets. |
| **NVIDIA DP `Colorspace` / `max bpc` driver quirks** | Some NVIDIA driver versions omit `"max bpc"` on DP or return `-EINVAL` on atomic `Colorspace=BT2020_RGB` without a full modeset or specific modifier. | Always gate HDR transitions behind atomic `TEST_ONLY | ALLOW_MODESET`, treat missing `"max bpc"` as non-fatal, and roll back automatically to SDR 8-bit with a clear `hdr_rejection_reason` surfaced to `kylver-settings`. |
| **`Rgba16Float` bandwidth & VRAM at 4K@240Hz** | An extra 4K `Rgba16Float` working buffer + `OutputColorPass` adds ~66 MiB VRAM and 1 full-screen memory read+write (~12 GB/s at 240 Hz). | Preserve the **SDR zero-overhead bypass fast-path** when unmanaged SDR is active, keep `BackdropBlurPipeline` strictly scissor-clipped (~2% pixels), and rely on **HDR Direct Scanout** (`0` GPU passes) for fullscreen 240 Hz HDR games. |
| **Multi-monitor mixed SDR + HDR sessions** | `drm.rs` currently drives the primary connector; Stage C ([stage-c-multimonitor-scaling-vrr.md](./stage-c-multimonitor-scaling-vrr.md)) introduces per-output `OutputId` and `OutputRuntime`. | Keep `OutputColorConfig`, `DrmHdrController`, `Rgba16Float` working target, and `wp_color_management_output_v1` strictly per-output (`OutputId`) from `WP-D4` onward, mounting `WP-D6`/`WP-D7` directly onto Stage C's `OutputRuntime` so mixed SDR+HDR multi-monitor works cleanly without refactoring `drm.rs` twice. |
| **Nested `winit` backend HDR preview** | `winit 0.30` / host compositors may only expose 8-bit `Bgra8Unorm` surfaces in nested dev mode. | In `nested.rs`, allow enabling a "simulated HDR working pipeline" (`Rgba16Float` → `CaptureToneMapPass` → 8-bit host surface) for rapid local shader/protocol debugging even on SDR dev laptops, while passing through `Rgb10a2Unorm`/`Rgba16Float` when the host Wayland compositor supports it. |
| **Resolved Decision: Tone-mapping operator** | BT.2408 Hermite EETF vs Oklab/ICtCp spline vs AgX/ACES for display & HDR→SDR capture tone mapping. | **Decided:** Ship **ITU-R BT.2408 Hermite EETF in maxRGB/luminance** as the default (fast, analytically invertible, matches KWin and ITU reference, preserves SDR UI 1:1 below the knee) and isolate it inside a single WGSL function (`tonemap_hdr`) so alternative curves can be A/B tested later. |
| **Open Question: Wide-gamut Rune UI tokens** | `kylver-tokens::Rgba` and `rune::render::OFFSCREEN_FORMAT` are currently sRGB 8-bit. | Keep `kylver-shell` and `kylver-ssd` SDR sRGB in Waves D1–D4 (zero complexity/VRAM growth in `kylver-shell`), and revisit wide-gamut Display-P3 theme tokens only after Wave D4 is daily-driven. |
