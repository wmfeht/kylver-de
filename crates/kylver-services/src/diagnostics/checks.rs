// SPDX-License-Identifier: MIT

use std::os::unix::fs::FileTypeExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kylver_protocol::ipc::{DiagnosticRequirement, DiagnosticStatus};
use serde_json::Value;
use zbus::fdo::ObjectManagerProxy;

#[cfg(test)]
pub(super) use super::env_probes::RfkillBluetoothFlags;
#[cfg(not(test))]
use super::env_probes::RfkillBluetoothFlags;
use super::env_probes::{
    ALSA_SPA_PLUGIN_REL, BLUEZ_SPA_PLUGIN_REL, BrightnessProbeInput, CONFLICTING_NETWORK_MANAGERS,
    PipewireNoNodeState, RTKIT_BUS_NAME, UPOWER_POWER_PROFILES_BUS_NAME,
    UPOWER_POWER_PROFILES_INTERFACE, UPOWER_POWER_PROFILES_OBJECT_PATH, classify_bluez_not_owned,
    classify_bluez_with_spa, classify_brightness, classify_network_manager,
    classify_pipewire_no_nodes, classify_power_profiles, classify_rtkit,
    count_connected_external_outputs, format_charge_threshold_detail, has_any_file,
    has_sound_cards, has_spa_plugin,
};
use super::probe::{
    BusKind, DbusProperty, ProbeOutcome, ProbeSpec, VersionFormat, command_version,
    dbus_name_activatable, dbus_owned_services, dbus_owner_check, dbus_property_string,
    find_executable, is_executable, run_command_stdout,
};
use super::{DiagnosticsOptions, RegisteredProbe};

const NM_PATH: &str = "/org/freedesktop/NetworkManager";
const NM_IFACE: &str = "org.freedesktop.NetworkManager";
const PORTAL_DESKTOP_BUS: &str = "org.freedesktop.portal.Desktop";
const PORTAL_KYLVER_BUS: &str = "org.freedesktop.impl.portal.desktop.kylver";
const UPOWER_PATH: &str = "/org/freedesktop/UPower";
const UPOWER_IFACE: &str = "org.freedesktop.UPower";

const PIPEWIRE_SPEC: ProbeSpec = ProbeSpec {
    id: "audio.pipewire",
    category: "audio",
    name: "PipeWire",
    requirement: DiagnosticRequirement::Required,
    timeout_hint: "PipeWire did not respond. Check your PipeWire user service status.",
};
const WIREPLUMBER_SPEC: ProbeSpec = ProbeSpec {
    id: "audio.wireplumber",
    category: "audio",
    name: "WirePlumber & PulseAudio compat",
    requirement: DiagnosticRequirement::Optional,
    timeout_hint: "Audio session manager probe timed out. Check WirePlumber / PipeWire-Pulse logs.",
};
const RTKIT_SPEC: ProbeSpec = ProbeSpec {
    id: "audio.rtkit",
    category: "audio",
    name: "RTKit realtime scheduling",
    requirement: DiagnosticRequirement::Optional,
    timeout_hint: "RTKit (org.freedesktop.RealtimeKit1) did not reply on the system bus.",
};
const NM_SPEC: ProbeSpec = ProbeSpec {
    id: "network.manager",
    category: "network",
    name: "NetworkManager",
    requirement: DiagnosticRequirement::Optional,
    timeout_hint: "NetworkManager did not reply on D-Bus. Check NetworkManager service health.",
};
const BLUEZ_SPEC: ProbeSpec = ProbeSpec {
    id: "bluetooth.bluez",
    category: "bluetooth",
    name: "BlueZ Bluetooth",
    requirement: DiagnosticRequirement::Optional,
    timeout_hint: "BlueZ did not reply on D-Bus. Check bluetoothd service health.",
};
const PORTAL_DESKTOP_SPEC: ProbeSpec = ProbeSpec {
    id: "portal.desktop",
    category: "portals",
    name: "xdg-desktop-portal",
    requirement: DiagnosticRequirement::Optional,
    timeout_hint: "xdg-desktop-portal did not reply on the session bus.",
};
const PORTAL_KYLVER_SPEC: ProbeSpec = ProbeSpec {
    id: "portal.kylver",
    category: "portals",
    name: "xdg-desktop-portal-kylver",
    requirement: DiagnosticRequirement::Optional,
    timeout_hint: "xdg-desktop-portal-kylver did not reply on the session bus.",
};
const SCREENCAST_SPEC: ProbeSpec = ProbeSpec {
    id: "portal.screencast",
    category: "portals",
    name: "PipeWire screencast readiness",
    requirement: DiagnosticRequirement::Optional,
    timeout_hint: "Screencast readiness check timed out. Check PipeWire and xdg-desktop-portal status.",
};
const POLKIT_SPEC: ProbeSpec = ProbeSpec {
    id: "auth.polkit",
    category: "auth",
    name: "Polkit authentication",
    requirement: DiagnosticRequirement::Optional,
    timeout_hint: "Polkit did not reply on the system bus.",
};
const SESSION_SPEC: ProbeSpec = ProbeSpec {
    id: "session.manager",
    category: "session",
    name: "Session manager (logind / seatd)",
    requirement: DiagnosticRequirement::Required,
    timeout_hint: "Session manager probe timed out. Check systemd-logind or seatd status.",
};
const UPOWER_SPEC: ProbeSpec = ProbeSpec {
    id: "power.upower",
    category: "session",
    name: "UPower battery & power state",
    requirement: DiagnosticRequirement::Optional,
    timeout_hint: "UPower did not reply on the system bus.",
};
const POWER_PROFILES_SPEC: ProbeSpec = ProbeSpec {
    id: "power.profiles",
    category: "session",
    name: "Power profiles (power-profiles-daemon / tuned-ppd)",
    requirement: DiagnosticRequirement::Optional,
    timeout_hint: "power-profiles-daemon / tuned-ppd did not reply on the system bus.",
};
const BRIGHTNESS_SPEC: ProbeSpec = ProbeSpec {
    id: "display.brightness",
    category: "display",
    name: "Backlight & DDC brightness",
    requirement: DiagnosticRequirement::Optional,
    timeout_hint: "Brightness interface probe timed out. Check sysfs backlight or ddcutil status.",
};
const GPU_VULKAN_SPEC: ProbeSpec = ProbeSpec {
    id: "display.gpu_vulkan",
    category: "display",
    name: "GPU / DRM / Vulkan",
    requirement: DiagnosticRequirement::Required,
    timeout_hint: "GPU/Vulkan probe timed out. Check /dev/dri devices and vulkaninfo.",
};
const XWAYLAND_SPEC: ProbeSpec = ProbeSpec {
    id: "display.xwayland",
    category: "display",
    name: "Xwayland",
    requirement: DiagnosticRequirement::Optional,
    timeout_hint: "Xwayland version probe timed out.",
};
const HELPERS_SPEC: ProbeSpec = ProbeSpec {
    id: "helpers.clipboard_screenshot",
    category: "helpers",
    name: "Clipboard & screenshot helpers",
    requirement: DiagnosticRequirement::Optional,
    timeout_hint: "Helper binary check timed out (wl-copy, wl-paste, grim, slurp, wf-recorder).",
};
const SHELL_SPEC: ProbeSpec = ProbeSpec {
    id: "shell.connection",
    category: "shell",
    name: "kylver-shell supervision",
    requirement: DiagnosticRequirement::Optional,
    timeout_hint: "kylver-shell status check timed out.",
};

struct SystemDaemonProbe {
    label: &'static str,
    bus_name: &'static str,
    version_prop: DbusProperty<'static>,
    missing_hint: &'static str,
}

const UPOWER_DAEMON: SystemDaemonProbe = SystemDaemonProbe {
    label: "UPower",
    bus_name: crate::power::UPOWER_BUS_NAME,
    version_prop: DbusProperty {
        destination: crate::power::UPOWER_BUS_NAME,
        path: UPOWER_PATH,
        interface: UPOWER_IFACE,
        property: "DaemonVersion",
    },
    missing_hint: "Install and start UPower via your service manager for battery telemetry.",
};

pub(super) fn build_probes(opts: Arc<DiagnosticsOptions>) -> Vec<RegisteredProbe> {
    let o = || Arc::clone(&opts);
    let mut probes = vec![
        RegisteredProbe::new(PIPEWIRE_SPEC, {
            let o = o();
            async move { probe_pipewire(&o).await }
        }),
        RegisteredProbe::new(WIREPLUMBER_SPEC, {
            let o = o();
            async move { probe_wireplumber(&o).await }
        }),
        RegisteredProbe::new(RTKIT_SPEC, probe_rtkit()),
        RegisteredProbe::new(NM_SPEC, {
            let o = o();
            async move { probe_network_manager(&o).await }
        }),
        RegisteredProbe::new(BLUEZ_SPEC, {
            let o = o();
            async move { probe_bluez(&o).await }
        }),
        RegisteredProbe::new(PORTAL_DESKTOP_SPEC, {
            let o = o();
            async move { probe_session_portal(&o, PORTAL_DESKTOP_BUS, "xdg-desktop-portal").await }
        }),
        RegisteredProbe::new(PORTAL_KYLVER_SPEC, {
            let o = o();
            async move { probe_kylver_portal(&o).await }
        }),
        RegisteredProbe::new(SCREENCAST_SPEC, {
            let o = o();
            async move { probe_screencast(&o).await }
        }),
        RegisteredProbe::new(POLKIT_SPEC, {
            let o = o();
            async move { probe_polkit(&o).await }
        }),
        RegisteredProbe::new(SESSION_SPEC, {
            let o = o();
            async move { probe_session_manager(&o).await }
        }),
        RegisteredProbe::new(UPOWER_SPEC, probe_system_daemon(&UPOWER_DAEMON)),
        RegisteredProbe::new(POWER_PROFILES_SPEC, {
            let o = o();
            async move { probe_power_profiles(&o).await }
        }),
        RegisteredProbe::new(BRIGHTNESS_SPEC, {
            let o = o();
            async move { probe_brightness(&o).await }
        }),
        RegisteredProbe::new(GPU_VULKAN_SPEC, {
            let o = o();
            async move { probe_gpu_vulkan(&o).await }
        }),
        RegisteredProbe::new(XWAYLAND_SPEC, {
            let o = o();
            async move { probe_xwayland(&o).await }
        }),
        RegisteredProbe::new(HELPERS_SPEC, {
            let o = o();
            async move { probe_helpers(&o).await }
        }),
    ];
    if opts.shell_connected.is_some() {
        probes.push(RegisteredProbe::new(SHELL_SPEC, async move {
            probe_shell(&opts)
        }));
    }
    probes
}

async fn probe_pipewire(opts: &DiagnosticsOptions) -> ProbeOutcome {
    let pw_bin = find_executable("pipewire", &opts.path_dirs);
    let pw_dump = find_executable("pw-dump", &opts.path_dirs);
    let socket_exists = has_pipewire_socket(opts);

    if !has_any_pipewire_surface(pw_bin.as_deref(), pw_dump.as_deref(), socket_exists) {
        return ProbeOutcome::with_status(
            DiagnosticStatus::Missing,
            "PipeWire binaries (pipewire, pw-dump) and socket (pipewire-0) were not found",
        )
        .remediation(
            "Install PipeWire (pipewire, pw-dump) using your distribution's package manager and enable pipewire.service.",
        );
    }

    let version =
        optional_version(pw_bin.as_deref(), &["--version"], VersionFormat::WithDigits).await;
    let Some(dump_path) = pw_dump.as_deref() else {
        return pipewire_socket_only_outcome(socket_exists, version);
    };
    let result = run_command_stdout(dump_path, &[]).await;
    let audio_env = PipewireAudioEnv {
        sound_cards: has_sound_cards(&opts.dev_dir, &opts.asound_cards_path),
        alsa_spa: has_spa_plugin(&opts.spa_plugin_dirs, ALSA_SPA_PLUGIN_REL),
        alsa_pipewire_conf: has_any_file(&opts.alsa_pipewire_confs),
    };
    classify_pw_dump_result_with_env(result, socket_exists, version, audio_env)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PipewireAudioEnv {
    pub(super) sound_cards: bool,
    pub(super) alsa_spa: bool,
    pub(super) alsa_pipewire_conf: bool,
}

impl Default for PipewireAudioEnv {
    fn default() -> Self {
        Self {
            sound_cards: false,
            alsa_spa: true,
            alsa_pipewire_conf: true,
        }
    }
}

pub(super) fn pipewire_socket_only_outcome(
    socket_exists: bool,
    version: Option<String>,
) -> ProbeOutcome {
    if socket_exists {
        ProbeOutcome::ok("PipeWire socket is present (`pw-dump` unavailable for device check)")
            .version(version)
    } else {
        ProbeOutcome::with_status(
            DiagnosticStatus::NotRunning,
            "PipeWire socket (pipewire-0) is missing",
        )
        .version(version)
        .remediation(
            "Start PipeWire via your user service manager (for example, pipewire.service).",
        )
    }
}

#[cfg(test)]
pub(super) fn classify_pw_dump_result(
    result: Result<String, String>,
    socket_exists: bool,
    version: Option<String>,
) -> ProbeOutcome {
    classify_pw_dump_result_with_env(result, socket_exists, version, PipewireAudioEnv::default())
}

pub(super) fn classify_pw_dump_result_with_env(
    result: Result<String, String>,
    socket_exists: bool,
    version: Option<String>,
    audio_env: PipewireAudioEnv,
) -> ProbeOutcome {
    match result {
        Ok(raw) => classify_pw_dump_json(&raw, socket_exists, version, audio_env),
        Err(err) if !socket_exists => ProbeOutcome::with_status(
            DiagnosticStatus::NotRunning,
            "PipeWire daemon is not running (pipewire-0 socket missing)",
        )
        .version(version)
        .detail(Some(err))
        .remediation(
            "Start PipeWire via your user service manager (for example, pipewire.service).",
        ),
        Err(err) => ProbeOutcome::with_status(
            DiagnosticStatus::Degraded,
            "PipeWire socket exists but `pw-dump` failed",
        )
        .version(version)
        .detail(Some(err))
        .remediation("Check PipeWire permissions, user service logs, and `pw-dump` output."),
    }
}

fn classify_pw_dump_json(
    raw: &str,
    socket_exists: bool,
    version: Option<String>,
    audio_env: PipewireAudioEnv,
) -> ProbeOutcome {
    let counts = match parse_pw_dump_audio(raw) {
        Ok(counts) => counts,
        Err(err) => {
            return ProbeOutcome::with_status(
                DiagnosticStatus::Degraded,
                "PipeWire responded with unreadable `pw-dump` graph data",
            )
            .version(version)
            .detail(Some(err))
            .remediation("Restart the PipeWire user service and verify `pw-dump` output.");
        }
    };
    if counts.sinks == 0 && counts.sources == 0 {
        let detail = Some(format!(
            "socket_present={socket_exists}, sinks=0, sources=0, wireplumber_node={}, sound_cards={}, alsa_spa={}, alsa_pipewire_conf={}",
            counts.has_wireplumber,
            audio_env.sound_cards,
            audio_env.alsa_spa,
            audio_env.alsa_pipewire_conf
        ));
        let (summary, remediation) = classify_pipewire_no_nodes(PipewireNoNodeState {
            has_wireplumber: counts.has_wireplumber,
            sound_cards: audio_env.sound_cards,
            alsa_spa: audio_env.alsa_spa,
            alsa_pipewire_conf: audio_env.alsa_pipewire_conf,
        });
        return ProbeOutcome::with_status(DiagnosticStatus::Degraded, summary)
            .version(version)
            .detail(detail)
            .remediation(remediation);
    }
    let detail = Some(format!(
        "socket_present={socket_exists}, sinks={}, sources={}, wireplumber_node={}, alsa_pipewire_conf={}",
        counts.sinks, counts.sources, counts.has_wireplumber, audio_env.alsa_pipewire_conf
    ));
    let summary = format!(
        "PipeWire reachable ({} sink(s), {} source(s))",
        counts.sinks, counts.sources
    );
    ProbeOutcome::ok(summary).version(version).detail(detail)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct PwAudioSummary {
    pub(super) sinks: usize,
    pub(super) sources: usize,
    pub(super) has_wireplumber: bool,
}

pub(super) fn parse_pw_dump_audio(raw: &str) -> Result<PwAudioSummary, String> {
    let items: Vec<Value> = serde_json::from_str(raw).map_err(|err| err.to_string())?;
    let mut summary = PwAudioSummary {
        sinks: 0,
        sources: 0,
        has_wireplumber: false,
    };
    for item in items {
        tally_pw_item(&item, &mut summary);
    }
    Ok(summary)
}

fn tally_pw_item(item: &Value, summary: &mut PwAudioSummary) {
    let Some(props) = item.pointer("/info/props") else {
        return;
    };
    match props.get("media.class").and_then(Value::as_str) {
        Some("Audio/Sink") => summary.sinks += 1,
        Some("Audio/Source") => summary.sources += 1,
        _ => {}
    }
    if props
        .get("application.name")
        .and_then(Value::as_str)
        .is_some_and(|name| name.to_ascii_lowercase().contains("wireplumber"))
    {
        summary.has_wireplumber = true;
    }
}

async fn probe_wireplumber(opts: &DiagnosticsOptions) -> ProbeOutcome {
    let wp = find_executable("wireplumber", &opts.path_dirs);
    let wpctl = find_executable("wpctl", &opts.path_dirs);
    let pactl = find_executable("pactl", &opts.path_dirs);
    let pulse_sock = has_runtime_file(opts, "pulse/native");

    if !has_any_audio_manager(wp.as_deref(), wpctl.as_deref(), pulse_sock) {
        return ProbeOutcome::with_status(
            DiagnosticStatus::Missing,
            "WirePlumber (wireplumber, wpctl) and PulseAudio compatibility socket (pulse/native) were not found",
        )
        .remediation(
            "Install WirePlumber (and pipewire-pulse for pulse/native compatibility) using your distribution's package manager.",
        );
    }

    let version = optional_version(wp.as_deref(), &["--version"], VersionFormat::WithDigits).await;
    let wp_running = match wpctl.as_deref() {
        Some(path) => run_command_stdout(path, &["status"]).await.is_ok(),
        None => pulse_sock,
    };
    let detail = Some(format!(
        "wireplumber_bin={}, wpctl_bin={}, pactl_bin={}, pulse_socket={pulse_sock}",
        wp.is_some(),
        wpctl.is_some(),
        pactl.is_some()
    ));
    classify_wireplumber(wp_running, pulse_sock, version, detail)
}

const fn has_any_audio_manager(wp: Option<&Path>, wpctl: Option<&Path>, pulse_sock: bool) -> bool {
    wp.is_some() || wpctl.is_some() || pulse_sock
}

pub(super) fn classify_wireplumber(
    wp_running: bool,
    pulse_sock: bool,
    version: Option<String>,
    detail: Option<String>,
) -> ProbeOutcome {
    match (wp_running, pulse_sock) {
        (true, true) => ProbeOutcome::ok("WirePlumber and PulseAudio compatibility are reachable")
            .version(version)
            .detail(detail),
        (true, false) => ProbeOutcome::with_status(
            DiagnosticStatus::Degraded,
            "WirePlumber is running; PulseAudio compatibility socket (pulse/native) is absent",
        )
        .version(version)
        .detail(detail)
        .remediation(
            "Enable pipewire-pulse if applications require PulseAudio (pulse/native) compatibility.",
        ),
        (false, true) => ProbeOutcome::with_status(
            DiagnosticStatus::NotRunning,
            "WirePlumber session manager is not responding",
        )
        .version(version)
        .detail(detail)
        .remediation("Start WirePlumber via your user service manager."),
        (false, false) => ProbeOutcome::with_status(
            DiagnosticStatus::NotRunning,
            "WirePlumber is not responding and PulseAudio compatibility socket (pulse/native) is absent",
        )
        .version(version)
        .detail(detail)
        .remediation(
            "Start WirePlumber via your user service manager, and enable pipewire-pulse for PulseAudio (pulse/native) compatibility.",
        ),
    }
}

async fn probe_system_daemon(spec: &'static SystemDaemonProbe) -> ProbeOutcome {
    let (conn, owned) = match dbus_owner_check(BusKind::System, spec.bus_name).await {
        Ok(res) => res,
        Err(err) => {
            return ProbeOutcome::with_status(
                DiagnosticStatus::NotRunning,
                format!("System D-Bus unavailable while checking {}", spec.label),
            )
            .detail(Some(err))
            .remediation("Ensure the system D-Bus daemon is running.");
        }
    };
    if !owned {
        return ProbeOutcome::with_status(
            DiagnosticStatus::NotRunning,
            format!("{} is not running on the system bus", spec.label),
        )
        .remediation(spec.missing_hint);
    }
    let version = dbus_property_string(&conn, spec.version_prop).await;
    ProbeOutcome::ok(format!("{} is running on the system bus", spec.label)).version(version)
}

async fn probe_rtkit() -> ProbeOutcome {
    let (conn, owned) = match dbus_owner_check(BusKind::System, RTKIT_BUS_NAME).await {
        Ok(res) => res,
        Err(err) => return classify_rtkit(Err(err), None),
    };
    if owned {
        return classify_rtkit(Ok(true), None);
    }
    let activatable = dbus_name_activatable(&conn, RTKIT_BUS_NAME).await;
    classify_rtkit(Ok(false), Some(activatable))
}

async fn probe_network_manager(opts: &DiagnosticsOptions) -> ProbeOutcome {
    let (conn, owned) = match dbus_owner_check(BusKind::System, crate::network::NM_BUS_NAME).await {
        Ok(res) => res,
        Err(err) => {
            return ProbeOutcome::with_status(
                DiagnosticStatus::NotRunning,
                "System D-Bus unavailable while checking NetworkManager",
            )
            .detail(Some(err))
            .remediation(
                "Ensure the system D-Bus daemon is running so NetworkManager can be reached.",
            );
        }
    };
    if owned {
        let version = dbus_property_string(
            &conn,
            DbusProperty {
                destination: crate::network::NM_BUS_NAME,
                path: NM_PATH,
                interface: NM_IFACE,
                property: "Version",
            },
        )
        .await;
        return ProbeOutcome::ok("NetworkManager is running on the system bus").version(version);
    }
    let nm_installed = find_executable("NetworkManager", &opts.path_dirs).is_some()
        || find_executable("nmcli", &opts.path_dirs).is_some()
        || has_any_file(&opts.nm_unit_paths);
    let other_managers = dbus_owned_services(&conn, CONFLICTING_NETWORK_MANAGERS).await;
    classify_network_manager(nm_installed, &other_managers)
}

async fn probe_power_profiles(opts: &DiagnosticsOptions) -> ProbeOutcome {
    let threshold_info =
        crate::power::probe_charge_threshold(&opts.sys_dir.join("class/power_supply"));
    let threshold_detail = format_charge_threshold_detail(threshold_info.as_ref());
    let conn = match BusKind::System.connect().await {
        Ok(conn) => conn,
        Err(err) => return classify_power_profiles(Err(err), threshold_detail),
    };
    let candidates = [
        (
            crate::power::POWER_PROFILES_BUS_NAME,
            crate::power::POWER_PROFILES_OBJECT_PATH,
            crate::power::POWER_PROFILES_INTERFACE,
        ),
        (
            UPOWER_POWER_PROFILES_BUS_NAME,
            UPOWER_POWER_PROFILES_OBJECT_PATH,
            UPOWER_POWER_PROFILES_INTERFACE,
        ),
    ];
    let owned = dbus_owned_services(
        &conn,
        &[
            (candidates[0].0, candidates[0].0),
            (candidates[1].0, candidates[1].0),
        ],
    )
    .await;
    let Some(active_bus) = owned.first().copied() else {
        return classify_power_profiles(Ok(None), threshold_detail);
    };
    let (_, path, iface) = candidates
        .iter()
        .copied()
        .find(|(name, _, _)| *name == active_bus)
        .unwrap_or(candidates[0]);
    let active_profile = dbus_property_string(
        &conn,
        DbusProperty {
            destination: active_bus,
            path,
            interface: iface,
            property: "ActiveProfile",
        },
    )
    .await;
    classify_power_profiles(Ok(Some((active_bus, active_profile))), threshold_detail)
}

async fn probe_bluez(opts: &DiagnosticsOptions) -> ProbeOutcome {
    let rfkill = parse_rfkill_bluetooth_flags(&opts.sys_dir);
    let rfkill_summary = rfkill.map(RfkillBluetoothFlags::summary);
    let bluez_spa = rfkill.map(|_| has_spa_plugin(&opts.spa_plugin_dirs, BLUEZ_SPA_PLUGIN_REL));
    let bluez_spa_detail = bluez_spa.map(|present| format!("bluez_spa={present}"));
    let bluetoothd_installed = opts.bluez_daemon_paths.iter().any(|p| is_executable(p));

    let (conn, owned) =
        match dbus_owner_check(BusKind::System, crate::bluetooth::BLUEZ_BUS_NAME).await {
            Ok(res) => res,
            Err(err) => {
                return ProbeOutcome::with_status(
                    DiagnosticStatus::NotRunning,
                    "System D-Bus unavailable while checking BlueZ",
                )
                .detail(Some(join_details(vec![
                    Some(err),
                    rfkill_summary,
                    bluez_spa_detail,
                ])))
                .remediation("Ensure the system D-Bus daemon is running.");
            }
        };
    if !owned {
        let detail = join_details(vec![
            Some(format!("bluetoothd_installed={bluetoothd_installed}")),
            rfkill_summary,
            bluez_spa_detail,
        ]);
        return classify_bluez_not_owned(
            bluetoothd_installed,
            bluez_spa,
            (!detail.is_empty()).then_some(detail),
        );
    }

    let adapter_count = count_bluez_adapters(&conn).await;
    let detail = join_details(vec![
        adapter_count.map(|n| format!("adapters={n}")),
        rfkill_summary,
        bluez_spa_detail,
    ]);
    classify_bluez_with_spa(adapter_count, rfkill, bluez_spa, detail)
}

#[cfg(test)]
pub(super) fn classify_bluez(
    adapter_count: Option<usize>,
    rfkill: Option<RfkillBluetoothFlags>,
    detail: String,
) -> ProbeOutcome {
    classify_bluez_with_spa(adapter_count, rfkill, None, detail)
}

async fn count_bluez_adapters(conn: &zbus::Connection) -> Option<usize> {
    let om = ObjectManagerProxy::builder(conn)
        .destination(crate::bluetooth::BLUEZ_BUS_NAME)
        .ok()?
        .path("/")
        .ok()?
        .build()
        .await
        .ok()?;
    let objects = om.get_managed_objects().await.ok()?;
    Some(
        objects
            .values()
            .filter(|ifaces| ifaces.contains_key(crate::bluetooth::BLUEZ_ADAPTER_INTERFACE))
            .count(),
    )
}

#[cfg(test)]
pub(super) fn parse_rfkill_bluetooth_summary(sys_dir: &Path) -> Option<String> {
    parse_rfkill_bluetooth_flags(sys_dir).map(RfkillBluetoothFlags::summary)
}

pub(super) fn parse_rfkill_bluetooth_flags(sys_dir: &Path) -> Option<RfkillBluetoothFlags> {
    let entries = std::fs::read_dir(sys_dir.join("class/rfkill")).ok()?;
    let mut found = false;
    let mut soft_blocked = false;
    let mut hard_blocked = false;
    for entry in entries.flatten() {
        let dir = entry.path();
        if read_trimmed(&dir.join("type")).as_deref() != Some("bluetooth") {
            continue;
        }
        found = true;
        soft_blocked |= read_trimmed(&dir.join("soft")).as_deref() == Some("1");
        hard_blocked |= read_trimmed(&dir.join("hard")).as_deref() == Some("1");
    }
    found.then_some(RfkillBluetoothFlags {
        soft_blocked,
        hard_blocked,
    })
}

fn read_trimmed(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_owned())
}

async fn probe_session_portal(
    opts: &DiagnosticsOptions,
    bus_name: &str,
    binary: &str,
) -> ProbeOutcome {
    let bin_found = find_executable(binary, &opts.path_dirs).is_some();
    let owned = dbus_owner_check(BusKind::Session, bus_name)
        .await
        .map(|(_, owned)| owned);
    classify_session_portal(binary, bin_found, owned)
}

pub(super) fn classify_session_portal(
    binary: &str,
    bin_found: bool,
    bus_owned: Result<bool, String>,
) -> ProbeOutcome {
    match bus_owned {
        Ok(true) => ProbeOutcome::ok(format!("{binary} is running on the session bus")),
        Ok(false) if bin_found => ProbeOutcome::with_status(
            DiagnosticStatus::NotRunning,
            format!("{binary} is installed but not active on the session bus"),
        )
        .remediation(format!(
            "Ensure {binary} is enabled via your user session manager."
        )),
        Ok(false) => ProbeOutcome::with_status(
            DiagnosticStatus::NotRunning,
            format!("{binary} is not installed and not active on the session bus"),
        )
        .remediation(format!(
            "Install {binary} using your distribution's package manager to enable desktop portals."
        )),
        Err(err) => ProbeOutcome::with_status(
            DiagnosticStatus::NotRunning,
            format!("Session D-Bus unavailable while checking {binary}"),
        )
        .detail(Some(err))
        .remediation("Ensure your Wayland session exports DBUS_SESSION_BUS_ADDRESS."),
    }
}

async fn probe_kylver_portal(opts: &DiagnosticsOptions) -> ProbeOutcome {
    let bin_found = find_executable("xdg-desktop-portal-kylver", &opts.path_dirs)
        .or_else(|| find_executable("kylver-portal", &opts.path_dirs))
        .is_some();
    let impl_owned = session_bus_owned(PORTAL_KYLVER_BUS).await;
    let picker_owned = session_bus_owned(crate::portal_picker::PORTAL_PICKER_BUS_NAME).await;
    let detail = Some(format!(
        "binary_found={bin_found}, portal_backend_owned={impl_owned}, picker_service_owned={picker_owned}"
    ));
    classify_kylver_portal(bin_found, impl_owned, picker_owned).detail(detail)
}

pub(super) fn classify_kylver_portal(
    bin_found: bool,
    impl_owned: bool,
    picker_owned: bool,
) -> ProbeOutcome {
    if impl_owned {
        return ProbeOutcome::ok("Kylver desktop portal backend is active on the session bus");
    }
    if bin_found {
        return ProbeOutcome::with_status(
            DiagnosticStatus::NotRunning,
            "xdg-desktop-portal-kylver is installed but not active on the session bus",
        )
        .remediation("Start `xdg-desktop-portal-kylver` or verify portal configuration files.");
    }
    if picker_owned {
        return ProbeOutcome::with_status(
            DiagnosticStatus::NotRunning,
            "xdg-desktop-portal-kylver binary is missing and backend is not active on the session bus",
        )
        .remediation("Install `xdg-desktop-portal-kylver` and verify portal configuration files.");
    }
    ProbeOutcome::with_status(
        DiagnosticStatus::Missing,
        "xdg-desktop-portal-kylver binary was not found on PATH",
    )
    .remediation("Install `xdg-desktop-portal-kylver` alongside Kylver.")
}

async fn probe_screencast(opts: &DiagnosticsOptions) -> ProbeOutcome {
    let pw_socket = has_pipewire_socket(opts);
    let portal_owned = session_bus_owned(PORTAL_DESKTOP_BUS).await;
    let detail = Some(format!(
        "pipewire_socket={pw_socket}, desktop_portal_owned={portal_owned}"
    ));
    classify_screencast(pw_socket, portal_owned).detail(detail)
}

pub(super) fn classify_screencast(pw_socket: bool, portal_owned: bool) -> ProbeOutcome {
    match (pw_socket, portal_owned) {
        (true, true) => {
            ProbeOutcome::ok("PipeWire socket and desktop portal are ready for screencasting")
        }
        (false, false) => ProbeOutcome::with_status(
            DiagnosticStatus::NotRunning,
            "Neither PipeWire (pipewire-0) nor xdg-desktop-portal is running",
        )
        .remediation("Start PipeWire and xdg-desktop-portal to enable screen sharing."),
        (true, false) => ProbeOutcome::with_status(
            DiagnosticStatus::Degraded,
            "xdg-desktop-portal is not running (PipeWire is ready)",
        )
        .remediation("Start xdg-desktop-portal in this session to enable screen sharing."),
        (false, true) => ProbeOutcome::with_status(
            DiagnosticStatus::Degraded,
            "PipeWire socket (pipewire-0) is missing (xdg-desktop-portal is ready)",
        )
        .remediation("Start PipeWire in this session to enable screen sharing."),
    }
}

async fn probe_polkit(opts: &DiagnosticsOptions) -> ProbeOutcome {
    let helper = resolve_polkit_helper(
        opts.polkit_helper_override.as_deref(),
        crate::polkit::POLKIT_HELPER_CANDIDATE_PATHS,
    );
    let agent_state = opts.polkit_agent_registered.map_or("unknown", |reg| {
        if reg { "registered" } else { "unregistered" }
    });
    let detail = Some(format!(
        "helper={}, kylver_agent={agent_state}",
        helper
            .as_deref()
            .and_then(Path::to_str)
            .unwrap_or("missing")
    ));

    let bus_owned = dbus_owner_check(BusKind::System, crate::polkit::POLKIT_BUS_NAME)
        .await
        .map(|(_, owned)| owned);
    classify_polkit(
        bus_owned,
        helper.is_some(),
        opts.polkit_agent_registered,
        detail,
    )
}

pub(super) fn classify_polkit(
    bus_owned: Result<bool, String>,
    has_helper: bool,
    agent_registered: Option<bool>,
    detail: Option<String>,
) -> ProbeOutcome {
    match (bus_owned, has_helper, agent_registered) {
        (Ok(true), true, Some(false)) => ProbeOutcome::with_status(
            DiagnosticStatus::Degraded,
            "polkitd and polkit-agent-helper-1 are present, but Kylver polkit agent is not registered",
        )
        .detail(detail)
        .remediation("Check Kylver shell logs for polkit agent registration errors."),
        (Ok(true), true, _) => {
            ProbeOutcome::ok("polkitd and polkit-agent-helper-1 are available").detail(detail)
        }
        (Ok(true), false, Some(false)) => ProbeOutcome::with_status(
            DiagnosticStatus::Degraded,
            "polkitd is running, but polkit-agent-helper-1 was not found and Kylver polkit agent is not registered",
        )
        .detail(detail)
        .remediation(
            "Install polkit or set `KYLVER_POLKIT_HELPER` to the path of `polkit-agent-helper-1`, and check Kylver shell logs for polkit agent registration errors.",
        ),
        (Ok(true), false, _) => ProbeOutcome::with_status(
            DiagnosticStatus::Degraded,
            "polkitd is running, but polkit-agent-helper-1 was not found",
        )
        .detail(detail)
        .remediation(
            "Install polkit or set `KYLVER_POLKIT_HELPER` to the path of `polkit-agent-helper-1`.",
        ),
        (Ok(false), true, _) => ProbeOutcome::with_status(
            DiagnosticStatus::NotRunning,
            "polkitd is not running on the system bus",
        )
        .detail(detail)
        .remediation("Start the polkit service via your system service manager."),
        (Ok(false), false, _) => ProbeOutcome::with_status(
            DiagnosticStatus::NotRunning,
            "polkitd is not running on the system bus and polkit-agent-helper-1 was not found",
        )
        .detail(detail)
        .remediation(
            "Install and start the polkit service (`polkitd`) via your system service manager, or set `KYLVER_POLKIT_HELPER` to the path of `polkit-agent-helper-1`.",
        ),
        (Err(err), _, _) => ProbeOutcome::with_status(
            DiagnosticStatus::NotRunning,
            "System D-Bus unavailable while checking polkitd",
        )
        .detail(Some(join_details(vec![Some(err), detail])))
        .remediation("Ensure the system D-Bus daemon is running."),
    }
}

pub(super) fn resolve_polkit_helper(
    override_path: Option<&Path>,
    candidates: &[&str],
) -> Option<PathBuf> {
    if let Some(custom) = override_path
        && is_executable(custom)
    {
        return Some(custom.to_path_buf());
    }
    candidates
        .iter()
        .map(PathBuf::from)
        .find(|candidate| is_executable(candidate))
}

async fn probe_session_manager(opts: &DiagnosticsOptions) -> ProbeOutcome {
    let seatd_present = is_unix_socket(&opts.seatd_socket_path);
    let logind_owned = matches!(
        dbus_owner_check(BusKind::System, crate::power::LOGIND_BUS_NAME).await,
        Ok((_, true))
    );
    let detail = Some(format!(
        "logind_owned={logind_owned}, seatd_socket={seatd_present}"
    ));

    match (logind_owned, seatd_present) {
        (true, true) => {
            ProbeOutcome::ok("systemd-logind and seatd are both reachable").detail(detail)
        }
        (true, false) => {
            ProbeOutcome::ok("systemd-logind is active on the system bus").detail(detail)
        }
        (false, true) => ProbeOutcome::ok("seatd socket is available").detail(detail),
        (false, false) => ProbeOutcome::with_status(
            DiagnosticStatus::Missing,
            "Neither systemd-logind nor seatd socket was detected",
        )
        .detail(detail)
        .remediation("Enable systemd-logind or start seatd so Kylver can acquire DRM/input seats."),
    }
}

async fn probe_brightness(opts: &DiagnosticsOptions) -> ProbeOutcome {
    let backlight_count = count_dir_entries(&opts.sys_dir.join("class/backlight"));
    let external_connected = count_connected_external_outputs(&opts.sys_dir);
    let ddcutil = find_executable("ddcutil", &opts.path_dirs);
    let version = optional_version(
        ddcutil.as_deref(),
        &["--version"],
        VersionFormat::FirstMeaningful,
    )
    .await;
    let i2c = if external_connected > 0 || ddcutil.is_some() {
        crate::monitor::probe_i2c_access_in(&opts.dev_dir)
    } else {
        crate::monitor::I2cDeviceAccess::default()
    };
    classify_brightness(&BrightnessProbeInput {
        backlight_count,
        external_connected,
        ddcutil_found: ddcutil.is_some(),
        i2c_device_count: i2c.device_count,
        i2c_accessible_count: i2c.accessible_count,
        version,
    })
}

async fn probe_gpu_vulkan(opts: &DiagnosticsOptions) -> ProbeOutcome {
    let (status, summary, detail, remediation) = collect_gpu_vulkan_summary(opts);
    let mut outcome = ProbeOutcome::with_status(status, summary).detail(detail);
    if let Some(hint) = remediation {
        outcome = outcome.remediation(hint);
    }
    let vkinfo = find_executable("vulkaninfo", &opts.path_dirs);
    outcome.version = optional_version(
        vkinfo.as_deref(),
        &["--summary"],
        VersionFormat::Prefixed("Vulkan Instance Version:"),
    )
    .await;
    outcome
}

pub(super) fn collect_gpu_vulkan_summary(
    opts: &DiagnosticsOptions,
) -> (
    DiagnosticStatus,
    String,
    Option<String>,
    Option<&'static str>,
) {
    let render_nodes = count_matching_entries(&opts.dri_dir, "renderD");
    let card_nodes = count_matching_entries(&opts.dri_dir, "card");
    let icd_count = count_vulkan_icds(opts);
    let detail = Some(format!(
        "render_nodes={render_nodes}, card_nodes={card_nodes}, vulkan_icds={icd_count}"
    ));

    if render_nodes == 0 && card_nodes == 0 {
        return (
            DiagnosticStatus::Missing,
            "No DRM GPU devices found under /dev/dri".to_owned(),
            detail,
            Some("Check kernel GPU drivers and /dev/dri device permissions (video/render groups)."),
        );
    }
    if icd_count == 0 {
        return (
            DiagnosticStatus::Degraded,
            format!("Found {render_nodes} render node(s), but no Vulkan ICD manifests"),
            detail,
            Some(
                "Install Vulkan ICD drivers for your GPU using your distribution's package manager.",
            ),
        );
    }
    (
        DiagnosticStatus::Ok,
        format!("{render_nodes} render node(s), {card_nodes} card(s), {icd_count} Vulkan ICD(s)"),
        detail,
        None,
    )
}

fn count_vulkan_icds(opts: &DiagnosticsOptions) -> usize {
    if let Some(explicit) = opts.vk_icd_filenames.as_deref() {
        return explicit
            .split(':')
            .filter(|p| !p.is_empty() && Path::new(p).is_file())
            .count();
    }
    let mut total = 0;
    for dir in &opts.vulkan_icd_dirs {
        if let Ok(entries) = std::fs::read_dir(dir) {
            total += entries
                .flatten()
                .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("json"))
                .count();
        }
    }
    total
}

async fn probe_xwayland(opts: &DiagnosticsOptions) -> ProbeOutcome {
    let Some(bin) = find_executable("Xwayland", &opts.path_dirs) else {
        return ProbeOutcome::with_status(
            DiagnosticStatus::Missing,
            "Xwayland binary was not found on PATH",
        )
        .remediation(
            "Install Xwayland using your distribution's package manager if you need X11 applications.",
        );
    };
    let version = command_version(&bin, &["-version"], VersionFormat::WithDigits).await;
    let active_display = opts.xwayland_display.as_deref().or(opts.display.as_deref());
    let detail = Some(format!(
        "display_env={}",
        active_display.unwrap_or("not set")
    ));
    ProbeOutcome::ok("Xwayland is installed")
        .version(version)
        .detail(detail)
}

pub(super) const OPTIONAL_HELPERS: &[&str] =
    &["wl-copy", "wl-paste", "grim", "slurp", "wf-recorder"];

async fn probe_helpers(opts: &DiagnosticsOptions) -> ProbeOutcome {
    let mut found = Vec::new();
    let mut missing = Vec::new();
    for tool in OPTIONAL_HELPERS {
        if find_executable(tool, &opts.path_dirs).is_some() {
            found.push(*tool);
        } else {
            missing.push(*tool);
        }
    }
    let detail = Some(format!(
        "found=[{}], missing=[{}]",
        found.join(", "),
        missing.join(", ")
    ));
    classify_helpers(&found, &missing, OPTIONAL_HELPERS.len()).detail(detail)
}

pub(super) fn classify_helpers(found: &[&str], missing: &[&str], total: usize) -> ProbeOutcome {
    if missing.is_empty() {
        return ProbeOutcome::ok("All optional clipboard and capture helpers are installed");
    }
    let missing_list = missing.join(", ");
    if !found.is_empty() {
        ProbeOutcome::with_status(
            DiagnosticStatus::Degraded,
            format!(
                "{}/{total} optional helpers installed (missing: {missing_list})",
                found.len()
            ),
        )
        .remediation(format!(
            "Install missing helper(s) ({missing_list}) using your distribution's package manager if scripts rely on them."
        ))
    } else {
        ProbeOutcome::with_status(
            DiagnosticStatus::Missing,
            format!("0/{total} optional helpers installed (missing: {missing_list})"),
        )
        .remediation(format!(
            "Install missing helper(s) ({missing_list}) using your distribution's package manager if external workflows need them."
        ))
    }
}

fn probe_shell(opts: &DiagnosticsOptions) -> ProbeOutcome {
    let connected = opts.shell_connected.unwrap_or(false);
    let sup = opts.shell_supervisor_state.as_deref().unwrap_or("unknown");
    let detail = Some(format!("connected={connected}, supervisor={sup}"));
    if connected {
        ProbeOutcome::ok(format!("kylver-shell is connected (supervisor: {sup})")).detail(detail)
    } else {
        ProbeOutcome::with_status(
            DiagnosticStatus::NotRunning,
            format!("kylver-shell is not connected (supervisor: {sup})"),
        )
        .detail(detail)
        .remediation(
            "Restart kylver-shell via `kylverctl shell restart` or your user service manager.",
        )
    }
}

fn has_pipewire_socket(opts: &DiagnosticsOptions) -> bool {
    has_runtime_file(opts, "pipewire-0")
}

const fn has_any_pipewire_surface(
    pw_bin: Option<&Path>,
    pw_dump: Option<&Path>,
    socket_exists: bool,
) -> bool {
    pw_bin.is_some() || pw_dump.is_some() || socket_exists
}

fn has_runtime_file(opts: &DiagnosticsOptions, rel: &str) -> bool {
    opts.xdg_runtime_dir
        .as_deref()
        .is_some_and(|dir| dir.join(rel).exists())
}

pub(super) fn is_unix_socket(path: &Path) -> bool {
    std::fs::metadata(path)
        .map(|meta| meta.file_type().is_socket())
        .unwrap_or(false)
}

async fn optional_version(
    bin: Option<&Path>,
    args: &[&str],
    format: VersionFormat,
) -> Option<String> {
    match bin {
        Some(path) => command_version(path, args, format).await,
        None => None,
    }
}

async fn session_bus_owned(name: &str) -> bool {
    matches!(
        dbus_owner_check(BusKind::Session, name).await,
        Ok((_, true))
    )
}

fn count_dir_entries(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .map(|entries| entries.flatten().count())
        .unwrap_or(0)
}

fn count_matching_entries(dir: &Path, prefix: &str) -> usize {
    std::fs::read_dir(dir)
        .map(|entries| {
            entries
                .flatten()
                .filter(|entry| {
                    entry
                        .file_name()
                        .to_str()
                        .is_some_and(|name| name.starts_with(prefix))
                })
                .count()
        })
        .unwrap_or(0)
}

fn join_details(parts: Vec<Option<String>>) -> String {
    parts.into_iter().flatten().collect::<Vec<_>>().join(", ")
}
