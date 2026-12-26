// SPDX-License-Identifier: MIT

use smithay::input::keyboard::xkb;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockPolicy {
    pub allow_vt_switch_while_locked: bool,
    pub allow_media_keys: bool,
}

impl Default for LockPolicy {
    fn default() -> Self {
        Self {
            allow_vt_switch_while_locked: true,
            allow_media_keys: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LockedMediaKey {
    AudioRaiseVolume,
    AudioLowerVolume,
    AudioMute,
    AudioMicMute,
    AudioPlay,
    AudioPause,
    AudioNext,
    AudioPrev,
    MonBrightnessUp,
    MonBrightnessDown,
}

#[must_use]
pub const fn classify_locked_media_key(raw_keysym: u32) -> Option<LockedMediaKey> {
    match raw_keysym {
        xkb::keysyms::KEY_XF86AudioRaiseVolume => Some(LockedMediaKey::AudioRaiseVolume),
        xkb::keysyms::KEY_XF86AudioLowerVolume => Some(LockedMediaKey::AudioLowerVolume),
        xkb::keysyms::KEY_XF86AudioMute => Some(LockedMediaKey::AudioMute),
        xkb::keysyms::KEY_XF86AudioMicMute => Some(LockedMediaKey::AudioMicMute),
        xkb::keysyms::KEY_XF86AudioPlay => Some(LockedMediaKey::AudioPlay),
        xkb::keysyms::KEY_XF86AudioPause => Some(LockedMediaKey::AudioPause),
        xkb::keysyms::KEY_XF86AudioNext => Some(LockedMediaKey::AudioNext),
        xkb::keysyms::KEY_XF86AudioPrev => Some(LockedMediaKey::AudioPrev),
        xkb::keysyms::KEY_XF86MonBrightnessUp => Some(LockedMediaKey::MonBrightnessUp),
        xkb::keysyms::KEY_XF86MonBrightnessDown => Some(LockedMediaKey::MonBrightnessDown),
        _ => None,
    }
}
