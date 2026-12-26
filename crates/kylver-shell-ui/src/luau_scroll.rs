// SPDX-License-Identifier: MIT

use std::collections::HashMap;

use kylver_kit::look::KylverLook;
use kylver_kit::scrollbar::{ScrollBar, ScrollBarLook, anchor};
use rune::El;

const MAX_CACHED_SCROLL_BARS: usize = 64;
const SCROLL_EDGE_FADE_PX: f32 = 20.0;
const SCROLL_BAR_ENDS_PX: f32 = 4.0;
const THUMB_REST_ALPHA: f32 = 0.55;
pub(crate) const PANEL_SCROLL_GUTTER_PX: f32 = 8.0;
pub(crate) const PANEL_SCROLL_CLIP_GUTTER_PX: f32 = 10.0;

#[derive(Clone, Copy)]
pub(crate) struct ScrollBarPlacement {
    pub(crate) edge: f32,
    pub(crate) gutter_offset: f32,
}

impl ScrollBarPlacement {
    pub(crate) const INSIDE: Self = Self {
        edge: 2.0,
        gutter_offset: 0.0,
    };

    pub(crate) const fn gutter(offset: f32) -> Self {
        Self {
            edge: 0.0,
            gutter_offset: offset,
        }
    }
}

#[derive(Default)]
struct ScrollBarCache(HashMap<String, ScrollBar>);

fn scroll_bar_for(scroll_key: &str) -> ScrollBar {
    let slot = rune::runtime_slot(ScrollBarCache::default, None);
    let mut cache = slot.borrow_mut();
    if let Some(bar) = cache.0.get(scroll_key) {
        return bar.clone();
    }
    if cache.0.len() >= MAX_CACHED_SCROLL_BARS {
        cache.0.clear();
    }
    let bar = ScrollBar::always();
    cache.0.insert(scroll_key.to_owned(), bar.clone());
    bar
}

pub(crate) fn panel_scroll_bar_look(look: &KylverLook, edge: f32) -> ScrollBarLook {
    let mut bar_look = ScrollBarLook::from_look(look).with_insets(edge, SCROLL_BAR_ENDS_PX);
    bar_look.thumb = look
        .kit
        .alpha(bar_look.thumb, bar_look.thumb.a * THUMB_REST_ALPHA);
    bar_look
}

pub(crate) fn wrap_vertical_scroll<S: 'static>(
    viewport: El,
    scroll_key: &str,
    look: &KylverLook,
    placement: ScrollBarPlacement,
) -> El {
    let bar = scroll_bar_for(scroll_key);
    let bar_look = panel_scroll_bar_look(look, placement.edge);
    let bar_key = format!("{scroll_key}:scrollbar");
    let vp = viewport
        .scroll_edge_fade(SCROLL_EDGE_FADE_PX)
        .on_scroll_offset(bar.watch());
    let bar_el = bar
        .build::<S>(&bar_key, scroll_key, bar_look)
        .wheel_scrolls(scroll_key.to_owned());
    rune::col()
        .shrink()
        .min_h(0.0)
        .min_w(0.0)
        .child(vp)
        .child(anchor(placement.gutter_offset, 0.0, bar_el))
}
