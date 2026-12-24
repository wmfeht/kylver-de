// SPDX-License-Identifier: MIT

use super::*;

const AUDIO: &str = include_str!("../../../../tests/scenarios/audio/mute-preserves-volume.jsonl");

#[test]
fn expands_each_viewport_and_checks_the_whole_suite_before_selection() {
    let dir = tempfile::tempdir().expect("private suite");
    let path = dir.path().join("audio.jsonl");
    std::fs::write(&path, AUDIO).expect("fixture");
    let files = std::slice::from_ref(&path);
    let runs = load(files, None).expect("valid example");
    assert_eq!(runs.len(), 3);
    assert_eq!(runs[2].name(), "mute-preserves-volume/left");
    assert_eq!(load(files, Some(&runs[1].name())).expect("one").len(), 1);
    assert!(load(files, Some("missing")).is_err());
    assert!(load(&[path.clone(), path.clone()], None).is_err());
    std::fs::write(
        &path,
        format!("{AUDIO}{{\"tick\":{{\"ms\":3,\"unknown\":true}}}}"),
    )
    .expect("fixture");
    assert!(load(files, Some(&runs[1].name())).is_err());
}

#[test]
fn rejects_untrusted_or_ambiguous_scenarios() {
    for (from, to) in [
        ("offline", "live"),
        ("wide", "left"),
        ("compact", ".."),
        ("1440", "100000"),
        ("mute-preserves-volume", "../escape"),
        ("68", "true"),
        ("68", "68,\"extra\":false"),
        ("\"as\":\"speakers\"", "\"as\":\"other\""),
        ("\"click\":", "\"tick\":{\"ms\":10},\"click\":"),
        ("\"key\":", "\"name\":\"test\",\"key\":"),
    ] {
        assert!(parse(&AUDIO.replace(from, to)).is_err(), "accepted {to}");
    }
}

#[test]
fn mixed_files_require_distinct_scenarios_and_preflight_unselected_hosts() {
    use std::os::unix::fs::symlink;

    let dir = tempfile::tempdir().expect("private suite");
    let audio = dir.path().join("audio");
    let tiles = dir.path().join("tiles");
    let linked = dir.path().join("alias");
    let source = r#"{"version":1,"host":"isolated","backend":"headless","scenario":"tiles"}
{"settle":{"timeout_ms":500}}"#;
    std::fs::write(&audio, AUDIO).expect("audio");
    std::fs::write(&tiles, source).expect("tiles");
    symlink(&tiles, &linked).expect("link");
    let files = [audio, tiles];
    let suite = |paths: &[PathBuf]| {
        collect(
            paths,
            Some("mute-preserves-volume/left"),
            FileRun::parse_file,
            FileRun::key,
        )
    };
    assert_eq!(suite(&files).expect("selection").len(), 1);
    assert!(parse(source).is_err());
    assert!(suite(&[files[0].clone(), linked]).is_err());
    for invalid in [
        source.replace("tiles", "mute-preserves-volume"),
        source.replace("isolated", "live"),
        format!("{source}\n{{}}"),
    ] {
        std::fs::write(&files[1], invalid).expect("bad file");
        assert!(suite(&files).is_err());
    }
}

#[test]
fn validates_theme_launcher_pins_and_view_options_before_launch() {
    let ok = r#"{"version":1,"scenario":"theme-launcher","host":"offline","fixture":"rich","theme":"tokyo-night","view":{"kind":"launcher"},"launcher_pins":"grid","variants":[{"id":"a"},{"id":"b","theme":"nord","launcher_pins":"list"}]}
{"expect":{"focus":{"window_focused":true}},"message":"focused"}"#;
    let runs = parse(ok).expect("valid options");
    assert_eq!(runs[0].variant.theme.as_deref(), Some("tokyo-night"));
    assert_eq!(runs[0].variant.launcher_pins, Some(LauncherPins::Grid));
    assert_eq!(runs[1].variant.theme.as_deref(), Some("nord"));
    assert_eq!(runs[1].variant.launcher_pins, Some(LauncherPins::List));

    for bad_header in [
        r#"{"version":1,"scenario":"t","host":"offline","fixture":"rich","theme":"unknown"}"#,
        r#"{"version":1,"scenario":"t","host":"offline","fixture":"rich","theme":"nord "}"#,
        r#"{"version":1,"scenario":"t","host":"offline","fixture":"rich","theme":null}"#,
        r#"{"version":1,"scenario":"t","host":"offline","fixture":"rich","launcher_pins":"stack"}"#,
        r#"{"version":1,"scenario":"t","host":"offline","fixture":"rich","launcher_pins":null}"#,
        r#"{"version":1,"scenario":"t","host":"offline","fixture":"rich","view":{"kind":"launcher","pins":"grid"},"launcher_pins":"list"}"#,
        r#"{"version":1,"scenario":"t","host":"offline","fixture":"rich","view":{"kind":"settings","target":"not-a-page"}}"#,
        r#"{"version":1,"scenario":"t","host":"offline","fixture":"rich","view":{"kind":"modal","id":"kylver.polkit"}}"#,
        r#"{"version":1,"scenario":"t","host":"offline","fixture":"rich","view":{"kind":"modal","id":"KYLVER.POLKIT"}}"#,
        r#"{"version":1,"scenario":"t","host":"offline","fixture":"rich","view":{"kind":"modal","id":" kylver.polkit "}}"#,
        r#"{"version":1,"scenario":"t","host":"offline","fixture":"rich","view":{"kind":"modal","id":"kylver.portal-picker"}}"#,
        r#"{"version":1,"scenario":"t","host":"offline","fixture":"rich","view":{"kind":"modal","id":"Kylver.Portal-Picker"}}"#,
        r#"{"version":1,"scenario":"t","host":"offline","fixture":"rich","view":{"kind":"modal","id":"kylver.agent-consent"}}"#,
        r#"{"version":1,"scenario":"t","host":"offline","fixture":"rich","view":{"kind":"modal","id":"KYLVER.AGENT-CONSENT"}}"#,
        r#"{"version":1,"scenario":"t","host":"offline","fixture":"rich","view":{"kind":"modal","id":"../bad"}}"#,
        r#"{"version":1,"scenario":"t","host":"offline","fixture":"rich","view":{"kind":"launcher","pins":null}}"#,
        r#"{"version":1,"scenario":"t","host":"offline","fixture":"rich","view":{"kind":"settings","target":null}}"#,
        r#"{"version":1,"scenario":"t","host":"offline","fixture":"rich","view":{"kind":"modal","id":null}}"#,
        r#"{"version":1,"scenario":"t","host":"offline","fixture":"rich","variants":[{"id":"v","view":{"kind":"launcher","pins":null}}]}"#,
        r#"{"version":1,"scenario":"t","host":"offline","fixture":"rich","launcher_pins":"grid"}"#,
        r#"{"version":1,"scenario":"t","host":"offline","fixture":"rich","view":{"kind":"bar"},"launcher_pins":"list"}"#,
        r#"{"version":1,"scenario":"t","host":"offline","fixture":"rich","view":{"kind":"settings"},"launcher_pins":"grid"}"#,
        r#"{"version":1,"scenario":"t","host":"offline","fixture":"rich","view":{"kind":"modal","id":"kylver.emojis"},"launcher_pins":"list"}"#,
        r#"{"version":1,"scenario":"t","host":"offline","fixture":"rich","view":null}"#,
        r#"{"version":1,"scenario":"t","host":"offline","fixture":"rich","variants":[{"id":"v","theme":"nope"}]}"#,
    ] {
        let doc = format!("{bad_header}\n{{\"tick\":{{\"ms\":16}}}}");
        assert!(parse(&doc).is_err(), "accepted {bad_header}");
    }

    for protected in [
        "kylver.polkit",
        "KYLVER.POLKIT",
        "Kylver.Portal-Picker",
        "KYLVER.AGENT-CONSENT",
        " kylver.polkit ",
    ] {
        assert!(!is_ordinary_modal_id(protected), "accepted {protected}");
        let err = validate_view(
            &View::Modal {
                id: protected.into(),
            },
            None,
        )
        .expect_err("protected modal");
        assert!(err.to_string().contains("protected modal"), "{err}");
    }
}

#[test]
fn restricts_key_steps_to_launcher_and_modal_views() {
    for view_json in [
        r#""view":{"kind":"launcher"}"#,
        r#""view":{"kind":"modal","id":"kylver.emojis"}"#,
    ] {
        let doc = format!(
            r#"{{"version":1,"scenario":"keys","host":"offline","fixture":"rich",{view_json}}}
{{"key":{{"key":"Enter"}}}}"#
        );
        parse(&doc).expect("key allowed on interactive view");
    }

    for view_json in [r#""view":{"kind":"bar"}"#, r#""view":{"kind":"settings"}"#] {
        let doc = format!(
            r#"{{"version":1,"scenario":"keys","host":"offline","fixture":"rich",{view_json}}}
{{"key":{{"key":"Enter"}}}}"#
        );
        assert!(parse(&doc).is_err(), "accepted key on {view_json}");
    }
    let default_bar = r#"{"version":1,"scenario":"keys","host":"offline","fixture":"rich"}
{"key":{"key":"Enter"}}"#;
    assert!(parse(default_bar).is_err(), "accepted key on default bar");
}

#[test]
fn validates_concrete_launcher_window_checks() {
    let ok = r#"{"version":1,"scenario":"lw","host":"offline","fixture":"rich","view":{"kind":"launcher"}}
{"expect":{"launcher":{"selected_window":103,"removed_window":102,"focused_window":103}},"message":"window ids"}"#;
    parse(ok).expect("valid launcher window checks");
    let empty = r#"{"version":1,"scenario":"lw","host":"offline","fixture":"rich","view":{"kind":"launcher"}}
{"expect":{"launcher":{}},"message":"empty"}"#;
    assert!(parse(empty).is_err(), "accepted empty launcher check");
}

#[test]
fn validates_typed_control_aliases_and_view_specific_steps() {
    let valid = r#"{"version":1,"scenario":"aliases","host":"offline","fixture":"rich"}
{"remember":{"device":"default_output"},"as":"speakers"}
{"remember":{"control":{"key":"luau-bar:kylver.audio:audio_bar_btn","within":{"surface":"bar"}}},"as":"audio_btn"}
{"click":{"ref":"audio_btn"}}
{"expect":{"visible":{"ref":"audio_btn"}},"message":"still visible"}
{"expect":{"device":{"ref":"speakers","muted":false}},"message":"audible"}"#;
    parse(valid).expect("valid typed aliases");

    for bad in [
        r#"{"remember":{"control":{"key":"x","within":{"surface":"bar"}}},"as":"speakers"}"#,
        r#"{"click":{"ref":"speakers"}}"#,
        r#"{"click":{"ref":"missing"}}"#,
        r#"{"expect":{"visible":{"ref":"speakers"}},"message":"wrong kind"}"#,
        r#"{"activate":{"ref":"audio_btn","action":"set_muted","value":true}}"#,
        r#"{"expect":{"device":{"ref":"audio_btn","muted":true}},"message":"wrong kind"}"#,
        r#"{"fault":"remove_preceding_result"}"#,
        r#"{"expect":{"launcher":{"rows":1}},"message":"wrong view"}"#,
        r#"{"expect":{"settings":{"pending":false}},"message":"wrong view"}"#,
        r#"{"key":{"key":"Unknown"}}"#,
        r#"{"key":{"key":"Enter","text":"hi"}}"#,
        r#"{"key":{}}"#,
        r#"{"hover":{"target":{"ref":"audio_btn"},"offset":[999,0]}}"#,
    ] {
        let header = r#"{"version":1,"scenario":"bad-alias","host":"offline","fixture":"rich"}
{"remember":{"device":"default_output"},"as":"speakers"}
{"remember":{"control":{"key":"x","within":{"surface":"bar"}}},"as":"audio_btn"}"#;
        let doc = format!("{header}\n{bad}");
        assert!(parse(&doc).is_err(), "accepted {bad}");
    }
    let settings_device = r#"{"version":1,"scenario":"s","host":"offline","fixture":"rich","view":{"kind":"settings"}}
{"remember":{"device":"default_output"},"as":"speakers"}"#;
    assert!(parse(settings_device).is_err());
}
