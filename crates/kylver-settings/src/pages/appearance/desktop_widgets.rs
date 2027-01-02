// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use rune::{El, col, row, text};

use crate::controls::{
    BadgeTone, RowSpec, action_button, badge_pill, card_surface, group_card,
    keyed_draft_text_field, mono_font, option_row, readable_body_ink, row_desc_font,
    row_title_font, switch_row,
};
use crate::search::{SearchMeta, SearchQuery};
use crate::search_results::{HitSpec, SearchResult, on_off};
use crate::state::{SettingsPage, SettingsState};

mod catalog;
mod permissions;
mod placements;

const DESKTOP_WIDGETS_META: SearchMeta = SearchMeta::new(
    "desktop-widgets",
    "Desktop widgets",
    "Place declarative Luau widgets on the desktop wallpaper and manage their permissions.",
    "desktop widgets wallpaper clock monitor motif edit add export import",
);
const PAUSE_ANIMATIONS_META: SearchMeta = SearchMeta::new(
    "desktop-widgets-pause-animations",
    "Pause desktop animations",
    "Freeze decorative desktop widget loops and snap finite transitions to their targets.",
    "desktop widgets pause animations motion freeze reduced",
);
const EDIT_WIDGETS_META: SearchMeta = SearchMeta::new(
    "desktop-widgets-edit",
    "Edit desktop widgets",
    "Open the shell placement editor to arrange, resize, align, or reorder desktop widgets.",
    "desktop widgets edit placement editor arrange move resize",
);
const PERMISSIONS_META: SearchMeta = SearchMeta::new(
    "desktop-widgets-permissions",
    "Desktop widget permissions",
    "Review Allow, Deny, and Revoke grants and redacted audit outcomes for desktop widgets.",
    "desktop widgets permissions grants allow deny revoke audit log",
);
const ADD_WIDGET_META: SearchMeta = SearchMeta::new(
    "desktop-widgets-add",
    "Add desktop widget",
    "Browse installed desktop widget packages, versions, and required permissions.",
    "desktop widgets add catalog package preview install",
);
const IMPORT_EXPORT_META: SearchMeta = SearchMeta::new(
    "desktop-widgets-import-export",
    "Import or export widget settings",
    "Share sanitized appearance settings without output IDs, paths, or permission grants.",
    "desktop widgets import export share settings sanitized",
);

const ALL_METAS: &[SearchMeta] = &[
    DESKTOP_WIDGETS_META,
    PAUSE_ANIMATIONS_META,
    EDIT_WIDGETS_META,
    PERMISSIONS_META,
    ADD_WIDGET_META,
    IMPORT_EXPORT_META,
];

#[must_use]
pub(super) fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    if query.is_empty() || ALL_METAS.iter().any(|m| m.matches(query)) {
        return true;
    }
    let snap = &state.desktop_widgets.snapshot;
    snap.catalog
        .iter()
        .any(|p| query.matches_fields(&[&p.id, &p.name, &p.description]))
        || snap
            .placements
            .iter()
            .any(|p| query.matches_fields(&[&p.id, &p.plugin, &p.output, &p.health_status]))
        || snap
            .permission_rules
            .iter()
            .any(|r| query.matches_fields(&[&r.placement_id, &r.rule_id, &r.decision, &r.detail]))
}

#[must_use]
pub(super) fn search_hits(state: &SettingsState, query: &SearchQuery) -> Vec<SearchResult> {
    if query.is_empty() {
        return Vec::new();
    }
    let snap = &state.desktop_widgets.snapshot;
    let mut hits = Vec::new();
    if PAUSE_ANIMATIONS_META.matches(query) {
        hits.push(hit(
            PAUSE_ANIMATIONS_META,
            on_off(snap.pause_animations).to_owned(),
            format!("settings-switch-{}", PAUSE_ANIMATIONS_META.id),
        ));
    }
    if EDIT_WIDGETS_META.matches(query) {
        hits.push(hit(
            EDIT_WIDGETS_META,
            if snap.editing { "Editing" } else { "Ready" }.to_owned(),
            "desktop-widgets-edit-btn".to_owned(),
        ));
    }
    if PERMISSIONS_META.matches(query) {
        hits.push(hit(
            PERMISSIONS_META,
            format!("{} rules", snap.permission_rules.len()),
            "desktop-widgets-permissions-btn".to_owned(),
        ));
    }
    if ADD_WIDGET_META.matches(query) {
        hits.push(hit(
            ADD_WIDGET_META,
            format!("{} available", snap.catalog.len()),
            "desktop-widgets-add-btn".to_owned(),
        ));
    }
    if IMPORT_EXPORT_META.matches(query) {
        hits.push(hit(
            IMPORT_EXPORT_META,
            "Settings JSON".to_owned(),
            "desktop-widgets-import-btn".to_owned(),
        ));
    }
    hits.extend(placement_hits(state, query));
    hits
}

fn hit(meta: SearchMeta, value: String, focus_key: String) -> SearchResult {
    let scroll_key = match meta.id {
        "desktop-widgets-pause-animations" => format!("settings-row-{}", meta.id),
        _ => format!("settings-row-{}", DESKTOP_WIDGETS_META.id),
    };
    SearchResult::from_spec(HitSpec {
        id: meta.id.to_owned(),
        page: SettingsPage::Appearance,
        destination: "Appearance \u{00B7} Desktop widgets".into(),
        title: meta.label.to_owned(),
        current_value: value,
        scroll_key,
        focus_key,
    })
}

fn placement_hits(state: &SettingsState, query: &SearchQuery) -> Vec<SearchResult> {
    state
        .desktop_widgets
        .snapshot
        .placements
        .iter()
        .filter(|p| query.matches_fields(&[&p.id, &p.plugin, &p.output, &p.health_status]))
        .map(|p| {
            let status = if p.parked {
                "Parked"
            } else if !p.enabled {
                "Disabled"
            } else {
                p.health_status.as_str()
            };
            SearchResult::from_spec(HitSpec {
                id: format!("desktop-widget-{}", p.id),
                page: SettingsPage::Appearance,
                destination: "Appearance \u{00B7} Desktop widgets".into(),
                title: p.id.clone(),
                current_value: status.to_owned(),
                scroll_key: format!("desktop-widget-row-{}", p.id),
                focus_key: format!("desktop-widget-toggle-{}", p.id),
            })
        })
        .collect()
}

pub(super) fn btn_32(el: El) -> El {
    el.min_h(32.0)
}

#[must_use]
pub(super) fn section(state: &SettingsState, look: &KylverLook, query: &SearchQuery) -> Option<El> {
    if !matches_query(state, query) {
        return None;
    }
    let snap = &state.desktop_widgets.snapshot;
    let ui = &state.desktop_widgets.ui;

    let mut rows: Vec<Option<El>> = Vec::new();
    rows.push(Some(header_controls_row(state, look)));
    rows.push(Some(switch_row(
        look,
        PAUSE_ANIMATIONS_META.row_spec(),
        snap.pause_animations,
        |s, on, _| s.set_desktop_animations_paused(on),
    )));

    if let Some(err) = &snap.error {
        rows.push(Some(status_notice_row(
            look,
            "Desktop widget service unavailable",
            err,
            BadgeTone::Warning,
        )));
    }

    if ui.permissions_open {
        rows.extend(permissions::subview_rows(state, look));
    } else {
        rows.extend(widget_body_rows(state, look));
    }

    if ui.import_open || ui.export_output.is_some() {
        rows.push(Some(import_export_row(state, look)));
    }

    group_card(look, rows)
}

fn widget_body_rows(state: &SettingsState, look: &KylverLook) -> Vec<Option<El>> {
    let mut rows = Vec::new();
    let catalog_open = state.desktop_widgets.ui.catalog_open;
    if catalog_open {
        rows.extend(catalog::catalog_rows(state, look));
    }
    if state.desktop_widgets.snapshot.placements.is_empty() {
        if !catalog_open {
            rows.push(Some(empty_state_row(state, look)));
        }
    } else {
        rows.extend(placements::placement_rows(state, look));
    }
    rows
}

fn header_controls_row(state: &SettingsState, look: &KylverLook) -> El {
    let c = &look.kit.c;
    let title_ink = readable_body_ink(look, c.bg_base, card_surface(look), c.text_strong);
    let desc_ink = readable_body_ink(look, c.bg_base, card_surface(look), c.text_base);
    col()
        .key(format!("settings-row-{}", DESKTOP_WIDGETS_META.id))
        .w_full()
        .min_w(0.0)
        .px(look.space.lg)
        .py(look.space.md)
        .gap(look.space.sm)
        .child(
            text(DESKTOP_WIDGETS_META.label)
                .font(row_title_font(look))
                .color(title_ink)
                .wrap(),
        )
        .child(
            text(DESKTOP_WIDGETS_META.description)
                .font(row_desc_font(look))
                .color(desc_ink)
                .wrap(),
        )
        .child(header_action_strip(state, look))
}

fn header_action_strip(state: &SettingsState, look: &KylverLook) -> El {
    let ui = &state.desktop_widgets.ui;
    let available = state.desktop_widgets.snapshot.available;
    let add_label = if ui.catalog_open {
        "Hide catalog"
    } else {
        "Add widget"
    };
    let perm_label = if ui.permissions_open {
        "Back to widgets"
    } else {
        "Permissions"
    };
    let highlight_add =
        !ui.permissions_open && state.desktop_widgets.snapshot.placements.is_empty();
    row()
        .w_full()
        .min_w(0.0)
        .gap(look.space.sm)
        .items_center()
        .flex_wrap()
        .child(btn_32(action_button(
            look,
            "desktop-widgets-add-btn".to_owned(),
            add_label,
            Some(IconName::Launcher),
            highlight_add,
            !available,
            |s, _| {
                s.desktop_widgets.ui.permissions_open = false;
                s.desktop_widgets.ui.catalog_open = !s.desktop_widgets.ui.catalog_open;
            },
        )))
        .child(btn_32(action_button(
            look,
            "desktop-widgets-edit-btn".to_owned(),
            "Edit desktop widgets",
            Some(IconName::Pencil),
            false,
            !available,
            |s, _| s.open_desktop_widget_editor(),
        )))
        .child(btn_32(action_button(
            look,
            "desktop-widgets-permissions-btn".to_owned(),
            perm_label,
            Some(IconName::Lock),
            false,
            false,
            |s, _| {
                s.desktop_widgets.ui.permissions_open = !s.desktop_widgets.ui.permissions_open;
            },
        )))
        .child(btn_32(action_button(
            look,
            "desktop-widgets-import-btn".to_owned(),
            "Import",
            Some(IconName::Download),
            false,
            !available,
            |s, _| {
                s.desktop_widgets.ui.import_open = !s.desktop_widgets.ui.import_open;
            },
        )))
}

fn empty_state_row(state: &SettingsState, look: &KylverLook) -> El {
    let spec = RowSpec::new(
        "desktop-widgets-empty",
        "No desktop widgets",
        "Add a bundled clock, CPU monitor, or breathing motif. An empty desktop runs zero widget surfaces, VMs, or timers.",
    );
    option_row(
        look,
        spec,
        btn_32(action_button(
            look,
            "desktop-widgets-empty-add-btn".to_owned(),
            "Add widget",
            Some(IconName::Launcher),
            true,
            !state.desktop_widgets.snapshot.available,
            |s, _| {
                s.desktop_widgets.ui.catalog_open = true;
            },
        )),
    )
}

fn status_notice_row(look: &KylverLook, title: &str, detail: &str, tone: BadgeTone) -> El {
    let c = &look.kit.c;
    let ink = readable_body_ink(look, c.bg_base, card_surface(look), c.text_base);
    row()
        .w_full()
        .min_w(0.0)
        .px(look.space.lg)
        .py(look.space.md)
        .gap(look.space.sm)
        .items_center()
        .flex_wrap()
        .child(badge_pill(look, title, tone))
        .child(
            text(detail.to_owned())
                .font(row_desc_font(look))
                .color(ink)
                .wrap()
                .grow(1.0),
        )
}

fn import_export_row(state: &SettingsState, look: &KylverLook) -> El {
    let c = &look.kit.c;
    let title_ink = readable_body_ink(look, c.bg_base, card_surface(look), c.text_strong);
    let desc_ink = readable_body_ink(look, c.bg_base, card_surface(look), c.text_base);
    let ui = &state.desktop_widgets.ui;

    let mut body = col()
        .key(format!("settings-row-{}", IMPORT_EXPORT_META.id))
        .w_full()
        .min_w(0.0)
        .px(look.space.lg)
        .py(look.space.md)
        .gap(look.space.sm)
        .child(
            text("Appearance settings export / import")
                .font(row_title_font(look))
                .color(title_ink)
                .wrap(),
        )
        .child(
            text("Output IDs, paths, live data, and permission grants are stripped automatically.")
                .font(row_desc_font(look))
                .color(desc_ink)
                .wrap(),
        );

    if let Some(exported) = &ui.export_output {
        body = body.child(
            col()
                .w_full()
                .min_w(0.0)
                .padding(look.space.sm)
                .radius(look.round(6.0))
                .fill(c.bg_base)
                .child(
                    text(exported.clone())
                        .font(mono_font(look))
                        .color(desc_ink)
                        .wrap(),
                ),
        );
    }

    if ui.import_open {
        body = body.child(import_controls_row(
            state,
            look,
            state.import_preview_matches_draft(),
        ));
        if let Some(preview) = &ui.import_preview {
            body = body.child(
                text(preview.clone())
                    .font(mono_font(look))
                    .color(desc_ink)
                    .wrap(),
            );
        }
    }

    body
}

fn import_controls_row(state: &SettingsState, look: &KylverLook, preview_valid: bool) -> El {
    let field = keyed_draft_text_field(
        state,
        look,
        crate::state::IMPORT_DRAFT_KEY.to_owned(),
        "Sanitized export JSON".to_owned(),
        "Paste exported widget JSON".to_owned(),
        280.0,
    );
    row()
        .w_full()
        .min_w(0.0)
        .gap(look.space.sm)
        .items_center()
        .flex_wrap()
        .child(field)
        .child(btn_32(action_button(
            look,
            "desktop-widgets-import-preview-btn".to_owned(),
            "Preview import",
            Some(IconName::Eye),
            false,
            !state.desktop_widgets.snapshot.available,
            |s, _| s.preview_import_desktop_widget(),
        )))
        .child(btn_32(action_button(
            look,
            "desktop-widgets-import-confirm-btn".to_owned(),
            "Apply import",
            Some(IconName::Check),
            preview_valid,
            !preview_valid || !state.desktop_widgets.snapshot.available,
            |s, _| s.confirm_import_desktop_widget(),
        )))
}
