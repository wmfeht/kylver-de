// SPDX-License-Identifier: MIT

use super::*;

/// Scans `/sys/class/drm` to map display connector names (e.g. `"DP-1"`) to Linux I2C bus indices
/// (e.g. `7` for `/dev/i2c-7`).
#[must_use]
pub fn discover_connector_i2c_buses() -> BTreeMap<String, u32> {
    discover_connector_i2c_buses_in(Path::new(SYSFS_DRM_ROOT))
}

/// Deterministic helper scanning `drm_root` (`card*-<connector>/ddc/i2c-*`,
/// `card*-<connector>/ddc` symlink -> `.../i2c-*`, and `card*-<connector>/i2c-*`) to map DRM
/// connector names to I2C bus numbers without stalling on unrelated SMBus/GPU adapters.
#[must_use]
pub fn discover_connector_i2c_buses_in(drm_root: &Path) -> BTreeMap<String, u32> {
    let Ok(read_dir) = fs::read_dir(drm_root) else {
        return BTreeMap::new();
    };

    let mut candidates: Vec<(u32, String, PathBuf)> = read_dir
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().to_str()?.to_owned();
            let (card_idx, connector) = parse_drm_connector_dir_name(&name)?;
            Some((card_idx, connector, entry.path()))
        })
        .collect();

    // Deterministic ordering: lowest card index first, then connector name.
    candidates.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

    let mut mapping = BTreeMap::new();
    for (_, connector, conn_dir) in candidates {
        if mapping.contains_key(&connector) {
            continue;
        }
        if let Some(bus) = find_connector_i2c_bus(&conn_dir) {
            mapping.insert(connector, bus);
        }
    }
    mapping
}

fn parse_drm_connector_dir_name(name: &str) -> Option<(u32, String)> {
    let rest = name.strip_prefix("card")?;
    let (card_digits, connector) = rest.split_once('-')?;
    if card_digits.is_empty() || !card_digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if connector.is_empty() {
        return None;
    }
    let card_idx = card_digits.parse::<u32>().ok()?;
    Some((card_idx, connector.to_owned()))
}

fn parse_i2c_bus_name(name: &str) -> Option<u32> {
    let digits = name.strip_prefix("i2c-")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u32>().ok()
}

fn find_i2c_bus_in_dir(dir: &Path) -> Option<u32> {
    let read_dir = fs::read_dir(dir).ok()?;
    read_dir
        .filter_map(Result::ok)
        .filter_map(|entry| parse_i2c_bus_name(entry.file_name().to_str()?))
        .min()
}

fn find_connector_i2c_bus(conn_dir: &Path) -> Option<u32> {
    // 1. Prefer `<conn_dir>/ddc`: either a symlink to `.../i2c-<N>` (real Linux DRM sysfs) or a
    //    directory containing `i2c-<N>` / `i2c-dev/i2c-<N>`.
    let ddc_path = conn_dir.join("ddc");
    if let Ok(target) = fs::read_link(&ddc_path)
        && let Some(bus) = target
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(parse_i2c_bus_name)
    {
        return Some(bus);
    }
    if ddc_path.is_dir() {
        if let Some(bus) = find_i2c_bus_in_dir(&ddc_path) {
            return Some(bus);
        }
        if let Some(bus) = find_i2c_bus_in_dir(&ddc_path.join("i2c-dev")) {
            return Some(bus);
        }
    }

    // 2. Fallback: `<conn_dir>/i2c-*` or `<conn_dir>/i2c-dev/i2c-*`.
    if let Some(bus) = find_i2c_bus_in_dir(conn_dir) {
        return Some(bus);
    }
    find_i2c_bus_in_dir(&conn_dir.join("i2c-dev"))
}

/// Diagnostic summary of Linux `/dev/i2c-*` character device accessibility for DDC/CI.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct I2cDeviceAccess {
    /// Total number of `/dev/i2c-*` device nodes discovered.
    pub device_count: usize,
    /// Number of `/dev/i2c-*` device nodes readable and writable by the current user.
    pub accessible_count: usize,
    /// Actionable remediation hint when `/dev/i2c-*` nodes exist but cannot be opened read/write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// Probes `/dev/i2c-*` read/write permissions for diagnostics (e.g. `kylverctl doctor`).
#[must_use]
pub fn probe_i2c_access() -> I2cDeviceAccess {
    probe_i2c_access_in(Path::new(DEV_ROOT))
}

/// Deterministic helper probing `i2c-*` device permissions inside `dev_root`.
#[must_use]
pub fn probe_i2c_access_in(dev_root: &Path) -> I2cDeviceAccess {
    let Ok(entries) = fs::read_dir(dev_root) else {
        return I2cDeviceAccess::default();
    };
    let mut device_count = 0usize;
    let mut accessible_count = 0usize;
    for entry in entries.filter_map(Result::ok) {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if parse_i2c_bus_name(&name).is_none() {
            continue;
        }
        device_count += 1;
        if fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(entry.path())
            .is_ok()
        {
            accessible_count += 1;
        }
    }
    let hint = if device_count > 0 && accessible_count == 0 {
        Some(
            "no accessible /dev/i2c-* devices; add your user to the `i2c` group (`sudo usermod -aG i2c $USER`) and load the `i2c-dev` kernel module".to_owned(),
        )
    } else {
        None
    };
    I2cDeviceAccess {
        device_count,
        accessible_count,
        hint,
    }
}

/// Single DDC/CI-capable display entry parsed from `ddcutil detect --terse`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DdcDetectedDisplay {
    /// 1-based display index reported by `ddcutil`.
    pub display_number: u32,
    /// Linux I2C bus number parsed from `/dev/i2c-<bus>`.
    pub bus: u32,
    /// Normalized DRM connector name (e.g. `"DP-1"` stripped from `"card0-DP-1"`), if reported.
    pub connector: Option<String>,
    /// EDID 3-letter manufacturer identifier (first field of `Monitor:`), if present.
    pub manufacturer: Option<String>,
    /// EDID monitor model name (second field of `Monitor:`), if present.
    pub model: Option<String>,
    /// EDID monitor serial number (third field of `Monitor:`), if present.
    pub serial: Option<String>,
}

/// Parses `ddcutil --terse getvcp 10` stdout (e.g. `VCP 10 C 65 100`) into a brightness
/// percentage (`0..=100`).
#[must_use]
pub fn parse_ddcutil_getvcp_terse(output: &str) -> Option<u32> {
    let (cur, max) = output.lines().find_map(brightness_values)?;
    if max == 0 {
        return None;
    }
    let pct = ((cur as f64 / max as f64) * 100.0).round();
    Some(pct.clamp(0.0, 100.0) as u32)
}

fn brightness_values(line: &str) -> Option<(u64, u64)> {
    let tokens: Vec<&str> = line.split_whitespace().collect();
    if tokens.len() < 5 {
        return None;
    }
    if !tokens[0].eq_ignore_ascii_case("VCP") {
        return None;
    }
    let feature = tokens[1]
        .strip_prefix("0x")
        .or_else(|| tokens[1].strip_prefix("0X"))
        .unwrap_or(tokens[1]);
    if !feature.eq_ignore_ascii_case(DDC_VCP_BRIGHTNESS) {
        return None;
    }
    if !tokens[2].eq_ignore_ascii_case("C") {
        return None;
    }
    Some((tokens[3].parse().ok()?, tokens[4].parse().ok()?))
}

/// Parses `ddcutil detect --terse` stdout into [`DdcDetectedDisplay`] records, skipping invalid or
/// phantom displays.
#[must_use]
pub fn parse_ddcutil_detect_terse(output: &str) -> Vec<DdcDetectedDisplay> {
    let mut displays = Vec::new();
    let mut current: Option<PartialDisplay> = None;

    for raw_line in output.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let is_indented = raw_line.starts_with(' ') || raw_line.starts_with('\t');
        if !is_indented {
            PartialDisplay::flush(&mut current, &mut displays);
            current = PartialDisplay::header(trimmed);
        } else if let Some(active) = current.as_mut() {
            active.parse_field(trimmed);
        }
    }
    PartialDisplay::flush(&mut current, &mut displays);
    displays
}

#[derive(Default)]
struct PartialDisplay {
    display_number: u32,
    bus: Option<u32>,
    connector: Option<String>,
    manufacturer: Option<String>,
    model: Option<String>,
    serial: Option<String>,
}
impl PartialDisplay {
    fn header(line: &str) -> Option<Self> {
        let display_number = line.strip_prefix("Display ")?.trim().parse().ok()?;
        Some(Self {
            display_number,
            ..Self::default()
        })
    }
    fn flush(slot: &mut Option<Self>, out: &mut Vec<DdcDetectedDisplay>) {
        if let Some(p) = slot.take()
            && let Some(bus) = p.bus
        {
            out.push(DdcDetectedDisplay {
                display_number: p.display_number,
                bus,
                connector: p.connector,
                manufacturer: p.manufacturer,
                model: p.model,
                serial: p.serial,
            });
        }
    }
    fn parse_field(&mut self, trimmed: &str) {
        let Some((key, value)) = trimmed.split_once(':') else {
            return;
        };
        let key_norm = key.trim().to_ascii_lowercase();
        let val = value.trim();
        match key_norm.as_str() {
            "i2c bus" => {
                let bus_name = val.rsplit('/').next().unwrap_or(val);
                if let Some(bus) = parse_i2c_bus_name(bus_name) {
                    self.bus = Some(bus);
                }
            }
            "drm connector" => {
                if !val.is_empty() {
                    let normalized = parse_drm_connector_dir_name(val)
                        .map_or_else(|| val.to_owned(), |(_, conn)| conn);
                    self.connector = Some(normalized);
                }
            }
            "monitor" => {
                let mut parts = val.splitn(3, ':');
                let mfg = parts.next().map(str::trim).filter(|s| !s.is_empty());
                let model = parts.next().map(str::trim).filter(|s| !s.is_empty());
                let serial = parts.next().map(str::trim).filter(|s| !s.is_empty());
                self.manufacturer = mfg.map(str::to_owned);
                self.model = model.map(str::to_owned);
                self.serial = serial.map(str::to_owned);
            }
            _ => {}
        }
    }
}

/// Matches an [`OutputDescriptor`] against `ddcutil detect --terse` entries using connector name
/// first, then EDID serial, then EDID model.
#[must_use]
pub fn match_detected_display_bus(
    output: &OutputDescriptor,
    detected: &[DdcDetectedDisplay],
) -> Option<u32> {
    // 1. Exact DRM connector name match.
    if !output.connector.trim().is_empty()
        && let Some(found) = detected.iter().find(|d| {
            d.connector
                .as_deref()
                .is_some_and(|c| c.eq_ignore_ascii_case(output.connector.trim()))
        })
    {
        return Some(found.bus);
    }

    match_serial(output, detected).or_else(|| match_model(output, detected))
}
fn match_serial(output: &OutputDescriptor, detected: &[DdcDetectedDisplay]) -> Option<u32> {
    // 2. Non-empty EDID serial match (tie-breaking with model if available).
    let out_serial = output.serial.trim();
    if !out_serial.is_empty() {
        let serial_matches: Vec<&DdcDetectedDisplay> = detected
            .iter()
            .filter(|d| {
                d.serial
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case(out_serial))
            })
            .collect();
        if serial_matches.len() == 1 {
            return Some(serial_matches[0].bus);
        }
        let out_model = output.model.trim();
        if !out_model.is_empty()
            && let Some(found) = serial_matches.iter().find(|d| {
                d.model
                    .as_deref()
                    .is_some_and(|m| m.eq_ignore_ascii_case(out_model))
            })
        {
            return Some(found.bus);
        }
        if let Some(first) = serial_matches.first() {
            return Some(first.bus);
        }
    }

    None
}
fn match_model(output: &OutputDescriptor, detected: &[DdcDetectedDisplay]) -> Option<u32> {
    // 3. Non-empty EDID model match (exact first, then case-insensitive containment).
    let out_model = output.model.trim();
    if !out_model.is_empty() {
        if let Some(found) = detected.iter().find(|d| {
            d.model
                .as_deref()
                .is_some_and(|m| m.eq_ignore_ascii_case(out_model))
        }) {
            return Some(found.bus);
        }
        let out_model_lower = out_model.to_ascii_lowercase();
        if let Some(found) = detected.iter().find(|d| {
            d.model.as_deref().is_some_and(|m| {
                let m_low = m.to_ascii_lowercase();
                m_low.contains(&out_model_lower) || out_model_lower.contains(&m_low)
            })
        }) {
            return Some(found.bus);
        }
    }

    None
}
