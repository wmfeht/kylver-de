//! Pure-Rust display backlight brightness reader and writer for `kylver-shell`.
//!
//! Reads `/sys/class/backlight/*/{brightness,max_brightness}` directly without spawning external
//! processes. When adjusting brightness, writes directly to sysfs if permitted and falls back to
//! `brightnessctl set <pct>%` otherwise. Systems without a Linux backlight device (e.g. desktop
//! monitors without DDC/sysfs backlight) report `available = false` cleanly.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use serde::{Deserialize, Serialize};

const SYSFS_BACKLIGHT_ROOT: &str = "/sys/class/backlight";

/// Snapshot of display backlight brightness availability and current percentage (`1..=100`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BacklightStatus {
    /// Whether a Linux backlight device is present on this machine.
    pub available: bool,
    /// Current brightness percentage (`1..=100`, or `100` when unavailable).
    pub percent: u32,
    /// Sysfs device directory name (e.g. `"intel_backlight"`, `"amdgpu_bl0"`), if available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<String>,
}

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
    let clamped = percent.clamp(1, 100);
    let root = Path::new(SYSFS_BACKLIGHT_ROOT);
    let Some((name, dev_dir)) = find_primary_backlight_device(root) else {
        return Err("no backlight device available".to_owned());
    };
    let (_, max) = read_raw_brightness(&dev_dir)
        .ok_or_else(|| format!("failed to read max_brightness for `{name}`"))?;
    let raw_target = percent_to_raw(clamped, max);

    if fs::write(dev_dir.join("brightness"), format!("{raw_target}\n")).is_ok() {
        return Ok(BacklightStatus {
            available: true,
            percent: clamped,
            device: Some(name),
        });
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
        device: Some(name),
    })
}

/// Adjusts backlight brightness relatively by `delta_percent` (clamped to `1..=100`).
///
/// # Errors
/// Returns an error if no backlight device is available or updating brightness fails.
pub fn adjust_backlight_percent(delta_percent: i32) -> Result<BacklightStatus, String> {
    let current = read_backlight_status();
    if !current.available {
        return Err("no backlight device available".to_owned());
    }
    let next = (i32::try_from(current.percent).unwrap_or(100) + delta_percent).clamp(1, 100);
    set_backlight_percent(u32::try_from(next).unwrap_or(1))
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

fn read_raw_brightness(dev_dir: &Path) -> Option<(u64, u64)> {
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

fn raw_to_percent(cur: u64, max: u64) -> u32 {
    if max == 0 {
        return 100;
    }
    let pct = ((cur as f64 / max as f64) * 100.0).round();
    (pct.clamp(1.0, 100.0)) as u32
}

fn percent_to_raw(percent: u32, max: u64) -> u64 {
    let raw = ((f64::from(percent.clamp(1, 100)) / 100.0) * max as f64).round();
    (raw.clamp(1.0, max as f64)) as u64
}

#[cfg(test)]
mod tests {
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn reads_backlight_status_from_mock_sysfs() {
        let tmp = TempDir::new().expect("tempdir");
        let bl = tmp.path().join("intel_backlight");
        fs::create_dir_all(&bl).expect("mkdir");
        fs::write(bl.join("brightness"), "600\n").expect("write brightness");
        fs::write(bl.join("max_brightness"), "1000\n").expect("write max_brightness");

        let status = read_backlight_status_in(tmp.path());
        assert!(status.available);
        assert_eq!(status.percent, 60);
        assert_eq!(status.device.as_deref(), Some("intel_backlight"));
    }

    #[test]
    fn reports_unavailable_when_backlight_dir_is_empty() {
        let tmp = TempDir::new().expect("tempdir");
        let status = read_backlight_status_in(tmp.path());
        assert!(!status.available);
        assert_eq!(status.percent, 100);
        assert!(status.device.is_none());
    }
}
