//! Live `libinput` device classification, per-device configuration resolution, hardware setting
//! application, and hotplug tracking registry.
//!
//! Hardware classification ([`classify_device_kind`]) and layered per-device setting resolution
//! ([`resolve_device_settings`]) are 100% pure functions over [`DeviceMetadata`] and
//! [`InputConfig`], allowing exhaustive unit testing without real `/dev/input` hardware.

use std::collections::BTreeMap;
use std::fmt;

use kylver_protocol::ipc::InputDeviceSummary;
use kylver_tokens::{
    AccelProfile, ClickMethod, DEFAULT_ACCEL_SPEED, DEFAULT_SCROLL_FACTOR, DeviceOverrideConfig,
    InputConfig, MAX_ACCEL_SPEED, MAX_SCROLL_FACTOR, MIN_ACCEL_SPEED, MIN_SCROLL_FACTOR,
    ScrollMethod, TapButtonMap, device_pattern_matches,
};
use smithay::reexports::input::{self, DeviceCapability, DeviceConfigError, DeviceConfigResult};
use tracing::{debug, warn};

/// All `libinput` capabilities queried when classifying a connected hardware device.
const ALL_DEVICE_CAPABILITIES: [DeviceCapability; 7] = [
    DeviceCapability::Keyboard,
    DeviceCapability::Pointer,
    DeviceCapability::Touch,
    DeviceCapability::TabletTool,
    DeviceCapability::TabletPad,
    DeviceCapability::Gesture,
    DeviceCapability::Switch,
];

/// Identity 2×3 affine touch calibration matrix (`[a, b, c, d, e, f]`).
const IDENTITY_CALIBRATION_MATRIX: [f32; 6] = [1.0, 0.0, 0.0, 0.0, 1.0, 0.0];

/// Classified hardware category of a `libinput` input device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeviceKind {
    /// Keyboard device.
    Keyboard,
    /// Multi-touch touchpad (pointer capability with tap-to-click support).
    Touchpad,
    /// Standard mouse, trackball, trackpoint, or external pointing device.
    Pointer,
    /// Direct touchscreen digitizer.
    Touch,
    /// Graphics tablet stylus / pen tool.
    TabletTool,
    /// Graphics tablet ExpressKeys / pad buttons.
    TabletPad,
    /// Dedicated gesture-only device.
    Gesture,
    /// Hardware switch (e.g. laptop lid or tablet-mode switch).
    Switch,
    /// Device with no recognized `libinput` capability.
    Unknown,
}

impl DeviceKind {
    /// Returns the canonical lowercase string stored in [`InputDeviceSummary::kind`].
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Keyboard => "keyboard",
            Self::Touchpad => "touchpad",
            Self::Pointer => "pointer",
            Self::Touch => "touch",
            Self::TabletTool => "tablet-tool",
            Self::TabletPad => "tablet-pad",
            Self::Gesture => "gesture",
            Self::Switch => "switch",
            Self::Unknown => "unknown",
        }
    }
}

impl fmt::Display for DeviceKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Pure classifier mapping a device's `libinput` capabilities and tap finger count to a
/// [`DeviceKind`].
///
/// Many physical input devices advertise multiple capabilities simultaneously (for example,
/// gaming mice advertising both `Pointer` and `Keyboard` for macro keys, or touchpads advertising
/// `Pointer` + `Gesture`). Classification resolves these deterministically by most-specific
/// primary input role:
/// 1. `TabletTool`
/// 2. `TabletPad`
/// 3. `Touch`
/// 4. `Pointer` (`Touchpad` when `tap_finger_count > 0`, otherwise `Pointer`)
/// 5. `Keyboard`
/// 6. `Gesture`
/// 7. `Switch`
/// 8. `Unknown`
#[must_use]
pub fn classify_device_kind(caps: &[DeviceCapability], tap_finger_count: u32) -> DeviceKind {
    let has = |target: DeviceCapability| caps.contains(&target);

    if has(DeviceCapability::TabletTool) {
        DeviceKind::TabletTool
    } else if has(DeviceCapability::TabletPad) {
        DeviceKind::TabletPad
    } else if has(DeviceCapability::Touch) {
        DeviceKind::Touch
    } else if has(DeviceCapability::Pointer) {
        if tap_finger_count > 0 {
            DeviceKind::Touchpad
        } else {
            DeviceKind::Pointer
        }
    } else if has(DeviceCapability::Keyboard) {
        DeviceKind::Keyboard
    } else if has(DeviceCapability::Gesture) {
        DeviceKind::Gesture
    } else if has(DeviceCapability::Switch) {
        DeviceKind::Switch
    } else {
        DeviceKind::Unknown
    }
}

/// Static hardware metadata extracted from a connected `libinput` device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceMetadata {
    /// Kernel sysfs device name (e.g. `"event4"`).
    pub sysname: String,
    /// Human-readable hardware device name reported by the kernel/driver.
    pub name: String,
    /// Classified device kind.
    pub kind: DeviceKind,
    /// USB/PCI vendor identifier (`0` when unknown).
    pub vendor_id: u32,
    /// USB/PCI product identifier (`0` when unknown).
    pub product_id: u32,
    /// Whether the device supports tap-to-click configuration.
    pub tap_supported: bool,
    /// Whether the device supports natural scrolling configuration.
    pub natural_scroll_supported: bool,
}

impl DeviceMetadata {
    /// Extracts [`DeviceMetadata`] from a live `libinput` [`input::Device`] handle.
    #[must_use]
    pub fn from_libinput_device(device: &input::Device) -> Self {
        let mut caps = Vec::with_capacity(ALL_DEVICE_CAPABILITIES.len());
        for cap in ALL_DEVICE_CAPABILITIES {
            if device.has_capability(cap) {
                caps.push(cap);
            }
        }
        let tap_finger_count = device.config_tap_finger_count();
        let kind = classify_device_kind(&caps, tap_finger_count);

        Self {
            sysname: device.sysname().to_owned(),
            name: device.name().to_owned(),
            kind,
            vendor_id: device.id_vendor(),
            product_id: device.id_product(),
            tap_supported: tap_finger_count > 0,
            natural_scroll_supported: device.config_scroll_has_natural_scroll(),
        }
    }

    /// Builds an IPC [`InputDeviceSummary`] combining this device's hardware metadata with its
    /// resolved Wayland output mapping.
    #[must_use]
    pub fn to_summary(&self, mapped_output: Option<String>) -> InputDeviceSummary {
        InputDeviceSummary {
            sysname: self.sysname.clone(),
            name: self.name.clone(),
            kind: self.kind.as_str().to_owned(),
            vendor_id: self.vendor_id,
            product_id: self.product_id,
            tap_supported: self.tap_supported,
            natural_scroll_supported: self.natural_scroll_supported,
            mapped_output,
        }
    }
}

/// Effective per-device settings produced by [`resolve_device_settings`].
///
/// Optional `libinput` knobs remain `None` when not applicable to the device's base class and not
/// explicitly specified by a matching `[[device]]` override block.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedDeviceSettings {
    /// Tap-to-click enablement.
    pub tap: Option<bool>,
    /// Multi-finger tap button mapping (`lrm` or `lmr`).
    pub tap_button_map: Option<TapButtonMap>,
    /// Tap-and-drag enablement.
    pub tap_and_drag: Option<bool>,
    /// Tap drag-lock enablement.
    pub tap_drag_lock: Option<bool>,
    /// Natural (inverted) scroll direction.
    pub natural_scroll: Option<bool>,
    /// Clickpad physical click method.
    pub click_method: Option<ClickMethod>,
    /// Virtual scroll trigger method.
    pub scroll_method: Option<ScrollMethod>,
    /// Disable-while-typing enablement.
    pub dwt: Option<bool>,
    /// Disable-while-trackpointing enablement (retained for forward compatibility with
    /// `libinput` 1.21+ bindings).
    pub dwtp: Option<bool>,
    /// Pointer acceleration speed clamped into `-1.0..=1.0`.
    pub accel_speed: Option<f64>,
    /// Pointer acceleration profile (`adaptive` or `flat`).
    pub accel_profile: Option<AccelProfile>,
    /// Middle-button emulation enablement.
    pub middle_emulation: Option<bool>,
    /// Left-handed button swap enablement.
    pub left_handed: Option<bool>,
    /// Compositor-applied scroll delta multiplier clamped into `0.1..=10.0`.
    pub scroll_factor: f64,
    /// Optional Wayland output connector name mapped to this touchscreen or graphics tablet.
    pub mapped_output: Option<String>,
    /// Optional validated finite 2×3 affine calibration matrix `[a, b, c, d, e, f]`.
    pub calibration_matrix: Option<[f32; 6]>,
}

impl Default for ResolvedDeviceSettings {
    fn default() -> Self {
        Self {
            tap: None,
            tap_button_map: None,
            tap_and_drag: None,
            tap_drag_lock: None,
            natural_scroll: None,
            click_method: None,
            scroll_method: None,
            dwt: None,
            dwtp: None,
            accel_speed: None,
            accel_profile: None,
            middle_emulation: None,
            left_handed: None,
            scroll_factor: DEFAULT_SCROLL_FACTOR,
            mapped_output: None,
            calibration_matrix: None,
        }
    }
}

/// Evaluates whether a `[[device]]` override block matches the given [`DeviceMetadata`].
///
/// An override must specify at least one non-empty match criterion (`match_name`, `sysname`,
/// `vendor_id`, or `product_id`); an override with zero criteria never matches so an incomplete
/// configuration block cannot accidentally mutate every attached device. When one or more
/// criteria are present, every specified criterion must match:
/// - `match_name` matches `meta.name` via case-insensitive `*`/`?` globbing
///   ([`device_pattern_matches`]).
/// - `sysname` matches `meta.sysname` via case-insensitive `*`/`?` globbing
///   ([`device_pattern_matches`]).
/// - `vendor_id` and `product_id` match exact numeric USB/PCI identifiers.
#[must_use]
pub fn device_override_matches(override_cfg: &DeviceOverrideConfig, meta: &DeviceMetadata) -> bool {
    let match_name = override_cfg
        .match_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let sysname = override_cfg
        .sysname
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    if match_name.is_none()
        && sysname.is_none()
        && override_cfg.vendor_id.is_none()
        && override_cfg.product_id.is_none()
    {
        return false;
    }

    if let Some(pattern) = match_name
        && !device_pattern_matches(pattern, &meta.name)
    {
        return false;
    }
    if let Some(pattern) = sysname
        && !device_pattern_matches(pattern, &meta.sysname)
    {
        return false;
    }
    if let Some(vid) = override_cfg.vendor_id
        && meta.vendor_id != vid
    {
        return false;
    }
    if let Some(pid) = override_cfg.product_id
        && meta.product_id != pid
    {
        return false;
    }

    true
}

/// Purely resolves effective per-device `libinput` and compositor settings for `meta` from
/// `config`.
///
/// Resolution begins from:
/// - `config.touchpad` for [`DeviceKind::Touchpad`],
/// - `config.pointer` for [`DeviceKind::Pointer`], or
/// - neutral defaults (`scroll_factor = 1.0`, all optional knobs `None`) for keyboards,
///   touchscreens, graphics tablets, gesture-only devices, switches, and unknown devices.
///
/// Every matching `[[device]]` block in `config.devices` is then overlaid in declaration order so
/// later blocks override earlier ones while preserving untouched fields. Numeric ranges and
/// calibration matrices are sanitized defensively even when `config` was constructed without
/// calling [`InputConfig::normalized`].
#[must_use]
pub fn resolve_device_settings(
    config: &InputConfig,
    meta: &DeviceMetadata,
) -> ResolvedDeviceSettings {
    let mut resolved = match meta.kind {
        DeviceKind::Touchpad => {
            let tp = &config.touchpad;
            ResolvedDeviceSettings {
                tap: Some(tp.tap),
                tap_button_map: Some(tp.tap_button_map),
                tap_and_drag: Some(tp.tap_and_drag),
                tap_drag_lock: Some(tp.tap_drag_lock),
                natural_scroll: Some(tp.natural_scroll),
                click_method: Some(tp.click_method),
                scroll_method: Some(tp.scroll_method),
                dwt: Some(tp.dwt),
                dwtp: Some(tp.dwtp),
                accel_speed: Some(sanitize_accel_speed(tp.accel_speed)),
                accel_profile: Some(tp.accel_profile),
                middle_emulation: Some(tp.middle_emulation),
                left_handed: Some(tp.left_handed),
                scroll_factor: sanitize_scroll_factor(tp.scroll_factor),
                mapped_output: None,
                calibration_matrix: None,
            }
        }
        DeviceKind::Pointer => {
            let ptr = &config.pointer;
            ResolvedDeviceSettings {
                natural_scroll: Some(ptr.natural_scroll),
                accel_speed: Some(sanitize_accel_speed(ptr.accel_speed)),
                accel_profile: Some(ptr.accel_profile),
                middle_emulation: Some(ptr.middle_emulation),
                left_handed: Some(ptr.left_handed),
                scroll_factor: sanitize_scroll_factor(ptr.scroll_factor),
                ..ResolvedDeviceSettings::default()
            }
        }
        DeviceKind::Keyboard
        | DeviceKind::Touch
        | DeviceKind::TabletTool
        | DeviceKind::TabletPad
        | DeviceKind::Gesture
        | DeviceKind::Switch
        | DeviceKind::Unknown => ResolvedDeviceSettings::default(),
    };

    for ov in &config.devices {
        if !device_override_matches(ov, meta) {
            continue;
        }
        if let Some(v) = ov.tap {
            resolved.tap = Some(v);
        }
        if let Some(v) = ov.tap_button_map {
            resolved.tap_button_map = Some(v);
        }
        if let Some(v) = ov.tap_and_drag {
            resolved.tap_and_drag = Some(v);
        }
        if let Some(v) = ov.tap_drag_lock {
            resolved.tap_drag_lock = Some(v);
        }
        if let Some(v) = ov.natural_scroll {
            resolved.natural_scroll = Some(v);
        }
        if let Some(v) = ov.click_method {
            resolved.click_method = Some(v);
        }
        if let Some(v) = ov.scroll_method {
            resolved.scroll_method = Some(v);
        }
        if let Some(v) = ov.dwt {
            resolved.dwt = Some(v);
        }
        if let Some(v) = ov.dwtp {
            resolved.dwtp = Some(v);
        }
        if let Some(v) = ov.accel_speed {
            resolved.accel_speed = Some(sanitize_accel_speed(v));
        }
        if let Some(v) = ov.accel_profile {
            resolved.accel_profile = Some(v);
        }
        if let Some(v) = ov.middle_emulation {
            resolved.middle_emulation = Some(v);
        }
        if let Some(v) = ov.left_handed {
            resolved.left_handed = Some(v);
        }
        if let Some(v) = ov.scroll_factor {
            resolved.scroll_factor = sanitize_scroll_factor(v);
        }
        if let Some(output) = ov
            .mapped_output
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            resolved.mapped_output = Some(output.to_owned());
        }
        if let Some(matrix) = ov.calibration_matrix
            && matrix.iter().all(|v| v.is_finite())
        {
            resolved.calibration_matrix = Some(matrix);
        }
    }

    resolved
}

/// Applies resolved settings to a live `libinput` [`input::Device`], guarding every setter with
/// its corresponding capability check.
///
/// Non-fatal `DeviceConfigError::Unsupported` responses are logged at `debug!` and
/// `DeviceConfigError::Invalid` responses are logged at `warn!`.
///
/// Note: `dwtp` (disable-while-trackpointing) is resolved on [`ResolvedDeviceSettings`] for schema
/// completeness, while Smithay 0.7 compiles `input` with the `libinput_1_19` feature set (prior to
/// `libinput_1_21` where `config_dwtp_*` bindings were introduced).
pub fn apply_settings_to_libinput_device(
    device: &mut input::Device,
    settings: &ResolvedDeviceSettings,
) {
    if device.config_tap_finger_count() > 0 {
        if let Some(enabled) = settings.tap {
            log_config_result(device.config_tap_set_enabled(enabled), device, "tap");
        }
        if let Some(map) = settings.tap_button_map {
            let libinput_map = to_libinput_tap_button_map(map);
            log_config_result(
                device.config_tap_set_button_map(libinput_map),
                device,
                "tap_button_map",
            );
        }
        if let Some(enabled) = settings.tap_and_drag {
            log_config_result(
                device.config_tap_set_drag_enabled(enabled),
                device,
                "tap_and_drag",
            );
        }
        if let Some(enabled) = settings.tap_drag_lock {
            log_config_result(
                device.config_tap_set_drag_lock_enabled(enabled),
                device,
                "tap_drag_lock",
            );
        }
    }

    if let Some(enabled) = settings.natural_scroll
        && device.config_scroll_has_natural_scroll()
    {
        log_config_result(
            device.config_scroll_set_natural_scroll_enabled(enabled),
            device,
            "natural_scroll",
        );
    }

    if let Some(method) = settings.click_method {
        let supported_methods = device.config_click_methods();
        match to_libinput_click_method(method) {
            Some(libinput_method) if supported_methods.contains(&libinput_method) => {
                log_config_result(
                    device.config_click_set_method(libinput_method),
                    device,
                    "click_method",
                );
            }
            Some(_) => {
                debug!(
                    sysname = device.sysname(),
                    name = device.name(),
                    click_method = %method,
                    "click method not supported by libinput device; skipping"
                );
            }
            None if !supported_methods.is_empty() => {
                debug!(
                    sysname = device.sysname(),
                    name = device.name(),
                    "libinput 0.9 bindings do not expose ClickMethod::None; leaving click method unchanged"
                );
            }
            None => {}
        }
    }

    if let Some(method) = settings.scroll_method {
        let supported_methods = device.config_scroll_methods();
        let libinput_method = to_libinput_scroll_method(method);
        // `input` 0.9's `config_scroll_methods()` tests `bitmask & 0 != 0` for `NoScroll` so
        // `NoScroll` is never pushed into the Vec, even though `libinput` always permits
        // disabling scrolling on any device with configurable scroll methods.
        let is_supported = if libinput_method == input::ScrollMethod::NoScroll {
            !supported_methods.is_empty()
        } else {
            supported_methods.contains(&libinput_method)
        };
        if is_supported {
            log_config_result(
                device.config_scroll_set_method(libinput_method),
                device,
                "scroll_method",
            );
        } else {
            debug!(
                sysname = device.sysname(),
                name = device.name(),
                scroll_method = %method,
                "scroll method not supported by libinput device; skipping"
            );
        }
    }

    if let Some(enabled) = settings.dwt
        && device.config_dwt_is_available()
    {
        log_config_result(device.config_dwt_set_enabled(enabled), device, "dwt");
    }

    if device.config_accel_is_available() {
        if let Some(speed) = settings.accel_speed {
            let clamped = sanitize_accel_speed(speed);
            log_config_result(
                device.config_accel_set_speed(clamped),
                device,
                "accel_speed",
            );
        }
        if let Some(profile) = settings.accel_profile {
            let libinput_profile = to_libinput_accel_profile(profile);
            if device.config_accel_profiles().contains(&libinput_profile) {
                log_config_result(
                    device.config_accel_set_profile(libinput_profile),
                    device,
                    "accel_profile",
                );
            } else {
                debug!(
                    sysname = device.sysname(),
                    name = device.name(),
                    accel_profile = %profile,
                    "accel profile not supported by libinput device; skipping"
                );
            }
        }
    }

    if let Some(enabled) = settings.middle_emulation
        && device.config_middle_emulation_is_available()
    {
        log_config_result(
            device.config_middle_emulation_set_enabled(enabled),
            device,
            "middle_emulation",
        );
    }

    if let Some(enabled) = settings.left_handed
        && device.config_left_handed_is_available()
    {
        log_config_result(
            device.config_left_handed_set(enabled),
            device,
            "left_handed",
        );
    }

    if device.config_calibration_has_matrix() {
        if let Some(matrix) = settings.calibration_matrix
            && matrix.iter().all(|v| v.is_finite())
        {
            log_config_result(
                device.config_calibration_set_matrix(matrix),
                device,
                "calibration_matrix",
            );
        } else if settings.calibration_matrix.is_none() {
            let default_matrix = device.config_calibration_default_matrix();
            if device.config_calibration_matrix() != default_matrix {
                let restore = default_matrix.unwrap_or(IDENTITY_CALIBRATION_MATRIX);
                log_config_result(
                    device.config_calibration_set_matrix(restore),
                    device,
                    "calibration_matrix",
                );
            }
        }
    }
}

/// Internal entry stored per connected `libinput` device inside [`DeviceRegistry`].
#[derive(Debug)]
struct TrackedDevice {
    device: input::Device,
    metadata: DeviceMetadata,
    settings: ResolvedDeviceSettings,
}

/// Live registry of connected `libinput` devices keyed deterministically by kernel sysname.
///
/// Handles hotplug registration/removal, immediate per-device configuration application, live
/// `input.toml` reconfiguration across all connected devices, and fast lookup of cached
/// `scroll_factor` and `mapped_output` values on hot input event paths.
#[derive(Debug, Default)]
pub struct DeviceRegistry {
    devices: BTreeMap<String, TrackedDevice>,
}

impl DeviceRegistry {
    /// Creates an empty [`DeviceRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a newly added `libinput` device, immediately resolves and applies `config`,
    /// stores the live handle keyed by sysname, and returns its IPC [`InputDeviceSummary`].
    pub fn on_device_added(
        &mut self,
        mut device: input::Device,
        config: &InputConfig,
    ) -> InputDeviceSummary {
        let metadata = DeviceMetadata::from_libinput_device(&device);
        let settings = resolve_device_settings(config, &metadata);
        apply_settings_to_libinput_device(&mut device, &settings);

        let summary = metadata.to_summary(settings.mapped_output.clone());
        let sysname = metadata.sysname.clone();
        self.devices.insert(
            sysname,
            TrackedDevice {
                device,
                metadata,
                settings,
            },
        );
        summary
    }

    /// Removes a disconnected `libinput` device from the registry, returning `true` if it was
    /// previously tracked.
    pub fn on_device_removed(&mut self, device: &input::Device) -> bool {
        self.remove_by_sysname(device.sysname())
    }

    /// Removes a tracked device by kernel sysname (e.g. `"event4"`), returning `true` if an entry
    /// was removed.
    pub fn remove_by_sysname(&mut self, sysname: &str) -> bool {
        self.devices.remove(sysname).is_some()
    }

    /// Re-resolves and re-applies `config` across every tracked `libinput` device (for live
    /// `input.toml` reloads, `kylverctl input` mutations, and VT resume).
    ///
    /// Returns the number of tracked devices reconfigured.
    pub fn reapply_all(&mut self, config: &InputConfig) -> usize {
        let mut count = 0_usize;
        for tracked in self.devices.values_mut() {
            let resolved = resolve_device_settings(config, &tracked.metadata);
            apply_settings_to_libinput_device(&mut tracked.device, &resolved);
            tracked.settings = resolved;
            count += 1;
        }
        count
    }

    /// Returns the resolved scroll speed multiplier for `sysname`, or `1.0`
    /// ([`DEFAULT_SCROLL_FACTOR`]) when `sysname` is not tracked.
    #[must_use]
    pub fn scroll_factor_for_sysname(&self, sysname: &str) -> f64 {
        self.devices
            .get(sysname)
            .map_or(DEFAULT_SCROLL_FACTOR, |tracked| {
                tracked.settings.scroll_factor
            })
    }

    /// Returns the resolved Wayland output connector name mapped to `sysname`, if any.
    #[must_use]
    pub fn mapped_output_for_sysname(&self, sysname: &str) -> Option<&str> {
        self.devices
            .get(sysname)
            .and_then(|tracked| tracked.settings.mapped_output.as_deref())
    }

    /// Returns deterministic, sysname-sorted [`InputDeviceSummary`] records for every tracked
    /// device.
    #[must_use]
    pub fn summaries(&self) -> Vec<InputDeviceSummary> {
        self.devices
            .values()
            .map(|tracked| {
                tracked
                    .metadata
                    .to_summary(tracked.settings.mapped_output.clone())
            })
            .collect()
    }

    /// Returns the number of currently tracked `libinput` devices.
    #[must_use]
    pub fn len(&self) -> usize {
        self.devices.len()
    }

    /// Returns `true` if no `libinput` devices are currently tracked.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.devices.is_empty()
    }
}

fn sanitize_accel_speed(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(MIN_ACCEL_SPEED, MAX_ACCEL_SPEED)
    } else {
        DEFAULT_ACCEL_SPEED
    }
}

fn sanitize_scroll_factor(value: f64) -> f64 {
    if value.is_finite() {
        value.clamp(MIN_SCROLL_FACTOR, MAX_SCROLL_FACTOR)
    } else {
        DEFAULT_SCROLL_FACTOR
    }
}

const fn to_libinput_tap_button_map(map: TapButtonMap) -> input::TapButtonMap {
    match map {
        TapButtonMap::Lrm => input::TapButtonMap::LeftRightMiddle,
        TapButtonMap::Lmr => input::TapButtonMap::LeftMiddleRight,
    }
}

const fn to_libinput_click_method(method: ClickMethod) -> Option<input::ClickMethod> {
    match method {
        ClickMethod::ButtonAreas => Some(input::ClickMethod::ButtonAreas),
        ClickMethod::Clickfinger => Some(input::ClickMethod::Clickfinger),
        ClickMethod::None => None,
    }
}

const fn to_libinput_scroll_method(method: ScrollMethod) -> input::ScrollMethod {
    match method {
        ScrollMethod::TwoFinger => input::ScrollMethod::TwoFinger,
        ScrollMethod::Edge => input::ScrollMethod::Edge,
        ScrollMethod::OnButtonDown => input::ScrollMethod::OnButtonDown,
        ScrollMethod::NoScroll => input::ScrollMethod::NoScroll,
    }
}

const fn to_libinput_accel_profile(profile: AccelProfile) -> input::AccelProfile {
    match profile {
        AccelProfile::Adaptive => input::AccelProfile::Adaptive,
        AccelProfile::Flat => input::AccelProfile::Flat,
    }
}

fn log_config_result(result: DeviceConfigResult, device: &input::Device, setting: &'static str) {
    match result {
        Ok(()) => {}
        Err(DeviceConfigError::Unsupported) => {
            debug!(
                sysname = device.sysname(),
                name = device.name(),
                setting,
                "libinput device does not support setting"
            );
        }
        Err(DeviceConfigError::Invalid) => {
            warn!(
                sysname = device.sysname(),
                name = device.name(),
                setting,
                "libinput rejected setting value as invalid"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use kylver_tokens::{PointerConfig, TouchpadConfig};

    use super::*;

    fn sample_touchpad() -> DeviceMetadata {
        DeviceMetadata {
            sysname: "event6".to_owned(),
            name: "SynPS/2 Synaptics TouchPad".to_owned(),
            kind: DeviceKind::Touchpad,
            vendor_id: 0x0002,
            product_id: 0x0007,
            tap_supported: true,
            natural_scroll_supported: true,
        }
    }

    fn sample_mouse() -> DeviceMetadata {
        DeviceMetadata {
            sysname: "event4".to_owned(),
            name: "Logitech MX Master 3S".to_owned(),
            kind: DeviceKind::Pointer,
            vendor_id: 0x046d,
            product_id: 0x4082,
            tap_supported: false,
            natural_scroll_supported: true,
        }
    }

    fn sample_touchscreen() -> DeviceMetadata {
        DeviceMetadata {
            sysname: "event9".to_owned(),
            name: "ELAN Touchscreen".to_owned(),
            kind: DeviceKind::Touch,
            vendor_id: 0x04f3,
            product_id: 0x2a10,
            tap_supported: false,
            natural_scroll_supported: false,
        }
    }

    fn sample_tablet_pen() -> DeviceMetadata {
        DeviceMetadata {
            sysname: "event12".to_owned(),
            name: "Wacom Intuos Pro M Pen".to_owned(),
            kind: DeviceKind::TabletTool,
            vendor_id: 0x056a,
            product_id: 0x0357,
            tap_supported: false,
            natural_scroll_supported: false,
        }
    }

    fn sample_keyboard() -> DeviceMetadata {
        DeviceMetadata {
            sysname: "event3".to_owned(),
            name: "AT Translated Set 2 keyboard".to_owned(),
            kind: DeviceKind::Keyboard,
            vendor_id: 0x0001,
            product_id: 0x0001,
            tap_supported: false,
            natural_scroll_supported: false,
        }
    }

    #[test]
    fn classify_device_kind_distinguishes_all_hardware_classes_and_multi_capability_devices() {
        // Touchpad: Pointer + Gesture with tap support.
        assert_eq!(
            classify_device_kind(&[DeviceCapability::Pointer, DeviceCapability::Gesture], 3),
            DeviceKind::Touchpad
        );
        // Standard mouse: Pointer without tap support.
        assert_eq!(
            classify_device_kind(&[DeviceCapability::Pointer], 0),
            DeviceKind::Pointer
        );
        // Gaming mouse exposing Pointer + Keyboard (macro keys) classifies as Pointer.
        assert_eq!(
            classify_device_kind(&[DeviceCapability::Keyboard, DeviceCapability::Pointer], 0),
            DeviceKind::Pointer
        );
        // Touchscreen (even if also advertising Gesture or Pointer) classifies as Touch.
        assert_eq!(
            classify_device_kind(&[DeviceCapability::Touch, DeviceCapability::Gesture], 0),
            DeviceKind::Touch
        );
        // Graphics tablet stylus (even if also advertising Pointer) classifies as TabletTool.
        assert_eq!(
            classify_device_kind(
                &[DeviceCapability::Pointer, DeviceCapability::TabletTool],
                0
            ),
            DeviceKind::TabletTool
        );
        // Graphics tablet pad (even if also advertising Keyboard) classifies as TabletPad.
        assert_eq!(
            classify_device_kind(
                &[DeviceCapability::Keyboard, DeviceCapability::TabletPad],
                0
            ),
            DeviceKind::TabletPad
        );
        // Keyboard (even if also advertising Switch) classifies as Keyboard.
        assert_eq!(
            classify_device_kind(&[DeviceCapability::Keyboard, DeviceCapability::Switch], 0),
            DeviceKind::Keyboard
        );
        // Gesture-only, Switch-only, and capability-less devices.
        assert_eq!(
            classify_device_kind(&[DeviceCapability::Gesture], 0),
            DeviceKind::Gesture
        );
        assert_eq!(
            classify_device_kind(&[DeviceCapability::Switch], 0),
            DeviceKind::Switch
        );
        assert_eq!(classify_device_kind(&[], 0), DeviceKind::Unknown);

        // Verify canonical string representations match IPC expectations.
        assert_eq!(DeviceKind::Keyboard.as_str(), "keyboard");
        assert_eq!(DeviceKind::Touchpad.as_str(), "touchpad");
        assert_eq!(DeviceKind::Pointer.as_str(), "pointer");
        assert_eq!(DeviceKind::Touch.as_str(), "touch");
        assert_eq!(DeviceKind::TabletTool.as_str(), "tablet-tool");
        assert_eq!(DeviceKind::TabletPad.as_str(), "tablet-pad");
        assert_eq!(DeviceKind::Gesture.as_str(), "gesture");
        assert_eq!(DeviceKind::Switch.as_str(), "switch");
        assert_eq!(DeviceKind::Unknown.as_str(), "unknown");
        assert_eq!(DeviceKind::Touchpad.to_string(), "touchpad");
    }

    #[test]
    fn resolve_base_settings_for_touchpad_pointer_and_neutral_classes() {
        let config = InputConfig {
            touchpad: TouchpadConfig {
                tap: false,
                tap_button_map: TapButtonMap::Lmr,
                tap_and_drag: false,
                tap_drag_lock: true,
                natural_scroll: false,
                click_method: ClickMethod::ButtonAreas,
                scroll_method: ScrollMethod::Edge,
                dwt: false,
                dwtp: false,
                accel_speed: 0.45,
                accel_profile: AccelProfile::Flat,
                middle_emulation: true,
                left_handed: true,
                scroll_factor: 1.75,
            },
            pointer: PointerConfig {
                accel_speed: -0.25,
                accel_profile: AccelProfile::Flat,
                natural_scroll: true,
                left_handed: true,
                middle_emulation: true,
                scroll_factor: 2.5,
            },
            ..InputConfig::default()
        };

        let tp = resolve_device_settings(&config, &sample_touchpad());
        assert_eq!(tp.tap, Some(false));
        assert_eq!(tp.tap_button_map, Some(TapButtonMap::Lmr));
        assert_eq!(tp.tap_and_drag, Some(false));
        assert_eq!(tp.tap_drag_lock, Some(true));
        assert_eq!(tp.natural_scroll, Some(false));
        assert_eq!(tp.click_method, Some(ClickMethod::ButtonAreas));
        assert_eq!(tp.scroll_method, Some(ScrollMethod::Edge));
        assert_eq!(tp.dwt, Some(false));
        assert_eq!(tp.dwtp, Some(false));
        assert_eq!(tp.accel_speed, Some(0.45));
        assert_eq!(tp.accel_profile, Some(AccelProfile::Flat));
        assert_eq!(tp.middle_emulation, Some(true));
        assert_eq!(tp.left_handed, Some(true));
        assert!((tp.scroll_factor - 1.75).abs() < 1e-9);
        assert_eq!(tp.mapped_output, None);
        assert_eq!(tp.calibration_matrix, None);

        let mouse = resolve_device_settings(&config, &sample_mouse());
        assert_eq!(mouse.tap, None);
        assert_eq!(mouse.tap_button_map, None);
        assert_eq!(mouse.tap_and_drag, None);
        assert_eq!(mouse.tap_drag_lock, None);
        assert_eq!(mouse.click_method, None);
        assert_eq!(mouse.scroll_method, None);
        assert_eq!(mouse.dwt, None);
        assert_eq!(mouse.dwtp, None);
        assert_eq!(mouse.natural_scroll, Some(true));
        assert_eq!(mouse.accel_speed, Some(-0.25));
        assert_eq!(mouse.accel_profile, Some(AccelProfile::Flat));
        assert_eq!(mouse.middle_emulation, Some(true));
        assert_eq!(mouse.left_handed, Some(true));
        assert!((mouse.scroll_factor - 2.5).abs() < 1e-9);

        // Keyboards, touchscreens, and tablets start neutral until matched by `[[device]]`.
        for meta in [sample_keyboard(), sample_touchscreen(), sample_tablet_pen()] {
            let neutral = resolve_device_settings(&config, &meta);
            assert_eq!(neutral, ResolvedDeviceSettings::default());
            assert!((neutral.scroll_factor - DEFAULT_SCROLL_FACTOR).abs() < 1e-9);
        }
    }

    #[test]
    fn stacked_device_overrides_apply_in_order_with_glob_sysname_and_usb_id_matching() {
        let config = InputConfig {
            devices: vec![
                // Empty criteria override must be ignored safely.
                DeviceOverrideConfig {
                    accel_speed: Some(-0.9),
                    scroll_factor: Some(9.0),
                    mapped_output: Some("BOGUS-1".to_owned()),
                    ..DeviceOverrideConfig::default()
                },
                // Whitespace-only criteria override must also be ignored safely.
                DeviceOverrideConfig {
                    match_name: Some("   ".to_owned()),
                    sysname: Some("\t".to_owned()),
                    left_handed: Some(true),
                    ..DeviceOverrideConfig::default()
                },
                // First matching rule (case-insensitive `*` + `?` glob): sets flat profile, speed,
                // scroll_factor, and natural_scroll.
                DeviceOverrideConfig {
                    match_name: Some("*logitech*mx master ??".to_owned()),
                    accel_profile: Some(AccelProfile::Flat),
                    accel_speed: Some(-0.2),
                    scroll_factor: Some(1.5),
                    natural_scroll: Some(true),
                    ..DeviceOverrideConfig::default()
                },
                // Non-matching rule (wrong product_id despite matching vendor_id and name).
                DeviceOverrideConfig {
                    match_name: Some("*Logitech*".to_owned()),
                    vendor_id: Some(0x046d),
                    product_id: Some(0x9999),
                    accel_speed: Some(0.99),
                    left_handed: Some(true),
                    ..DeviceOverrideConfig::default()
                },
                // Second matching rule (vendor_id + product_id + sysname glob): partially overrides
                // accel_speed and scroll_factor while preserving accel_profile and natural_scroll.
                DeviceOverrideConfig {
                    sysname: Some("event?".to_owned()),
                    vendor_id: Some(0x046d),
                    product_id: Some(0x4082),
                    accel_speed: Some(0.35),
                    scroll_factor: Some(2.25),
                    middle_emulation: Some(true),
                    ..DeviceOverrideConfig::default()
                },
            ],
            ..InputConfig::default()
        };

        let mouse = resolve_device_settings(&config, &sample_mouse());
        assert_eq!(mouse.accel_profile, Some(AccelProfile::Flat));
        assert_eq!(mouse.accel_speed, Some(0.35));
        assert_eq!(mouse.natural_scroll, Some(true));
        assert_eq!(mouse.middle_emulation, Some(true));
        assert_eq!(mouse.left_handed, Some(false));
        assert!((mouse.scroll_factor - 2.25).abs() < 1e-9);
        assert_eq!(mouse.mapped_output, None);

        // Unmatched touchpad is untouched by mouse/empty overrides.
        let tp = resolve_device_settings(&config, &sample_touchpad());
        assert_eq!(tp.accel_speed, Some(DEFAULT_ACCEL_SPEED));
        assert!((tp.scroll_factor - DEFAULT_SCROLL_FACTOR).abs() < 1e-9);
        assert_eq!(tp.mapped_output, None);
    }

    #[test]
    fn sanitization_clamps_ranges_and_rejects_non_finite_floats_and_matrices() {
        let config = InputConfig {
            touchpad: TouchpadConfig {
                accel_speed: 4.2,
                scroll_factor: f64::NAN,
                ..TouchpadConfig::default()
            },
            pointer: PointerConfig {
                accel_speed: f64::NEG_INFINITY,
                scroll_factor: 0.001,
                ..PointerConfig::default()
            },
            devices: vec![
                // Touchscreen: valid calibration matrix & trimmed mapped_output.
                DeviceOverrideConfig {
                    match_name: Some("*ELAN*Touchscreen*".to_owned()),
                    mapped_output: Some("  eDP-1  ".to_owned()),
                    calibration_matrix: Some([0.0, -1.0, 1.0, 1.0, 0.0, 0.0]),
                    ..DeviceOverrideConfig::default()
                },
                // Later override with NaN calibration matrix and whitespace mapped_output must NOT
                // corrupt the valid values from the earlier block.
                DeviceOverrideConfig {
                    sysname: Some("event9".to_owned()),
                    mapped_output: Some("   ".to_owned()),
                    calibration_matrix: Some([1.0, f32::NAN, 0.0, 0.0, 1.0, 0.0]),
                    scroll_factor: Some(999.0),
                    accel_speed: Some(-99.0),
                    ..DeviceOverrideConfig::default()
                },
                // Tablet: invalid infinite calibration matrix alone resolves to None.
                DeviceOverrideConfig {
                    match_name: Some("Wacom*".to_owned()),
                    mapped_output: Some("DP-2".to_owned()),
                    calibration_matrix: Some([f32::INFINITY, 0.0, 0.0, 0.0, 1.0, 0.0]),
                    left_handed: Some(true),
                    ..DeviceOverrideConfig::default()
                },
            ],
            ..InputConfig::default()
        };

        let tp = resolve_device_settings(&config, &sample_touchpad());
        assert_eq!(tp.accel_speed, Some(MAX_ACCEL_SPEED));
        assert_eq!(tp.scroll_factor, DEFAULT_SCROLL_FACTOR);

        let mouse = resolve_device_settings(&config, &sample_mouse());
        assert_eq!(mouse.accel_speed, Some(DEFAULT_ACCEL_SPEED));
        assert_eq!(mouse.scroll_factor, MIN_SCROLL_FACTOR);

        let touch = resolve_device_settings(&config, &sample_touchscreen());
        assert_eq!(touch.mapped_output.as_deref(), Some("eDP-1"));
        assert_eq!(
            touch.calibration_matrix,
            Some([0.0, -1.0, 1.0, 1.0, 0.0, 0.0])
        );
        assert_eq!(touch.scroll_factor, MAX_SCROLL_FACTOR);
        assert_eq!(touch.accel_speed, Some(MIN_ACCEL_SPEED));

        let pen = resolve_device_settings(&config, &sample_tablet_pen());
        assert_eq!(pen.mapped_output.as_deref(), Some("DP-2"));
        assert_eq!(pen.calibration_matrix, None);
        assert_eq!(pen.left_handed, Some(true));
    }

    #[test]
    fn touchpad_and_trackpoint_overrides_apply_all_knob_fields_and_sanitize_non_finite_overrides() {
        let trackpoint = DeviceMetadata {
            sysname: "event7".to_owned(),
            name: "TPPS/2 Elan TrackPoint".to_owned(),
            kind: DeviceKind::Pointer,
            vendor_id: 0x0002,
            product_id: 0x000a,
            tap_supported: false,
            natural_scroll_supported: true,
        };

        let config = InputConfig {
            devices: vec![
                // Touchpad override exercising every touchpad-specific knob and NaN/Inf override
                // sanitization.
                DeviceOverrideConfig {
                    match_name: Some("SynPS/2 Synaptics TouchPad".to_owned()),
                    sysname: Some("event6".to_owned()),
                    vendor_id: Some(0x0002),
                    product_id: Some(0x0007),
                    tap: Some(false),
                    tap_button_map: Some(TapButtonMap::Lmr),
                    tap_and_drag: Some(false),
                    tap_drag_lock: Some(true),
                    natural_scroll: Some(false),
                    click_method: Some(ClickMethod::ButtonAreas),
                    scroll_method: Some(ScrollMethod::Edge),
                    dwt: Some(false),
                    dwtp: Some(false),
                    accel_speed: Some(f64::NAN),
                    accel_profile: Some(AccelProfile::Flat),
                    middle_emulation: Some(true),
                    left_handed: Some(true),
                    scroll_factor: Some(f64::INFINITY),
                    ..DeviceOverrideConfig::default()
                },
                // TrackPoint (classified as Pointer) opting into OnButtonDown scroll_method.
                DeviceOverrideConfig {
                    match_name: Some("*TrackPoint*".to_owned()),
                    scroll_method: Some(ScrollMethod::OnButtonDown),
                    accel_speed: Some(0.25),
                    scroll_factor: Some(0.75),
                    ..DeviceOverrideConfig::default()
                },
            ],
            ..InputConfig::default()
        };

        let tp = resolve_device_settings(&config, &sample_touchpad());
        assert_eq!(tp.tap, Some(false));
        assert_eq!(tp.tap_button_map, Some(TapButtonMap::Lmr));
        assert_eq!(tp.tap_and_drag, Some(false));
        assert_eq!(tp.tap_drag_lock, Some(true));
        assert_eq!(tp.natural_scroll, Some(false));
        assert_eq!(tp.click_method, Some(ClickMethod::ButtonAreas));
        assert_eq!(tp.scroll_method, Some(ScrollMethod::Edge));
        assert_eq!(tp.dwt, Some(false));
        assert_eq!(tp.dwtp, Some(false));
        assert_eq!(tp.accel_speed, Some(DEFAULT_ACCEL_SPEED));
        assert_eq!(tp.accel_profile, Some(AccelProfile::Flat));
        assert_eq!(tp.middle_emulation, Some(true));
        assert_eq!(tp.left_handed, Some(true));
        assert_eq!(tp.scroll_factor, DEFAULT_SCROLL_FACTOR);

        let tp_point = resolve_device_settings(&config, &trackpoint);
        assert_eq!(tp_point.scroll_method, Some(ScrollMethod::OnButtonDown));
        assert_eq!(tp_point.accel_speed, Some(0.25));
        assert!((tp_point.scroll_factor - 0.75).abs() < 1e-9);
        // Unspecified touchpad-only fields remain None on Pointer devices.
        assert_eq!(tp_point.tap, None);
        assert_eq!(tp_point.click_method, None);
        assert_eq!(tp_point.dwt, None);
    }

    #[test]
    fn device_metadata_summary_and_empty_registry_defaults_behave_deterministically() {
        let config = InputConfig {
            devices: vec![DeviceOverrideConfig {
                match_name: Some("*Wacom*Intuos*".to_owned()),
                mapped_output: Some("DP-1".to_owned()),
                ..DeviceOverrideConfig::default()
            }],
            ..InputConfig::default()
        };

        let pen_meta = sample_tablet_pen();
        let resolved = resolve_device_settings(&config, &pen_meta);
        let summary = pen_meta.to_summary(resolved.mapped_output);
        assert_eq!(
            summary,
            InputDeviceSummary {
                sysname: "event12".to_owned(),
                name: "Wacom Intuos Pro M Pen".to_owned(),
                kind: "tablet-tool".to_owned(),
                vendor_id: 0x056a,
                product_id: 0x0357,
                tap_supported: false,
                natural_scroll_supported: false,
                mapped_output: Some("DP-1".to_owned()),
            }
        );

        let mut registry = DeviceRegistry::new();
        assert!(registry.is_empty());
        assert_eq!(registry.len(), 0);
        assert!(registry.summaries().is_empty());
        assert!(
            (registry.scroll_factor_for_sysname("event4") - DEFAULT_SCROLL_FACTOR).abs() < 1e-9
        );
        assert_eq!(registry.mapped_output_for_sysname("event4"), None);
        assert!(!registry.remove_by_sysname("event4"));
        assert_eq!(registry.reapply_all(&config), 0);
    }

    #[test]
    fn libinput_enum_conversions_cover_all_variants() {
        assert_eq!(
            to_libinput_tap_button_map(TapButtonMap::Lrm),
            input::TapButtonMap::LeftRightMiddle
        );
        assert_eq!(
            to_libinput_tap_button_map(TapButtonMap::Lmr),
            input::TapButtonMap::LeftMiddleRight
        );
        assert_eq!(
            to_libinput_click_method(ClickMethod::ButtonAreas),
            Some(input::ClickMethod::ButtonAreas)
        );
        assert_eq!(
            to_libinput_click_method(ClickMethod::Clickfinger),
            Some(input::ClickMethod::Clickfinger)
        );
        assert_eq!(to_libinput_click_method(ClickMethod::None), None);
        assert_eq!(
            to_libinput_scroll_method(ScrollMethod::TwoFinger),
            input::ScrollMethod::TwoFinger
        );
        assert_eq!(
            to_libinput_scroll_method(ScrollMethod::Edge),
            input::ScrollMethod::Edge
        );
        assert_eq!(
            to_libinput_scroll_method(ScrollMethod::OnButtonDown),
            input::ScrollMethod::OnButtonDown
        );
        assert_eq!(
            to_libinput_scroll_method(ScrollMethod::NoScroll),
            input::ScrollMethod::NoScroll
        );
        assert_eq!(
            to_libinput_accel_profile(AccelProfile::Adaptive),
            input::AccelProfile::Adaptive
        );
        assert_eq!(
            to_libinput_accel_profile(AccelProfile::Flat),
            input::AccelProfile::Flat
        );
    }
}
