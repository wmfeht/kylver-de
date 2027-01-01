// SPDX-License-Identifier: MIT

use tear_host::Choice;

use super::PwAction;
use super::dump::DumpScenario;

pub(super) fn all() -> Vec<Choice<PwAction>> {
    let mut out = Vec::new();
    dump_choices(&mut out);
    route_choices(&mut out);
    move_and_math_choices(&mut out);
    out
}

fn dump_choices(out: &mut Vec<Choice<PwAction>>) {
    for scenario in [
        DumpScenario::Standard,
        DumpScenario::NoWirePlumber,
        DumpScenario::NoDefaultMetadata,
        DumpScenario::DuplicateDeviceKeys,
        DumpScenario::RecorderAndExternalLinks,
        DumpScenario::EmptyNodeNames,
        DumpScenario::Empty,
    ] {
        for shuffle_mode in 0..3 {
            out.push(Choice::exact(PwAction::ParseDump {
                scenario,
                shuffle_mode,
            }));
        }
    }
    for raw in ["", "{not-an-array}", "[{\"id\": 1", "null", "42"] {
        out.push(Choice::exact(PwAction::ParseMalformedDump(raw.to_owned())));
    }
    for variant in 0..3 {
        out.push(Choice::exact(PwAction::ParsePactl { variant }));
    }
}

fn route_choices(out: &mut Vec<Choice<PwAction>>) {
    for (app_id, playback, role, device_key, port) in [
        (
            "org.mozilla.firefox",
            true,
            "Music",
            Some("sink.hdmi"),
            Some("HDMI-1"),
        ),
        (
            "org.mozilla.firefox",
            true,
            "Music",
            Some("sink.speakers"),
            None,
        ),
        ("org.mozilla.firefox", true, "Music", None, None),
        (
            "com.obsproject.Studio",
            false,
            "mic-capture",
            Some("source.usb_mic"),
            None,
        ),
        ("   ", true, "", Some("sink.hdmi"), None),
        ("", true, "", Some("sink.hdmi"), None),
        ("org.mozilla.firefox", true, "", Some("  "), None),
        ("org.mozilla.firefox", true, "", Some(""), None),
    ] {
        out.push(Choice::exact(PwAction::RememberRoute {
            app_id: app_id.to_owned(),
            playback,
            role: role.to_owned(),
            device_key: device_key.map(str::to_owned),
            port: port.map(str::to_owned),
        }));
    }
    for key in ["sink.hdmi", "sink.speakers", "  ", "nonexistent"] {
        out.push(Choice::exact(PwAction::ForgetDevice(key.to_owned())));
    }
    out.push(Choice::exact(PwAction::ReloadRouteStore {
        corrupt_disk: false,
    }));
    out.push(Choice::exact(PwAction::ReloadRouteStore {
        corrupt_disk: true,
    }));
    for (playback, device_key, port) in [
        (true, "sink.speakers", None),
        (true, "sink.hdmi", None),
        (true, "sink.hdmi", Some("HDMI-1")),
        (true, "sink.missing", None),
        (true, "", None),
        (true, "   ", None),
        (false, "source.usb_mic", None),
    ] {
        out.push(Choice::exact(PwAction::ResolveTarget {
            playback,
            device_key: device_key.to_owned(),
            port: port.map(str::to_owned),
        }));
    }
    out.push(Choice::exact(PwAction::PlanRestores).weight(2));
}

fn move_and_math_choices(out: &mut Vec<Choice<PwAction>>) {
    for (req_id, stream_id, target_id, playback, stale_gen, wrong_serial, wrong_expected) in [
        ("mv-1", 60, 41, true, false, false, false),
        ("mv-2", 60, 40, true, false, false, false),
        ("mv-3", 60, 50, true, false, false, false),
        ("mv-4", 60, 41, true, true, false, false),
        ("mv-5", 60, 41, true, false, true, false),
        ("mv-6", 60, 41, true, false, false, true),
        ("mv-7", 63, 50, false, false, false, false),
        ("  ", 60, 41, true, false, false, false),
        ("mv-8", 999, 41, true, false, false, false),
    ] {
        out.push(Choice::exact(PwAction::MoveStream {
            request_id: req_id.to_owned(),
            stream_id,
            target_id,
            playback,
            stale_gen,
            wrong_serial,
            wrong_expected,
        }));
    }
    for (a_bits, b_bits, special) in [
        (-50, 0, 0),
        (0, 75, 1),
        (75, 150, 2),
        (100, 300, 3),
        (150, 150, 0),
    ] {
        out.push(Choice::exact(PwAction::CheckVolumeMath {
            a_bits,
            b_bits,
            special,
        }));
    }
    out.push(Choice::exact(PwAction::CheckPcmPeak {
        samples_s16: vec![0, i16::MIN, i16::MAX, -1000],
        samples_f32_milli: vec![-2500, 0, 500, 1000],
        trailing_bytes: vec![0xAB],
        inject_non_finite: true,
    }));
    out.push(Choice::exact(PwAction::CheckPcmPeak {
        samples_s16: vec![],
        samples_f32_milli: vec![],
        trailing_bytes: vec![0x11, 0x22, 0x33],
        inject_non_finite: false,
    }));
    for variant in 0..4 {
        out.push(Choice::exact(PwAction::MonitorNoopBatch { variant }));
    }
    for (volume_milli, muted) in [(512, false), (1000, false), (1000, true), (250, false)] {
        out.push(Choice::exact(PwAction::MonitorVolumePatch {
            volume_milli,
            muted,
        }));
    }
    out.push(Choice::exact(PwAction::OptimisticVolumeWrite {
        fail_wpctl: false,
        volume_milli: 500,
    }));
    out.push(Choice::exact(PwAction::OptimisticVolumeWrite {
        fail_wpctl: true,
        volume_milli: 750,
    }));
    out.push(Choice::exact(PwAction::OptimisticVolumeInactive));
}
