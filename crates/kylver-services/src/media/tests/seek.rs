// SPDX-License-Identifier: MIT

use super::*;
use crate::{ServiceSlice, SliceRevisions};
use std::sync::atomic::{AtomicUsize, Ordering};

fn register_spotify_owner(svc: &MediaService) {
    let mut guard = svc
        .inner
        .state
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.bus_owners.insert(
        "org.mpris.MediaPlayer2.spotify".to_owned(),
        ":1.77".to_owned(),
    );
}

fn observe_media(svc: &MediaService) -> (Arc<Mutex<SliceRevisions>>, Arc<AtomicUsize>) {
    let revisions = Arc::new(Mutex::new(SliceRevisions::initial()));
    let calls = Arc::new(AtomicUsize::new(0));
    {
        let revisions_cb = Arc::clone(&revisions);
        let calls_cb = Arc::clone(&calls);
        *svc.inner
            .on_change
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::new(move |_snap| {
            calls_cb.fetch_add(1, Ordering::SeqCst);
            revisions_cb
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .bump(ServiceSlice::Media);
        }));
    }

    (revisions, calls)
}

fn assert_revision(revisions: &Mutex<SliceRevisions>, expected: u64) {
    assert_eq!(
        revisions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(ServiceSlice::Media),
        expected
    );
}

#[test]
fn seeked_signal_clamps_position_updates_timestamp_and_bumps_media_revision() {
    let svc = MediaService::offline();
    let mut player = mk_player(
        "org.mpris.MediaPlayer2.spotify",
        "Spotify",
        PlaybackStatus::Playing,
        "Seekable Track",
    );
    player.length_us = Some(180_000_000);
    player.position_us = Some(10_000_000);
    player.position_updated_at_ms = Some(1_700_000_000_000);
    player.can_seek = true;
    svc.set_players(vec![player], true);

    register_spotify_owner(&svc);
    let (revisions, calls) = observe_media(&svc);
    // Normal seek within track duration.
    let snap1 = svc
        .apply_seeked_signal(":1.77", 45_000_000, 1_700_000_001_000)
        .expect("seeked should update snapshot");
    let active1 = snap1.active.expect("active player");
    assert_position(&active1, 45_000_000, Some(1_700_000_001_000));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_revision(&revisions, 2);

    // Negative position clamps to 0.
    let snap2 = svc
        .apply_seeked_signal(":1.77", -25_000_000, 1_700_000_002_000)
        .expect("negative seeked should clamp to 0");
    let active2 = snap2.active.expect("active player");
    assert_position(&active2, 0, Some(1_700_000_002_000));
    assert_revision(&revisions, 3);

    // Position beyond length_us clamps to length_us.
    let snap3 = svc
        .apply_seeked_signal(":1.77", 500_000_000, 1_700_000_003_000)
        .expect("overshoot seeked should clamp to length_us");
    let active3 = snap3.active.expect("active player");
    assert_position(&active3, 180_000_000, Some(1_700_000_003_000));
    assert_revision(&revisions, 4);

    // Unknown sender is ignored without bumping revision.
    assert!(
        svc.apply_seeked_signal(":1.999", 10_000_000, 1_700_000_004_000)
            .is_none()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert_revision(&revisions, 4);

    // Player with unknown length_us clamps negative to 0 and keeps positive values unclamped.
    let mut live_stream = mk_player(
        "org.mpris.MediaPlayer2.mpv",
        "mpv",
        PlaybackStatus::Playing,
        "Live Stream",
    );
    live_stream.length_us = None;
    svc.set_players(vec![live_stream], true);
    let snap_live = svc
        .apply_seeked_signal("org.mpris.MediaPlayer2.mpv", 999_000_000, 1_700_000_005_000)
        .expect("live stream seeked");
    assert_eq!(
        snap_live.active.expect("active").position_us,
        Some(999_000_000)
    );
}

#[test]
fn set_position_clamping_and_fallback_seek_offset_math() {
    for (position, expected) in [
        (-1, 0),
        (i64::MIN, 0),
        (0, 0),
        (42_000_000, 42_000_000),
        (250_000_000, 100_000_000),
    ] {
        assert_eq!(clamp_position_us(position, Some(100_000_000)), expected);
    }
    // Clamping without length
    assert_eq!(clamp_position_us(-50, None), 0);
    assert_eq!(clamp_position_us(500_000_000, None), 500_000_000);

    // Fallback relative Seek(clamped_target - current) offset computation
    for (target, current, expected) in [
        (60_000_000, Some(15_000_000), 45_000_000),
        (15_000_000, Some(60_000_000), -45_000_000),
        (30_000_000, Some(30_000_000), 0),
        (30_000_000, None, 30_000_000),
        (u64::MAX, Some(0), i64::MAX),
        (0, Some(u64::MAX), i64::MIN),
    ] {
        assert_eq!(compute_seek_offset_us(target, current), expected);
    }

    // Relative seek estimation and clamping
    for (base, offset, expected) in [
        (30_000_000, 15_000_000, 45_000_000),
        (90_000_000, 30_000_000, 100_000_000),
        (10_000_000, -30_000_000, 0),
        (10_000_000, i64::MIN, 0),
    ] {
        assert_eq!(
            apply_relative_seek_us(Some(base), offset, Some(100_000_000)),
            expected
        );
    }
    assert_eq!(apply_relative_seek_us(None, 25_000_000, None), 25_000_000);
    assert_eq!(apply_relative_seek_us(None, -25_000_000, None), 0);
}

#[tokio::test]
async fn offline_seek_set_position_and_refresh_position_avoid_dbus_io() {
    let svc = MediaService::offline();

    // No active player
    assert!(matches!(
        svc.set_position(10_000_000).await,
        Err(ServiceError::Dbus(_))
    ));
    assert!(matches!(
        svc.seek(5_000_000).await,
        Err(ServiceError::Dbus(_))
    ));
    assert_eq!(
        svc.refresh_position()
            .await
            .expect("offline refresh with no player"),
        None
    );

    // Active player with can_seek == false
    let mut non_seekable = mk_player(
        "org.mpris.MediaPlayer2.radio",
        "Radio",
        PlaybackStatus::Playing,
        "Live Radio",
    );
    non_seekable.can_seek = false;
    non_seekable.position_us = Some(12_000_000);
    svc.set_players(vec![non_seekable], true);

    assert!(matches!(
        svc.set_position(30_000_000).await,
        Err(ServiceError::InvalidArgs(_))
    ));
    assert!(matches!(
        svc.seek(5_000_000).await,
        Err(ServiceError::InvalidArgs(_))
    ));
    assert_eq!(
        svc.refresh_position()
            .await
            .expect("offline refresh returns cached position"),
        Some(12_000_000)
    );

    // Active player with can_seek == true while offline
    let mut seekable = mk_player(
        "org.mpris.MediaPlayer2.spotify",
        "Spotify",
        PlaybackStatus::Playing,
        "Seekable Song",
    );
    seekable.can_seek = true;
    seekable.track_id = Some("/org/mpris/MediaPlayer2/Track/1".to_owned());
    seekable.length_us = Some(180_000_000);
    seekable.position_us = Some(25_000_000);
    svc.set_players(vec![seekable], true);

    assert!(matches!(
        svc.set_position(40_000_000).await,
        Err(ServiceError::Dbus(_))
    ));
    assert!(matches!(
        svc.seek(-5_000_000).await,
        Err(ServiceError::Dbus(_))
    ));
    assert_eq!(
        svc.refresh_position()
            .await
            .expect("offline refresh returns cached position without D-Bus"),
        Some(25_000_000)
    );
}

#[test]
fn elapsed_position_depends_on_playback_status() {
    for (status, expected) in [
        (PlaybackStatus::Playing, 40_000_000),
        (PlaybackStatus::Paused, 30_000_000),
        (PlaybackStatus::Stopped, 30_000_000),
    ] {
        assert_eq!(
            estimate_current_position_us(
                Some(30_000_000),
                Some(1_000_000),
                status,
                Some(180_000_000),
                1_010_000
            ),
            Some(expected)
        );
    }
    // Playing past track length clamps to length_us.
    assert_eq!(
        estimate_current_position_us(
            Some(170_000_000),
            Some(1_000_000),
            PlaybackStatus::Playing,
            Some(180_000_000),
            1_030_000,
        ),
        Some(180_000_000)
    );
}

fn finish_five_second_seek(
    svc: &MediaService,
    player: &MprisPlayer,
    authoritative_pos: Option<u64>,
    now_ms: u64,
) {
    svc.finalize_seek_position(
        player,
        SeekResult {
            offset_us: 5_000_000,
            authoritative_pos,
            now_ms,
        },
    );
}

#[test]
fn finalize_seek_position_interpolates_playing_vs_paused_and_preserves_concurrent_seeked() {
    let svc = MediaService::offline();
    let mut playing = mk_player(
        "org.mpris.MediaPlayer2.spotify",
        "Spotify",
        PlaybackStatus::Playing,
        "Playing Track",
    );
    playing.can_seek = true;
    playing.length_us = Some(180_000_000);
    playing.position_us = Some(30_000_000);
    playing.position_updated_at_ms = Some(1_000_000);
    svc.set_players(vec![playing.clone()], true);

    // Fallback while Playing advances by 10s elapsed (30s -> 40s) before adding +5s -> 45s.
    finish_five_second_seek(&svc, &playing, None, 1_010_000);
    let after_playing = svc.snapshot().active.expect("active playing");
    assert_eq!(after_playing.position_us, Some(45_000_000));
    assert_eq!(after_playing.position_updated_at_ms, Some(1_010_000));

    // Fallback while Paused does NOT advance elapsed time (30s + 5s -> 35s).
    let mut paused = playing.clone();
    paused.playback_status = PlaybackStatus::Paused;
    svc.set_players(vec![paused.clone()], true);
    finish_five_second_seek(&svc, &paused, None, 1_010_000);
    let after_paused = svc.snapshot().active.expect("active paused");
    assert_eq!(after_paused.position_us, Some(35_000_000));
    assert_eq!(after_paused.position_updated_at_ms, Some(1_010_000));

    // 2. A concurrent Seeked signal landing during Seek MUST NOT be overwritten by fallback.
    svc.set_players(vec![playing.clone()], true);
    register_spotify_owner(&svc);
    let notify_count = Arc::new(AtomicUsize::new(0));
    {
        let notify_cb = Arc::clone(&notify_count);
        *svc.inner
            .on_change
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::new(move |_snap| {
            notify_cb.fetch_add(1, Ordering::SeqCst);
        }));
    }

    // Simulate Seeked arriving while Seek RPC is in flight.
    svc.apply_seeked_signal(":1.77", 92_500_000, 1_010_050)
        .expect("concurrent seeked applied");
    assert_eq!(notify_count.load(Ordering::SeqCst), 1);

    // Now Seek finishes without authoritative Position: must preserve 92_500_000 @ 1_010_050!
    finish_five_second_seek(&svc, &playing, None, 1_010_100);
    let preserved = svc
        .snapshot()
        .active
        .expect("active after concurrent seeked");
    assert_eq!(preserved.position_us, Some(92_500_000));
    assert_eq!(preserved.position_updated_at_ms, Some(1_010_050));
    assert_eq!(notify_count.load(Ordering::SeqCst), 1);

    // 3. When authoritative post-seek Position succeeds, it IS applied (clamped to length_us).
    finish_five_second_seek(&svc, &playing, Some(250_000_000), 1_010_200);
    let authoritative = svc.snapshot().active.expect("active after authoritative");
    assert_eq!(authoritative.position_us, Some(180_000_000));
    assert_eq!(authoritative.position_updated_at_ms, Some(1_010_200));
    assert_eq!(notify_count.load(Ordering::SeqCst), 2);
}

#[test]
fn seeked_signal_updates_multiple_players_for_same_unique_sender_with_per_player_clamping() {
    let svc = MediaService::offline();
    let mut alpha = mk_player(
        "org.mpris.MediaPlayer2.alpha",
        "Alpha",
        PlaybackStatus::Playing,
        "Short Clip",
    );
    alpha.length_us = Some(60_000_000);
    alpha.position_us = Some(5_000_000);

    let mut beta = mk_player(
        "org.mpris.MediaPlayer2.beta",
        "Beta",
        PlaybackStatus::Paused,
        "Long Podcast",
    );
    beta.length_us = Some(240_000_000);
    beta.position_us = Some(10_000_000);

    let mut unrelated = mk_player(
        "org.mpris.MediaPlayer2.gamma",
        "Gamma",
        PlaybackStatus::Paused,
        "Other Player",
    );
    unrelated.length_us = Some(300_000_000);
    unrelated.position_us = Some(20_000_000);

    svc.set_players(vec![alpha, beta, unrelated], true);
    {
        let mut guard = svc
            .inner
            .state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.bus_owners.insert(
            "org.mpris.MediaPlayer2.alpha".to_owned(),
            ":1.77".to_owned(),
        );
        guard
            .bus_owners
            .insert("org.mpris.MediaPlayer2.beta".to_owned(), ":1.77".to_owned());
        guard.bus_owners.insert(
            "org.mpris.MediaPlayer2.gamma".to_owned(),
            ":1.88".to_owned(),
        );
    }

    let snap = svc
        .apply_seeked_signal(":1.77", 150_000_000, 1_700_000_010_000)
        .expect("shared sender seeked updates both owned players");
    let find = |key: &str| {
        snap.players
            .iter()
            .find(|p| p.key == key)
            .expect("player present")
    };

    // Alpha is clamped to its 60s length; Beta accepts full 150s; Gamma is untouched.
    assert_position(find("alpha"), 60_000_000, Some(1_700_000_010_000));
    assert_position(find("beta"), 150_000_000, Some(1_700_000_010_000));
    assert_position(find("gamma"), 20_000_000, None);
}
