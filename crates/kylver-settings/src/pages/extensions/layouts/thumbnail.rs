// SPDX-License-Identifier: MIT

use kylver_kit::KylverLook;
use rune::{El, col, el, row};

const THUMB_WIDTH: f32 = 72.0;
const THUMB_HEIGHT: f32 = 44.0;
const THUMB_GAP: f32 = 3.0;

pub(super) fn layout_thumbnail(look: &KylverLook, id: &str, enabled: bool) -> El {
    let slug = id.strip_prefix("kylver.").unwrap_or(id);
    let panes = match slug {
        "master" => thumb_master(look, enabled),
        "dwindle" => thumb_dwindle(look, enabled),
        "scroll" => thumb_scroll(look, enabled),
        "floating" => thumb_floating(look, enabled),
        _ => thumb_generic(look, enabled),
    };
    el().size(THUMB_WIDTH, THUMB_HEIGHT)
        .child(panes)
        .a11y_hidden()
}

fn thumb_pane(look: &KylverLook, enabled: bool, primary: bool) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let (fill, border) = if enabled {
        if primary {
            (kit.alpha(c.bg_accent, 0.22), kit.alpha(c.bg_accent, 0.78))
        } else {
            (kit.alpha(c.bg_accent, 0.08), kit.alpha(c.bg_accent, 0.52))
        }
    } else if primary {
        (kit.alpha(c.text_muted, 0.14), kit.alpha(c.text_muted, 0.55))
    } else {
        (kit.alpha(c.text_muted, 0.06), kit.alpha(c.text_muted, 0.36))
    };
    el().radius(look.round(2.0)).fill(fill).border(1.5, border)
}

fn thumb_master(look: &KylverLook, enabled: bool) -> El {
    let stack = col()
        .grow(1.0)
        .h_full()
        .gap(THUMB_GAP)
        .child(thumb_pane(look, enabled, false).w_full().grow(1.0))
        .child(thumb_pane(look, enabled, false).w_full().grow(1.0));
    row()
        .w_full()
        .h_full()
        .gap(THUMB_GAP)
        .child(thumb_pane(look, enabled, true).h_full().grow(1.4))
        .child(stack)
}

fn thumb_dwindle(look: &KylverLook, enabled: bool) -> El {
    let bottom = row()
        .w_full()
        .grow(1.0)
        .gap(THUMB_GAP)
        .child(thumb_pane(look, enabled, false).h_full().grow(1.0))
        .child(thumb_pane(look, enabled, false).h_full().grow(1.0));
    let right = col()
        .grow(1.0)
        .h_full()
        .gap(THUMB_GAP)
        .child(thumb_pane(look, enabled, false).w_full().grow(1.0))
        .child(bottom);
    row()
        .w_full()
        .h_full()
        .gap(THUMB_GAP)
        .child(thumb_pane(look, enabled, true).h_full().grow(1.0))
        .child(right)
}

fn thumb_scroll(look: &KylverLook, enabled: bool) -> El {
    row()
        .w_full()
        .h_full()
        .gap(THUMB_GAP)
        .child(thumb_pane(look, enabled, false).w(10.0).h_full())
        .child(thumb_pane(look, enabled, true).h_full().grow(1.0))
        .child(thumb_pane(look, enabled, false).w(10.0).h_full())
}

fn thumb_floating(look: &KylverLook, enabled: bool) -> El {
    el().w_full()
        .h_full()
        .child(thumb_pane(look, enabled, false).pin(Some(4.0), Some(2.0), Some(24.0), Some(14.0)))
        .child(thumb_pane(look, enabled, true).pin(Some(22.0), Some(14.0), Some(4.0), Some(2.0)))
}

fn thumb_generic(look: &KylverLook, enabled: bool) -> El {
    row()
        .w_full()
        .h_full()
        .gap(THUMB_GAP)
        .child(thumb_pane(look, enabled, true).h_full().grow(1.0))
        .child(thumb_pane(look, enabled, false).h_full().grow(1.0))
}
