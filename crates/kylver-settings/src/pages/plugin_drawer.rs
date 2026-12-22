// SPDX-License-Identifier: MIT

//! Shared disclosure behavior for the Extensions and App Sync plugin lists.

use kylver_kit::{IconName, KylverLook};
use rune::{Color, Cursor, El, TextEdit, Tx, col, row, text};
use rune_kit::headless::Disclosure;

use crate::controls::row_desc_font;
use crate::schema_form::SchemaFormTarget;
use crate::state::SettingsState;

/// Search can reveal a field without replacing the user's unfiltered selection.
pub(super) fn expanded_id<'a>(
    visible: impl Iterator<Item = &'a str>,
    selected: Option<&str>,
    search: &TextEdit,
    collapsed_search: Option<u64>,
) -> Option<&'a str> {
    let mut visible = visible.peekable();
    let first = visible.peek().copied();
    let explicit = selected.and_then(|id| visible.find(|&key| key == id));
    explicit.or_else(|| {
        first.filter(|_| {
            !search.text.trim().is_empty() && collapsed_search != Some(search.content_revision())
        })
    })
}

pub(super) struct PluginRow<'a> {
    pub target: SchemaFormTarget,
    pub name: &'a str,
    pub description: &'a str,
    pub expanded: bool,
}

impl PluginRow<'_> {
    /// Clip new controls as the row grows so they cannot overlap the next plugin.
    pub fn container(look: &KylverLook, expanded: bool) -> El {
        col()
            .w_full()
            .min_w(0.0)
            .clip_rounded(0.0)
            .fill(if expanded {
                look.kit.alpha(look.kit.c.bg_accent, 0.08)
            } else {
                Color::TRANSPARENT
            })
    }

    pub fn parts(
        self,
        look: &KylverLook,
        title: El,
        settings: impl FnOnce() -> Option<El>,
    ) -> (El, Option<El>) {
        let expanded = self.expanded;
        let trigger = self.trigger(look, title);
        let (key, drawer) = match &self.target {
            SchemaFormTarget::Extension(id) => {
                (extension_key(id), format!("extensions-drawer-{id}"))
            }
            SchemaFormTarget::SyncTarget(id) => (
                format!("app-sync-target-row-{id}"),
                format!("app-sync-drawer-{id}"),
            ),
            SchemaFormTarget::Layout(id) => (
                format!("layouts-select-{id}"),
                format!("layouts-drawer-{id}"),
            ),
        };
        Disclosure::new(&key, expanded)
            .trigger_key(key.clone())
            .content_key(&drawer)
            .label(format!("{} settings", self.name))
            .trigger(trigger)
            .content_with(|| {
                col()
                    .w_full()
                    .min_w(0.0)
                    .px(12.0)
                    .pb(12.0)
                    .children(settings())
            })
            .on_toggle_tx(move |s: &mut SettingsState, tx| {
                toggle(s, &self.target, expanded);
                if !expanded {
                    // Switching away from a tall drawer can move this row offscreen.
                    tx.scroll_into_view_in("settings-page-scroll", &drawer);
                    tx.scroll_into_view_in("settings-page-scroll", &key);
                }
                tx.focus(&key, tx.by_keys() || tx.focus_visible());
            })
            .build_parts()
    }

    fn trigger(&self, look: &KylverLook, title: El) -> El {
        let c = &look.kit.c;
        let id = match &self.target {
            SchemaFormTarget::Extension(id)
            | SchemaFormTarget::SyncTarget(id)
            | SchemaFormTarget::Layout(id) => id,
        };
        let description = match self.description.trim() {
            "" => id.clone(),
            desc => format!("{desc} · {id}"),
        };
        let chevron = if self.expanded {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        };
        row()
            .min_w(0.0)
            .px(18.0)
            .py(14.0)
            .gap(look.space.md)
            .items_center()
            .hover(look.kit.alpha(c.bg_accent, 0.08))
            .press(c.pressed)
            .cursor(Cursor::Pointer)
            .focus_ring(2.0, -2.0, c.border_focus)
            .child(look.icon_el(chevron, 16.0, c.icon_accent))
            .child(
                col()
                    .grow(1.0)
                    .shrink()
                    .min_w(0.0)
                    .gap(3.0)
                    .child(title)
                    .child(
                        text(description)
                            .font(row_desc_font(look))
                            .color(c.text_muted)
                            .wrap(),
                    ),
            )
    }
}

fn toggle(state: &mut SettingsState, target: &SchemaFormTarget, expanded: bool) {
    state.open_choice = None;
    match (target, expanded) {
        (SchemaFormTarget::Extension(id), false) => state.select_extension(id),
        (SchemaFormTarget::SyncTarget(id), false) => state.select_sync_target(id),
        (SchemaFormTarget::Layout(id), false) => state.select_layout_plugin(id),
        (SchemaFormTarget::Extension(_), true) => {
            state.selected_extension_id = None;
            state.collapsed_extension_search = Some(state.search_query.content_revision());
        }
        (SchemaFormTarget::SyncTarget(_), true) => {
            state.selected_sync_target = None;
            state.collapsed_sync_search = Some(state.search_query.content_revision());
        }
        (SchemaFormTarget::Layout(_), true) => {
            state.selected_layout_id = None;
            state.collapsed_layout_search = Some(state.search_query.content_revision());
        }
    }
}

fn extension_key(id: &str) -> String {
    format!("extensions-select-{id}")
}

pub(super) fn reveal_extension(id: &str, tx: &mut Tx) {
    let key = extension_key(id);
    tx.scroll_center_in("settings-page-scroll", &key);
    tx.focus(key, tx.by_keys() || tx.focus_visible());
}
