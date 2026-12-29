// SPDX-License-Identifier: MIT

use std::path::{Path, PathBuf};

use kylver_protocol::ipc::DiagnosticStatus;

use super::probe::ProbeOutcome;
use crate::monitor::is_internal_connector;
use crate::power::BatteryThresholdInfo;

pub(super) const ALSA_SPA_PLUGIN_REL: &str = "alsa/libspa-alsa.so";
pub(super) const BLUEZ_SPA_PLUGIN_REL: &str = "bluez5/libspa-bluez5.so";

pub(super) const RTKIT_BUS_NAME: &str = "org.freedesktop.RealtimeKit1";
pub(super) const UPOWER_POWER_PROFILES_BUS_NAME: &str = "org.freedesktop.UPower.PowerProfiles";
pub(super) const UPOWER_POWER_PROFILES_OBJECT_PATH: &str = "/org/freedesktop/UPower/PowerProfiles";
pub(super) const UPOWER_POWER_PROFILES_INTERFACE: &str = "org.freedesktop.UPower.PowerProfiles";

pub(super) const CONFLICTING_NETWORK_MANAGERS: &[(&str, &str)] = &[
    ("org.freedesktop.network1", "systemd-networkd"),
    ("net.connman.iwd", "iwd"),
    ("net.connman", "connman"),
    ("fi.w1.wpa_supplicant1", "wpa_supplicant"),
];

pub(super) fn has_sound_cards(dev_dir: &Path, asound_cards_path: &Path) -> bool {
    let has_control = std::fs::read_dir(dev_dir.join("snd"))
        .ok()
        .is_some_and(|entries| {
            entries.flatten().any(|entry| {
                entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| name.starts_with("controlC"))
            })
        });
    if has_control {
        return true;
    }
    std::fs::read_to_string(asound_cards_path)
        .ok()
        .is_some_and(|text| {
            text.lines().any(|line| {
                let trimmed = line.trim();
                !trimmed.is_empty() && !trimmed.contains("no soundcards")
            })
        })
}

pub(super) fn has_spa_plugin(spa_plugin_dirs: &[PathBuf], rel_path: &str) -> bool {
    spa_plugin_dirs
        .iter()
        .any(|dir| dir.join(rel_path).is_file())
}

pub(super) fn has_any_file(paths: &[PathBuf]) -> bool {
    paths.iter().any(|path| path.is_file())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PipewireNoNodeState {
    pub(super) has_wireplumber: bool,
    pub(super) sound_cards: bool,
    pub(super) alsa_spa: bool,
    pub(super) alsa_pipewire_conf: bool,
}

pub(super) fn classify_pipewire_no_nodes(state: PipewireNoNodeState) -> (String, String) {
    if state.sound_cards && !state.alsa_spa {
        return (
            "PipeWire reachable (0 sink(s), 0 source(s)), but libspa-alsa.so (pipewire-audio) is missing while sound cards are present".to_owned(),
            "Install `pipewire-audio` (providing `libspa-alsa.so`) and restart PipeWire and WirePlumber so ALSA sound cards are exposed.".to_owned(),
        );
    }
    let (mut summary, mut fix) = if state.has_wireplumber {
        (
            "PipeWire reachable (0 sink(s), 0 source(s))".to_owned(),
            "Check that audio hardware is available and WirePlumber has exposed sinks or sources."
                .to_owned(),
        )
    } else {
        (
            "PipeWire reachable (0 sink(s), 0 source(s); WirePlumber not detected)".to_owned(),
            "Check that WirePlumber or a PipeWire session manager is running and audio hardware is available.".to_owned(),
        )
    };
    if !state.alsa_pipewire_conf {
        summary.push_str("; 99-pipewire-default.conf missing");
        fix.push_str(" Also verify ALSA-to-PipeWire routing (`99-pipewire-default.conf`).");
    }
    (summary, fix)
}

pub(super) fn classify_rtkit(
    bus_owned: Result<bool, String>,
    activatable: Option<bool>,
) -> ProbeOutcome {
    match (bus_owned, activatable) {
        (Ok(true), known) => {
            let detail = match known {
                Some(flag) => format!("owned=true, activatable={flag}"),
                None => "owned=true, activatable=unknown".to_owned(),
            };
            ProbeOutcome::ok("RTKit (org.freedesktop.RealtimeKit1) is running on the system bus")
                .detail(Some(detail))
        }
        (Ok(false), Some(true)) => ProbeOutcome::ok(
            "RTKit (org.freedesktop.RealtimeKit1) is D-Bus activatable on the system bus",
        )
        .detail(Some("owned=false, activatable=true".to_owned())),
        (Ok(false), Some(false) | None) => ProbeOutcome::with_status(
            DiagnosticStatus::NotRunning,
            "RTKit (`rtkit` / org.freedesktop.RealtimeKit1) is not running or activatable on the system bus",
        )
        .detail(Some(format!(
            "owned=false, activatable={}",
            activatable.map_or("unknown", |v| if v { "true" } else { "false" })
        )))
        .remediation(
            "Install and enable `rtkit` (`org.freedesktop.RealtimeKit1`) for real-time PipeWire audio scheduling.",
        ),
        (Err(err), _) => ProbeOutcome::with_status(
            DiagnosticStatus::NotRunning,
            "System D-Bus unavailable while checking RTKit",
        )
        .detail(Some(err))
        .remediation("Ensure the system D-Bus daemon is running so RTKit can be reached."),
    }
}

pub(super) fn format_charge_threshold_detail(info: Option<&BatteryThresholdInfo>) -> String {
    match info {
        Some(t) => format!(
            "charge_threshold={}:{}, charge_threshold_writable={}",
            t.device, t.attr_name, t.writable
        ),
        None => "charge_threshold=none".to_owned(),
    }
}

pub(super) fn classify_power_profiles(
    bus_state: Result<Option<(&'static str, Option<String>)>, String>,
    threshold_detail: String,
) -> ProbeOutcome {
    match bus_state {
        Ok(Some((bus_name, active_profile))) => {
            let profile_part = active_profile
                .as_deref()
                .map_or_else(|| "active=unknown".to_owned(), |p| format!("active={p}"));
            let detail = format!("bus={bus_name}, {profile_part}, {threshold_detail}");
            let summary = match active_profile {
                Some(profile) => {
                    format!("Power profiles daemon is running (active: {profile})")
                }
                None => "Power profiles daemon is running on the system bus".to_owned(),
            };
            ProbeOutcome::ok(summary).detail(Some(detail))
        }
        Ok(None) => ProbeOutcome::with_status(
            DiagnosticStatus::NotRunning,
            "No power profiles daemon (power-profiles-daemon / tuned-ppd) is running on the system bus",
        )
        .detail(Some(threshold_detail))
        .remediation(
            "Install and enable `power-profiles-daemon` or `tuned-ppd` for power profile switching.",
        ),
        Err(err) => ProbeOutcome::with_status(
            DiagnosticStatus::NotRunning,
            "System D-Bus unavailable while checking power-profiles-daemon / tuned-ppd",
        )
        .detail(Some(format!("{err}, {threshold_detail}")))
        .remediation(
            "Ensure the system D-Bus daemon is running so power-profiles-daemon or tuned-ppd can be reached.",
        ),
    }
}

pub(super) fn count_connected_external_outputs(sys_dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(sys_dir.join("class/drm")) else {
        return 0;
    };
    entries
        .flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let Some(connector) = name.to_str().and_then(parse_drm_connector) else {
                return false;
            };
            if is_internal_connector(connector) {
                return false;
            }
            std::fs::read_to_string(entry.path().join("status"))
                .ok()
                .is_some_and(|status| status.trim().eq_ignore_ascii_case("connected"))
        })
        .count()
}

fn parse_drm_connector(entry_name: &str) -> Option<&str> {
    let rest = entry_name.strip_prefix("card")?;
    let (digits, connector) = rest.split_once('-')?;
    if !is_ascii_digits(digits) || connector.is_empty() {
        return None;
    }
    Some(connector)
}

fn is_ascii_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BrightnessProbeInput {
    pub(super) backlight_count: usize,
    pub(super) external_connected: usize,
    pub(super) ddcutil_found: bool,
    pub(super) i2c_device_count: usize,
    pub(super) i2c_accessible_count: usize,
    pub(super) version: Option<String>,
}

pub(super) fn classify_brightness(input: &BrightnessProbeInput) -> ProbeOutcome {
    let i2c_dev = input.i2c_device_count > 0;
    let i2c_rw = input.i2c_accessible_count > 0;
    let detail = Some(format!(
        "backlight_interfaces={}, external_connected={}, ddcutil={}, i2c_dev={i2c_dev}, i2c_rw={i2c_rw}",
        input.backlight_count, input.external_connected, input.ddcutil_found
    ));

    if input.external_connected > 0 {
        return classify_ddc_brightness(
            input,
            DdcReadiness {
                ddcutil_found: input.ddcutil_found,
                i2c_dev,
                i2c_rw,
            },
            detail,
        );
    }

    if input.ddcutil_found {
        return ProbeOutcome::ok(format!(
            "{} backlight interface(s), no external outputs connected, ddcutil installed",
            input.backlight_count
        ))
        .version(input.version.clone())
        .detail(detail);
    }

    if input.backlight_count > 0 {
        return ProbeOutcome::ok(format!(
            "{} backlight interface(s), no external outputs detected, ddcutil not installed",
            input.backlight_count
        ))
        .detail(detail);
    }

    ProbeOutcome::with_status(
        DiagnosticStatus::Missing,
        "No sysfs backlight interface or `ddcutil` helper was found",
    )
    .detail(detail)
    .remediation(
        "Check sysfs backlight drivers for built-in displays, or install `ddcutil` and enable i2c-dev permissions for external monitors.",
    )
}

#[derive(Clone, Copy, Debug)]
struct DdcReadiness {
    ddcutil_found: bool,
    i2c_dev: bool,
    i2c_rw: bool,
}

fn classify_ddc_brightness(
    input: &BrightnessProbeInput,
    readiness: DdcReadiness,
    detail: Option<String>,
) -> ProbeOutcome {
    let (issues, fixes) = collect_ddc_issues(readiness);
    if issues.is_empty() {
        return ProbeOutcome::ok(format!(
            "{} backlight interface(s), {} external output(s), ddcutil and /dev/i2c-* ready",
            input.backlight_count, input.external_connected
        ))
        .version(input.version.clone())
        .detail(detail);
    }
    let scope = if input.external_connected > 0 {
        format!("{} external output(s) connected", input.external_connected)
    } else {
        "ddcutil installed".to_owned()
    };
    ProbeOutcome::with_status(
        DiagnosticStatus::Degraded,
        format!(
            "DDC brightness unavailable ({scope}): {}",
            issues.join("; ")
        ),
    )
    .version(input.version.clone())
    .detail(detail)
    .remediation(format!(
        "To enable external DDC brightness, {}.",
        fixes.join(" and ")
    ))
}

fn collect_ddc_issues(readiness: DdcReadiness) -> (Vec<&'static str>, Vec<&'static str>) {
    let mut issues = Vec::new();
    let mut fixes = Vec::new();
    if !readiness.ddcutil_found {
        issues.push("ddcutil is missing");
        fixes.push("install `ddcutil`");
    }
    if !readiness.i2c_dev {
        issues.push("no /dev/i2c-* devices (i2c-dev module not loaded)");
        fixes.push("load the `i2c-dev` kernel module to expose `/dev/i2c-*`");
    } else if !readiness.i2c_rw {
        issues.push("/dev/i2c-* is not read/write accessible");
        fixes.push(
            "add your user to the `i2c` group (or configure udev rules) for read/write /dev/i2c-* access",
        );
    }
    (issues, fixes)
}

pub(super) fn classify_network_manager(
    nm_installed: bool,
    other_managers: &[&str],
) -> ProbeOutcome {
    let other_list = other_managers.join(", ");
    let detail = Some(format!(
        "nm_installed={nm_installed}, other_managers=[{other_list}]"
    ));
    let base_summary = if nm_installed {
        "NetworkManager is installed but not running on the system bus"
    } else {
        "NetworkManager is not installed (and not active on the system bus)"
    };
    let base_fix = if nm_installed {
        "Enable and start NetworkManager via your service manager for GUI network management."
    } else {
        "Install and enable NetworkManager via your service manager for GUI network management."
    };

    if other_managers.is_empty() {
        return ProbeOutcome::with_status(DiagnosticStatus::NotRunning, base_summary)
            .detail(detail)
            .remediation(base_fix);
    }

    let iwd_note = if other_managers.contains(&"iwd") {
        " (or configure NetworkManager's iwd backend)"
    } else {
        ""
    };
    ProbeOutcome::with_status(
        DiagnosticStatus::NotRunning,
        format!("{base_summary}; conflicting active manager(s): {other_list}"),
    )
    .detail(detail)
    .remediation(format!(
        "{base_fix} Disable conflicting manager(s) ({other_list}){iwd_note} before enabling NetworkManager."
    ))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RfkillBluetoothFlags {
    pub(super) soft_blocked: bool,
    pub(super) hard_blocked: bool,
}

impl RfkillBluetoothFlags {
    pub(super) fn summary(self) -> String {
        format!(
            "rfkill_bt=present, soft_blocked={}, hard_blocked={}",
            self.soft_blocked, self.hard_blocked
        )
    }

    pub(super) const fn is_blocked(self) -> bool {
        self.soft_blocked || self.hard_blocked
    }

    pub(super) const fn block_reason_and_hint(self) -> (&'static str, &'static str) {
        match (self.soft_blocked, self.hard_blocked) {
            (true, true) => (
                "soft- and hard-blocked",
                "Unblock Bluetooth with a hardware radio switch and `rfkill unblock bluetooth`.",
            ),
            (true, false) => (
                "soft-blocked",
                "Unblock Bluetooth with `rfkill unblock bluetooth`.",
            ),
            (false, true) => (
                "hard-blocked",
                "Unblock Bluetooth with your hardware radio switch (rfkill hard block).",
            ),
            (false, false) => ("", ""),
        }
    }
}

pub(super) fn classify_bluez_not_owned(
    bluetoothd_installed: bool,
    bluez_spa: Option<bool>,
    detail: Option<String>,
) -> ProbeOutcome {
    let mut summary = if bluetoothd_installed {
        "BlueZ (`bluetoothd`) is installed but not running on the system bus".to_owned()
    } else {
        "BlueZ (`bluetoothd`) is not installed".to_owned()
    };
    let mut remediation = if bluetoothd_installed {
        "Enable/start `bluetooth.service` if this system has Bluetooth hardware.".to_owned()
    } else {
        "Install `bluez` and enable `bluetooth.service` if this system has Bluetooth hardware."
            .to_owned()
    };
    if bluez_spa == Some(false) {
        summary.push_str("; libspa-bluez5.so (Bluetooth audio) is missing");
        remediation.push_str(" Install `pipewire-audio` for `libspa-bluez5.so`.");
    }
    ProbeOutcome::with_status(DiagnosticStatus::NotRunning, summary)
        .detail(detail)
        .remediation(remediation)
}

pub(super) fn classify_bluez_with_spa(
    adapter_count: Option<usize>,
    rfkill: Option<RfkillBluetoothFlags>,
    bluez_spa: Option<bool>,
    detail: String,
) -> ProbeOutcome {
    let detail_opt = (!detail.is_empty()).then_some(detail);
    let spa_missing = bluez_spa == Some(false);
    let spa_summary = "; libspa-bluez5.so (Bluetooth audio) is missing";

    match (adapter_count, rfkill.filter(|f| f.is_blocked())) {
        (Some(0), Some(flags)) => {
            let (reason, hint) = flags.block_reason_and_hint();
            degraded_bluez_outcome(
                format!("BlueZ is running (0 adapter(s)), and Bluetooth is {reason} by rfkill"),
                hint,
                spa_missing,
                detail_opt,
            )
        }
        (Some(0), None) => degraded_bluez_outcome(
            "BlueZ is running, but no Bluetooth adapters were detected".to_owned(),
            "Check Bluetooth hardware presence and rfkill state.",
            spa_missing,
            detail_opt,
        ),
        (Some(n), Some(flags)) => {
            let (reason, hint) = flags.block_reason_and_hint();
            degraded_bluez_outcome(
                format!("BlueZ is running ({n} adapter(s)), but Bluetooth is {reason} by rfkill"),
                hint,
                spa_missing,
                detail_opt,
            )
        }
        (None, Some(flags)) => {
            let (reason, hint) = flags.block_reason_and_hint();
            degraded_bluez_outcome(
                format!(
                    "BlueZ is running (adapter count unavailable), but Bluetooth is {reason} by rfkill"
                ),
                hint,
                spa_missing,
                detail_opt,
            )
        }
        (Some(n), None) if spa_missing => ProbeOutcome::with_status(
            DiagnosticStatus::Degraded,
            format!("BlueZ is running ({n} adapter(s)){spa_summary}"),
        )
        .detail(detail_opt)
        .remediation("Install `pipewire-audio` to provide `libspa-bluez5.so` for Bluetooth audio."),
        (None, None) if spa_missing => ProbeOutcome::with_status(
            DiagnosticStatus::Degraded,
            format!("BlueZ is running on the system bus{spa_summary}"),
        )
        .detail(detail_opt)
        .remediation("Install `pipewire-audio` to provide `libspa-bluez5.so` for Bluetooth audio."),
        (Some(n), None) => ProbeOutcome::ok(format!("BlueZ is running ({n} adapter(s) detected)"))
            .detail(detail_opt),
        (None, None) => ProbeOutcome::ok("BlueZ is running on the system bus").detail(detail_opt),
    }
}

fn degraded_bluez_outcome(
    mut summary: String,
    hint: &str,
    spa_missing: bool,
    detail: Option<String>,
) -> ProbeOutcome {
    let mut fix = hint.to_owned();
    if spa_missing {
        summary.push_str("; libspa-bluez5.so (Bluetooth audio) is missing");
        fix.push_str(" Install `pipewire-audio` for `libspa-bluez5.so`.");
    }
    ProbeOutcome::with_status(DiagnosticStatus::Degraded, summary)
        .detail(detail)
        .remediation(fix)
}
