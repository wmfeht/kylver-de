// SPDX-License-Identifier: MIT

use std::path::Path;

use image::{ImageBuffer, Rgba};
use kylver_tokens::WallpaperFit;
use tempfile::TempDir;

use super::images::MAX_WALLPAPER_CACHE_ENTRIES;
use super::raster::render_shm_fallback_xrgb8888;
use super::recovery::{
    RuneRecoveryAction, RuneRecoveryTrigger, next_rune_ack_remaining, plan_rune_recovery_action,
};
use super::*;

fn assert_inactive(sm: &LockStateMachine) {
    assert!(!sm.is_locked());
    assert!(!sm.is_secure());
}

fn assert_request_pending(sm: &LockStateMachine) {
    assert_eq!(sm.phase(), &LockPhase::Requesting);
    assert!(sm.is_locked());
    assert!(!sm.is_secure());
}

fn assert_secure_snapshot(snap: &LockStatusSnapshot) {
    assert!(snap.locked);
    assert!(snap.secure);
    assert!(snap.session_locked);
}

#[test]
fn lock_state_machine_enforces_strict_is_secure_invariant() {
    let mut sm = LockStateMachine::new(true);
    assert_inactive(&sm);
    assert_eq!(sm.is_locked_reply(), "false");

    sm.on_output_added(1, "eDP-1".to_owned(), 1920, 1080);
    sm.on_output_added(2, "DP-1".to_owned(), 2560, 1440);

    assert_eq!(sm.request_lock(), LockRequestReply::Started);
    assert_request_pending(&sm);
    assert_eq!(sm.request_lock(), LockRequestReply::AlreadyLocked);

    // Compositor confirms lock, but neither output has committed yet.
    sm.on_compositor_locked();
    assert_eq!(sm.phase(), &LockPhase::LockedPendingSurfaces);
    assert!(!sm.is_secure());

    // Only output 1 committed -> still NOT secure!
    sm.on_surface_committed(1);
    assert_eq!(sm.phase(), &LockPhase::LockedPendingSurfaces);
    assert!(!sm.is_secure());

    // Output 2 commits -> NOW secure!
    sm.on_surface_committed(2);
    assert_eq!(sm.phase(), &LockPhase::LockedSecure);
    assert!(sm.is_secure());

    // Hotplugging a 3rd output while locked drops secure until it commits.
    sm.on_output_added(3, "HDMI-A-1".to_owned(), 1920, 1080);
    assert_eq!(sm.phase(), &LockPhase::LockedPendingSurfaces);
    assert!(!sm.is_secure());

    // Removing the uncommitted 3rd output restores secure immediately.
    sm.on_output_removed(3);
    assert_eq!(sm.phase(), &LockPhase::LockedSecure);
    assert!(sm.is_secure());

    // Status snapshot JSON round-trip.
    let snap = sm.status_snapshot();
    assert_secure_snapshot(&snap);
    assert!(snap.password_pam);
    assert_eq!(snap.surfaces.len(), 2);
    let parsed: LockStatusSnapshot =
        serde_json::from_str(&sm.status_json()).expect("valid lock status json");
    assert_eq!(parsed, snap);
}

#[test]
fn lock_state_machine_rejects_missing_pam_and_finished_before_locked() {
    let mut no_pam = LockStateMachine::new(false);
    assert_eq!(no_pam.request_lock(), LockRequestReply::MissingPam);
    assert_eq!(LockRequestReply::MissingPam.as_ipc_str(), "missing-pam");
    assert!(!no_pam.is_locked());

    let mut sm = LockStateMachine::new(true);
    sm.on_output_added(1, "eDP-1".to_owned(), 1920, 1080);
    assert_eq!(sm.request_lock(), LockRequestReply::Started);
    sm.on_compositor_finished();
    assert!(matches!(sm.phase(), LockPhase::Error(_)));
    assert_inactive(&sm);
    assert!(sm.error_message().is_some());
}

fn check_empty_input(sm: &mut LockStateMachine) {
    for ch in ['\0', '\n', '\x1b'] {
        assert!(!sm.on_char(ch));
    }
    assert_eq!(sm.password_char_count(), 0);
    assert!(sm.on_submit().is_none());
}

fn type_password(sm: &mut LockStateMachine, text: &str) {
    for ch in text.chars() {
        assert!(sm.on_char(ch));
    }
}

fn check_utf8_editing(sm: &mut LockStateMachine) {
    type_password(sm, "päs");
    assert_eq!(sm.password_char_count(), 3);
    assert!(sm.on_backspace());
    assert_eq!(sm.password_char_count(), 2);
    check_clear(sm);
}

fn check_clear(sm: &mut LockStateMachine) {
    assert!(sm.on_clear());
    assert_eq!(sm.password_char_count(), 0);
    assert!(!sm.on_clear());
}

fn check_caps_lock(sm: &mut LockStateMachine) {
    assert!(sm.on_caps_lock_changed(true));
    assert!(!sm.on_caps_lock_changed(true));
    assert!(sm.caps_lock());
}

fn check_password_limit(sm: &mut LockStateMachine) {
    for _ in 0..MAX_PASSWORD_CHARS {
        assert!(sm.on_char('x'));
    }
    assert!(!sm.on_char('y'));
    assert_eq!(sm.password_char_count(), MAX_PASSWORD_CHARS);
    assert!(sm.on_clear());
}

fn check_verifying_rejects_input(sm: &mut LockStateMachine) {
    assert!(sm.is_authenticating());
    assert!(!sm.on_char('z'));
    assert!(sm.on_submit().is_none());
}

fn check_wrong_password(sm: &mut LockStateMachine) {
    assert_eq!(
        sm.on_pam_result(PamAuthResult::Denied {
            message: "Wrong password".to_owned(),
        }),
        LockAuthOutcome::Failed
    );
    assert_denied(sm);
}

fn assert_denied(sm: &LockStateMachine) {
    assert_eq!(sm.failed_attempts(), 1);
    assert_eq!(sm.error_message(), Some("Wrong password"));
    assert!(sm.is_secure());
}

fn check_retry_clears_failure(sm: &mut LockStateMachine) {
    assert!(sm.on_char('o'));
    assert_eq!(sm.phase(), &LockPhase::LockedSecure);
    assert!(sm.error_message().is_none());
}

#[test]
fn lock_state_machine_handles_password_input_caps_and_pam_flow() {
    let mut sm = LockStateMachine::new(true);
    sm.on_output_added(1, "eDP-1".to_owned(), 1920, 1080);
    assert_eq!(sm.request_lock(), LockRequestReply::Started);
    // Input ignored before compositor Locked.
    assert!(!sm.on_char('a'));
    assert!(sm.on_submit().is_none());

    sm.on_compositor_locked();
    sm.on_surface_committed(1);
    assert!(sm.is_secure());
    check_empty_input(&mut sm);
    check_utf8_editing(&mut sm);
    check_caps_lock(&mut sm);
    check_password_limit(&mut sm);

    type_password(&mut sm, "wr");
    let secret = sm.on_submit().expect("submit secret");
    assert_eq!(secret.as_bytes(), b"wr");
    assert_eq!(sm.password_char_count(), 0);
    check_verifying_rejects_input(&mut sm);
    check_wrong_password(&mut sm);
    check_retry_clears_failure(&mut sm);
    assert!(sm.on_char('k'));

    // Right password unlocks cleanly.
    let secret2 = sm.on_submit().expect("second submit");
    assert_eq!(secret2.as_bytes(), b"ok");
    assert_eq!(
        sm.on_pam_result(PamAuthResult::Authenticated),
        LockAuthOutcome::Unlock
    );
    assert_eq!(sm.phase(), &LockPhase::Unlocked);
    assert_inactive(&sm);
    assert_eq!(sm.failed_attempts(), 0);
}

#[test]
fn lock_state_machine_focus_switching_and_wake() {
    let mut sm = LockStateMachine::new(true);
    assert!(!sm.on_wake());
    assert_eq!(sm.wake_reply(), "unlocked");

    sm.on_output_added(10, "eDP-1".to_owned(), 1920, 1080);
    sm.on_output_added(20, "DP-1".to_owned(), 2560, 1440);
    assert_eq!(sm.primary_output_id(), Some(10));
    check_focus_switch(&mut sm, 20);
    assert!(!sm.on_output_focused(999));

    check_locked_wake(&mut sm);
}

fn check_focus_switch(sm: &mut LockStateMachine, id: u32) {
    assert!(sm.on_output_focused(id));
    assert!(!sm.on_output_focused(id));
    assert_eq!(sm.primary_output_id(), Some(id));
}

fn check_locked_wake(sm: &mut LockStateMachine) {
    assert_eq!(sm.request_lock(), LockRequestReply::Started);
    assert_eq!(sm.wake_reply(), "ok");
    assert_eq!(sm.wake_count(), 1);
}

#[test]
fn shake_animation_decays_and_completes_at_320ms() {
    let start = Instant::now();
    let mut shake = LockShakeAnimation::new();
    assert_shake_idle(&shake, start);

    shake.trigger(start);
    assert!(shake.is_active(start));
    let mid = shake.offset_at(start + Duration::from_millis(35));
    assert!(mid.abs() > 1.0, "expected non-zero shake offset, got {mid}");

    let end = start + SHAKE_ANIMATION_DURATION;
    assert_shake_idle(&shake, end);
    assert!(shake.finish_if_elapsed(end));
    assert!(!shake.finish_if_elapsed(end));
}

fn assert_shake_idle(shake: &LockShakeAnimation, at: Instant) {
    assert!(!shake.is_active(at));
    assert_eq!(shake.offset_at(at), 0.0);
}

fn assert_arms(confirm: &mut PowerConfirmState, action: LockPowerAction, at: Instant) {
    assert_eq!(confirm.tap(action, at), PowerTapOutcome::Armed(action));
}

#[test]
fn power_confirm_state_enforces_4s_double_tap_for_reboot_and_shutdown() {
    let t0 = Instant::now();
    let mut confirm = PowerConfirmState::new();

    // Suspend executes immediately without confirmation.
    assert_eq!(
        confirm.tap(LockPowerAction::Suspend, t0),
        PowerTapOutcome::Execute(LockPowerAction::Suspend)
    );
    assert_eq!(confirm.armed_action(t0), None);

    // Reboot requires 2nd tap within 4 s.
    assert_arms(&mut confirm, LockPowerAction::Reboot, t0);
    assert_eq!(
        confirm.armed_action(t0 + Duration::from_secs(2)),
        Some(LockPowerAction::Reboot)
    );

    // Tapping Shutdown while Reboot is armed switches confirmation to Shutdown.
    let t1 = t0 + Duration::from_secs(1);
    assert_arms(&mut confirm, LockPowerAction::Shutdown, t1);

    // Second tap on Shutdown within 4 s executes!
    let t2 = t1 + Duration::from_secs(3);
    assert_eq!(
        confirm.tap(LockPowerAction::Shutdown, t2),
        PowerTapOutcome::Execute(LockPowerAction::Shutdown)
    );
    assert_eq!(confirm.armed_action(t2), None);

    // Expired confirmation (> 4 s) re-arms instead of executing.
    assert_arms(&mut confirm, LockPowerAction::Reboot, t2);
    let t_expired = t2 + POWER_CONFIRM_WINDOW + Duration::from_millis(50);
    assert_eq!(confirm.armed_action(t_expired), None);
    assert_arms(&mut confirm, LockPowerAction::Reboot, t_expired);
}

#[test]
fn wallpaper_backdrop_guards_video_missing_oversized_and_caches_lru() {
    assert!(!WallpaperBackdrop::empty().is_loaded());
    for video in ["/wallpapers/loop.mp4", "/wallpapers/loop.WEBM"] {
        assert!(is_video_extension(Path::new(video)));
    }
    assert!(!is_video_extension(Path::new("/wallpapers/still.png")));

    let tmp = TempDir::new().expect("tempdir");

    // Video files are rejected before decoding.
    let video_path = tmp.path().join("bg.mp4");
    std::fs::write(&video_path, b"not a still image").expect("write fake video");
    assert!(!WallpaperBackdrop::from_path(Some(video_path)).is_loaded());

    // Missing files degrade gracefully.
    assert!(!WallpaperBackdrop::from_path(Some(tmp.path().join("nope.png"))).is_loaded());

    // Valid PNG loads, blurs, and caches with bounded LRU size.
    let png_path = tmp.path().join("bg.png");
    let img = ImageBuffer::from_fn(64, 48, |x, y| {
        Rgba([(x * 4) as u8, (y * 5) as u8, 128, 255])
    });
    img.save(&png_path).expect("save test png");

    let mut backdrop = WallpaperBackdrop::from_path(Some(png_path));
    assert!(backdrop.is_loaded());

    // Reject invalid target dimensions.
    assert!(backdrop.get_or_prepare(0, 100).is_none());
    assert!(
        backdrop
            .get_or_prepare(MAX_TARGET_RENDER_DIM + 1, 100)
            .is_none()
    );

    // Prepare > MAX_WALLPAPER_CACHE_ENTRIES unique resolutions and verify LRU cap.
    for i in 0..(MAX_WALLPAPER_CACHE_ENTRIES + 3) {
        let w = 120 + (i as u32) * 8;
        let h = 90 + (i as u32) * 6;
        let buf = backdrop.get_or_prepare(w, h).expect("prepared wallpaper");
        assert!(buf.width > 0 && buf.width <= MAX_BLURRED_WALLPAPER_WIDTH);
        assert!(buf.height > 0 && buf.height <= MAX_BLURRED_WALLPAPER_HEIGHT);
        assert_eq!(buf.rgba.len(), (buf.width * buf.height * 4) as usize);
    }
    assert_eq!(
        backdrop.cached_resolution_count(),
        MAX_WALLPAPER_CACHE_ENTRIES
    );
}

#[test]
fn wallpaper_backdrop_keeps_4k_and_ultrawide_blurred_images_compact_for_rune() {
    let tmp = TempDir::new().expect("tempdir");
    let png_path = tmp.path().join("4k-wall.png");
    let img = ImageBuffer::from_fn(640, 360, |x, y| {
        Rgba([((x * 255) / 640) as u8, ((y * 255) / 360) as u8, 160, 255])
    });
    img.save(&png_path).expect("save test wallpaper png");

    let mut backdrop = WallpaperBackdrop::from_path(Some(png_path));
    assert!(backdrop.is_loaded());

    // 4K (3840x2160) blurred wallpaper stays <= 480x270 (< 1 MiB) instead of 31.64 MiB.
    let wall_4k = backdrop
        .get_or_prepare(3840, 2160)
        .expect("4K blurred wallpaper");
    assert_eq!((wall_4k.width, wall_4k.height), (480, 270));
    assert!(
        wall_4k.rgba.len() < 1024 * 1024,
        "4K blurred wallpaper must stay < 1 MiB, got {} bytes",
        wall_4k.rgba.len()
    );
    assert_eq!(
        wall_4k.rgba.len(),
        (wall_4k.width * wall_4k.height * 4) as usize
    );

    // Ultrawide (5120x1440) blurred wallpaper preserves 32:9 aspect ratio inside 480x270.
    let wall_uw = backdrop
        .get_or_prepare(5120, 1440)
        .expect("ultrawide blurred wallpaper");
    assert_blur_bounds(&wall_uw);
    assert_eq!((wall_uw.width, wall_uw.height), (480, 135));
    assert!(wall_uw.rgba.len() < 1024 * 1024);

    // Unblurred mode (blur_wallpaper = false) on 4K/ultrawide stays bounded <= 1920x1080.
    let unblurred_4k = backdrop
        .get_or_prepare_for_mode(3840, 2160, false)
        .expect("4K unblurred wallpaper");
    assert_eq!(
        (unblurred_4k.width, unblurred_4k.height),
        (
            MAX_UNBLURRED_WALLPAPER_WIDTH,
            MAX_UNBLURRED_WALLPAPER_HEIGHT
        )
    );
    assert_eq!(
        unblurred_4k.rgba.len(),
        (unblurred_4k.width * unblurred_4k.height * 4) as usize
    );

    // wl_shm CPU fallback scales compact blurred wallpaper cleanly to full target output size.
    let shm_pixels = render_shm_fallback_xrgb8888(
        (640, 360),
        Some(wall_4k.as_ref()),
        &SemanticTokens::dark_default(),
        None,
    );
    assert_eq!(shm_pixels.len(), 640 * 360 * 4);
    assert!(
        shm_pixels.as_chunks::<4>().0.iter().all(|px| px[3] == 0xFF),
        "wl_shm Xrgb8888 alpha channel must be opaque"
    );
    // Verify wallpaper was actually composited (bright blue channel > dark gradient fallback).
    let center = &shm_pixels[((180 * 640 + 320) * 4)..((180 * 640 + 320) * 4 + 4)];
    assert!(
        center[0] > 40,
        "expected upscaled blurred wallpaper blue tint in wl_shm fallback, got {center:?}"
    );
}

fn assert_blur_bounds(wall: &RgbaImageBuffer) {
    assert!(wall.width <= MAX_BLURRED_WALLPAPER_WIDTH);
    assert!(wall.height <= MAX_BLURRED_WALLPAPER_HEIGHT);
}

#[test]
fn user_initials_and_dot_cap_work_as_expected() {
    let cfg = LockRuntimeConfig {
        username: "alice".to_owned(),
        display_name: "Alice Lovelace".to_owned(),
        ..LockRuntimeConfig::default()
    };
    let mut st = LockSurfaceState::new(1, "eDP-1".to_owned(), 1920, 1080, true, &cfg, None);
    assert_eq!(st.user_initials(), "AL");

    st.display_name = "bob".to_owned();
    assert_eq!(st.user_initials(), "BO");

    st.password_dot_count = 100;
    assert_eq!(st.displayed_dot_count(), MAX_DISPLAYED_PASSWORD_DOTS);
}

#[test]
fn configure_dimension_guard_rejects_zero_and_oversized_dimensions() {
    for (width, height) in [
        (0, 0),
        (0, 1080),
        (1920, 0),
        (MAX_TARGET_RENDER_DIM + 1, 1080),
        (1920, MAX_TARGET_RENDER_DIM + 1),
    ] {
        assert!(
            !is_valid_lock_configure_dimensions(width, height),
            "{width}x{height}"
        );
    }
    for (width, height) in [
        (1, 1),
        (1920, 1080),
        (MAX_TARGET_RENDER_DIM, MAX_TARGET_RENDER_DIM),
    ] {
        assert!(
            is_valid_lock_configure_dimensions(width, height),
            "{width}x{height}"
        );
    }
}

#[test]
fn load_bounded_avatar_validates_image_video_and_size_caps() {
    let tmp = TempDir::new().expect("tempdir");

    // Missing file -> None.
    assert!(load_bounded_avatar(&tmp.path().join("missing.png"), 64).is_none());

    // Empty file -> None.
    let empty = tmp.path().join("empty.png");
    std::fs::write(&empty, b"").expect("write empty");
    assert!(load_bounded_avatar(&empty, 64).is_none());

    // Video extension -> skipped before decode.
    let vid = tmp.path().join("face.mp4");
    std::fs::write(&vid, b"fake video bytes").expect("write fake video");
    assert!(load_bounded_avatar(&vid, 64).is_none());

    // Oversized file (> MAX_AVATAR_FILE_BYTES) -> rejected via metadata check before decode.
    let big = tmp.path().join("huge.png");
    let f = File::create(&big).expect("create huge file");
    f.set_len(MAX_AVATAR_FILE_BYTES + 1)
        .expect("extend huge file");
    drop(f);
    assert!(load_bounded_avatar(&big, 64).is_none());

    // Valid rectangular PNG -> center-cropped & resized to square target_px × target_px.
    let png = tmp.path().join("face.png");
    let img = ImageBuffer::from_fn(80, 40, |x, y| {
        Rgba([(x * 3) as u8, (y * 6) as u8, 200, 255])
    });
    img.save(&png).expect("save avatar png");

    // Invalid target sizes rejected.
    assert!(load_bounded_avatar(&png, 0).is_none());
    assert!(load_bounded_avatar(&png, 513).is_none());

    let loaded = load_bounded_avatar(&png, 56).expect("valid avatar loads");
    assert_eq!(loaded.width, 56);
    assert_eq!(loaded.height, 56);
    assert_eq!(loaded.rgba.len(), 56 * 56 * 4);
}

#[test]
fn rune_recovery_planner_progresses_cleanly_and_never_recurses_on_step_error_without_shm() {
    // Builder configures custom frame ack timeout deterministically.
    let custom_timeout = Duration::from_millis(150);
    let locker = NativeSessionLocker::default().with_frame_ack_timeout(custom_timeout);
    assert_eq!(locker.frame_ack_timeout, custom_timeout);

    // Stage 1: wallpaper active -> drop wallpaper and retry compact gradient-only v1 Rune ring.
    assert_eq!(
        plan_rune_recovery_action(true, true, RuneRecoveryTrigger::FrameAckTimeout),
        RuneRecoveryAction::RetryGradientOnlyRune
    );
    assert_eq!(
        plan_rune_recovery_action(true, false, RuneRecoveryTrigger::StepError),
        RuneRecoveryAction::RetryGradientOnlyRune
    );

    // Stage 2: already gradient-only (or no wallpaper) with wl_shm -> switch to wl_shm fallback.
    for trigger in [
        RuneRecoveryTrigger::FrameAckTimeout,
        RuneRecoveryTrigger::StepError,
    ] {
        assert_eq!(
            plan_rune_recovery_action(false, true, trigger),
            RuneRecoveryAction::FallbackToWlShm
        );
    }

    // Stage 3 without wl_shm:
    // - Async FrameAckTimeout retries once via resync.
    // - Synchronous StepError MUST abort without recursing into render_and_commit_surface.
    assert_eq!(
        plan_rune_recovery_action(false, false, RuneRecoveryTrigger::FrameAckTimeout),
        RuneRecoveryAction::ResyncRuneOnce
    );
    assert_eq!(
        plan_rune_recovery_action(false, false, RuneRecoveryTrigger::StepError),
        RuneRecoveryAction::AbortWithoutRecursing
    );
}

#[test]
fn rune_ack_watchdog_ignores_idle_surfaces_and_tracks_earliest_in_flight_deadline() {
    let t0 = Instant::now();
    let timeout = Duration::from_millis(200);
    check_idle_watchdog(t0, timeout);
    check_single_frame_deadline(t0, timeout);

    // Multiple outputs return the shortest remaining deadline.
    let t1 = t0 + Duration::from_millis(80);
    assert_eq!(
        next_rune_ack_remaining(
            [Some(t1), Some(t0)],
            t0 + Duration::from_millis(100),
            timeout
        ),
        Some(Duration::from_millis(100))
    );
}

fn check_idle_watchdog(t0: Instant, timeout: Duration) {
    // Idle surfaces (`in_flight_since == None`) must never arm or fire the ack timeout.
    assert_eq!(next_rune_ack_remaining([None, None], t0, timeout), None);
    assert_eq!(
        next_rune_ack_remaining([None], t0 + Duration::from_secs(60), timeout),
        None
    );
}

fn check_single_frame_deadline(t0: Instant, timeout: Duration) {
    // Single in-flight surface tracks remaining time accurately down to Duration::ZERO.
    assert_eq!(
        next_rune_ack_remaining([Some(t0), None], t0 + Duration::from_millis(50), timeout),
        Some(Duration::from_millis(150))
    );
    assert_eq!(
        next_rune_ack_remaining([Some(t0)], t0 + Duration::from_millis(250), timeout),
        Some(Duration::ZERO)
    );
}

#[test]
fn effective_scale_120_prefers_fractional_scale_and_falls_back_to_output_scale() {
    assert_eq!(effective_scale_120(None, 2), 240);
    assert_eq!(effective_scale_120(None, 0), 120);
    assert_eq!(effective_scale_120(None, -3), 120);
    assert_eq!(effective_scale_120(Some(0), 2), 240);
    assert_eq!(effective_scale_120(Some(180), 2), 180);
    assert_eq!(effective_scale_120(Some(120), 1), 120);
    assert_eq!(effective_scale_120(Some(30), 1), 60);
    assert_eq!(effective_scale_120(Some(2400), 1), 1200);
}

#[test]
fn lock_wallpaper_cache_shares_single_decode_and_crops_span_slices_within_caps() {
    let tmp = TempDir::new().expect("tempdir");
    let wide_path = tmp.path().join("span.png");
    let img = ImageBuffer::from_fn(800, 400, |x, _| {
        if x < 400 {
            Rgba([220u8, 40, 40, 255])
        } else {
            Rgba([30u8, 80, 230, 255])
        }
    });
    img.save(&wide_path).expect("save span.png");

    let mut cfg = LockRuntimeConfig::default();
    let status = serde_json::json!({
        "mode": "span",
        "outputs": [
            {
                "name": "DP-1",
                "path": wide_path.to_string_lossy(),
                "fit": "cover",
                "crop": { "x": 0.0, "y": 0.0, "width": 0.5, "height": 1.0 },
                "bbox": { "width": 3840.0, "height": 1080.0 }
            },
            {
                "name": "DP-2",
                "path": wide_path.to_string_lossy(),
                "fit": "cover",
                "crop": { "x": 0.5, "y": 0.0, "width": 0.5, "height": 1.0 },
                "bbox": { "width": 3840.0, "height": 1080.0 }
            }
        ]
    });
    cfg.apply_wallpaper_status_json(&status);
    assert_eq!(cfg.output_wallpapers.len(), 2);

    let mut cache = LockWallpaperCache::from_output_map(
        cfg.output_wallpapers
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
    );
    let left_blur = cache
        .prepare_for_output("DP-1", 3840, 2160, true)
        .expect("DP-1 blurred slice");
    let right_blur = cache
        .prepare_for_output("DP-2", 3840, 2160, true)
        .expect("DP-2 blurred slice");
    assert_eq!(cache.decoded_source_count(), 1);
    assert_blur_bounds(&left_blur);
    assert_blur_bounds(&right_blur);
    assert!(left_blur.rgba[0] > 180 && left_blur.rgba[2] < 80);
    assert!(right_blur.rgba[2] > 180 && right_blur.rgba[0] < 80);

    let left_unblurred = cache
        .prepare_for_output("DP-1", 3840, 2160, false)
        .expect("DP-1 unblurred slice");
    assert!(left_unblurred.width <= MAX_UNBLURRED_WALLPAPER_WIDTH);
    assert!(left_unblurred.height <= MAX_UNBLURRED_WALLPAPER_HEIGHT);
}

#[test]
fn lock_wallpaper_supports_contain_center_dst_rect_and_non_overlapping_span_returns_none() {
    let tmp = TempDir::new().expect("tempdir");
    let small_path = tmp.path().join("small.png");
    let small = ImageBuffer::from_pixel(200, 100, Rgba([240u8, 20, 20, 255]));
    small.save(&small_path).expect("save small.png");
    let bg = [10, 20, 30, 255];

    let mut backdrop = WallpaperBackdrop::from_path(Some(small_path.clone())).with_bg_rgba(bg);
    let contain = backdrop
        .get_or_prepare_with_spec(800, 800, false, WallpaperFit::Contain, None, None)
        .expect("contain");
    assert_eq!(&contain.rgba[0..4], &bg);
    let center_idx = ((400 * 800 + 400) * 4) as usize;
    assert_eq!(
        &contain.rgba[center_idx..center_idx + 4],
        &[240, 20, 20, 255]
    );

    let centered = backdrop
        .get_or_prepare_with_spec(800, 600, false, WallpaperFit::Center, None, None)
        .expect("center");
    assert_eq!(&centered.rgba[0..4], &bg);
    let edge_idx = ((240 * 800 + 400) * 4) as usize;
    assert_eq!(&centered.rgba[edge_idx..edge_idx + 4], &bg);
    let mid_idx = ((300 * 800 + 400) * 4) as usize;
    assert_eq!(&centered.rgba[mid_idx..mid_idx + 4], &[240, 20, 20, 255]);

    let mut cache = LockWallpaperCache::from_output_map(
        [
            (
                "LEFT-GAP".to_owned(),
                LockOutputWallpaper {
                    path: small_path.clone(),
                    fit: WallpaperFit::Center,
                    span_crop: Some(kylver_tokens::NormalizedRect::new(0.0, 0.0, 0.25, 1.0)),
                    span_bbox_size: Some((2000.0, 1000.0)),
                },
            ),
            (
                "PARTIAL".to_owned(),
                LockOutputWallpaper {
                    path: small_path,
                    fit: WallpaperFit::Center,
                    span_crop: Some(kylver_tokens::NormalizedRect::new(0.0, 0.0, 0.5, 1.0)),
                    span_bbox_size: Some((2000.0, 1000.0)),
                },
            ),
        ]
        .into_iter()
        .collect(),
    )
    .with_bg_rgba(bg);

    assert!(
        cache
            .prepare_for_output("LEFT-GAP", 500, 1000, false)
            .is_none()
    );

    let partial = cache
        .prepare_for_output("PARTIAL", 1000, 1000, false)
        .expect("partial span overlaps center");
    assert_eq!(&partial.rgba[0..4], &bg);
    let right_mid_idx = ((500 * 1000 + 950) * 4) as usize;
    assert_eq!(
        &partial.rgba[right_mid_idx..right_mid_idx + 4],
        &[240, 20, 20, 255]
    );
}

#[test]
fn lock_wallpaper_cache_enforces_lru_cap() {
    let tmp = TempDir::new().expect("tempdir");
    let path = tmp.path().join("wall.png");
    let img = ImageBuffer::from_pixel(64, 64, Rgba([100u8, 150, 200, 255]));
    img.save(&path).expect("save wall.png");

    let mut cache = LockWallpaperCache::from_output_map(
        [(
            "DP-1".to_owned(),
            LockOutputWallpaper {
                path,
                fit: WallpaperFit::Cover,
                span_crop: None,
                span_bbox_size: None,
            },
        )]
        .into_iter()
        .collect(),
    );

    for i in 0..(MAX_WALLPAPER_CACHE_ENTRIES + 4) {
        let w = 100 + (i as u32) * 16;
        let h = 80 + (i as u32) * 12;
        assert!(cache.prepare_for_output("DP-1", w, h, true).is_some());
    }
    assert_eq!(cache.cached_prepared_count(), MAX_WALLPAPER_CACHE_ENTRIES);
}

#[test]
fn apply_wallpaper_status_json_honors_explicit_lockscreen_override() {
    let mut cfg = LockRuntimeConfig::default();
    let desktop_status = serde_json::json!({
        "mode": "per-monitor",
        "lockscreen": null,
        "outputs": [
            { "name": "DP-1", "path": "/wp/desktop.png", "fit": "cover" }
        ]
    });
    cfg.apply_wallpaper_status_json(&desktop_status);
    assert_eq!(cfg.output_wallpapers.len(), 1);

    let lock_status = serde_json::json!({
        "mode": "per-monitor",
        "lockscreen": { "path": "/wp/lock.png", "fit": "contain" },
        "outputs": [
            { "name": "DP-1", "path": "/wp/desktop.png", "fit": "cover" }
        ]
    });
    cfg.apply_wallpaper_status_json(&lock_status);
    assert_eq!(
        cfg.wallpaper_path,
        Some(std::path::PathBuf::from("/wp/lock.png"))
    );
    assert_eq!(cfg.wallpaper_fit, WallpaperFit::Contain);
    assert!(cfg.output_wallpapers.is_empty());
}
