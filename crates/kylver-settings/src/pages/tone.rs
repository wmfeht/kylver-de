// SPDX-License-Identifier: MIT

//! Shared palette choices for the independent shell and App Sync preferences.

use std::rc::Rc;

use kylver_kit::KylverLook;
use kylver_tokens::ThemeTone;
use rune::El;

use crate::controls::{PickHandler, segmented_toggles};
use crate::state::SettingsState;

pub(super) const fn tone_label(tone: ThemeTone) -> &'static str {
    match tone {
        ThemeTone::Default => "Default",
        ThemeTone::Darker => "Darker",
        ThemeTone::Lighter => "Lighter",
        ThemeTone::Contrast => "Contrast",
    }
}

pub(super) fn tone_selector(
    look: &KylverLook,
    key: &'static str,
    current: ThemeTone,
    select: fn(&mut SettingsState, ThemeTone),
) -> El {
    let choices = ThemeTone::ALL
        .into_iter()
        .map(|tone| {
            let pick: PickHandler = Rc::new(move |state, _| select(state, tone));
            (tone_label(tone), tone == current, pick)
        })
        .collect();
    segmented_toggles(look, key, choices)
}
