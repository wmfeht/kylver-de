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
