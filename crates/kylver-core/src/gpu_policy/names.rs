// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

struct ColonParts<'a>(Vec<&'a str>);

impl<'a> ColonParts<'a> {
    fn from_raw(raw: &'a str) -> Self {
        Self(raw.split(':').map(str::trim).collect())
    }

    fn join_pci_at(&self, idx: usize) -> Option<(String, usize)> {
        let first = self.0.get(idx)?;
        let mut combined = (*first).to_owned();
        let mut next = idx + 1;
        while let Some(tail) = self.pci_tail(&combined, next) {
            combined.push(':');
            combined.push_str(tail.0);
            combined.push(':');
            combined.push_str(tail.1);
            next += 2;
        }
        (next > idx + 1).then_some((combined, next))
    }

    fn pci_tail(&self, prefix: &str, idx: usize) -> Option<(&'a str, &'a str)> {
        if !ends_with_pci_domain(prefix.as_bytes()) {
            return None;
        }
        let bus = self.0.get(idx)?;
        let slot_fn = self.0.get(idx + 1)?;
        let valid = is_hex_len(bus.as_bytes(), 2) && starts_with_pci_slot_fn(slot_fn.as_bytes());
        valid.then_some((*bus, *slot_fn))
    }

    fn collect_devices(&self) -> Vec<String> {
        let mut devices = Vec::new();
        let mut idx = 0;
        while idx < self.0.len() {
            if let Some((joined, next)) = self.join_pci_at(idx) {
                devices.push(joined);
                idx = next;
                continue;
            }
            if !self.0[idx].is_empty() {
                devices.push(self.0[idx].to_owned());
            }
            idx += 1;
        }
        devices
    }
}

#[must_use]
pub fn parse_drm_devices_env(raw: &str) -> Vec<String> {
    if raw.contains(',') {
        return raw
            .split(',')
            .map(str::trim)
            .filter(|entry| !entry.is_empty())
            .map(str::to_owned)
            .collect();
    }
    ColonParts::from_raw(raw).collect_devices()
}

fn ends_with_pci_domain(bytes: &[u8]) -> bool {
    let Some(split) = bytes.len().checked_sub(4) else {
        return false;
    };
    let (prefix, tail) = bytes.split_at(split);
    if !is_hex_len(tail, 4) {
        return false;
    }
    matches!(prefix.last(), None | Some(b'-' | b'/'))
}

fn starts_with_pci_slot_fn(bytes: &[u8]) -> bool {
    if bytes.len() < 4 {
        return false;
    }
    let is_slot = bytes[0].is_ascii_hexdigit() && bytes[1].is_ascii_hexdigit();
    let is_func = bytes[2] == b'.' && bytes[3].is_ascii_hexdigit();
    let valid_tail = bytes.len() == 4 || !bytes[4].is_ascii_hexdigit();
    is_slot && is_func && valid_tail
}

fn is_hex_len(bytes: &[u8], expected: usize) -> bool {
    bytes.len() == expected && bytes.iter().all(u8::is_ascii_hexdigit)
}

#[must_use]
pub fn parse_hex_sysfs_u32(raw: &str) -> Option<u32> {
    let trimmed = raw.trim();
    let hex = trimmed
        .strip_prefix("0x")
        .or_else(|| trimmed.strip_prefix("0X"))
        .unwrap_or(trimmed);
    u32::from_str_radix(hex, 16).ok()
}

#[must_use]
pub fn is_internal_panel_connector(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    upper.starts_with("EDP") || upper.starts_with("LVDS") || upper.starts_with("DSI")
}

#[must_use]
pub fn card_suffix_for_path(card_path: &str) -> &str {
    card_path
        .rsplit('/')
        .next()
        .filter(|segment| !segment.is_empty())
        .unwrap_or(card_path)
}

#[must_use]
pub fn disambiguate_connector_name(
    connector_name: &str,
    card_path: &str,
    colliding: bool,
) -> String {
    let trimmed = connector_name.trim();
    if !colliding {
        return trimmed.to_owned();
    }
    format!("{trimmed}@{}", card_suffix_for_path(card_path))
}

#[must_use]
pub fn disambiguate_connector_names(entries: &[(&str, &str)]) -> Vec<String> {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for &(connector_name, _) in entries {
        *counts.entry(connector_name.trim()).or_insert(0) += 1;
    }
    entries
        .iter()
        .map(|&(connector_name, card_path)| {
            let colliding = counts.get(connector_name.trim()).copied().unwrap_or(0) > 1;
            disambiguate_connector_name(connector_name, card_path, colliding)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disambiguates_colliding_connector_names_and_keeps_unique_short() {
        let names = disambiguate_connector_names(&[
            ("eDP-1", "/dev/dri/card0"),
            ("HDMI-A-1", "/dev/dri/card0"),
            ("HDMI-A-1", "/dev/dri/card1"),
        ]);
        assert_eq!(names, vec!["eDP-1", "HDMI-A-1@card0", "HDMI-A-1@card1"]);
        assert_eq!(
            disambiguate_connector_name("DP-1", "/dev/dri/card0", false),
            "DP-1"
        );
        assert_eq!(
            disambiguate_connector_name("HDMI-A-1", "/dev/dri/card1", true),
            "HDMI-A-1@card1"
        );
    }

    #[test]
    fn parses_drm_devices_preserving_pci_colons_and_hex_sysfs_values() {
        assert_eq!(
            parse_drm_devices_env(" /dev/dri/card1 : : /dev/dri/card0 "),
            vec!["/dev/dri/card1", "/dev/dri/card0"]
        );
        assert_eq!(
            parse_drm_devices_env(
                "/dev/dri/by-path/pci-0000:01:00.0-card:/dev/dri/by-path/pci-0000:00:02.0-card"
            ),
            vec![
                "/dev/dri/by-path/pci-0000:01:00.0-card",
                "/dev/dri/by-path/pci-0000:00:02.0-card",
            ]
        );
        assert_eq!(
            parse_drm_devices_env("0000:01:00.0:0000:00:02.0"),
            vec!["0000:01:00.0", "0000:00:02.0"]
        );
        assert_eq!(
            parse_drm_devices_env("0000:01:00.0, 0000:00:02.0"),
            vec!["0000:01:00.0", "0000:00:02.0"]
        );
        assert_eq!(
            parse_drm_devices_env(
                "/dev/dri/by-path/pci-0000:00:0d.0-pci-0000:01:00.0-card:/dev/dri/by-path/pci-0000:00:02.0-card"
            ),
            vec![
                "/dev/dri/by-path/pci-0000:00:0d.0-pci-0000:01:00.0-card",
                "/dev/dri/by-path/pci-0000:00:02.0-card",
            ]
        );
        assert_eq!(parse_hex_sysfs_u32("0x8086\n"), Some(0x8086));
        assert_eq!(parse_hex_sysfs_u32("0X030200"), Some(0x030200));
        assert_eq!(parse_hex_sysfs_u32("invalid"), None);
        assert!(is_internal_panel_connector("eDP-1"));
        assert!(is_internal_panel_connector("LVDS-1"));
        assert!(is_internal_panel_connector("DSI-1"));
        assert!(!is_internal_panel_connector("HDMI-A-1"));
    }
}
