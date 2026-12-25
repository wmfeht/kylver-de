// SPDX-License-Identifier: MIT

use std::path::Path;
use std::sync::Arc;

use kylver_luau::LockscreenKeybindPolicy;
use tempfile::TempDir;

use crate::host::{KylverSettingsHost, LiveSettingsHost};
use crate::pages;
use crate::state::{SettingsPage, SettingsState};

fn make_live_host(tmp: &TempDir, kb_path: &Path) -> Arc<dyn KylverSettingsHost> {
    Arc::new(LiveSettingsHost::with_service_paths(
        kylver_services::ServicePaths::in_dir(tmp.path()),
        Some(kb_path.to_path_buf()),
        tmp.path().join("missing.sock"),
        None,
    ))
}

fn assert_single_toggle_preserves_others(
    state: &mut SettingsState,
    initial: LockscreenKeybindPolicy,
) {
    state.set_lockscreen_audio_keys_allowed(!initial.allow_audio_keys);
    assert_eq!(
        state.lockscreen_keybind_policy,
        LockscreenKeybindPolicy {
            allow_audio_keys: !initial.allow_audio_keys,
            ..initial
        }
    );
    state.set_lockscreen_audio_keys_allowed(initial.allow_audio_keys);

    state.set_lockscreen_media_keys_allowed(!initial.allow_media_keys);
    assert_eq!(
        state.lockscreen_keybind_policy,
        LockscreenKeybindPolicy {
            allow_media_keys: !initial.allow_media_keys,
            ..initial
        }
    );
    state.set_lockscreen_media_keys_allowed(initial.allow_media_keys);

    state.set_lockscreen_brightness_keys_allowed(!initial.allow_brightness_keys);
    assert_eq!(
        state.lockscreen_keybind_policy,
        LockscreenKeybindPolicy {
            allow_brightness_keys: !initial.allow_brightness_keys,
            ..initial
        }
    );
    state.set_lockscreen_brightness_keys_allowed(initial.allow_brightness_keys);
}

#[test]
fn lockscreen_keybind_policy_preserves_all_eight_combinations_and_resets() {
    let tmp = TempDir::new().expect("tempdir");
    let kb_path = tmp.path().join("config/keybinds.toml");

    for bits in 0u8..8 {
        let initial = LockscreenKeybindPolicy {
            allow_audio_keys: bits & 1 != 0,
            allow_media_keys: bits & 2 != 0,
            allow_brightness_keys: bits & 4 != 0,
        };
        make_live_host(&tmp, &kb_path)
            .set_lockscreen_keybind_policy(initial)
            .expect("seed lockscreen policy");
        let mut state = SettingsState::new(make_live_host(&tmp, &kb_path), SettingsPage::PowerLock);
        let expected_count = usize::from(initial.allow_audio_keys)
            + usize::from(initial.allow_media_keys)
            + usize::from(initial.allow_brightness_keys);
        assert_eq!(state.lockscreen_keybind_policy, initial);
        assert_eq!(
            state.lockscreen_keybind_policy.allowed_count(),
            expected_count
        );
        assert_eq!(
            pages::keybinds::format_lockscreen_keys_summary(state.lockscreen_keybind_policy),
            format!("{expected_count} of 3 allowed")
        );

        let before_widget = state.shell_config.lock.show_media_widget;
        assert_single_toggle_preserves_others(&mut state, initial);

        let reloaded = SettingsState::new(make_live_host(&tmp, &kb_path), SettingsPage::PowerLock);
        assert_eq!(reloaded.lockscreen_keybind_policy, initial);
        assert_eq!(reloaded.shell_config.lock.show_media_widget, before_widget);

        state.reset_all_keybinds();
        assert_eq!(
            state.lockscreen_keybind_policy,
            LockscreenKeybindPolicy::default()
        );
        let after_reset =
            SettingsState::new(make_live_host(&tmp, &kb_path), SettingsPage::PowerLock);
        assert!(after_reset.lockscreen_keybind_policy.is_default());
    }
}

#[test]
fn navigate_to_clears_pending_scroll_target_for_lock_keys() {
    let tmp = TempDir::new().expect("tempdir");
    let kb_path = tmp.path().join("config/keybinds.toml");
    let mut state = SettingsState::new(make_live_host(&tmp, &kb_path), SettingsPage::Keybinds);
    let target = crate::state::parse_page_target("power-lock#lock-keys").expect("parse target");
    state.apply_page_target(&target);
    assert_eq!(
        state.pending_scroll_target.as_deref(),
        Some("power-lock-keys-section")
    );

    let alias_target =
        crate::state::parse_page_target("power-lock#lockscreen-keys").expect("parse alias target");
    state.apply_page_target(&alias_target);
    assert_eq!(
        state.pending_scroll_target.as_deref(),
        Some("power-lock-keys-section")
    );

    state.navigate_to(SettingsPage::Audio);
    assert_eq!(state.pending_scroll_target, None);
}
