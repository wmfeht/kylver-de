// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use rune::{El, col, row, text};

use super::btn_32;
use crate::controls::{
    BadgeTone, action_button, badge_pill, card_surface, readable_body_ink, row_desc_font,
    row_title_font,
};
use crate::host::DesktopWidgetCatalogEntry;
use crate::state::SettingsState;

pub(super) fn catalog_rows(state: &SettingsState, look: &KylverLook) -> Vec<Option<El>> {
    let entries = &state.desktop_widgets.snapshot.catalog;
    if entries.is_empty() {
        let c = &look.kit.c;
        let ink = readable_body_ink(look, c.bg_base, card_surface(look), c.text_base);
        return vec![Some(
            row()
                .key("settings-row-desktop-widgets-add")
                .w_full()
                .min_w(0.0)
                .px(look.space.lg)
                .py(look.space.md)
                .child(
                    text("No desktop widget packages discovered yet.")
                        .font(row_desc_font(look))
                        .color(ink)
                        .wrap(),
                ),
        )];
    }
    entries
        .iter()
        .map(|entry| Some(catalog_entry_row(state, look, entry)))
        .collect()
}

fn catalog_entry_row(
    state: &SettingsState,
    look: &KylverLook,
    entry: &DesktopWidgetCatalogEntry,
) -> El {
    let previewing = state.desktop_widgets.ui.preview_plugin_id.as_deref() == Some(&entry.id);
    row()
        .key(format!("desktop-widget-catalog-{}", entry.id))
        .w_full()
        .min_w(0.0)
        .px(look.space.lg)
        .py(look.space.md)
        .gap(look.space.md)
        .items_center()
        .flex_wrap()
        .child(catalog_entry_info(look, entry, previewing))
        .child(catalog_entry_actions(look, entry, previewing))
}

fn catalog_entry_info(
    look: &KylverLook,
    entry: &DesktopWidgetCatalogEntry,
    previewing: bool,
) -> El {
    let c = &look.kit.c;
    let title_ink = readable_body_ink(look, c.bg_base, card_surface(look), c.text_strong);
    let desc_ink = readable_body_ink(look, c.bg_base, card_surface(look), c.text_base);
    let origin = if entry.overrides_bundled {
        format!("{} (overrides bundled)", entry.source)
    } else {
        entry.source.clone()
    };
    let meta_line = format!("{} \u{00B7} v{} \u{00B7} {origin}", entry.id, entry.version);
    let mut info = col()
        .grow(1.0)
        .min_w(0.0)
        .gap(look.space.xxs)
        .child(
            row()
                .min_w(0.0)
                .gap(look.space.sm)
                .items_center()
                .flex_wrap()
                .child(
                    text(entry.name.clone())
                        .font(row_title_font(look))
                        .color(title_ink)
                        .wrap(),
                )
                .child(badge_pill(
                    look,
                    format!("v{}", entry.version),
                    BadgeTone::Muted,
                )),
        )
        .child(
            text(meta_line)
                .font(row_desc_font(look))
                .color(desc_ink)
                .wrap(),
        );

    if !entry.description.is_empty() {
        info = info.child(
            text(entry.description.clone())
                .font(row_desc_font(look))
                .color(desc_ink)
                .wrap(),
        );
    }
    if !entry.missing_permissions.is_empty() {
        let perms = format!("Needs approval: {}", entry.missing_permissions.join(", "));
        info = info.child(badge_pill(look, perms, BadgeTone::Warning));
    }
    if previewing {
        info = info.child(
            text("Preview uses deterministic offline fixtures and grants no permissions.")
                .font(row_desc_font(look))
                .color(desc_ink)
                .wrap(),
        );
    }
    info
}

fn catalog_entry_actions(
    look: &KylverLook,
    entry: &DesktopWidgetCatalogEntry,
    previewing: bool,
) -> El {
    let add_id = entry.id.clone();
    let preview_id = entry.id.clone();
    row()
        .min_w(0.0)
        .gap(look.space.sm)
        .items_center()
        .flex_wrap()
        .child(btn_32(action_button(
            look,
            format!("desktop-widget-preview-{}", entry.id),
            if previewing {
                "Hide preview"
            } else {
                "Preview"
            },
            Some(IconName::Eye),
            false,
            false,
            move |s, _| {
                if s.desktop_widgets.ui.preview_plugin_id.as_deref() == Some(preview_id.as_str()) {
                    s.desktop_widgets.ui.preview_plugin_id = None;
                } else {
                    s.desktop_widgets.ui.preview_plugin_id = Some(preview_id.clone());
                }
            },
        )))
        .child(btn_32(action_button(
            look,
            format!("desktop-widget-add-{}", entry.id),
            "Add",
            Some(IconName::Check),
            true,
            false,
            move |s, _| s.add_desktop_widget(&add_id),
        )))
}
