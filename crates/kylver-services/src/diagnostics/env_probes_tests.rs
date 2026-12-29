// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::DiagnosticStatus;
use tempfile::tempdir;

use super::checks::{PipewireAudioEnv, RfkillBluetoothFlags, classify_pw_dump_result_with_env};
use super::env_probes::{
    ALSA_SPA_PLUGIN_REL, BLUEZ_SPA_PLUGIN_REL, BrightnessProbeInput, classify_bluez_not_owned,
    classify_bluez_with_spa, classify_brightness, classify_network_manager,
    classify_power_profiles, classify_rtkit, count_connected_external_outputs,
    format_charge_threshold_detail, has_sound_cards, has_spa_plugin,
};
use super::tests::assert_names_in_summary_and_remediation;

#[test]
fn pipewire_detects_missing_alsa_spa_plugin_and_conf_routing() {
    let tmp = tempdir().expect("tempdir");
    let dev_dir = tmp.path().join("dev");
    let cards_path = tmp.path().join("cards");
    assert!(!has_sound_cards(&dev_dir, &cards_path));

    std::fs::write(&cards_path, "--- no soundcards ---\n").expect("write empty cards");
    assert!(!has_sound_cards(&dev_dir, &cards_path));

    std::fs::write(&cards_path, " 0 [PCH            ]: USB-Audio\n").expect("write card");
    assert!(has_sound_cards(&dev_dir, &cards_path));

    let dev2 = tmp.path().join("dev2");
    std::fs::create_dir_all(dev2.join("snd")).expect("mkdir snd");
    std::fs::write(dev2.join("snd/controlC0"), "").expect("write controlC0");
    assert!(has_sound_cards(&dev2, &tmp.path().join("missing-cards")));

    let spa_dir = tmp.path().join("spa-0.2");
    assert!(!has_spa_plugin(
        std::slice::from_ref(&spa_dir),
        ALSA_SPA_PLUGIN_REL
    ));
    std::fs::create_dir_all(spa_dir.join("alsa")).expect("mkdir alsa");
    std::fs::write(spa_dir.join(ALSA_SPA_PLUGIN_REL), "").expect("write alsa spa");
    assert!(has_spa_plugin(
        std::slice::from_ref(&spa_dir),
        ALSA_SPA_PLUGIN_REL
    ));
    assert!(!has_spa_plugin(
        std::slice::from_ref(&spa_dir),
        BLUEZ_SPA_PLUGIN_REL
    ));

    let missing_alsa_spa = classify_pw_dump_result_with_env(
        Ok("[]".to_owned()),
        true,
        None,
        PipewireAudioEnv {
            sound_cards: true,
            alsa_spa: false,
            alsa_pipewire_conf: false,
        },
    );
    assert_eq!(missing_alsa_spa.status, DiagnosticStatus::Degraded);
    assert_names_in_summary_and_remediation(
        &missing_alsa_spa,
        &["libspa-alsa.so", "pipewire-audio"],
    );
    let detail = missing_alsa_spa.detail.as_deref().expect("detail");
    assert!(detail.contains("sound_cards=true"), "{detail}");
    assert!(detail.contains("alsa_spa=false"), "{detail}");
    assert!(detail.contains("alsa_pipewire_conf=false"), "{detail}");

    let wp_no_conf = classify_pw_dump_result_with_env(
        Ok(r#"[{"info":{"props":{"application.name":"WirePlumber"}}}]"#.to_owned()),
        true,
        None,
        PipewireAudioEnv {
            sound_cards: true,
            alsa_spa: true,
            alsa_pipewire_conf: false,
        },
    );
    assert_eq!(wp_no_conf.status, DiagnosticStatus::Degraded);
    assert_names_in_summary_and_remediation(&wp_no_conf, &["99-pipewire-default.conf"]);
}

#[test]
fn rtkit_classifies_all_states() {
    let rtkit_owned = classify_rtkit(Ok(true), None);
    assert_eq!(rtkit_owned.status, DiagnosticStatus::Ok);
    assert!(
        rtkit_owned
            .detail
            .as_deref()
            .expect("detail")
            .contains("activatable=unknown")
    );

    let rtkit_activatable = classify_rtkit(Ok(false), Some(true));
    assert_eq!(rtkit_activatable.status, DiagnosticStatus::Ok);
    assert!(
        rtkit_activatable
            .detail
            .as_deref()
            .expect("detail")
            .contains("activatable=true")
    );

    let rtkit_missing = classify_rtkit(Ok(false), Some(false));
    assert_eq!(rtkit_missing.status, DiagnosticStatus::NotRunning);
    assert_names_in_summary_and_remediation(
        &rtkit_missing,
        &["rtkit", "org.freedesktop.RealtimeKit1"],
    );

    let rtkit_err = classify_rtkit(Err("no bus".to_owned()), None);
    assert_eq!(rtkit_err.status, DiagnosticStatus::NotRunning);
    assert_names_in_summary_and_remediation(&rtkit_err, &["RTKit"]);
}

#[test]
fn power_profiles_classifies_all_states() {
    let threshold = crate::power::BatteryThresholdInfo {
        device: "BAT0".to_owned(),
        attr_name: "charge_control_end_threshold",
        writable: true,
    };
    let threshold_detail = format_charge_threshold_detail(Some(&threshold));
    assert!(threshold_detail.contains("BAT0:charge_control_end_threshold"));
    assert!(threshold_detail.contains("charge_threshold_writable=true"));
    assert_eq!(
        format_charge_threshold_detail(None),
        "charge_threshold=none"
    );

    let ppd_ok = classify_power_profiles(
        Ok(Some((
            "net.hadess.PowerProfiles",
            Some("balanced".to_owned()),
        ))),
        threshold_detail.clone(),
    );
    assert_eq!(ppd_ok.status, DiagnosticStatus::Ok);
    let ppd_detail = ppd_ok.detail.as_deref().expect("detail");
    assert!(ppd_detail.contains("active=balanced"), "{ppd_detail}");
    assert!(
        ppd_detail.contains("BAT0:charge_control_end_threshold"),
        "{ppd_detail}"
    );

    let ppd_missing = classify_power_profiles(Ok(None), "charge_threshold=none".to_owned());
    assert_eq!(ppd_missing.status, DiagnosticStatus::NotRunning);
    assert_names_in_summary_and_remediation(&ppd_missing, &["power-profiles-daemon", "tuned-ppd"]);
}

#[test]
fn brightness_counts_only_connected_external_outputs() {
    let tmp = tempdir().expect("tempdir");
    let drm = tmp.path().join("class/drm");
    for (name, status) in [
        ("card0-eDP-1", "connected\n"),
        ("card0-LVDS-1", "connected\n"),
        ("card0-DSI-1", "connected\n"),
        ("card0-HDMI-A-1", "disconnected\n"),
        ("card0-DP-1", "connected\n"),
        ("card1-HDMI-A-2", "connected\n"),
    ] {
        let dir = drm.join(name);
        std::fs::create_dir_all(&dir).expect("mkdir connector");
        std::fs::write(dir.join("status"), status).expect("write status");
    }
    assert_eq!(count_connected_external_outputs(tmp.path()), 2);
}

#[test]
fn brightness_classifies_ddcutil_and_i2c_states() {
    let all_missing = classify_brightness(&BrightnessProbeInput {
        backlight_count: 1,
        external_connected: 1,
        ddcutil_found: false,
        i2c_device_count: 0,
        i2c_accessible_count: 0,
        version: None,
    });
    assert_eq!(all_missing.status, DiagnosticStatus::Degraded);
    assert_names_in_summary_and_remediation(&all_missing, &["ddcutil", "i2c-dev"]);
    let d = all_missing.detail.as_deref().expect("detail");
    assert!(
        d.contains("ddcutil=false, i2c_dev=false, i2c_rw=false"),
        "{d}"
    );

    let no_i2c_dev = classify_brightness(&BrightnessProbeInput {
        backlight_count: 0,
        external_connected: 1,
        ddcutil_found: true,
        i2c_device_count: 0,
        i2c_accessible_count: 0,
        version: None,
    });
    assert_eq!(no_i2c_dev.status, DiagnosticStatus::Degraded);
    assert_names_in_summary_and_remediation(&no_i2c_dev, &["i2c-dev", "/dev/i2c-*"]);

    let no_i2c_rw = classify_brightness(&BrightnessProbeInput {
        backlight_count: 0,
        external_connected: 1,
        ddcutil_found: true,
        i2c_device_count: 2,
        i2c_accessible_count: 0,
        version: None,
    });
    assert_eq!(no_i2c_rw.status, DiagnosticStatus::Degraded);
    assert_names_in_summary_and_remediation(&no_i2c_rw, &["/dev/i2c-*"]);
    assert!(
        no_i2c_rw
            .detail
            .as_deref()
            .expect("detail")
            .contains("i2c_dev=true, i2c_rw=false")
    );

    let ready = classify_brightness(&BrightnessProbeInput {
        backlight_count: 1,
        external_connected: 1,
        ddcutil_found: true,
        i2c_device_count: 2,
        i2c_accessible_count: 2,
        version: Some("ddcutil 2.1.4".to_owned()),
    });
    assert_eq!(ready.status, DiagnosticStatus::Ok);
}

#[test]
fn brightness_handles_laptop_only_and_missing_interfaces() {
    let laptop_only = classify_brightness(&BrightnessProbeInput {
        backlight_count: 1,
        external_connected: 0,
        ddcutil_found: false,
        i2c_device_count: 0,
        i2c_accessible_count: 0,
        version: None,
    });
    assert_eq!(laptop_only.status, DiagnosticStatus::Ok);

    let pre_hotplug_ddc = classify_brightness(&BrightnessProbeInput {
        backlight_count: 1,
        external_connected: 0,
        ddcutil_found: true,
        i2c_device_count: 0,
        i2c_accessible_count: 0,
        version: Some("ddcutil 2.1.4".to_owned()),
    });
    assert_eq!(pre_hotplug_ddc.status, DiagnosticStatus::Ok);
    let pre_detail = pre_hotplug_ddc.detail.as_deref().expect("detail");
    assert!(
        pre_detail.contains("ddcutil=true, i2c_dev=false, i2c_rw=false"),
        "{pre_detail}"
    );

    let none = classify_brightness(&BrightnessProbeInput {
        backlight_count: 0,
        external_connected: 0,
        ddcutil_found: false,
        i2c_device_count: 0,
        i2c_accessible_count: 0,
        version: None,
    });
    assert_eq!(none.status, DiagnosticStatus::Missing);
    assert_names_in_summary_and_remediation(&none, &["backlight", "ddcutil"]);
}

#[test]
fn network_manager_distinguishes_installed_state_and_conflicts() {
    let not_installed = classify_network_manager(false, &[]);
    assert_eq!(not_installed.status, DiagnosticStatus::NotRunning);
    assert_names_in_summary_and_remediation(&not_installed, &["NetworkManager"]);
    assert!(not_installed.summary.contains("not installed"));
    assert!(
        not_installed
            .remediation
            .as_deref()
            .expect("remediation")
            .contains("Install")
    );

    let stopped = classify_network_manager(true, &[]);
    assert_eq!(stopped.status, DiagnosticStatus::NotRunning);
    assert_names_in_summary_and_remediation(&stopped, &["NetworkManager"]);
    assert!(stopped.summary.contains("installed but not running"));

    let conflicts = classify_network_manager(true, &["systemd-networkd", "iwd"]);
    assert_eq!(conflicts.status, DiagnosticStatus::NotRunning);
    assert_names_in_summary_and_remediation(
        &conflicts,
        &["NetworkManager", "systemd-networkd", "iwd"],
    );
    assert!(
        conflicts
            .detail
            .as_deref()
            .expect("detail")
            .contains("other_managers=[systemd-networkd, iwd]")
    );
    assert!(
        conflicts
            .remediation
            .as_deref()
            .expect("remediation")
            .contains("iwd backend")
    );
}

#[test]
fn bluez_differentiates_install_state_fixes_unknown_adapters_and_checks_spa() {
    let not_installed = classify_bluez_not_owned(false, Some(false), None);
    assert_eq!(not_installed.status, DiagnosticStatus::NotRunning);
    assert!(not_installed.summary.contains("not installed"));
    assert_names_in_summary_and_remediation(&not_installed, &["libspa-bluez5.so"]);
    assert!(
        not_installed
            .remediation
            .as_deref()
            .expect("remediation")
            .contains("Install `bluez`")
    );

    let stopped = classify_bluez_not_owned(true, Some(true), None);
    assert_eq!(stopped.status, DiagnosticStatus::NotRunning);
    assert!(stopped.summary.contains("installed but not running"));
    assert!(
        stopped
            .remediation
            .as_deref()
            .expect("remediation")
            .contains("Enable/start `bluetooth.service`")
    );
}

#[test]
fn bluez_handles_rfkill_blocks_and_missing_spa() {
    let zero_blocked = classify_bluez_with_spa(
        Some(0),
        Some(RfkillBluetoothFlags {
            soft_blocked: true,
            hard_blocked: false,
        }),
        Some(true),
        String::new(),
    );
    assert_eq!(zero_blocked.status, DiagnosticStatus::Degraded);
    assert!(zero_blocked.summary.contains("soft-blocked"));
    assert_names_in_summary_and_remediation(&zero_blocked, &["Bluetooth"]);
    assert!(
        zero_blocked
            .remediation
            .as_deref()
            .expect("remediation")
            .contains("rfkill unblock bluetooth")
    );

    let unknown_blocked = classify_bluez_with_spa(
        None,
        Some(RfkillBluetoothFlags {
            soft_blocked: true,
            hard_blocked: false,
        }),
        Some(true),
        String::new(),
    );
    assert_eq!(unknown_blocked.status, DiagnosticStatus::Degraded);
    assert_names_in_summary_and_remediation(&unknown_blocked, &["Bluetooth"]);
    assert!(
        unknown_blocked
            .remediation
            .as_deref()
            .expect("remediation")
            .contains("rfkill unblock bluetooth")
    );

    let missing_spa =
        classify_bluez_with_spa(Some(1), None, Some(false), "bluez_spa=false".to_owned());
    assert_eq!(missing_spa.status, DiagnosticStatus::Degraded);
    assert_names_in_summary_and_remediation(&missing_spa, &["libspa-bluez5.so"]);
    assert!(
        missing_spa
            .remediation
            .as_deref()
            .expect("remediation")
            .contains("pipewire-audio")
    );

    let ok = classify_bluez_with_spa(Some(1), None, Some(true), "bluez_spa=true".to_owned());
    assert_eq!(ok.status, DiagnosticStatus::Ok);
}
