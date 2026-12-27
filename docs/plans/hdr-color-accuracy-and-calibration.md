# Follow-Up Plan: HDR Settings Calibration Wizard & Hardware Re-Verification

The core HDR color-accuracy pipeline, `.cube` 3D LUT + PQ/SDR shaper pass, raw calibration patch lease protocol, `moxcms` input ICC ingestion, `kylver-services::calibration` (`ArgyllTransport`), `kylverctl hdr calibrate`/`verify` CLI runner, and the pure Elm wizard state machine/UI in `kylver-settings` are implemented.

See [Compositor, Elm Core & GPU Pipeline](../architecture/compositor-and-rendering.md#5-color-management-hdr-calibration--capture-kylver-corehdr-kylver-compositor) for the settled pipeline architecture.

## Remaining Work

- [ ] **Wire live `ArgyllTransport` background worker into `kylver-settings`**
  - Connect `crates/kylver-settings/src/state/hdr_calibration.rs` and `crates/kylver-settings/src/host/live/hdr.rs` to `kylver_services::calibration::ArgyllTransport` so the Displays → HDR wizard drives `HardwareAdjust`, `Measuring`, `Computing`, `Verifying`, and `ReviewAndActivate` end-to-end without leaving the UI thread blocked.
  - Preserve unconditional `CalibrationPatchClear` and idle-inhibit release on cancel, error, window close, output disconnect, or HDR mode change.

- [ ] **Settings wizard UX ergonomics (from hardware bring-up)**
  - **Duration expectations & progress:** Show upfront estimates before capture (~5–8 min for the 265-patch OLED sweep due to adaptive low-light integration) and on the `33³` vs. `65³` LUT selector (VRAM + compile time: `colprof` ~1 min, `collink` `33³` ~15–20 s vs. `65³` ~2–3 min), plus live `patch i / N`, elapsed time, rolling ETA during `Measuring`, and explicit `colprof` / `collink` sub-stage labels during `Computing`.
  - **OSD brightness & neutral activation alignment:** Stream live white-patch luminance and CCT during `HardwareAdjust` so users catch misconfigured monitor OSD brightness (e.g., LG UltraGear OLED OSD Brightness < 100 scaling down PQ EOTF and halving peak nits) before starting a full sweep. On profile activation, offer a one-click option to align `peak_luminance_nits` / `min_luminance_nits` to measured extents and reset SDR/HDR saturation/contrast/AutoHDR/gamut-expansion overrides (`accurate-rec709`, `saturation = 1.0`, `contrast = 1.0`, `inverse_tone_map = "off"`, `sdr_white_nits = 203 nits`).
  - **Linux USB / `hidraw` udev guidance:** When preflight detects a sensor permission failure, show a copyable `udev` rule covering both `SUBSYSTEM=="usb"` and `SUBSYSTEM=="hidraw"` with `TAG+="uaccess"` plus `udevadm trigger --action=add` (stock Arch `55-Argyll.rules` omits `hidraw`).
  - **Outside-the-wizard controls & honest verification breakdowns:** Expose a standalone Enable/Disable calibration LUT switch and tetrahedral toggle on the Displays HDR card for already-installed `.cube` profiles, and report in-gamut / in-peak $\Delta E_{2000}$ alongside full BT.2020 container metrics in `ReviewAndActivate`.

- [ ] **Physical WOLED `.ccss` re-verification & interpolation comparison (`DP-3`)**
  - Re-verify on `DP-3` (`LG ULTRAGEAR+` 4K 144 Hz WOLED + `X-Rite i1 Display Pro`) with a matching WOLED `.ccss` spectral correction and compare `33³` tetrahedral vs. `65³` hardware trilinear interpolation, targeting `< 1.0` avg $\Delta E_{2000}$, `< 2.5` max $\Delta E_{2000}$, CCT within `±100 K` of D65, and `±3%` PQ EOTF tracking.

## Baseline Hardware Evidence (`DP-3`, without WOLED `.ccss`)

Initial verification via `kylverctl hdr calibrate` (`LG ULTRAGEAR+` `DP-3`, `3840×2160 @ 144.05 Hz`, OSD Brightness `100`, Peak Brightness active, HDR10 PQ, `X-Rite i1 Display Pro`, ArgyllCMS `3.5.0`, 265-patch interleaved sweep, `65³` hardware trilinear):

- **Black floor:** `0.000 nits` (`0.15 nit` patch measured `0.10 nits`, $\Delta E_{2000} = 0.21$).
- **Grayscale CCT (`> 1 nit`):** avg `6563 K` (`6390–6854 K`, within `+59 K` of D65 `6504 K`).
- **PQ EOTF (`10..550 nits`):** max `7.44%` (`60 nits: -2.2%`, `140 nits: +3.7%`, `550 nits: +2.3%`, down from `+61%` raw panel over-brightening).
- **$\Delta E_{2000}$ (`≤ 573 nits`):** `1.35` avg across in-gamut grayscale/shadow/skin patches (`2.14` avg including out-of-P3-gamut pure BT.2020 primaries).
