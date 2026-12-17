// SPDX-License-Identifier: MIT

use super::*;
use smithay::input::keyboard::xkb;

mod wayland_and_lavapipe_tests;

#[test]
fn lock_policy_defaults_enable_vt_switch_and_media_keys() {
    let policy = LockPolicy::default();
    assert!(policy.allow_vt_switch_while_locked);
    assert!(policy.allow_media_keys);
}

#[test]
fn classify_locked_media_key_matches_allowlisted_xf86_keysyms_only() {
    for (keysym, expected) in [
        (
            xkb::keysyms::KEY_XF86AudioRaiseVolume,
            LockedMediaKey::AudioRaiseVolume,
        ),
        (
            xkb::keysyms::KEY_XF86AudioLowerVolume,
            LockedMediaKey::AudioLowerVolume,
        ),
        (xkb::keysyms::KEY_XF86AudioMute, LockedMediaKey::AudioMute),
        (
            xkb::keysyms::KEY_XF86AudioMicMute,
            LockedMediaKey::AudioMicMute,
        ),
        (xkb::keysyms::KEY_XF86AudioPlay, LockedMediaKey::AudioPlay),
        (xkb::keysyms::KEY_XF86AudioPause, LockedMediaKey::AudioPause),
        (xkb::keysyms::KEY_XF86AudioNext, LockedMediaKey::AudioNext),
        (xkb::keysyms::KEY_XF86AudioPrev, LockedMediaKey::AudioPrev),
        (
            xkb::keysyms::KEY_XF86MonBrightnessUp,
            LockedMediaKey::MonBrightnessUp,
        ),
        (
            xkb::keysyms::KEY_XF86MonBrightnessDown,
            LockedMediaKey::MonBrightnessDown,
        ),
    ] {
        assert_eq!(classify_locked_media_key(keysym), Some(expected));
    }
    assert_eq!(classify_locked_media_key(xkb::keysyms::KEY_Return), None);
    assert_eq!(classify_locked_media_key(xkb::keysyms::KEY_a), None);
    assert_eq!(classify_locked_media_key(xkb::keysyms::KEY_Escape), None);
}

fn assert_no_locker(runtime: &SessionLockRuntime) {
    assert!(!runtime.has_live_lock());
    assert!(runtime.active_client_id().is_none());
}
#[test]
fn empty_session_lock_runtime_is_not_secure_and_has_no_live_lock() {
    let mut runtime = SessionLockRuntime::new();
    assert_no_locker(&runtime);
    assert!(!runtime.is_secure(&[]));
    assert!(!runtime.is_secure(&[OutputId::DEFAULT]));
    assert!(runtime.preferred_live_surface().is_none());

    runtime.record_media_key(LockedMediaKey::AudioMute);
    assert_eq!(
        runtime.take_pending_media_keys(),
        vec![LockedMediaKey::AudioMute]
    );
    assert!(runtime.take_pending_media_keys().is_empty());
}
