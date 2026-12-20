// SPDX-License-Identifier: MIT

use super::*;

/// Reads the current primary backlight status from `/sys/class/backlight`.
#[must_use]
pub fn read_backlight_status() -> BacklightStatus {
    read_backlight_status_in(Path::new(SYSFS_BACKLIGHT_ROOT))
}

/// Deterministic helper reading backlight status from `root`.
#[must_use]
pub fn read_backlight_status_in(root: &Path) -> BacklightStatus {
    let Some((name, dev_dir)) = find_primary_backlight_device(root) else {
        return BacklightStatus {
            available: false,
            percent: 100,
            device: None,
        };
    };

    let Some((cur, max)) = read_raw_brightness(&dev_dir) else {
        return BacklightStatus {
            available: false,
            percent: 100,
            device: Some(name),
        };
    };

    let pct = raw_to_percent(cur, max);
    BacklightStatus {
        available: true,
        percent: pct,
        device: Some(name),
    }
}

/// Sets backlight brightness to `percent` (clamped to `1..=100`).
///
/// Tries direct sysfs write first and falls back to `brightnessctl set <pct>%` if sysfs is
/// root-owned. Returns the resulting [`BacklightStatus`].
///
/// # Errors
/// Returns an error message if no backlight device exists or neither sysfs nor `brightnessctl`
/// succeeded.
pub fn set_backlight_percent(percent: u32) -> Result<BacklightStatus, String> {
    set_backlight_percent_in(Path::new(SYSFS_BACKLIGHT_ROOT), percent)
}

/// Deterministic helper setting the primary backlight inside `root` to `percent` (`1..=100`).
///
/// Falls back to `brightnessctl` only when `root` is the live `/sys/class/backlight` directory.
///
/// # Errors
/// Returns an error message if no backlight device exists in `root` or writing fails.
pub fn set_backlight_percent_in(root: &Path, percent: u32) -> Result<BacklightStatus, String> {
    let clamped = percent.clamp(1, 100);
    let Some((name, dev_dir)) = find_primary_backlight_device(root) else {
        return Err("no backlight device available".to_owned());
    };
    set_backlight_device_percent_in(root, &name, &dev_dir, clamped)
}

pub(super) fn set_backlight_device_percent_in(
    root: &Path,
    name: &str,
    dev_dir: &Path,
    clamped: u32,
) -> Result<BacklightStatus, String> {
    let (_, max) = read_raw_brightness(dev_dir)
        .ok_or_else(|| format!("failed to read max_brightness for `{name}`"))?;
    let raw_target = percent_to_raw(clamped, max);

    if fs::write(dev_dir.join("brightness"), format!("{raw_target}\n")).is_ok() {
        return Ok(BacklightStatus {
            available: true,
            percent: clamped,
            device: Some(name.to_owned()),
        });
    }

    if root != Path::new(SYSFS_BACKLIGHT_ROOT) {
        return Err(format!(
            "failed to write sysfs brightness for `{name}` in `{}`",
            root.display()
        ));
    }

    // Fallback to `brightnessctl` when sysfs requires udev/logind permissions.
    let status = Command::new("brightnessctl")
        .args(["-q", "set", &format!("{clamped}%")])
        .status()
        .map_err(|err| format!("failed to invoke brightnessctl: {err}"))?;
    if !status.success() {
        return Err(format!("brightnessctl exited with status {status}"));
    }

    Ok(BacklightStatus {
        available: true,
        percent: clamped,
        device: Some(name.to_owned()),
    })
}

/// Adjusts backlight brightness relatively by `delta_percent` (clamped to `1..=100`).
///
/// # Errors
/// Returns an error if no backlight device is available or updating brightness fails.
pub fn adjust_backlight_percent(delta_percent: i32) -> Result<BacklightStatus, String> {
    adjust_backlight_percent_in(Path::new(SYSFS_BACKLIGHT_ROOT), delta_percent)
}

/// Deterministic helper adjusting the primary backlight inside `root` relatively by
/// `delta_percent` (clamped to `1..=100`).
///
/// # Errors
/// Returns an error if no backlight device is available in `root` or updating brightness fails.
pub fn adjust_backlight_percent_in(
    root: &Path,
    delta_percent: i32,
) -> Result<BacklightStatus, String> {
    let current = read_backlight_status_in(root);
    if !current.available {
        return Err("no backlight device available".to_owned());
    }
    let next = i32::try_from(current.percent)
        .unwrap_or(100)
        .saturating_add(delta_percent)
        .clamp(1, 100);
    set_backlight_percent_in(root, u32::try_from(next).unwrap_or(1))
}

fn find_primary_backlight_device(root: &Path) -> Option<(String, PathBuf)> {
    let mut entries: Vec<(String, PathBuf)> = fs::read_dir(root)
        .ok()?
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().to_str()?.to_owned();
            let path = e.path();
            if path.join("brightness").exists() && path.join("max_brightness").exists() {
                Some((name, path))
            } else {
                None
            }
        })
        .collect();
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries.into_iter().next()
}

pub(super) fn read_raw_brightness(dev_dir: &Path) -> Option<(u64, u64)> {
    let cur: u64 = fs::read_to_string(dev_dir.join("brightness"))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    let max: u64 = fs::read_to_string(dev_dir.join("max_brightness"))
        .ok()?
        .trim()
        .parse()
        .ok()?;
    if max == 0 {
        return None;
    }
    Some((cur, max))
}

pub(super) fn raw_to_percent(cur: u64, max: u64) -> u32 {
    if max == 0 {
        return 100;
    }
    let cur128 = u128::from(cur.min(max));
    let max128 = u128::from(max);
    let pct = (cur128 * 100 + max128 / 2) / max128;
    pct.clamp(1, 100) as u32
}

pub(super) fn percent_to_raw(percent: u32, max: u64) -> u64 {
    if max == 0 {
        return 0;
    }
    let max128 = u128::from(max);
    let raw = (max128 * u128::from(percent.clamp(1, 100)) + 50) / 100;
    raw.clamp(1, max128) as u64
}
