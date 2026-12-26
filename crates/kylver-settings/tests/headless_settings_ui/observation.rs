// SPDX-License-Identifier: MIT

use kylver_protocol::automation::NameStatus;
use kylver_settings::SettingsObservation;
use rune::TextEdit;

use super::*;

fn observe_step(obs: &mut SettingsObservation, rt: &mut Panel, surface_id: u32) -> u32 {
    obs.request(rt, surface_id);
    let commit = obs
        .step_frame(rt, 0.016)
        .expect("step observed settings frame")
        .expect("committed frame");
    rt.on_frame_done(commit.slot_idx, commit.frame_seq);
    commit.frame_seq
}

#[test]
fn settings_observation_tracks_revisions_and_clears_on_revoke_or_protection() {
    let (_host, mut rt) = open_page(SettingsPage::System);
    let mut obs = SettingsObservation::new();
    let seq1 = observe_step(&mut obs, &mut rt, 11);
    let tree1 = obs.panel_tree(&rt, 11, seq1).expect("first tree");
    tree1.validate_tree().expect("valid panel tree");
    assert_eq!(tree1.wl_surface_id, 11);
    assert_eq!(tree1.frame_seq, seq1);
    assert_eq!(
        tree1.size_logical,
        [SETTINGS_WIDTH as u32, SETTINGS_HEIGHT as u32]
    );
    assert_eq!(tree1.scale_120, 120);
    let rev1 = tree1.semantic_revision;
    assert!(obs.panel_tree(&rt, 12, seq1).is_none());

    // Wait for the initial rail reveal so subsequent unchanged frames share a revision.
    let seq_settled = observe_step(&mut obs, &mut rt, 11);
    let settled_rev = obs
        .panel_tree(&rt, 11, seq_settled)
        .expect("settled tree")
        .semantic_revision;
    let seq2 = observe_step(&mut obs, &mut rt, 11);
    let tree2 = obs.panel_tree(&rt, 11, seq2).expect("unchanged tree");
    assert_eq!(tree2.semantic_revision, settled_rev);

    // Content change advances semantic_revision.
    let _ = rt.update_state(|state, _| {
        state.page = SettingsPage::Audio;
        true
    });
    let seq3 = observe_step(&mut obs, &mut rt, 11);
    let tree3 = obs.panel_tree(&rt, 11, seq3).expect("changed tree");
    tree3.validate_tree().expect("valid changed tree");
    assert!(tree3.semantic_revision > rev1);

    // Revocation clears immediately and stays cleared until next request.
    obs.revoke();
    assert!(obs.panel_tree(&rt, 11, seq3).is_none());
    obs.allow();
    assert!(obs.panel_tree(&rt, 11, seq3).is_none());

    // Protection clears immediately even on idle frames.
    let seq4 = observe_step(&mut obs, &mut rt, 11);
    assert!(obs.panel_tree(&rt, 11, seq4).is_some());
    obs.set_protected(true);
    assert!(obs.panel_tree(&rt, 11, seq4).is_none());
    obs.request(&mut rt, 11);
    let seq5 = obs
        .step_frame(&mut rt, 0.016)
        .expect("step protected")
        .map(|meta| {
            rt.on_frame_done(meta.slot_idx, meta.frame_seq);
            meta.frame_seq
        })
        .unwrap_or(seq4);
    obs.set_protected(false);
    assert!(obs.panel_tree(&rt, 11, seq5).is_none());
}

#[test]
fn settings_observation_redacts_wifi_password_input_and_leaks_zero_secret_text() {
    let (_host, mut rt) = open_page(SettingsPage::Network);
    let _ = rt.update_state(|state, _| {
        state.network_set_wifi(true);
        state.open_wifi_passphrase("Studio-Guest");
        state.draft_edits.insert(
            "wifi-passphrase-Studio-Guest".to_owned(),
            TextEdit::new("super-secret-wifi-password-99").secure(),
        );
        true
    });
    let mut obs = SettingsObservation::new();
    let seq = observe_step(&mut obs, &mut rt, 17);
    let tree = obs.panel_tree(&rt, 17, seq).expect("network tree");
    tree.validate_tree().expect("valid network tree");
    let json = serde_json::to_string(tree).expect("serialize");
    assert!(
        !json.contains("super-secret-wifi-password-99"),
        "password leaked in panel tree: {json}"
    );
    assert!(
        tree.nodes.iter().any(|n| n.role == "passwordinput"
            && n.name.is_none()
            && n.name_status == NameStatus::Redacted
            && n.actions.is_empty()),
        "expected redacted passwordinput node"
    );
}
