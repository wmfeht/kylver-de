// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use rune::{Color, Cursor, El, Tx, col, row, text};
use rune_kit::headless::Disclosure;

use super::{BadgeTone, badge_pill, row_desc_font, row_title_font};
use crate::state::SettingsState;

pub struct DisclosureSpec<'a> {
    pub id: &'a str,
    pub title: &'a str,
    pub description: &'a str,
    pub summary: Option<String>,
    pub expanded: bool,
    pub indented: bool,
}

impl<'a> DisclosureSpec<'a> {
    #[must_use]
    pub const fn new(id: &'a str, title: &'a str, description: &'a str, expanded: bool) -> Self {
        Self {
            id,
            title,
            description,
            summary: None,
            expanded,
            indented: false,
        }
    }

    #[must_use]
    pub const fn indented(mut self) -> Self {
        self.indented = true;
        self
    }

    #[must_use]
    pub fn summary(mut self, label: impl Into<String>) -> Self {
        self.summary = Some(label.into());
        self
    }
}

#[must_use]
pub fn disclosure_trigger_key(id: &str) -> String {
    format!("settings-disclosure-{id}")
}

#[must_use]
pub fn disclosure_content_key(id: &str) -> String {
    format!("settings-disclosure-content-{id}")
}

#[must_use]
pub fn focus_parent_if_collapsed(tx: &mut Tx, parent_key: &str, child_prefixes: &[&str]) -> bool {
    let child_focused = tx.focused().is_some_and(|focused| {
        child_prefixes
            .iter()
            .any(|prefix| focused.starts_with(prefix))
    });
    if child_focused {
        tx.focus(parent_key, tx.by_keys() || tx.focus_visible());
    }
    child_focused
}

#[must_use]
pub fn disclosure_row(
    look: &KylverLook,
    spec: DisclosureSpec<'_>,
    content: impl FnOnce() -> Option<El>,
) -> El {
    let trigger_key = disclosure_trigger_key(spec.id);
    let content_key = disclosure_content_key(spec.id);
    let id_owned = spec.id.to_owned();
    let expanded = spec.expanded;
    let trigger = disclosure_trigger(look, &spec);

    let trigger_for_focus = trigger_key.clone();
    let (trig_el, content_el) = Disclosure::new(spec.id, expanded)
        .trigger_key(trigger_key)
        .content_key(&content_key)
        .label(spec.title)
        .trigger(trigger)
        .content_with(|| col().w_full().min_w(0.0).children(content()))
        .on_toggle_tx(move |s: &mut SettingsState, tx| {
            s.toggle_disclosure(&id_owned, expanded);
            if expanded {
                tx.focus(&trigger_for_focus, tx.by_keys() || tx.focus_visible());
            }
        })
        .build_parts();

    let bg = if expanded {
        look.kit.alpha(look.kit.c.bg_accent, 0.05)
    } else {
        Color::TRANSPARENT
    };
    col()
        .w_full()
        .min_w(0.0)
        .clip_rounded(0.0)
        .fill(bg)
        .child(trig_el)
        .children(content_el)
}

fn disclosure_trigger(look: &KylverLook, spec: &DisclosureSpec<'_>) -> El {
    let c = &look.kit.c;
    let chevron = if spec.expanded {
        IconName::ChevronDown
    } else {
        IconName::ChevronRight
    };
    let mut trigger = row()
        .w_full()
        .min_w(0.0)
        .pl(if spec.indented { 28.0 } else { 18.0 })
        .pr(18.0)
        .py(13.0)
        .gap(10.0)
        .items_center()
        .hover(look.kit.alpha(c.bg_accent, 0.08))
        .press(c.pressed)
        .cursor(Cursor::Pointer)
        .focus_ring(2.0, -2.0, c.border_focus)
        .child(look.icon_el(chevron, 15.0, c.icon_accent))
        .child(disclosure_copy(look, spec));
    if let Some(summary) = &spec.summary {
        trigger = trigger.child(badge_pill(look, summary.clone(), BadgeTone::Muted));
    }
    trigger
}

fn disclosure_copy(look: &KylverLook, spec: &DisclosureSpec<'_>) -> El {
    let c = &look.kit.c;
    let mut title_line = row().w_full().min_w(0.0).gap(look.space.xs).items_center();
    if spec.indented {
        title_line = title_line.child(look.icon_el(
            IconName::CornerDownRight,
            12.0,
            look.kit.alpha(c.icon_accent, 0.65),
        ));
    }
    title_line = title_line.child(
        text(spec.title.to_owned())
            .key(format!("settings-disclosure-title-{}", spec.id))
            .font(row_title_font(look))
            .color(c.text_base)
            .shrink()
            .min_w(0.0)
            .truncate(),
    );

    let mut copy = col()
        .grow(1.0)
        .shrink()
        .min_w(180.0)
        .gap(3.0)
        .child(title_line);
    if !spec.description.is_empty() {
        copy = copy.child(
            text(spec.description.to_owned())
                .font(row_desc_font(look))
                .color(c.text_muted)
                .wrap(),
        );
    }
    copy
}
