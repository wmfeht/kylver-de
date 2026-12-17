// SPDX-License-Identifier: MIT

use super::*;

/// Reads the current keyboard LED backlight status from `/sys/class/leds/*kbd_backlight`.
#[must_use]
pub fn read_kbd_backlight_status() -> KbdBacklightStatus {
    read_kbd_backlight_status_in(Path::new(SYSFS_LEDS_ROOT))
}

/// Deterministic helper reading keyboard LED backlight status from `root`
/// (`<root>/*kbd_backlight/{brightness,max_brightness}`).
#[must_use]
pub fn read_kbd_backlight_status_in(root: &Path) -> KbdBacklightStatus {
    let Some((name, dev_dir)) = find_primary_kbd_backlight_device(root) else {
        return KbdBacklightStatus {
            available: false,
            percent: 0,
            device: None,
        };
    };

    let Some((cur, max)) = read_raw_brightness(&dev_dir) else {
        return KbdBacklightStatus {
            available: false,
            percent: 0,
            device: Some(name),
        };
    };

    KbdBacklightStatus {
        available: true,
        percent: kbd_raw_to_percent(cur, max),
        device: Some(name),
    }
}

/// Sets keyboard LED backlight brightness to `percent` (clamped to `0..=100`).
///
/// Writes directly to `/sys/class/leds/*kbd_backlight/brightness` first; if sysfs denies access
/// (`EACCES`/`EPERM`), falls back to native `zbus` `org.freedesktop.UPower.KbdBacklight` D-Bus
/// calls without spawning external binaries.
///
/// # Errors
/// Returns an error message if no keyboard backlight device exists or both sysfs and UPower D-Bus
/// writes fail.
pub fn set_kbd_backlight_percent(percent: u32) -> Result<KbdBacklightStatus, String> {
    set_kbd_backlight_percent_in(Path::new(SYSFS_LEDS_ROOT), percent)
}

/// Deterministic helper setting the primary keyboard LED backlight inside `root` to `percent`
/// (`0..=100`).
///
/// Falls back to `org.freedesktop.UPower.KbdBacklight` over system D-Bus only when `root` is the
/// live `/sys/class/leds` directory and the sysfs write fails with `PermissionDenied`.
///
/// # Errors
/// Returns an error message if no `*kbd_backlight` device exists in `root` or writing fails.
pub fn set_kbd_backlight_percent_in(
    root: &Path,
    percent: u32,
) -> Result<KbdBacklightStatus, String> {
    let clamped = percent.min(100);
    let led = KeyboardLed::primary(root)?;
    let max = led.max;
    let raw_target = kbd_percent_to_raw(clamped, max);
    led.write(raw_target)
}

struct KeyboardLed<'a> {
    root: &'a Path,
    name: String,
    dev_dir: PathBuf,
    current: u64,
    max: u64,
}

impl<'a> KeyboardLed<'a> {
    fn primary(root: &'a Path) -> Result<Self, String> {
        let Some((name, dev_dir)) = find_primary_kbd_backlight_device(root) else {
            return Err("no keyboard backlight device available".to_owned());
        };
        let (current, max) = read_raw_brightness(&dev_dir)
            .ok_or_else(|| format!("failed to read max_brightness for `{name}`"))?;
        Ok(Self {
            root,
            name,
            dev_dir,
            current,
            max,
        })
    }

    fn write(self, raw_target: u64) -> Result<KbdBacklightStatus, String> {
        let Self {
            root,
            name,
            dev_dir,
            max,
            ..
        } = self;
        let clamped_raw = raw_target.min(max);
        let quantized_pct = kbd_raw_to_percent(clamped_raw, max);

        match fs::write(dev_dir.join("brightness"), format!("{clamped_raw}\n")) {
            Ok(()) => Ok(KbdBacklightStatus {
                available: true,
                percent: quantized_pct,
                device: Some(name),
            }),
            Err(err)
                if err.kind() == std::io::ErrorKind::PermissionDenied
                    && root == Path::new(SYSFS_LEDS_ROOT) =>
            {
                set_kbd_backlight_via_upower_sync(quantized_pct)?;
                Ok(KbdBacklightStatus {
                    available: true,
                    percent: quantized_pct,
                    device: Some(name),
                })
            }
            Err(err) => Err(format!(
                "failed to write sysfs keyboard brightness for `{name}` in `{}`: {err}",
                root.display()
            )),
        }
    }
}

/// Adjusts keyboard LED backlight brightness relatively by `delta_percent` (clamped to `0..=100`).
///
/// # Errors
/// Returns an error if no keyboard backlight device is available or updating brightness fails.
pub fn adjust_kbd_backlight_percent(delta_percent: i32) -> Result<KbdBacklightStatus, String> {
    adjust_kbd_backlight_percent_in(Path::new(SYSFS_LEDS_ROOT), delta_percent)
}

/// Deterministic helper adjusting the primary keyboard LED backlight inside `root` relatively by
/// `delta_percent` (clamped to `0..=100`).
///
/// Guarantees at least one discrete hardware step when `delta_percent` is non-zero and the device
/// is not already at `0` or `max_brightness` (preventing stalls on 2-step or 3-step laptop
/// keyboard backlights).
///
/// # Errors
/// Returns an error if no `*kbd_backlight` device is available in `root` or updating brightness
/// fails.
pub fn adjust_kbd_backlight_percent_in(
    root: &Path,
    delta_percent: i32,
) -> Result<KbdBacklightStatus, String> {
    let led = KeyboardLed::primary(root)?;
    let max = led.max;
    let cur = led.current.min(max);
    let current_pct = kbd_raw_to_percent(cur, max);
    let next_pct = i32::try_from(current_pct)
        .unwrap_or(0)
        .saturating_add(delta_percent)
        .clamp(0, 100);
    let mut raw_target = kbd_percent_to_raw(u32::try_from(next_pct).unwrap_or(0), max);

    match delta_percent.cmp(&0) {
        std::cmp::Ordering::Greater if cur < max && raw_target <= cur => {
            raw_target = cur.saturating_add(1).min(max)
        }
        std::cmp::Ordering::Less if cur > 0 && raw_target >= cur => {
            raw_target = cur.saturating_sub(1)
        }
        _ => {}
    }

    led.write(raw_target)
}

fn find_primary_kbd_backlight_device(root: &Path) -> Option<(String, PathBuf)> {
    let mut entries: Vec<(String, PathBuf)> = fs::read_dir(root)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().to_str()?.to_owned();
            if !name.to_ascii_lowercase().ends_with("kbd_backlight") {
                return None;
            }
            let path = e.path();
            let has_brightness = fs::symlink_metadata(path.join("brightness"))
                .is_ok_and(|m| m.file_type().is_file());
            let has_max = fs::symlink_metadata(path.join("max_brightness"))
                .is_ok_and(|m| m.file_type().is_file());
            if has_brightness && has_max {
                Some((name, path))
            } else {
                None
            }
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries.into_iter().next()
}

pub(super) fn kbd_raw_to_percent(cur: u64, max: u64) -> u32 {
    if max == 0 {
        return 0;
    }
    let cur128 = u128::from(cur.min(max));
    let max128 = u128::from(max);
    let pct = (cur128 * 100 + max128 / 2) / max128;
    pct.min(100) as u32
}

pub(super) fn kbd_percent_to_raw(percent: u32, max: u64) -> u64 {
    if percent == 0 || max == 0 {
        return 0;
    }
    let max128 = u128::from(max);
    let raw = (max128 * u128::from(percent.min(100)) + 50) / 100;
    raw.min(max128) as u64
}
