// SPDX-License-Identifier: MIT

use kylver_core::{ChromeSpec, TabStripRecipe, TitlebarButton, TitlebarRecipe};

use super::sanitized::verify_spec_sanitized;

pub(super) fn check(
    use_nan: bool,
    use_inf: bool,
    overflow_buttons: bool,
) -> Result<(), (String, String)> {
    let bad = if use_nan {
        f32::NAN
    } else if use_inf {
        f32::INFINITY
    } else {
        -500.0
    };
    let spec = ChromeSpec {
        titlebar: TitlebarRecipe {
            height: Some(bad),
            padding_x: Some(if use_inf { f32::NEG_INFINITY } else { 999.0 }),
            buttons: if overflow_buttons {
                vec![TitlebarButton::Close; 20]
            } else {
                vec![TitlebarButton::Close]
            },
            button_size: Some(bad),
            button_gap: Some(bad),
            ..TitlebarRecipe::default()
        },
        tab_strip: TabStripRecipe {
            height: Some(bad),
            padding_x: Some(bad),
            padding_y: Some(bad),
            gap: Some(bad),
            close_size: Some(bad),
            indicator_height: bad,
            compact_indicator_thickness: 999,
            ..TabStripRecipe::default()
        },
    }
    .sanitized();
    verify_spec_sanitized(&spec)
}
