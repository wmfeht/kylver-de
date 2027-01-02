// SPDX-License-Identifier: MIT

use std::fs;
use std::path::Path;
use std::time::Duration;

use kylver_services::monitor::{
    DdcDetectedDisplay, DdcError, DdcTransport, OutputDescriptor, WriteSchedule,
    adjust_backlight_percent_in, adjust_kbd_backlight_percent_in, match_detected_display_bus,
    parse_ddcutil_detect_terse, parse_ddcutil_getvcp_terse, read_backlight_status_in,
    read_kbd_backlight_status_in, set_backlight_percent_in, set_kbd_backlight_percent_in,
};
use tear_host::Failure;

use super::EshApp;

pub(super) struct DdcOpSpec {
    pub bus: u32,
    pub percent: u32,
    pub force_err: bool,
}

pub(super) struct DebouncerSpec {
    pub output: String,
    pub percent: u32,
    pub advance_ms: u64,
    pub take_pending: bool,
}

pub(super) struct WriteQueueSpec {
    pub op: u8,
    pub percent: u32,
    pub advance_ms: u64,
}

pub(super) struct SysfsSpec {
    pub is_kbd: bool,
    pub set_pct: Option<u32>,
    pub delta: i32,
}

pub(super) fn seed_sysfs(backlight_root: &Path, leds_root: &Path) -> Result<(), Failure> {
    let bl = backlight_root.join("intel_backlight");
    let kbd = leds_root.join("tpacpi::kbd_backlight");
    fs::create_dir_all(&bl).map_err(|e| Failure::assert("mkdir-bl", format!("{e}")))?;
    fs::create_dir_all(&kbd).map_err(|e| Failure::assert("mkdir-kbd", format!("{e}")))?;
    fs::write(bl.join("max_brightness"), "1000\n")
        .map_err(|e| Failure::assert("write-bl-max", format!("{e}")))?;
    fs::write(bl.join("brightness"), "500\n")
        .map_err(|e| Failure::assert("write-bl-cur", format!("{e}")))?;
    fs::write(kbd.join("max_brightness"), "3\n")
        .map_err(|e| Failure::assert("write-kbd-max", format!("{e}")))?;
    fs::write(kbd.join("brightness"), "1\n")
        .map_err(|e| Failure::assert("write-kbd-cur", format!("{e}")))?;
    Ok(())
}

pub(super) fn check_ddc_parsers(app: &mut EshApp, variant: u8) {
    app.err = verify_detect_and_match(variant)
        .and_then(|()| verify_getvcp())
        .err();
}

fn verify_detect_and_match(variant: u8) -> Result<(), (String, String)> {
    let detect_sample = "Display 1\n   I2C bus:  /dev/i2c-4\n   DRM connector: card0-DP-1\n   Monitor: DEL:DELL U2723QE:ABC123\n\nDisplay 2\n   I2C bus: /dev/i2c-6\n   Monitor: SAM:Odyssey:XYZ789\n\nInvalid display\n   I2C bus: /dev/i2c-9\n";
    let detected = parse_ddcutil_detect_terse(detect_sample);
    if !first_detected_valid(&detected) {
        return Err((
            "ddc-detect-parse".to_owned(),
            format!("unexpected detected displays: {detected:?}"),
        ));
    }
    let (desc, expected_bus) = match_probe(variant);
    if match_detected_display_bus(&desc, &detected) != Some(expected_bus) {
        return Err((
            "ddc-bus-match".to_owned(),
            format!("expected bus {expected_bus} for {desc:?}"),
        ));
    }
    Ok(())
}

fn first_detected_valid(detected: &[DdcDetectedDisplay]) -> bool {
    detected.len() == 2 && detected[0].bus == 4 && detected[0].connector.as_deref() == Some("DP-1")
}

fn match_probe(variant: u8) -> (OutputDescriptor, u32) {
    match variant % 3 {
        0 => (
            OutputDescriptor {
                connector: "dp-1".to_owned(),
                ..OutputDescriptor::default()
            },
            4,
        ),
        1 => (
            OutputDescriptor {
                connector: "HDMI-A-9".to_owned(),
                serial: "xyz789".to_owned(),
                ..OutputDescriptor::default()
            },
            6,
        ),
        _ => (
            OutputDescriptor {
                connector: "HDMI-A-9".to_owned(),
                model: "Odyssey".to_owned(),
                ..OutputDescriptor::default()
            },
            6,
        ),
    }
}

fn verify_getvcp() -> Result<(), (String, String)> {
    let valid_vcp = parse_ddcutil_getvcp_terse("VCP 10 C 75 100\n");
    let capped_vcp = parse_ddcutil_getvcp_terse("VCP 0x10 C 150 100\n");
    let zero_max = parse_ddcutil_getvcp_terse("VCP 10 C 50 0\n");
    let bad_vcp = parse_ddcutil_getvcp_terse("VCP 12 C 50 100\n");
    let ok =
        valid_vcp == Some(75) && capped_vcp == Some(100) && zero_max.is_none() && bad_vcp.is_none();
    if !ok {
        return Err((
            "ddc-getvcp-parse".to_owned(),
            format!("getvcp results: {valid_vcp:?} {capped_vcp:?} {zero_max:?} {bad_vcp:?}"),
        ));
    }
    Ok(())
}

pub(super) fn check_in_memory_ddc(app: &mut EshApp, spec: DdcOpSpec) {
    let forced = spec
        .force_err
        .then(|| DdcError::CommandFailed("simulated i2c error".to_owned()));
    app.ddc.set_forced_set_error(forced);
    let set_res = app
        .rt
        .block_on(app.ddc.set_brightness(spec.bus, spec.percent));
    app.ddc.set_forced_set_error(None);
    if spec.force_err {
        if set_res.is_ok() {
            app.err = Some((
                "ddc-forced-error".to_owned(),
                "InMemoryDdcTransport ignored forced_set_error".to_owned(),
            ));
        }
        return;
    }
    if let Err(e) = set_res {
        app.err = Some(("ddc-set-ok".to_owned(), format!("{e}")));
        return;
    }
    let expected = spec.percent.min(100);
    if app.ddc.brightness_for_bus(spec.bus) != Some(expected) {
        app.err = Some((
            "ddc-clamped-stored".to_owned(),
            format!(
                "bus {} expected {expected}, got {:?}",
                spec.bus,
                app.ddc.brightness_for_bus(spec.bus)
            ),
        ));
    }
}

pub(super) fn step_debouncer(app: &mut EshApp, spec: &DebouncerSpec) {
    app.clock += Duration::from_millis(spec.advance_ms);
    app.err = if spec.take_pending {
        take_pending_debouncer(app, &spec.output)
    } else {
        record_debouncer(app, &spec.output, spec.percent)
    }
    .err();
}

fn take_pending_debouncer(app: &EshApp, output: &str) -> Result<(), (String, String)> {
    if let Some(val) = app.debouncer.take_pending_ready_at(output, app.clock)
        && !(1..=100).contains(&val)
    {
        return Err((
            "debouncer-bounds".to_owned(),
            format!("debouncer emitted out-of-bounds value {val}"),
        ));
    }
    Ok(())
}

fn record_debouncer(app: &EshApp, output: &str, percent: u32) -> Result<(), (String, String)> {
    let clamped = percent.clamp(1, 100);
    match app.debouncer.record_at(output, percent, app.clock) {
        Some(val) if val != clamped || app.debouncer.pending_value(output).is_some() => Err((
            "debouncer-leading-edge".to_owned(),
            format!("unexpected immediate dispatch {val} for {percent}"),
        )),
        Some(_) => Ok(()),
        None if app.debouncer.pending_value(output) != Some(clamped) => Err((
            "debouncer-coalesced-pending".to_owned(),
            "debouncer did not store latest coalesced value".to_owned(),
        )),
        None => Ok(()),
    }
}

pub(super) fn step_write_queue(app: &mut EshApp, spec: WriteQueueSpec) {
    app.clock += Duration::from_millis(spec.advance_ms);
    match spec.op % 3 {
        0 => {
            let _ = app.write_queue.enqueue(spec.percent);
        }
        1 => {
            let sched = app.write_queue.schedule(app.clock);
            let dispatched = app.write_queue.begin_dispatch(app.clock);
            if matches!(sched, WriteSchedule::InFlight) && dispatched.is_some() {
                app.err = Some((
                    "write-queue-single-in-flight".to_owned(),
                    "begin_dispatch succeeded while already in flight".to_owned(),
                ));
            }
        }
        _ => {
            let _ = app.write_queue.finish_dispatch();
        }
    }
}

pub(super) fn check_sysfs(app: &mut EshApp, spec: SysfsSpec) {
    let (avail, pct, min_pct, reread) = if spec.is_kbd {
        let res = match spec.set_pct {
            Some(p) => set_kbd_backlight_percent_in(&app.leds_root, p),
            None => adjust_kbd_backlight_percent_in(&app.leds_root, spec.delta),
        };
        let Ok(st) = res else {
            app.err = Some(("kbd-backlight-op".to_owned(), format!("{res:?}")));
            return;
        };
        let rr = read_kbd_backlight_status_in(&app.leds_root);
        (st.available, st.percent, 0, (rr.available, rr.percent))
    } else {
        let res = match spec.set_pct {
            Some(p) => set_backlight_percent_in(&app.backlight_root, p),
            None => adjust_backlight_percent_in(&app.backlight_root, spec.delta),
        };
        let Ok(st) = res else {
            app.err = Some(("backlight-op".to_owned(), format!("{res:?}")));
            return;
        };
        let rr = read_backlight_status_in(&app.backlight_root);
        (st.available, st.percent, 1, (rr.available, rr.percent))
    };
    app.err = verify_sysfs_result(spec.is_kbd, (avail, pct, min_pct), reread).err();
}

fn verify_sysfs_result(
    exact_reread: bool,
    (avail, pct, min_pct): (bool, u32, u32),
    (rr_avail, rr_pct): (bool, u32),
) -> Result<(), (String, String)> {
    if !avail || !(min_pct..=100).contains(&pct) {
        return Err((
            "sysfs-backlight-bounds".to_owned(),
            format!("written backlight invalid: avail={avail} pct={pct}"),
        ));
    }
    if !rr_avail || !(min_pct..=100).contains(&rr_pct) {
        return Err((
            "sysfs-backlight-reread-bounds".to_owned(),
            format!("reread backlight invalid: avail={rr_avail} pct={rr_pct}"),
        ));
    }
    if exact_reread && rr_pct != pct {
        return Err((
            "kbd-backlight-roundtrip".to_owned(),
            format!("wrote {pct}% but reread {rr_pct}%"),
        ));
    }
    Ok(())
}

pub(super) fn check_invariants(app: &EshApp) -> Result<(), Failure> {
    let min = app.write_queue.min_percent();
    if let Some(p) = app.write_queue.pending()
        && !(min..=100).contains(&p)
    {
        return Err(Failure::assert(
            "write-queue-pending-bounds",
            format!("pending {p} out of bounds"),
        ));
    }
    if let Some(v) = app.write_queue.in_flight()
        && !(min..=100).contains(&v)
    {
        return Err(Failure::assert(
            "write-queue-in-flight-bounds",
            format!("in_flight {v} out of bounds"),
        ));
    }
    if app.write_queue.in_flight().is_some()
        && app.write_queue.in_flight() == app.write_queue.pending()
    {
        return Err(Failure::assert(
            "write-queue-no-redundant-pending",
            "pending equals in_flight",
        ));
    }
    Ok(())
}
