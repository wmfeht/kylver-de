# Architecture: HDR Color Accuracy, 3D LUT Calibration & Profiling Utility

- **Status:** Proposed (Design Draft)
- **Scope:** `kylver-tokens`, `kylver-protocol`, `kylver-core`, `kylver-gpu`, `kylver-compositor`, `kylver-services`, `kylver-settings`, `kylverctl`
- **Related:** [Implementation Plan](../plans/hdr-color-accuracy-and-calibration.md), [Technical Specification: HDR Color Calibration](./hdr-color-calibration-spec.md), [Compositor, Elm Core & GPU Pipeline](../architecture/compositor-and-rendering.md#5-color-management-hdr--capture-kylver-corehdr-kylver-compositor), [Workspace & Crate Layering](../architecture/workspace.md), [Multi-Monitor Identity & Topology](./multi-monitor-identity-and-topology.md)

---

## 1. Summary & Motivation

`kylver-de` already implements the hardest structural prerequisites for reference-grade HDR on Linux: linear optical BT.2020 `Rgba16Float` compositing (`1.0 = 1.0 cd/m²`), 10-bit ST 2084 PQ scanout (`XB30`/`AB30`/`XR30`/`AR30`), white-normalized Bradford Night Light adaptation, spatial TPDF dithering, `wp_color_management_v1` (v1–v3), atomic KMS `HDR_OUTPUT_METADATA` signaling, and fail-closed direct-scanout/capture gating.

For everyday desktop use, HDR gaming, and media playback, the pipeline is already strong. However, direct audit of `master` (`ce703ef7`) identified concrete gaps that keep it short of color-critical, macOS ColorSync-grade accuracy—and Linux has historically lacked a clean way to close those gaps with a colorimeter under Wayland HDR.

### Codebase Audit Evidence

| Observed Gap | Root Cause in `master` (`ce703ef7`) | Design Consequence |
| --- | --- | --- |
| No per-output display calibration in HDR | `hdr/props.rs:153-167` clears CRTC `CTM`/`GAMMA_LUT`/`DEGAMMA_LUT` on HDR modeset; `backend/drm/gamma.rs:572-579` ignores `zwlr_gamma_control_v1` in HDR; no 3D LUT pass exists in `hdr_output.wgsl`. | Add a GPU `texture_3d<f32>` calibration LUT + PQ-domain shaper pass inside `hdr_output.wgsl` backed by `.cube` profiles. |
| Explicit sRGB / `compound_power_2_4` surfaces decoded as Gamma 2.2 on HDR outputs | `surface_tf_to_sdr_eotf` (`backend/scene/hdr_helpers.rs:444-457`) maps `SrgbPiecewise` and `CompoundPower24` to `default_eotf` (`Gamma22` by default in `kylver-tokens/src/hdr/types.rs:263`). | Reserve `default_eotf` for *untagged* SDR surfaces and desktop chrome; decode explicitly tagged `srgb`/`compound_power_2_4` with exact IEC 61966-2-1 piecewise sRGB. |
| Protocol fields parsed but unused at render time | `render_intent` stored (`color_management/manager.rs:391`) and hardcoded in `frog.rs:260` (ignoring `SetRenderIntent` at line 129); `min_lum_nits`, `target_min_lum_nits`, `reference_lum_nits`, and `target_primaries` are unused in `backend/` and `kylver-gpu`. | Implement exact ITU-R BT.1886 black lift, BT.2390-10 `minLum`/`E3` black-floor mapping, HLG pre-$\text{OETF}^{-1}$ black lift, and `render_intent` semantics (`Perceptual`, `Relative`, `RelativeBpc`). |
| Output descriptions hide real panel primaries | `output_color_description` (`color_management/mod.rs:277-304`) hardcodes `BT2020_PRIMARIES` for HDR and Rec.709 for SDR; `edid_calibration_from_summary` (lines 435-448) omits `EdidChromaticity`. | Advertise measured profile primaries when calibrated, otherwise valid EDID chromaticity, falling back to `BT2020`/`Rec709`. |
| Hue shifts on saturated out-of-gamut colors | `bt2020_to_rec709_clamped` (`shaders/hdr_common.wgsl:133-156`, `capture/hdr_png.rs:312-345`) linearly mixes toward `(Y, Y, Y)`; `scene_hdr.wgsl:209-212,252-255` hard-clip negative channels before mapping. | Preserve negative wide-gamut channels through matrix conversion and replace linear `(Y, Y, Y)` clamping with Oklab hue-preserving gamut compression. |
| Input ICC profiles rejected | `CreateIccCreator` (`color_management/manager.rs:203-209`) and `WpImageDescriptionCreatorIccV1` (`image_desc.rs:451-461`) return unsupported errors. | Ingest ICC v2/v4 RGB display profiles via pure-Rust `moxcms` (behind opt-in `kylver-core` `icc` feature) compiled to fast D50-adapted matrix+TRC or `33³` GPU LUTs. |
| No Wayland HDR-safe way to emit raw test patches | External X11/Wayland calibration tools route patches through desktop SDR mapping, Night Light, dimmer, and active LUTs. | Add a compositor-native raw calibration patch mode with strict bypass guarantees, lease TTL, and lock/VT/hotplug auto-teardown. |
| `hdr_store` matches only `name` + `serial` | `hdr_store/mod.rs:790-831` does not yet adopt `MonitorIdentity`/`MonitorKey` (`kylver-tokens/src/monitor.rs:84-104, 159`, populated at `connectors.rs:507-525`). | Bind saved calibration profiles via `MonitorIdentity` cascade (strict serial fallback until upgraded) so identical serial-less panels never share wrong LUTs. |
| SDR companion PNG lacks `gAMA` / `sRGB` chunk | `encode_rgba8_png` (`capture/hdr_png.rs:384-392`) writes plain PNG bytes encoded with `default_sdr.eotf` (`Gamma22`). | Encode HDR→SDR companion PNGs with `SrgbPiecewise` or embed matching `gAMA`/`sRGB` metadata so standard viewers render accurate shadow density. |

### Design Goals

1. **Colorimeter-Verified Accuracy ($\Delta E_{2000} < 1.0$ avg):** Close the gap between factory monitor tracking and macOS-class accuracy across both HDR10 and wide-gamut SDR outputs when calibrated with a colorimeter (e.g., Calibrite Display Pro HL / Plus HL).
2. **Reuse Battle-Tested Instrument Tooling:** Delegate USB HID drivers, CCSS spectral corrections, OLED adaptive low-light timing, and ICC/3D LUT optimization to **ArgyllCMS** (`spotread`, `colprof`, `collink`) instead of reimplementing hardware drivers in `kylver-de`.
3. **Solve the Wayland HDR Patch Gap Natively:** Render un-color-managed 10-bit PQ BT.2020 (or SDR) test patches directly inside `hdr_output.wgsl` with deterministic bypass, TTL leases, and guaranteed teardown.
4. **Respect Workspace Layering & Keep Binaries Lean:** Keep `kylver-compositor`, `kylver`, and `kylverctl` free of `kylver-services` and keep `moxcms` behind an opt-in Cargo feature so `kylverctl` and `kylver-protocol` stay tiny.
5. **Fail-Closed Safety:** Corrupted LUTs, dropped sensors, crashed wizards, session locks, VT switches, or monitor unplugs must always revert cleanly to normal desktop rendering with zero stuck patches or stale color transforms.

### Non-Goals

- **Custom USB HID colorimeter drivers:** Out of scope; ArgyllCMS already supports i1Display Pro / Plus and Calibrite HL sensors cleanly on Linux.
- **Replacing monitor firmware / defeating Dynamic Tone Mapping:** No static LUT can invert per-frame Dynamic Tone Mapping or aggressive OLED ABL. Displays must be profiled in a deterministic HDR mode (e.g., HGiG / True Black / Creator / DTM Off).
- **CMYK / print / camera profiling:** `wp_image_description_creator_icc_v1` scopes to RGB display/color-space ICC v2/v4 profiles.
- **YCbCr (`P010` / `NV12`) direct video import:** Important for efficiency, but orthogonal to output calibration and tracked separately from this document.
- **8-bit → 10-bit hardware cursor plane rewrite:** Documented as a known limitation; when a calibration LUT is active, routing through the software cursor automatically calibrates cursor color and eliminates the 8-bit PQ blending mismatch.

---

## 2. Architectural Decisions

### 2.1 Why ArgyllCMS + Compositor Patch Mode + GPU 3D LUT

| Option | Verdict | Reason |
| --- | --- | --- |
| Write native Rust USB drivers + spline profiler | Rejected | Huge maintenance burden across sensor revisions, spectral tables, and low-light OLED integration quirks. |
| Shell out to DisplayCAL / X11 tools | Rejected | Legacy Python/X11 stack assumes XRandR VCGT ramps and raw un-managed X11 windows; breaks on Wayland HDR. |
| **ArgyllCMS CLI + native compositor raw patch IPC + GPU `.cube` 3D LUT** | **Selected** | Zero USB/driver code in `kylver-de`; exact 10-bit PQ patch control in `hdr_output.wgsl`; single-pass GPU hardware-interpolated LUT works identically for HDR10 and wide-gamut SDR. |

### 2.2 Crate Placement & `deny.toml` Compliance

`deny.toml` restricts `kylver-services` strictly to shell/settings crates (`kylver-shell-core`, `kylver-shell-ui`, `kylver-shell`, `kylver-settings`, `kylver-shell-harness`), and `kylverctl` intentionally avoids `tokio`, `zbus`, `kylver-core`, and GPU crates.

- **`crates/kylver-tokens/src/hdr/`** — TOML schema additions for per-output calibration profiles, patch definitions, and validation/sanitization.
- **`crates/kylver-protocol/src/ipc/hdr.rs`** — Minimal IPC commands (`CalibrationStatus`, `CalibrationReload`, `CalibrationPatchSet`, `CalibrationPatchClear`).
- **`crates/kylver-core/src/hdr/`** — Pure safe `.cube` LUT parser (`lut.rs`), BT.1886 / BT.2390 `minLum` / Oklab / CIEDE2000 math, and opt-in `moxcms` (`0.8`, already locked in `Cargo.lock`) + `sha2` ICC ingestion behind `feature = "icc"` (`icc.rs`).
- **`crates/kylver-gpu/`** — Optional `@group(2)` bind group on `HDR_OUTPUT` (`texture_3d<f32>` + height-1 `texture_2d<f32>` shaper + linear sampler), `HdrOutputUniforms` growth (112 B → 192 B, fitting inside typical 256 B Vulkan slab alignment with zero extra VRAM), and raw patch bypass in `hdr_output.wgsl`.
- **`crates/kylver-compositor/`** — Patch lease ownership & lifecycle teardown (`session_lock`, `session_events`, `outputs`, `outputs_reconcile`), LUT loading/hot-reload in `hdr_store/` and `ipc/monitors.rs`, direct-scanout & hardware-cursor gating, and `output_color_description` primary propagation.
- **`crates/kylver-services/src/calibration/`** — Async `CalibrationTransport` trait (`ArgyllTransport` + `InMemoryCalibrationTransport`) following `monitor/transport.rs`, using a dedicated cancellable long-running `tokio::process::Command` runner (avoiding `io_host::process`'s `30_000` ms cap).
- **`crates/kylver-settings/`** — Pure Elm guided calibration wizard inside Displays → HDR (`pages/displays/hdr_calibration.rs`), wired via `host/trait_def.rs` for both `InMemorySettingsHost` and `LiveSettingsHost`.
- **`crates/kylverctl/src/cli/hdr/`** — Thin synchronous CLI exposing `status`/`reload`/`patch` over IPC and an optional minimal synchronous `calibrate`/`verify` runner using `std::process::Command` + the same compositor patch IPC (no `tokio` or `kylver-services` dependency).

---

## 3. End-to-End Color Pipeline Architecture

```mermaid
flowchart LR
    subgraph Inputs["Wayland Surfaces & Desktop Chrome"]
        SdrUntagged["Untagged SDR\n(default_eotf, Gamma 2.2)"]
        SdrTagged["Explicit sRGB / BT.1886\n(exact IEC / black lift)"]
        HdrProto["PQ / HLG / scRGB\n(wp_color_management_v1)"]
        IccSurf["ICC v2/v4 RGB\n(moxcms -> matrix/LUT)"]
    end

    subgraph ScenePass["scene_hdr.wgsl (Rgba16Float Linear BT.2020)"]
        Decode["Range Expand -> Un-premul\n-> EOTF -> Primaries Matrix"]
        Map["Render Intent + BT.2390 minLum\n+ Oklab Gamut Compression"]
        Blend["Linear Premultiplied Blend\n(1.0 = 1.0 cd/m²)"]
    end

    subgraph OutputPass["hdr_output.wgsl (Live Scanout Only)"]
        Adjust["Dimmer + Bradford Night Light\n+ Peak Ceiling Clamp"]
        Lut["PQ/SDR Shaper + 3D .cube LUT\n(half-texel coords, optional tetrahedral)"]
        Dither["Black-Safe TPDF Dither\n(10-bit HDR / 8-bit SDR)"]
        SwapRB["XR30/AR30 R/B Swap"]
        Patch["Raw Calibration Patch Bypass\n(10% APL window, TTL lease)"]
    end

    Capture["Offscreen Captures & Recordings\n(capture_blit.wgsl / HdrLinearBt2020)"]

    SdrUntagged --> Decode
    SdrTagged --> Decode
    HdrProto --> Decode
    IccSurf --> Decode
    Decode --> Map --> Blend
    Blend --> Adjust --> Lut --> Dither --> SwapRB --> Panel["Physical Display\n(10-bit PQ BT.2020 / SDR)"]
    Patch -.->|"replaces frame, skips dither"| SwapRB
    Blend -.->|"bypasses dimmer, Night Light,\nLUT, dither, and patch"| Capture
```

Key architectural invariants:
- **Linear scene stays monitor-independent:** `hdr_scene_target` (`Rgba16Float`) always holds clean linear optical BT.2020 nits independent of dimmer, Night Light, calibration LUT, and test patches.
- **Captures stay clean:** Every screenshot, video recording, `zwlr_screencopy_v1`, and `ext-image-copy-capture-v1` path sets `is_offscreen_capture = true` (or `HdrLinearBt2020`), so monitor-specific LUTs and calibration patches never leak into saved images or screen shares.
- **Dimmer & Night Light precede the LUT:** Applying dimmer and white-normalized Night Light before the 3D calibration LUT ensures dimmed or warmed grays stay on the panel's calibrated neutral axis.
- **Raw patch mode skips everything except `FLAG_SWAP_RB`:** Profiling patches emit exact un-dithered PQ BT.2020 (or SDR) code values straight to scanout; verification patches optionally re-enable the active LUT while keeping dimmer and Night Light bypassed.

---

## 4. Guided Calibration & Verification UX

Both `kylverctl` and `kylver-settings` share the same backend protocol and patch presets:

1. **Preflight:** Detect ArgyllCMS (`spotread`, `colprof`, `collink`), check connected USB colorimeter (e.g., Calibrite Display Pro HL / Plus HL) and `udev` permissions, confirm target output state (HDR active, DTM advisory).
2. **Panel Setup:** Choose CCSS spectral correction matching panel tech (WOLED, QD-OLED, Mini-LED quantum dot, WLED, or custom `.ccss`), APL patch window (`5%`, `10%` default, `18%`), LUT resolution (`33³` default or `65³`), and mode (HDR10 or SDR).
3. **Hardware Adjust (Interactive):** Live repeating `spotread` measurement on a centered white patch displaying real-time RGB gain balance, CCT (target 6500 K D65), luminance (cd/m²), and peak-stability check so users can dial in monitor OSD controls and verify Dynamic Tone Mapping is disabled before committing to a full sweep.
4. **Automated Measurement:** Compositor displays the patch sequence under a renewable TTL lease while a persistent `spotread -e -O -x` session (or `-N` after initial calibration on supported sensors) measures each patch after display settle time (`150 ms` OLED / `250 ms` LCD default). Shows live progress, ETA, and a single-click Cancel button.
5. **Profile & LUT Generation:** Writes 7-field `.ti3`, runs `colprof -v -qh -aX` + `collink -v -qh -3c -G -ia` (HDR10 PQ) or `-ir` (SDR), validates the `.cube` through `kylver-core::hdr::lut::parse_cube`, and installs atomically under `~/.config/kylver/profiles/`.
6. **Independent Verification & Activation:** Measures a separate verification patch set with `apply_calibration_lut: true`, computes CIE $\Delta E_{2000}$ (average, P95, max, using a shared D65 reference white $Y_n$), grayscale CCT error, and PQ EOTF tracking error, and lets the user **Activate**, **Discard**, or **Re-run**.

CLI-first workflow (`kylverctl`) unblocks real hardware $\Delta E_{2000}$ testing as soon as a colorimeter arrives, while the `kylver-settings` wizard wraps the same flow in a native Rune UI inside Displays → HDR.

### Wizard Ergonomics & Real-Hardware Setup Notes

Hardware bring-up with an X-Rite i1 Display Pro on an LG UltraGear+ 4K 144 Hz WOLED (`DP-3`) highlighted concrete UX requirements for the Settings wizard follow-up:

- **Set clear duration expectations for both capture and compile:**
  - **Capture (`Measuring`):** Display upfront time estimates before starting (~5–8 min for the 265-patch HDR10 sweep on OLED because sensors use adaptive low-light integration on dark patches), plus live `patch i / N`, elapsed time, and rolling ETA. Consider offering a fast vs. precision preset selector once baseline accuracy is validated.
  - **Compile (`Computing`):** Show explicit sub-stage labels and expected durations (`Building ICC profile via colprof (~1 min)` → `Compiling 3D LUT via collink (~15–20 s for 33³ or ~2–3 min for 65³)`), and annotate the `33³` vs. `65³` selector with both VRAM and compile time so users never mistake a 2–3 minute `collink -r 65` run for a frozen window.
- **Catch OSD brightness and pre-existing desktop boosts early:**
  - On LG UltraGear OLED monitors, setting OSD **Brightness < 100** scales the entire HDR10 PQ EOTF down and caps peak luminance (e.g., `75` halved the EOTF and capped 10% peak at `301 nits` vs. `573 nits` at `100`). Streaming live white-patch luminance and CCT during `Hardware Adjust` lets users verify OSD Brightness = `100` and Peak Brightness mode before committing to a multi-minute sweep.
  - On profile activation, offer a one-click option to align `peak_luminance_nits` / `min_luminance_nits` to the measured extents and reset SDR/HDR saturation/contrast/AutoHDR/gamut-expansion overrides (`accurate-rec709`, `saturation = 1.0`, `contrast = 1.0`, `inverse_tone_map = "off"`, `sdr_white_nits = 203 nits`) so pre-calibration desktop boosts do not stack on top of the calibrated 3D LUT.
- **Actionable Linux USB / `hidraw` permission guidance:**
  - Stock distro `55-Argyll.rules` on Arch only matches `SUBSYSTEM=="usb"` on `ACTION=="add"` and misses `SUBSYSTEM=="hidraw"` required by HID colorimeters such as the i1 Display Pro (`0765:5020`). When preflight detects a permission failure, display a copyable `udev` rule covering both `usb` and `hidraw` with `TAG+="uaccess"` plus `udevadm trigger --action=add`.
- **Outside-the-wizard profile controls and honest verification breakdowns:**
  - Provide a standalone Enable/Disable calibration LUT switch and tetrahedral toggle on the Displays HDR card for already-installed `.cube` profiles without requiring a full wizard run.
  - In `ReviewAndActivate`, report in-gamut / in-peak $\Delta E_{2000}$ alongside full BT.2020 metrics so physical panel gamut walls (e.g., pure BT.2020 primaries on a Display-P3 OLED) and highlights clipped above panel peak are clearly distinguished from actual LUT tracking error.

---

## 5. Safety, Fail-Closed & Lifecycle Invariants

- **Direct scanout gating:** Active calibration LUTs force GPU compositing on **both** HDR and SDR outputs (fixing the current `caps.hdr_enabled &&` gate in `crates/kylver-gpu/src/direct_scanout.rs:381`, `backend/drm/runtime.rs:439`, and `backend/drm/scanout_eval.rs:519`). Active patch mode forces GPU compositing unconditionally.
- **Hardware cursor gating:** When an output 3D LUT is active, `sync_all_hw_cursors` switches that output to software cursor compositing so the pointer is calibrated consistently. During active raw patch mode, the cursor is hidden on the target output so it never occludes the sensor aperture.
- **Guaranteed patch teardown:** Active patch leases expire automatically via TTL and are unconditionally cleared on:
  - session lock (`enforce_lock_entry_lockdown`),
  - VT switch / session pause (`handle_session_pause` / `handle_session_activate`),
  - output removal, disable, mirror, rename, DPMS off, or HDR→SDR drop,
  - explicit cancel (`CalibrationPatchClear` or `Escape`).
- **Path traversal & corruption protection:** Profile paths must resolve canonically inside `$XDG_CONFIG_HOME/kylver/profiles/`; invalid, truncated, `NaN`/`Inf`, or oversized (`> 16 MiB`) `.cube` files fail closed without disturbing the active desktop.
- **HDR/SDR polarity safety:** SDR calibration LUTs never apply to HDR scanout and vice versa; output profiles are stored separately (`calibration_profile` vs `calibration_sdr_profile`).

---

## 6. Implementation Milestones

Ordered to deliver measurable accuracy improvements early and validate on real hardware before polishing the full wizard:

1. **Colorimetric Spec Fixes (no colorimeter required):**
   - Preserve explicit `SrgbPiecewise`/`CompoundPower24` decode on HDR outputs.
   - Implement ITU-R BT.1886 black-lift EOTF, BT.2390-10 `minLum`/`E3` black-floor mapping, HLG pre-$\text{OETF}^{-1}$ black lift, and `render_intent` semantics (including fixing `frog.rs:129`).
   - Fix negative channel clipping and Step B4 denominator guard in `scene_hdr.wgsl`.
   - Replace linear `(Y, Y, Y)` gamut compression with Oklab hue-preserving compression.
   - Propagate EDID chromaticity into `output_color_description` and emit `sRGB`/`gAMA` metadata (or `SrgbPiecewise`) on SDR companion PNGs.
2. **GPU 3D LUT Pass & Raw Patch Mode:**
   - Implement pure `.cube` parser (`kylver-core/src/hdr/lut.rs`) and `hdr_store` profile fields.
   - Add `@group(2)` 3D LUT + shaper and raw patch bypass in `hdr_output.wgsl` / `pipelines.rs` / `hdr_output.rs`.
   - Wire direct-scanout gating (HDR & SDR), software-cursor fallback, offscreen-capture bypass, and all lease teardown hooks.
3. **CLI Calibration & Hardware Verification:**
   - Add `CalibrationPatchSet`/`Clear`/`Status`/`Reload` IPC commands and `kylverctl hdr` CLI runner wrapping `spotread`/`colprof`/`collink -3c`.
   - Measure real $\Delta E_{2000}$ and PQ EOTF tracking on physical HDR hardware (iterating on shaper/interpolation/gamut mapping against measured numbers).
4. **Input ICC Ingestion (`moxcms`):**
   - Add opt-in `icc` feature in `kylver-core`, implement `wp_image_description_creator_icc_v1` with bounded GPU LUT caching, and advertise `Feature::IccV2V4`.
5. **Settings Calibration Wizard (`kylver-settings`):**
   - Add `kylver-services/src/calibration/` (`CalibrationTransport` + `ArgyllTransport` + `InMemoryCalibrationTransport`).
   - Build the Displays → HDR guided calibration wizard and verification report over the pure Elm state machine, with full mocked E2E tests.

---

## 7. Open Questions

1. **Tetrahedral vs. hardware trilinear default:** Hardware trilinear on a `65³` `Rgba16Float` LUT (~2.1 MiB VRAM) is essentially free on desktop GPUs; verify on real hardware whether tetrahedral interpolation on `33³` provides visibly smoother dark-gray ramps at lower `.cube` generation time.
2. **Bundled CCSS spectral corrections:** Determine whether `kylver-de` should ship links/discovery only for user/system-installed ArgyllCMS/DisplayCAL `.ccss` files (avoiding license/redistribution questions) or ship a minimal curated CCSS set.
3. **SDR wide-gamut desktop path:** Decide whether uncalibrated wide-gamut SDR outputs should use a lightweight gamut-limiting shader (`SdrWithHdrTonemap` / `hdr_output.wgsl` 3×3 matrix) automatically whenever EDID chromaticity exceeds Rec.709, or only when a user enables calibration or color management.
4. **Monitor identity migration sequencing:** Coordinate migrating `hdr_store` from `name` + `serial` matching to the shared `MonitorIdentity` / `MonitorKey` cascade defined in [Multi-Monitor Identity & Topology](./multi-monitor-identity-and-topology.md) before shipping calibration profiles for serial-less multi-monitor setups.
5. **8-bit PQ hardware cursor follow-up:** On *uncalibrated* HDR outputs, decide later whether to leave the cursor on the 8-bit PQ hardware plane or opt into software cursor compositing for artifact-free anti-aliasing over bright HDR highlights.
