// SPDX-License-Identifier: MIT

use kylver_kit::KylverLook;
use rune::El;

use crate::controls::group_card;
use crate::search::{SearchMeta, SearchQuery};
use crate::state::SettingsState;

use super::lock_appearance::compact_switch_row;

const AUDIO_KEYS_META: SearchMeta = SearchMeta::new(
    "power-lock-allow-audio-keys",
    "Volume & mute",
    "Permit volume and mute keys while locked (keybinds.toml). Reset all keybinds restores this to allowed.",
    "power lock lockscreen hardware audio volume mute keys keybinds.toml reset",
);
const MEDIA_KEYS_META: SearchMeta = SearchMeta::new(
    "power-lock-allow-media-keys",
    "Playback",
    "Permit media playback keys while locked (keybinds.toml). Independent of Show media controls; Reset all keybinds restores this to allowed.",
    "power lock lockscreen hardware media playback transport keys keybinds.toml reset",
);
const BRIGHTNESS_KEYS_META: SearchMeta = SearchMeta::new(
    "power-lock-allow-brightness-keys",
    "Brightness",
    "Permit display and keyboard brightness keys while locked (keybinds.toml). Reset all keybinds restores this to allowed.",
    "power lock lockscreen hardware brightness backlight keyboard keys keybinds.toml reset",
);

const LOCK_KEY_METAS: &[SearchMeta] = &[AUDIO_KEYS_META, MEDIA_KEYS_META, BRIGHTNESS_KEYS_META];

pub(super) fn matches_query(query: &SearchQuery) -> bool {
    LOCK_KEY_METAS.iter().any(|meta| meta.matches(query))
}

pub(super) fn section(state: &SettingsState, look: &KylverLook, query: &SearchQuery) -> Option<El> {
    let policy = state.lockscreen_keybind_policy;
    let mut rows = Vec::new();

    if AUDIO_KEYS_META.matches(query) {
        rows.push(Some(compact_switch_row(
            look,
            AUDIO_KEYS_META
                .row_spec()
                .overridden(!policy.allow_audio_keys),
            policy.allow_audio_keys,
            |s, allowed, _| s.set_lockscreen_audio_keys_allowed(allowed),
        )));
    }

    if MEDIA_KEYS_META.matches(query) {
        rows.push(Some(compact_switch_row(
            look,
            MEDIA_KEYS_META
                .row_spec()
                .overridden(!policy.allow_media_keys),
            policy.allow_media_keys,
            |s, allowed, _| s.set_lockscreen_media_keys_allowed(allowed),
        )));
    }

    if BRIGHTNESS_KEYS_META.matches(query) {
        rows.push(Some(compact_switch_row(
            look,
            BRIGHTNESS_KEYS_META
                .row_spec()
                .overridden(!policy.allow_brightness_keys),
            policy.allow_brightness_keys,
            |s, allowed, _| s.set_lockscreen_brightness_keys_allowed(allowed),
        )));
    }

    group_card(look, rows)
}
