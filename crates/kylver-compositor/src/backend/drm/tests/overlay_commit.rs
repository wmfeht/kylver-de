// SPDX-License-Identifier: MIT

use kylver_core::Size;
use kylver_gpu::{DirectScanoutFallbackReason, GpuError, OverlayBlockerKind, PanelId};
use kylver_protocol::{
    shm_ring::FrameCommitMeta,
    wayland::client::kylver_shell_manager_v1::{
        PanelLayer as ClientLayer, PanelRole as ClientRole,
    },
};
use smithay::reexports::wayland_server::Display;

use super::wayland_harness::ConnectedTestClient;
use super::{finalize_overlay_commit_ingest, record_overlay_commit_outcome};
use crate::{shell_protocol::CommitFreshness, state::KylverState};

struct TestOverlayEnv {
    _display: Display<KylverState>,
    state: KylverState,
    _client: ConnectedTestClient,
    panel_id: PanelId,
}

fn setup_overlay_panel_env() -> TestOverlayEnv {
    let mut display: Display<KylverState> = Display::new().expect("create Display");
    let mut state = KylverState::new(
        display.handle(),
        "kylver-drm-overlay-freshness-test".to_owned(),
        Size::new(1920, 1080),
        false,
        None,
        None,
        None,
    )
    .expect("create KylverState");
    let mut client = ConnectedTestClient::connect_trusted_shell(&mut display, &mut state);
    let compositor = client.state.compositor.clone().expect("wl_compositor");
    let manager = client
        .state
        .shell_manager
        .clone()
        .expect("kylver_shell_manager_v1");

    let surf = compositor.create_surface(&client.qh, ());
    let panel = manager.create_panel(
        &surf,
        None,
        ClientRole::Panel,
        ClientLayer::Top,
        "luau-panel".to_owned(),
        &client.qh,
        (),
    );
    panel.set_geometry(100, 38, 320, 260);
    panel.set_visible(1);
    surf.commit();
    client.pump(&mut display, &mut state);
    let panel_id = state.shell.panels().next().expect("mounted panel").id;
    TestOverlayEnv {
        _display: display,
        state,
        _client: client,
        panel_id,
    }
}

fn test_commit(frame_seq: u32) -> FrameCommitMeta {
    FrameCommitMeta {
        frame_seq,
        ..FrameCommitMeta::default()
    }
}

fn arm_pending(state: &mut KylverState, panel_id: PanelId, frame_seq: u32, visible: bool) {
    let rec = state.shell.panel_mut(panel_id).expect("panel");
    rec.visible = visible;
    rec.pending_commit = Some(test_commit(frame_seq));
    rec.freshness = CommitFreshness::PendingFresh;
}

fn snapshot_panel_state(
    state: &KylverState,
    panel_id: PanelId,
) -> (Option<FrameCommitMeta>, Option<u32>, CommitFreshness, u64) {
    let rec = state.shell.panel(panel_id).expect("panel");
    (
        rec.pending_commit,
        rec.last_frame_seq,
        rec.freshness,
        state.structural_revision,
    )
}

#[test]
fn overlay_ingest_err_keeps_pending_commit_and_freshness_for_composited_fallback() {
    let mut env = setup_overlay_panel_env();
    arm_pending(&mut env.state, env.panel_id, 10, true);
    let rev_before = env.state.structural_revision;

    let res = finalize_overlay_commit_ingest(
        &mut env.state,
        env.panel_id,
        10,
        Err(GpuError::RendererInit("transient".to_owned())),
    );
    assert_eq!(
        res,
        Err(DirectScanoutFallbackReason::ObstructedByOverlay(
            OverlayBlockerKind::HudOrOsd
        ))
    );
    assert_eq!(
        snapshot_panel_state(&env.state, env.panel_id),
        (
            Some(test_commit(10)),
            None,
            CommitFreshness::PendingFresh,
            rev_before,
        )
    );
}

#[test]
fn overlay_commit_outcome_transitions_freshness_and_structural_revision() {
    let mut env = setup_overlay_panel_env();
    let rev_before = env.state.structural_revision;

    arm_pending(&mut env.state, env.panel_id, 11, true);
    record_overlay_commit_outcome(&mut env.state, env.panel_id, 11, false);
    assert_eq!(
        snapshot_panel_state(&env.state, env.panel_id),
        (None, Some(11), CommitFreshness::AwaitingNew, rev_before)
    );

    arm_pending(&mut env.state, env.panel_id, 12, true);
    record_overlay_commit_outcome(&mut env.state, env.panel_id, 12, true);
    assert_eq!(
        snapshot_panel_state(&env.state, env.panel_id),
        (None, Some(12), CommitFreshness::Fresh, rev_before + 1)
    );

    arm_pending(&mut env.state, env.panel_id, 13, false);
    record_overlay_commit_outcome(&mut env.state, env.panel_id, 13, true);
    assert_eq!(
        snapshot_panel_state(&env.state, env.panel_id),
        (None, Some(13), CommitFreshness::Fresh, rev_before + 1)
    );
}
