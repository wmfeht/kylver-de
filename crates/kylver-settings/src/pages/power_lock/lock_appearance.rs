// SPDX-License-Identifier: MIT

use kylver_kit::KylverLook;
use rune::{Color, El, Tx, el, row, text};

use crate::controls::{
    RowSpec, card_surface, group_card, readable_body_ink, row_title_font, switch_control,
};
use crate::search::{SearchMeta, SearchQuery};
use crate::state::SettingsState;

const LOCK_CARD_ROW_MIN_H: f32 = 56.0;

const SHOW_CLOCK_META: SearchMeta = SearchMeta::new(
    "power-lock-show-clock",
    "Show clock",
    "Display the digital clock and date on the built-in lock screen.",
    "power lock lock screen lockscreen appearance show clock time date",
);
const SHOW_MEDIA_META: SearchMeta = SearchMeta::new(
    "power-lock-show-media",
    "Show media controls",
    "Display MPRIS now-playing metadata and playback controls while locked.",
    "power lock lock screen lockscreen appearance show media controls mpris player",
);
const BLUR_WALLPAPER_META: SearchMeta = SearchMeta::new(
    "power-lock-blur-wallpaper",
    "Blur wallpaper",
    "Apply a soft blur over the desktop wallpaper behind the lock screen.",
    "power lock lockscreen appearance blur wallpaper background",
);
const LOCK_BEFORE_SUSPEND_META: SearchMeta = SearchMeta::new(
    "power-lock-before-suspend",
    "Lock before suspend",
    "Automatically lock and censor the session before entering system suspend.",
    "power lock lockscreen before suspend sleep prepare security",
);

const APPEARANCE_METAS: &[SearchMeta] = &[SHOW_CLOCK_META, SHOW_MEDIA_META, BLUR_WALLPAPER_META];

pub(super) fn matches_appearance(query: &SearchQuery) -> bool {
    APPEARANCE_METAS.iter().any(|meta| meta.matches(query))
}

pub(super) fn matches_before_suspend(query: &SearchQuery) -> bool {
    LOCK_BEFORE_SUSPEND_META.matches(query)
}

pub(super) fn before_suspend_meta() -> SearchMeta {
    LOCK_BEFORE_SUSPEND_META
}

pub(super) fn compact_switch_row(
    look: &KylverLook,
    spec: RowSpec<'_>,
    checked: bool,
    on_toggle: impl Fn(&mut SettingsState, bool, &mut Tx) + 'static,
) -> El {
    let c = &look.kit.c;
    let title_ink = readable_body_ink(look, card_surface(look), Color::TRANSPARENT, c.text_base);
    let mut title_line = row()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(look.space.xs)
        .items_center()
        .child(
            text(spec.title.to_owned())
                .key(format!("settings-row-title-{}", spec.key))
                .font(row_title_font(look))
                .color(title_ink)
                .shrink()
                .min_w(0.0)
                .truncate(),
        );
    if spec.overridden {
        title_line = title_line.child(
            el().key(format!("settings-override-dot-{}", spec.key))
                .size(6.0, 6.0)
                .radius(look.round(999.0).min(3.0))
                .fill(c.bg_accent)
                .a11y_hidden(),
        );
    }

    let toggle = switch_control(
        look,
        format!("settings-switch-{}", spec.key),
        spec.title,
        checked,
        spec.disabled,
        on_toggle,
    )
    .description(spec.description.to_owned());

    row()
        .key(format!("settings-row-{}", spec.key))
        .w_full()
        .min_w(0.0)
        .min_h(LOCK_CARD_ROW_MIN_H)
        .px(18.0)
        .py(14.0)
        .gap(16.0)
        .items_center()
        .child(title_line)
        .child(toggle)
}

pub(super) fn section(state: &SettingsState, look: &KylverLook, query: &SearchQuery) -> Option<El> {
    let lock = &state.shell_config.lock;
    let mut rows = Vec::new();

    if SHOW_CLOCK_META.matches(query) {
        rows.push(Some(compact_switch_row(
            look,
            SHOW_CLOCK_META.row_spec(),
            lock.show_clock,
            |s, on, _| s.update_shell_config(|cfg| cfg.lock.show_clock = on),
        )));
    }

    if SHOW_MEDIA_META.matches(query) {
        rows.push(Some(compact_switch_row(
            look,
            SHOW_MEDIA_META.row_spec(),
            lock.show_media_widget,
            |s, on, _| s.update_shell_config(|cfg| cfg.lock.show_media_widget = on),
        )));
    }

    if BLUR_WALLPAPER_META.matches(query) {
        rows.push(Some(compact_switch_row(
            look,
            BLUR_WALLPAPER_META.row_spec(),
            lock.blur_wallpaper,
            |s, on, _| s.update_shell_config(|cfg| cfg.lock.blur_wallpaper = on),
        )));
    }

    group_card(look, rows)
}
