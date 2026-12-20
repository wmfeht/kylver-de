// SPDX-License-Identifier: MIT

use smithay::input::keyboard::xkb;

/// Runtime compositor policy controlling which hardware keys remain active while locked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LockPolicy {
    /// Whether `Ctrl+Alt+F1..F12` virtual terminal switching is allowed while the session is
    /// locked.
    pub allow_vt_switch_while_locked: bool,
    /// Whether hardware media and brightness keys (`XF86Audio*`, `XF86MonBrightness*`) are
    /// intercepted and dispatched while locked instead of being forwarded to clients.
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

/// Hardware media or backlight key intercepted while the session is locked (when
/// [`LockPolicy::allow_media_keys`] is enabled).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LockedMediaKey {
    /// `XF86AudioRaiseVolume`.
    AudioRaiseVolume,
    /// `XF86AudioLowerVolume`.
    AudioLowerVolume,
    /// `XF86AudioMute`.
    AudioMute,
    /// `XF86AudioMicMute`.
    AudioMicMute,
    /// `XF86AudioPlay`.
    AudioPlay,
    /// `XF86AudioPause`.
    AudioPause,
    /// `XF86AudioNext`.
    AudioNext,
    /// `XF86AudioPrev`.
    AudioPrev,
    /// `XF86MonBrightnessUp`.
    MonBrightnessUp,
    /// `XF86MonBrightnessDown`.
    MonBrightnessDown,
}

/// Classifies an XKB raw keysym into an opted-in [`LockedMediaKey`] when it belongs to the
/// allowlisted hardware media/brightness keysym set.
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
