// SPDX-License-Identifier: MIT

use std::rc::Rc;

use kylver_kit::KylverLook;
use kylver_services::notifications::{
    MAX_NOTIFICATION_MAX_VISIBLE, MAX_NOTIFICATION_WIDTH, MIN_NOTIFICATION_MAX_VISIBLE,
    MIN_NOTIFICATION_WIDTH, NotificationsConfig,
};
use rune::{El, Tx};

use super::search::{
    CARD_WIDTH_META, CRITICAL_DND_META, MAX_VISIBLE_META, PAUSE_HOVER_META, QUIET_FULLSCREEN_META,
    SOUND_ENABLED_META, STACK_LAYOUT_META,
};
use crate::controls::{
    PickHandler, Range, RowSpec, group_card, keyed_number_stepper, option_row, segmented_toggles,
    switch_row,
};
use crate::search::SearchQuery;
use crate::state::SettingsState;

pub(super) fn behavior_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let cfg = &state.shell_config.notifications;
    let mut rows = Vec::new();
    let specs = [
        (
            PAUSE_HOVER_META,
            cfg.pause_on_hover,
            (|n: &mut NotificationsConfig, on| n.pause_on_hover = on)
                as fn(&mut NotificationsConfig, bool),
        ),
        (QUIET_FULLSCREEN_META, cfg.quiet_on_fullscreen, |n, on| {
            n.quiet_on_fullscreen = on
        }),
        (CRITICAL_DND_META, cfg.critical_bypasses_dnd, |n, on| {
            n.critical_bypasses_dnd = on
        }),
        (SOUND_ENABLED_META, cfg.sound_enabled, |n, on| {
            n.sound_enabled = on
        }),
    ];
    for (meta, enabled, update) in specs {
        if meta.matches(query) {
            rows.push(Some(behavior_switch(
                look,
                meta.row_spec(),
                enabled,
                update,
            )));
        }
    }
    group_card(look, rows)
}

fn behavior_switch(
    look: &KylverLook,
    spec: RowSpec<'_>,
    enabled: bool,
    update: fn(&mut NotificationsConfig, bool),
) -> El {
    switch_row(look, spec, enabled, move |s, on, _| {
        let mut next = s.shell_config.notifications.clone();
        update(&mut next, on);
        s.set_notifications_config(next);
    })
}

pub(super) fn layout_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let mut rows = Vec::new();
    if STACK_LAYOUT_META.matches(query) {
        rows.push(Some(stack_layout_row(state, look)));
    }
    if MAX_VISIBLE_META.matches(query) {
        rows.push(Some(max_visible_row(state, look)));
    }
    if CARD_WIDTH_META.matches(query) {
        rows.push(Some(card_width_row(state, look)));
    }
    group_card(look, rows)
}

fn stack_layout_row(state: &SettingsState, look: &KylverLook) -> El {
    let cfg = &state.shell_config.notifications;
    let ctrl = segmented_toggles(
        look,
        "settings-notifications-stack-layout",
        vec![
            (
                "Per-app decks",
                cfg.group_by_app,
                Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                    let mut next = s.shell_config.notifications.clone();
                    next.group_by_app = true;
                    s.set_notifications_config(next);
                }) as PickHandler,
            ),
            (
                "Flat stack",
                !cfg.group_by_app,
                Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                    let mut next = s.shell_config.notifications.clone();
                    next.group_by_app = false;
                    s.set_notifications_config(next);
                }),
            ),
        ],
    );
    option_row(
        look,
        RowSpec::new(
            "notifications-group-by-app",
            "Stack layout",
            "Group multiple toasts from the same app into collapsible decks or show a flat stack.",
        ),
        ctrl,
    )
}

fn max_visible_row(state: &SettingsState, look: &KylverLook) -> El {
    let cfg = &state.shell_config.notifications;
    let ctrl = keyed_number_stepper(
        state,
        look,
        "notifications-max-visible".to_owned(),
        "Max visible toasts".to_owned(),
        cfg.max_visible as f64,
        Range::new(
            MIN_NOTIFICATION_MAX_VISIBLE as f64,
            MAX_NOTIFICATION_MAX_VISIBLE as f64,
            1.0,
        ),
        "",
        false,
        |s, v, _| {
            let mut next = s.shell_config.notifications.clone();
            next.max_visible = (v.round().max(1.0) as usize)
                .clamp(MIN_NOTIFICATION_MAX_VISIBLE, MAX_NOTIFICATION_MAX_VISIBLE);
            s.set_notifications_config(next);
        },
    );
    option_row(
        look,
        RowSpec::new(
            "notifications-max-visible",
            "Max visible toasts",
            "Maximum cards or app decks shown simultaneously before folding extras (1\u{2013}8).",
        ),
        ctrl,
    )
}

fn card_width_row(state: &SettingsState, look: &KylverLook) -> El {
    let cfg = &state.shell_config.notifications;
    let ctrl = keyed_number_stepper(
        state,
        look,
        "notifications-card-width".to_owned(),
        "Card width".to_owned(),
        f64::from(cfg.width),
        Range::new(
            f64::from(MIN_NOTIFICATION_WIDTH),
            f64::from(MAX_NOTIFICATION_WIDTH),
            8.0,
        ),
        "px",
        false,
        |s, v, _| {
            let mut next = s.shell_config.notifications.clone();
            next.width =
                (v.round().max(0.0) as u32).clamp(MIN_NOTIFICATION_WIDTH, MAX_NOTIFICATION_WIDTH);
            s.set_notifications_config(next);
        },
    );
    option_row(
        look,
        RowSpec::new(
            "notifications-card-width",
            "Card width",
            "Horizontal width of notification toast cards in logical pixels (300\u{2013}440 px).",
        ),
        ctrl,
    )
}
