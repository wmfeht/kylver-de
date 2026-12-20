// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn discovers_drm_sysfs_connector_i2c_buses_from_ddc_dir_symlink_and_direct_child() {
    let tmp = TempDir::new().expect("tempdir");

    // 1. Nested `card0-DP-1/ddc/i2c-7` directory layout.
    fs::create_dir_all(tmp.path().join("card0-DP-1/ddc/i2c-7")).expect("mkdir DP-1");

    // 2. Real Linux symlink layout `card0-HDMI-A-1/ddc -> ../../i2c-9`.
    let hdmi_dir = tmp.path().join("card0-HDMI-A-1");
    fs::create_dir_all(&hdmi_dir).expect("mkdir HDMI-A-1");
    symlink("../../i2c-9", hdmi_dir.join("ddc")).expect("symlink ddc");

    // 3. Direct child fallback `card1-DP-2/i2c-12`.
    fs::create_dir_all(tmp.path().join("card1-DP-2/i2c-12")).expect("mkdir DP-2");

    // 4. Unrelated DRM entries that must be ignored.
    fs::create_dir_all(tmp.path().join("card0/i2c-0")).expect("mkdir card0");
    fs::create_dir_all(tmp.path().join("renderD128/i2c-1")).expect("mkdir renderD128");
    fs::create_dir_all(tmp.path().join("card0-eDP-1")).expect("mkdir eDP-1");

    let buses = discover_connector_i2c_buses_in(tmp.path());
    for (connector, bus) in [("DP-1", 7), ("HDMI-A-1", 9), ("DP-2", 12)] {
        assert_eq!(buses.get(connector), Some(&bus));
    }
    assert!(!buses.contains_key("eDP-1"));
    assert_eq!(buses.len(), 3);
}

#[test]
fn parses_ddcutil_getvcp_terse_output() {
    for (line, expected) in [
        ("VCP 10 C 65 100\n", Some(65)),
        ("VCP 10 C 325 500", Some(65)),
        ("VCP 10 C 0 100", Some(0)),
        ("VCP 10 C 100 100", Some(100)),
        ("VCP 10 C 150 100", Some(100)),
        ("VCP 10 C 50 0", None),
        ("VCP 12 C 65 100", None),
        ("VCP 10 SNC x01", None),
        ("", None),
    ] {
        assert_eq!(parse_ddcutil_getvcp_terse(line), expected, "{line:?}");
    }
}

#[test]
fn parses_ddcutil_detect_terse_and_matches_by_connector_serial_and_model() {
    let sample = "\
Display 1
   I2C bus:             /dev/i2c-7
   DRM connector:       card0-DP-1
   Monitor:             DEL:DELL U2723QE:SER12345

Invalid display
   I2C bus:             /dev/i2c-3
   DRM connector:       card0-eDP-1
   Monitor:             AUO::

Display 2
   I2C bus:             /dev/i2c-11
   Monitor:             GSM:LG ULTRAGEAR:LG998877
";
    let detected = parse_ddcutil_detect_terse(sample);
    assert_eq!(detected.len(), 2);
    assert_display_bus(&detected[0], 1, 7, Some("DP-1"));
    assert_eq!(detected[0].manufacturer.as_deref(), Some("DEL"));
    assert_edid(&detected[0], "DELL U2723QE", "SER12345");
    assert_display_bus(&detected[1], 2, 11, None);
    assert_edid(&detected[1], "LG ULTRAGEAR", "LG998877");

    let by_conn = OutputDescriptor {
        connector: "DP-1".to_owned(),
        ..OutputDescriptor::default()
    };
    assert_eq!(match_detected_display_bus(&by_conn, &detected), Some(7));

    let by_serial = OutputDescriptor {
        connector: "HDMI-A-1".to_owned(),
        serial: "LG998877".to_owned(),
        ..OutputDescriptor::default()
    };
    assert_eq!(match_detected_display_bus(&by_serial, &detected), Some(11));

    let by_model = OutputDescriptor {
        connector: "HDMI-A-2".to_owned(),
        model: "LG ULTRAGEAR".to_owned(),
        ..OutputDescriptor::default()
    };
    assert_eq!(match_detected_display_bus(&by_model, &detected), Some(11));
}

#[test]
fn probes_mock_i2c_device_access() {
    let dev_dir = TempDir::new().expect("dev tempdir");
    fs::write(dev_dir.path().join("i2c-7"), b"").expect("create i2c-7");
    fs::write(dev_dir.path().join("null"), b"").expect("create null");

    let access = probe_i2c_access_in(dev_dir.path());
    assert_eq!(access.device_count, 1);
    assert_eq!(access.accessible_count, 1);
    assert!(access.hint.is_none());
}

#[tokio::test]
async fn ddcutil_transport_kills_and_reaps_timed_out_child_cleanly() {
    use std::os::unix::fs::PermissionsExt;

    let dir = TempDir::new().expect("script tempdir");
    let script = dir.path().join("slow-ddcutil.sh");
    fs::write(&script, "#!/bin/sh\nexec sleep 10\n").expect("write script");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).expect("chmod script");

    let transport = DdcutilTransport::with_program(&script, Duration::from_millis(60));
    let started = Instant::now();
    let err = transport
        .get_brightness(7)
        .await
        .expect_err("slow ddcutil must time out");
    assert_eq!(
        err,
        DdcError::Timeout {
            bus: 7,
            timeout_ms: 60,
        }
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "timeout + kill + reap must complete promptly, took {:?}",
        started.elapsed()
    );
}

fn assert_display_bus(
    display: &DdcDetectedDisplay,
    number: u32,
    bus: u32,
    connector: Option<&str>,
) {
    assert_eq!(display.display_number, number);
    assert_eq!(display.bus, bus);
    assert_eq!(display.connector.as_deref(), connector);
}
fn assert_edid(display: &DdcDetectedDisplay, model: &str, serial: &str) {
    assert_eq!(display.model.as_deref(), Some(model));
    assert_eq!(display.serial.as_deref(), Some(serial));
}
