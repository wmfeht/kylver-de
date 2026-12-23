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
