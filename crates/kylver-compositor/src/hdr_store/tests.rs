// SPDX-License-Identifier: MIT

use std::{
    fs,
    time::{Duration, Instant},
};

use kylver_core::{
    WindowId,
    hdr::{EffectiveOutputCalibration, WindowMatchInput},
};
use kylver_protocol::ipc::HdrSaveScope;
use kylver_tokens::hdr::{
    ClearableF32, HdrContentPatch, HdrPatchField, HdrRuleSource, MatchPattern, OutputHdrPatch,
    SdrEotfMode, SdrPatchField, SdrToHdrPatch, ToneMapOperator, WindowHdrMatcher, WindowHdrRule,
};
use tempfile::TempDir;

use super::{HdrConfigStore, HdrLineageNode, HdrReloadOutcome};

fn input<'a>(
    app_id: &'a str,
    title: &'a str,
    output_name: &'a str,
    output_serial: &'a str,
) -> WindowMatchInput<'a> {
    WindowMatchInput {
        app_id,
        title,
        output_name,
        output_serial,
    }
}

fn rule(id: &str, enabled: bool, matcher: WindowHdrMatcher, sdr: SdrToHdrPatch) -> WindowHdrRule {
    WindowHdrRule {
        id: id.to_owned(),
        label: id.to_owned(),
        enabled,
        matcher,
        sdr,
        hdr: Default::default(),
        session_gen: 0,
    }
}

#[test]
fn atomic_write_self_write_guard_preserves_pending_debounce_and_reloads_external_edit() {
    let tmp = TempDir::new().expect("tempdir");
    let path = tmp.path().join("hdr.toml");
    let mut store = HdrConfigStore::load_from_path(&path);

    // Immediate write creates file via hidden temp + rename and leaves zero temp artifacts.
    store
        .upsert_output_patch(
            "DP-1",
            Some("SER1"),
            &OutputHdrPatch {
                global_hdr_luminance_scale: Some(0.8),
                ..OutputHdrPatch::default()
            },
            false,
        )
        .expect("immediate output patch");
    assert!(path.exists());
    let leftovers: Vec<_> = fs::read_dir(tmp.path())
        .expect("read_dir")
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".tmp."))
        .collect();
    assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");

    // Queue a debounced write, then simulate delayed self-write notify event.
    store
        .upsert_output_patch(
            "DP-1",
            Some("SER1"),
            &OutputHdrPatch {
                global_hdr_luminance_scale: Some(0.6),
                ..OutputHdrPatch::default()
            },
            true,
        )
        .expect("debounced output patch");
    assert!(store.has_pending_write());
    assert_eq!(
        store.reload_if_external_change(),
        HdrReloadOutcome::IgnoredSelfWrite
    );
    assert!(
        store.has_pending_write(),
        "self-write guard must not cancel pending debounced write"
    );

    // True external edit discards stale debounced write and stamps session_gen on added/modified rules.
    let ext_toml = r#"
[[window_rules]]
id = "app:mpv"
label = "mpv"
enabled = true
[window_rules.matcher]
app_id = { mode = "exact", value = "mpv" }
[window_rules.sdr]
sdr_white_nits = 160.0
"#;
    fs::write(&path, ext_toml).expect("write external hdr.toml");
    assert_eq!(
        store.reload_if_external_change(),
        HdrReloadOutcome::Reloaded
    );
    assert!(
        !store.has_pending_write(),
        "external reload must discard stale debounced output write"
    );
    let mpv_gen_1 = store.window_rules()[0].session_gen;
    assert!(mpv_gen_1 > 0);

    // External edit keeping `app:mpv` unchanged while adding `app:vlc` preserves `mpv`'s session_gen.
    let ext_toml_2 = r#"
[[window_rules]]
id = "app:mpv"
label = "mpv renamed"
enabled = true
[window_rules.matcher]
app_id = { mode = "exact", value = "mpv" }
[window_rules.sdr]
sdr_white_nits = 160.0

[[window_rules]]
id = "app:vlc"
label = "vlc"
enabled = true
[window_rules.matcher]
app_id = { mode = "exact", value = "vlc" }
[window_rules.sdr]
sdr_white_nits = 180.0
"#;
    fs::write(&path, ext_toml_2).expect("write second external hdr.toml");
    assert_eq!(
        store.reload_if_external_change(),
        HdrReloadOutcome::Reloaded
    );
    assert_eq!(store.window_rules()[0].session_gen, mpv_gen_1);
    assert!(store.window_rules()[1].session_gen > mpv_gen_1);

    // Flush pending write works synchronously when queued.
    store
        .upsert_output_patch(
            "DP-1",
            Some("SER1"),
            &OutputHdrPatch {
                global_hdr_luminance_scale: Some(0.5),
                ..OutputHdrPatch::default()
            },
            true,
        )
        .expect("queue debounced write");
    assert!(store.flush_pending_write().expect("flush"));
    assert!(!store.has_pending_write());
    assert!(
        !store.poll_debounced_write(Instant::now() + Duration::from_secs(1)),
        "no second write after flush"
    );
}

#[test]
fn serial_first_output_upsert_refreshes_name_and_never_clobbers_conflicting_serial() {
    let mut store = HdrConfigStore::in_memory();
    store
        .upsert_output_patch(
            "DP-3",
            Some("OLED-A"),
            &OutputHdrPatch {
                peak_luminance_nits: Some(ClearableF32::Value(1000.0)),
                ..OutputHdrPatch::default()
            },
            false,
        )
        .expect("insert OLED-A");

    // Same serial re-enumerated on DP-5 refreshes name in place.
    store
        .upsert_output_patch(
            "DP-5",
            Some("OLED-A"),
            &OutputHdrPatch {
                global_hdr_luminance_scale: Some(0.75),
                ..OutputHdrPatch::default()
            },
            false,
        )
        .expect("update OLED-A");
    assert_eq!(store.outputs().len(), 1);
    assert_eq!(store.outputs()[0].name, "DP-5");
    assert_eq!(
        store.outputs()[0].peak_luminance_nits,
        ClearableF32::Value(1000.0)
    );

    // Different non-empty serial sharing connector name DP-5 inserts a distinct entry.
    store
        .upsert_output_patch(
            "DP-5",
            Some("LCD-B"),
            &OutputHdrPatch {
                peak_luminance_nits: Some(ClearableF32::Value(400.0)),
                ..OutputHdrPatch::default()
            },
            false,
        )
        .expect("insert LCD-B");
    assert_eq!(store.outputs().len(), 2);
    assert_eq!(
        store
            .output_config_for("DP-5", Some("OLED-A"))
            .expect("OLED-A")
            .peak_luminance_nits,
        ClearableF32::Value(1000.0)
    );
    assert_eq!(
        store
            .output_config_for("DP-5", Some("LCD-B"))
            .expect("LCD-B")
            .peak_luminance_nits,
        ClearableF32::Value(400.0)
    );
}

#[test]
fn load_deduplicates_rule_ids_strips_clear_fields_and_sanitizes() {
    let tmp = TempDir::new().expect("tempdir");
    let path = tmp.path().join("hdr.toml");
    fs::write(
        &path,
        r#"
[[outputs]]
name = "DP-1"
global_hdr_luminance_scale = 0.01

[[window_rules]]
id = "  "
[window_rules.matcher]
app_id = { mode = "exact", value = "ignored" }

[[window_rules]]
id = "dup"
label = "first"
[window_rules.matcher]
app_id = { mode = "exact", value = "mpv" }
[window_rules.sdr]
sdr_white_nits = 120.0
clear_fields = ["contrast"]

[[window_rules]]
id = "dup"
label = "second"
[window_rules.matcher]
app_id = { mode = "exact", value = "mpv" }
[window_rules.sdr]
sdr_white_nits = 180.0
clear_fields = ["saturation"]
"#,
    )
    .expect("write hdr.toml");

    let store = HdrConfigStore::load_from_path(&path);
    assert_eq!(store.outputs()[0].global_hdr_luminance_scale, 0.25);
    assert_eq!(store.window_rules().len(), 1);
    assert_eq!(store.window_rules()[0].label, "second");
    assert!(store.window_rules()[0].sdr.clear_fields.is_empty());
    assert_eq!(store.window_rules()[0].sdr.sdr_white_nits, Some(180.0));
}

#[test]
fn shadow_safe_save_scope_availability_move_to_end_and_clear_fields_stripping() {
    let tmp = TempDir::new().expect("tempdir");
    let path = tmp.path().join("hdr.toml");
    let mut store = HdrConfigStore::load_from_path(&path);
    let cal = EffectiveOutputCalibration::default();

    // Seed an app rule and a higher-specificity Tier 6 window rule.
    store
        .upsert_rule(rule(
            "app:firefox",
            true,
            WindowHdrMatcher {
                app_id: MatchPattern::Exact("firefox".to_owned()),
                title: None,
                output_name: None,
                output_serial: None,
            },
            SdrToHdrPatch {
                sdr_white_nits: Some(220.0),
                contrast: Some(1.1),
                ..SdrToHdrPatch::default()
            },
        ))
        .expect("app rule");
    store
        .upsert_rule(rule(
            "win:yt",
            true,
            WindowHdrMatcher {
                app_id: MatchPattern::Exact("firefox".to_owned()),
                title: Some(MatchPattern::Exact("YouTube".to_owned())),
                output_name: None,
                output_serial: None,
            },
            SdrToHdrPatch {
                sdr_white_nits: Some(260.0),
                ..SdrToHdrPatch::default()
            },
        ))
        .expect("win rule");

    let wid = WindowId(1);
    let yt_node = [HdrLineageNode {
        window_id: wid,
        match_input: input("firefox", "YouTube", "DP-1", "SER1"),
    }];
    let avail = store.save_scope_availability(&yt_node, None, cal);
    assert!(
        !avail.app_global,
        "app_global must be shadowed by Tier 6 win rule"
    );
    assert!(avail.window_global);
    assert!(avail.window_output);

    // Shadowed app save is rejected.
    let err = store
        .save_window_hdr(&yt_node, None, cal, HdrSaveScope::App, "", false)
        .expect_err("shadowed save must fail");
    assert!(err.contains("shadows"), "unexpected error: {err}");

    // Live session override with clear_fields tombstone reverts contrast cleanly back to default,
    // and saving strips clear_fields before persisting to hdr.toml.
    store
        .set_window_session_override(
            wid,
            Some(&SdrToHdrPatch {
                sdr_white_nits: Some(280.0),
                clear_fields: vec![SdrPatchField::Contrast],
                ..SdrToHdrPatch::default()
            }),
            None,
        )
        .expect("session override");
    let saved = store
        .save_window_hdr(
            &yt_node,
            None,
            cal,
            HdrSaveScope::Window,
            "YT Custom",
            false,
        )
        .expect("save window rule");
    assert_eq!(saved.rule.id, "win:yt");
    assert_eq!(saved.rule.sdr.sdr_white_nits, Some(280.0));
    assert!(saved.rule.sdr.clear_fields.is_empty());
    let disk_raw = fs::read_to_string(&path).expect("read hdr.toml");
    assert!(!disk_raw.contains("clear_fields"));
    assert!(store.session_override(wid).is_none());
}

#[test]
fn disabled_exact_scope_rule_is_replaced_enabled_seeded_and_moved_to_end() {
    let mut store = HdrConfigStore::in_memory();
    let cal = EffectiveOutputCalibration::default();

    store
        .upsert_rule(rule(
            "app:mpv-old",
            false,
            WindowHdrMatcher {
                app_id: MatchPattern::Exact("mpv".to_owned()),
                title: None,
                output_name: None,
                output_serial: None,
            },
            SdrToHdrPatch {
                contrast: Some(1.9), // stale dormant field must NOT be resurrected
                ..SdrToHdrPatch::default()
            },
        ))
        .expect("disabled old");
    store
        .upsert_rule(rule(
            "app:mpv-glob",
            true,
            WindowHdrMatcher {
                app_id: MatchPattern::Glob("mp*".to_owned()),
                title: None,
                output_name: None,
                output_serial: None,
            },
            SdrToHdrPatch {
                eotf: Some(SdrEotfMode::Gamma24),
                ..SdrToHdrPatch::default()
            },
        ))
        .expect("active glob");

    let wid = WindowId(7);
    let node = [HdrLineageNode {
        window_id: wid,
        match_input: input("mpv", "Movie", "DP-1", "SER1"),
    }];
    store
        .set_window_session_override(
            wid,
            Some(&SdrToHdrPatch {
                sdr_white_nits: Some(150.0),
                ..SdrToHdrPatch::default()
            }),
            None,
        )
        .expect("override");

    let outcome = store
        .save_window_hdr(&node, None, cal, HdrSaveScope::App, "mpv", false)
        .expect("replace disabled exact rule");
    assert!(outcome.updated_existing);
    assert!(outcome.rule.enabled);
    assert_eq!(outcome.rule.id, "app:mpv-old");
    assert_eq!(
        store.window_rules().last().expect("last").id,
        "app:mpv-old",
        "replaced disabled rule must move to end"
    );
    assert_eq!(outcome.rule.sdr.eotf, Some(SdrEotfMode::Gamma24));
    assert_eq!(outcome.rule.sdr.sdr_white_nits, Some(150.0));
    assert_eq!(outcome.rule.sdr.contrast, None);
}

#[test]
fn transient_lineage_inheritance_break_recursive_session_gen_ab_bypass_and_safe_reset() {
    let mut store = HdrConfigStore::in_memory();
    let cal = EffectiveOutputCalibration::default();
    let a = WindowId(1);
    let b = WindowId(2);
    let c = WindowId(3);

    // Parent A has live session tweak (gen 1).
    store
        .set_window_session_override(
            a,
            Some(&SdrToHdrPatch {
                sdr_white_nits: Some(300.0),
                ..SdrToHdrPatch::default()
            }),
            None,
        )
        .expect("override A");
    // B has no rule, C inherits through A -> B -> C.
    let lineage_abc = [
        HdrLineageNode {
            window_id: a,
            match_input: input("game", "Game", "DP-1", "SER1"),
        },
        HdrLineageNode {
            window_id: b,
            match_input: input("game", "Options", "DP-1", "SER1"),
        },
        HdrLineageNode {
            window_id: c,
            match_input: input("portal", "Save File", "DP-1", "SER1"),
        },
    ];
    let res = store
        .resolve_effective_window_hdr(&lineage_abc, None, cal)
        .expect("resolve");
    assert_eq!(res.resolved.sdr.sdr_white_nits, 300.0);
    assert_eq!(res.resolved.source, HdrRuleSource::SessionOverride);
    assert_eq!(res.inherited_from_window_title.as_deref(), Some("Options"));
    assert!(!res.can_delete_saved_rule);
    assert_eq!(res.resolved.effective_session_gen, Some(1));

    // A/B bypass held on child C works even when A is not bypassed.
    assert!(store.set_hdr_ab_compare(c, true));
    let res_ab = store
        .resolve_effective_window_hdr(&lineage_abc, None, cal)
        .expect("resolve ab");
    assert!(res_ab.effective_ab_bypass);
    store.set_hdr_ab_compare(c, false);

    // Save cross-app rule on C (`portal`) while A has older live session gen -> breaks inheritance immediately!
    let saved_c = store
        .save_window_hdr(&lineage_abc, None, cal, HdrSaveScope::App, "Portal", false)
        .expect("save portal");
    assert!(saved_c.rule.session_gen > 1);
    let res_c_after = store
        .resolve_effective_window_hdr(&lineage_abc, None, cal)
        .expect("resolve C after save");
    assert_eq!(res_c_after.inherited_from_window_title, None);
    assert_eq!(res_c_after.resolved.source, HdrRuleSource::SavedRule);
    assert!(res_c_after.can_delete_saved_rule);

    // Deleting via reset_window_hdr on non-inheriting C deletes C's rule cleanly.
    let reset_c = store
        .reset_window_hdr(&lineage_abc, None, cal, true)
        .expect("reset C");
    assert!(reset_c.deleted_rule.is_some());

    // Calling reset_window_hdr(delete_saved = true) on inheriting B must NEVER delete A's rule.
    store
        .upsert_rule(rule(
            "app:game",
            true,
            WindowHdrMatcher {
                app_id: MatchPattern::Exact("game".to_owned()),
                title: None,
                output_name: None,
                output_serial: None,
            },
            SdrToHdrPatch {
                contrast: Some(1.2),
                ..SdrToHdrPatch::default()
            },
        ))
        .expect("game rule");
    let lineage_ab = &lineage_abc[..2];
    store.clear_window_session_override(a);
    let res_b = store
        .resolve_effective_window_hdr(lineage_ab, None, cal)
        .expect("resolve B");
    assert_eq!(res_b.inherited_from_window_title.as_deref(), Some("Game"));
    assert!(!res_b.can_delete_saved_rule);
    let reset_b = store
        .reset_window_hdr(lineage_ab, None, cal, true)
        .expect("reset B");
    assert!(reset_b.deleted_rule.is_none());
    assert!(
        store.window_rules().iter().any(|r| r.id == "app:game"),
        "ancestor rule must remain intact"
    );

    // Sparse session override on child keeps inherited values while overriding one field.
    store
        .set_window_session_override(
            b,
            Some(&SdrToHdrPatch {
                sdr_white_nits: Some(250.0),
                ..SdrToHdrPatch::default()
            }),
            Some(&kylver_tokens::hdr::HdrContentPatch {
                clear_fields: vec![HdrPatchField::ToneMap],
                ..kylver_tokens::hdr::HdrContentPatch::default()
            }),
        )
        .expect("child sparse override");
    let res_b_sparse = store
        .resolve_effective_window_hdr(lineage_ab, None, cal)
        .expect("resolve B sparse");
    assert_eq!(
        res_b_sparse.inherited_from_window_title.as_deref(),
        Some("Game")
    );
    assert_eq!(res_b_sparse.resolved.sdr.sdr_white_nits, 250.0);
    assert_eq!(res_b_sparse.resolved.sdr.contrast, 1.2);
}

#[test]
fn a_b_c_where_b_breaks_inheritance_from_a_live_session_override() {
    let mut store = HdrConfigStore::in_memory();
    let cal = EffectiveOutputCalibration::default();
    let a = WindowId(10);
    let b = WindowId(11);
    let c = WindowId(12);

    // Parent A has live session tweak (gen 1).
    store
        .set_window_session_override(
            a,
            Some(&SdrToHdrPatch {
                sdr_white_nits: Some(320.0),
                ..SdrToHdrPatch::default()
            }),
            None,
        )
        .expect("override A");

    // B matches a newer cross-app rule (gen 2 > 1) that does NOT match A -> B breaks inheritance.
    let rule_b = store
        .upsert_rule(rule(
            "app:settings",
            true,
            WindowHdrMatcher {
                app_id: MatchPattern::Exact("settings".to_owned()),
                title: None,
                output_name: None,
                output_serial: None,
            },
            SdrToHdrPatch {
                sdr_white_nits: Some(140.0),
                ..SdrToHdrPatch::default()
            },
        ))
        .expect("rule B");
    assert!(rule_b.session_gen > 1);

    let lineage = [
        HdrLineageNode {
            window_id: a,
            match_input: input("game", "Game", "DP-1", "SER1"),
        },
        HdrLineageNode {
            window_id: b,
            match_input: input("settings", "Settings", "DP-1", "SER1"),
        },
        HdrLineageNode {
            window_id: c,
            match_input: input("portal", "Confirm", "DP-1", "SER1"),
        },
    ];

    // C inherits B's rule (140 nits), NOT A's live session override (320 nits).
    let res_c = store
        .resolve_effective_window_hdr(&lineage, None, cal)
        .expect("resolve C");
    assert_eq!(res_c.resolved.sdr.sdr_white_nits, 140.0);
    assert_eq!(res_c.resolved.source, HdrRuleSource::SavedRule);
    assert_eq!(
        res_c.resolved.matched_rule_id.as_deref(),
        Some("app:settings")
    );
    assert_eq!(
        res_c.inherited_from_window_title.as_deref(),
        Some("Settings")
    );
    assert_eq!(res_c.resolved.effective_session_gen, None);
}

#[test]
fn update_defaults_clear_fields_resets_to_canonical_defaults() {
    let mut store = HdrConfigStore::in_memory();
    let updated = store
        .update_defaults(
            Some(&SdrToHdrPatch {
                contrast: Some(1.4),
                ..SdrToHdrPatch::default()
            }),
            Some(&HdrContentPatch {
                tone_map: Some(ToneMapOperator::HardClip),
                ..HdrContentPatch::default()
            }),
        )
        .expect("set custom defaults");
    assert_eq!(updated.sdr.contrast, 1.4);
    assert_eq!(updated.hdr.tone_map, ToneMapOperator::HardClip);

    let reset = store
        .update_defaults(
            Some(&SdrToHdrPatch {
                clear_fields: vec![SdrPatchField::Contrast],
                ..SdrToHdrPatch::default()
            }),
            Some(&HdrContentPatch {
                clear_fields: vec![HdrPatchField::ToneMap],
                ..HdrContentPatch::default()
            }),
        )
        .expect("clear custom defaults");
    assert_eq!(
        reset.sdr.contrast,
        kylver_tokens::hdr::SdrToHdrConfig::default().contrast
    );
    assert_eq!(
        reset.hdr.tone_map,
        kylver_tokens::hdr::HdrContentConfig::default().tone_map
    );
}
