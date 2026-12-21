// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn bar_display_mode_round_trips_defaults_and_normalizes_connector() {
    // Legacy shell.toml without display_mode / display_output defaults cleanly to All + None.
    let legacy = ShellConfig::from_toml_str(
        r#"
[bar]
position = "top"
floating = false
"#,
    )
    .expect("legacy bar section parses");
    assert_eq!(legacy.bar.display_mode, BarDisplayMode::All);
    assert_eq!(legacy.bar.display_output, None);
    assert_display_mode_names();

    // Primary mode round-trips cleanly and omits None display_output.
    let mut primary = ShellConfig::default();
    primary.bar.display_mode = BarDisplayMode::Primary;
    let primary_toml = primary.to_toml_string_pretty().expect("serialize primary");
    assert!(primary_toml.contains("display_mode = \"primary\""));
    assert!(!primary_toml.contains("display_output"));
    let parsed_primary = ShellConfig::from_toml_str(&primary_toml).expect("parse primary");
    assert_eq!(parsed_primary.bar.display_mode, BarDisplayMode::Primary);
    assert_eq!(parsed_primary.bar.display_output, None);

    // Output mode trims surrounding whitespace and round-trips through atomic persistence.
    let parsed_output = ShellConfig::from_toml_str(
        r#"
[bar]
display_mode = "output"
display_output = "  HDMI-A-1  "
"#,
    )
    .expect("parse output mode");
    assert_eq!(parsed_output.bar.display_mode, BarDisplayMode::Output);
    assert_eq!(
        parsed_output.bar.display_output.as_deref(),
        Some("HDMI-A-1")
    );

    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("shell.toml");
    parsed_output.save_atomic(&path).expect("save atomic");
    let reloaded = ShellConfig::load_from_path(&path).expect("reload");
    assert_eq!(reloaded.bar.display_mode, BarDisplayMode::Output);
    assert_eq!(reloaded.bar.display_output.as_deref(), Some("HDMI-A-1"));

    // Blank display_output collapses to None during normalization.
    let blank_output = ShellConfig::from_toml_str(
        r#"
[bar]
display_mode = "output"
display_output = "   "
"#,
    )
    .expect("parse blank display_output");
    assert_eq!(blank_output.bar.display_mode, BarDisplayMode::Output);
    assert_eq!(blank_output.bar.display_output, None);
}

#[test]
fn bar_layout_config_zone_helpers_prevent_duplicates_and_reorder_cleanly() {
    assert_eq!(BarZone::ALL.len(), 5);
    for zone in BarZone::ALL {
        assert_eq!(BarZone::from_key(zone.key()), Some(zone));
        assert!(!zone.label().is_empty());
    }

    let mut layout = BarLayoutConfig::default();
    assert!(layout.add_to_zone(BarZone::Left, "kylver.workspaces"));
    assert!(layout.add_to_zone(BarZone::Left, "kylver.perf"));
    reject_duplicate_and_blank_widgets(&mut layout);

    assert_eq!(
        layout.zone(BarZone::Left),
        &["kylver.workspaces", "kylver.perf"]
    );
    move_perf_to_front(&mut layout);

    assert!(layout.move_to_zone("kylver.perf", BarZone::CenterBegin));
    assert_eq!(layout.contains("kylver.perf"), Some(BarZone::CenterBegin));
    reject_unchanged_and_missing_moves(&mut layout);

    assert!(layout.remove_from_zone(BarZone::CenterBegin, "kylver.perf"));
    assert_eq!(layout.contains("kylver.perf"), None);
}

#[test]
fn bar_layout_config_move_to_zone_at_handles_intra_zone_cross_zone_empty_and_noops() {
    let mut layout = BarLayoutConfig {
        left: vec![
            "w.a".to_owned(),
            "w.b".to_owned(),
            "w.c".to_owned(),
            "w.d".to_owned(),
        ],
        center_begin: Vec::new(),
        center: vec!["w.clock".to_owned()],
        center_end: Vec::new(),
        right: vec!["w.tray".to_owned(), "w.power".to_owned()],
    };

    reject_adjacent_slots(&mut layout);

    for (widget, slot, expected) in [
        // Slot 3 becomes index 2 after removing the source.
        ("w.b", 3, ["w.a", "w.c", "w.b", "w.d"]),
        // Clamp past the end, then move back to the front.
        ("w.a", 99, ["w.c", "w.b", "w.d", "w.a"]),
        ("w.a", 0, ["w.a", "w.c", "w.b", "w.d"]),
    ] {
        assert!(layout.move_to_zone_at(widget, BarZone::Left, slot));
        assert_eq!(layout.zone(BarZone::Left), &expected);
    }

    drop_into_empty_zone(&mut layout);

    drop_between_right_widgets(&mut layout);

    // Unknown and blank IDs return false cleanly.
    assert!(!layout.move_to_zone_at("w.missing", BarZone::CenterEnd, 0));
    assert!(!layout.move_to_zone_at("   ", BarZone::CenterEnd, 0));
}

#[test]
fn bar_layout_config_default_bundled_matches_five_zone_spec() {
    let layout = BarLayoutConfig::default_bundled();
    assert_eq!(layout.left, vec!["kylver.workspaces"]);
    assert_bundled_center_zones(&layout);
    assert_eq!(
        layout.right,
        vec![
            "kylver.perf",
            "kylver.media",
            "kylver.tray",
            "kylver.keyboard-layout",
            "kylver.bluetooth",
            "kylver.audio",
            "kylver.network",
            "kylver.notifications",
            "kylver.power",
            "kylver.monitor",
        ]
    );
    assert_eq!(
        BarZone::ALL
            .into_iter()
            .map(|z| layout.zone(z).len())
            .sum::<usize>(),
        15
    );
}

fn assert_display_mode_names() {
    assert_eq!(BarDisplayMode::All.as_str(), "all");
    assert_eq!(BarDisplayMode::Primary.as_str(), "primary");
    assert_eq!(BarDisplayMode::Output.as_str(), "output");
}

fn reject_duplicate_and_blank_widgets(layout: &mut BarLayoutConfig) {
    // Duplicate prevention across zones.
    assert!(!layout.add_to_zone(BarZone::Right, "kylver.workspaces"));
    assert!(!layout.add_to_zone(BarZone::Left, "   "));
}

fn move_perf_to_front(layout: &mut BarLayoutConfig) {
    assert!(layout.move_in_zone(BarZone::Left, "kylver.perf", -1));
    assert_eq!(
        layout.zone(BarZone::Left),
        &["kylver.perf", "kylver.workspaces"]
    );
    // Out-of-bounds move is a no-op returning false.
    assert!(!layout.move_in_zone(BarZone::Left, "kylver.perf", -1));
}

fn reject_unchanged_and_missing_moves(layout: &mut BarLayoutConfig) {
    assert!(!layout.move_to_zone("kylver.perf", BarZone::CenterBegin));
    assert!(!layout.move_to_zone("kylver.missing", BarZone::Right));
}

fn reject_adjacent_slots(layout: &mut BarLayoutConfig) {
    // Same-zone no-op slots (own index and index + 1) do not mutate ordering.
    assert!(!layout.move_to_zone_at("w.b", BarZone::Left, 1));
    assert!(!layout.move_to_zone_at("w.b", BarZone::Left, 2));
    assert_eq!(layout.zone(BarZone::Left), &["w.a", "w.b", "w.c", "w.d"]);
}

fn drop_into_empty_zone(layout: &mut BarLayoutConfig) {
    // Cross-zone drop into an empty zone.
    assert!(layout.move_to_zone_at("w.c", BarZone::CenterBegin, 0));
    assert_eq!(layout.zone(BarZone::Left), &["w.a", "w.b", "w.d"]);
    assert_eq!(layout.zone(BarZone::CenterBegin), &["w.c"]);
}

fn drop_between_right_widgets(layout: &mut BarLayoutConfig) {
    // Cross-zone drop into the middle of another populated zone.
    assert!(layout.move_to_zone_at("w.c", BarZone::Right, 1));
    assert!(layout.zone(BarZone::CenterBegin).is_empty());
    assert_eq!(layout.zone(BarZone::Right), &["w.tray", "w.c", "w.power"]);
}

fn assert_bundled_center_zones(layout: &BarLayoutConfig) {
    assert!(layout.center_begin.is_empty());
    assert_eq!(layout.center, vec!["kylver.clock"]);
    assert_eq!(
        layout.center_end,
        vec!["kylver.capture", "kylver.indicators", "kylver.stay-awake"]
    );
}
