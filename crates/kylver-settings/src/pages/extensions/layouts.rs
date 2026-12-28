// SPDX-License-Identifier: MIT

mod thumbnail;

use std::collections::BTreeMap;

use kylver_kit::{IconName, KylverLook};
use kylver_luau::{FocusPolicy, SettingFieldSchema};
use kylver_services::EditorTarget;
use rune::{Color, Cursor, El, col, el, row, text};
use rune_kit::headless::Disclosure;
use serde_json::Value;

use self::thumbnail::layout_thumbnail;
use crate::controls::{
    action_button, card_surface, icon_button, panel_border, readable_body_ink, row_desc_font,
    row_title_font, small_medium_font, switch_control,
};
use crate::host::LayoutPluginSummary;
use crate::pages::plugin_drawer::expanded_id;
use crate::schema_form::{
    SchemaFormTarget, build_schema_rows, field_matches_query, schema_matches_query,
};
use crate::search::{SearchMeta, SearchQuery};
use crate::state::SettingsState;

const CARD_LEFT_INSET: f32 = 14.0;
const CHEVRON_SIZE: f32 = 16.0;
const TRIGGER_GAP: f32 = 14.0;
const THUMB_LEFT_INSET: f32 = CARD_LEFT_INSET + CHEVRON_SIZE + TRIGGER_GAP;
const CARD_RIGHT_INSET: f32 = 18.0;
const SCHEMA_ROW_LEFT_INSET: f32 = 18.0;

pub(super) const LAYOUTS_LIST_META: SearchMeta = SearchMeta::new(
    "extensions-layouts-list",
    "Window layouts",
    "Turn off a layout to hide it from the layout switcher.",
    "window layouts installed layout plugins master dwindle scroll floating bundled user override enable disable reload manifest.toml layout.luau",
);

pub(super) fn any_layout_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    LAYOUTS_LIST_META.matches(query) || state.layouts.iter().any(|l| layout_entry_matches(l, query))
}

fn layout_entry_matches(layout: &LayoutPluginSummary, query: &SearchQuery) -> bool {
    let focus_label = focus_policy_label(layout.focus_policy);
    let source_label = source_label(layout);
    let state_label = if layout.enabled {
        "enabled"
    } else {
        "disabled"
    };
    query.matches_fields(&[
        &layout.id,
        &layout.name,
        &layout.description,
        layout.icon.as_deref().unwrap_or(""),
        focus_label,
        source_label,
        state_label,
    ]) || schema_matches_query(&layout.settings_schema, query)
}

pub(super) fn header_actions(state: &SettingsState, look: &KylverLook, compact: bool) -> El {
    let folder_target = EditorTarget::Directory(state.diagnostics.layouts_dir.clone());
    let reload_btn = if compact {
        icon_button(
            look,
            "layouts-reload-button".to_owned(),
            "Reload layouts",
            IconName::Refresh,
            false,
            |s, _| s.reload_layouts(),
        )
    } else {
        action_button(
            look,
            "layouts-reload-button".to_owned(),
            "Reload layouts",
            Some(IconName::Refresh),
            false,
            false,
            |s, _| s.reload_layouts(),
        )
    };
    let folder_btn = icon_button(
        look,
        "layouts-open-folder-button".to_owned(),
        "Open layouts folder",
        IconName::FolderOpen,
        false,
        move |s, _| s.open_in_editor(&folder_target),
    );
    row()
        .gap(look.space.xs)
        .items_center()
        .child(reload_btn)
        .child(folder_btn)
}

pub(super) fn section_header(state: &SettingsState, look: &KylverLook, first: bool) -> El {
    let c = &look.kit.c;
    let backdrop = look.transparency.opaque(c.bg_base);
    let muted_ink = readable_body_ink(look, backdrop, Color::TRANSPARENT, c.text_muted);
    let total = state.layouts.len();
    let enabled = state.layouts.iter().filter(|l| l.enabled).count();
    let mut title_row = row()
        .key("layouts-heading-row")
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .gaps(4.0, look.space.md)
        .items_center()
        .child(
            text("Window layouts")
                .key("layouts-heading-title")
                .font(row_title_font(look))
                .color(c.text_strong)
                .grow(1.0)
                .shrink()
                .min_w(160.0),
        );
    if total > 0 {
        title_row = title_row.child(
            text(format!("{enabled} of {total} enabled"))
                .key("layouts-enabled-count")
                .font(small_medium_font(look))
                .color(muted_ink),
        );
    }
    col()
        .key("layouts-heading")
        .w_full()
        .min_w(0.0)
        .px(4.0)
        .pt(if first { 0.0 } else { 24.0 })
        .pb(12.0)
        .gap(2.0)
        .child(title_row)
        .child(
            text("Turn off a layout to hide it from the layout switcher.")
                .font(row_desc_font(look))
                .color(muted_ink)
                .wrap(),
        )
}

pub(super) fn layouts_list_section(
    state: &SettingsState,
    list_matches: bool,
    query: &SearchQuery,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let look = &state.look;
    let visible: Vec<&LayoutPluginSummary> = state
        .layouts
        .iter()
        .filter(|layout| list_matches || layout_entry_matches(layout, query))
        .collect();
    if !list_matches && visible.is_empty() {
        return None;
    }
    if visible.is_empty() {
        let backdrop = card_surface(look);
        let desc_ink = readable_body_ink(look, backdrop, Color::TRANSPARENT, look.kit.c.text_muted);
        let empty = row()
            .key("layouts-empty-state")
            .w_full()
            .min_w(0.0)
            .px(18.0)
            .py(18.0)
            .radius(look.round(10.0))
            .fill(backdrop)
            .border(1.0, panel_border(look))
            .child(
                text("No layout plugins found. Place custom layouts in ~/.config/kylver/layouts/ and click Reload layouts.")
                    .font(row_desc_font(look))
                    .color(desc_ink)
                    .wrap(),
            );
        return Some(col().w_full().min_w(0.0).child(empty));
    }

    let expanded = expanded_id(
        visible.iter().map(|layout| layout.id.as_str()),
        state.selected_layout_id.as_deref(),
        &state.search_query,
        state.nav.collapsed_layout_search,
    );
    let empty_query = SearchQuery::default();
    let filter = if list_matches { &empty_query } else { query };
    let mut stack = col().w_full().min_w(0.0).gap(look.space.md);
    for layout in visible {
        let spec = LayoutCardSpec {
            layout,
            open: expanded == Some(layout.id.as_str()),
            query: filter,
        };
        stack = stack.child(layout_card(state, spec, menu_layer));
    }
    Some(stack)
}

struct LayoutCardSpec<'a> {
    layout: &'a LayoutPluginSummary,
    open: bool,
    query: &'a SearchQuery,
}

fn layout_card(state: &SettingsState, spec: LayoutCardSpec<'_>, menu_layer: &mut Vec<El>) -> El {
    let LayoutCardSpec {
        layout,
        open,
        query,
    } = spec;
    let look = &state.look;
    let id = layout.id.clone();
    let select_key = format!("layouts-select-{}", layout.id);
    let drawer_key = format!("layouts-drawer-{}", layout.id);
    let trigger = layout_trigger(look, layout, open);
    let (trigger_el, drawer_el) = Disclosure::new(&select_key, open)
        .trigger_key(select_key.clone())
        .content_key(&drawer_key)
        .label(format!("{} details", layout.name))
        .trigger(trigger)
        .content_with(|| layout_drawer_body(state, layout, query, menu_layer))
        .on_toggle_tx(move |s: &mut SettingsState, tx| {
            s.open_choice = None;
            if open {
                s.selected_layout_id = None;
                s.nav.collapsed_layout_search = Some(s.search_query.content_revision());
            } else {
                s.select_layout_plugin(&id);
                tx.scroll_into_view_in("settings-page-scroll", &drawer_key);
                tx.scroll_into_view_in("settings-page-scroll", &select_key);
            }
            tx.focus(&select_key, tx.by_keys() || tx.focus_visible());
        })
        .build_parts();

    let header_row = row()
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .gaps(0.0, 0.0)
        .items_center()
        .child(trigger_el.grow(1.0).shrink().min_w(210.0))
        .child(layout_enable_control(look, layout));

    col()
        .key(format!("layouts-row-{}", layout.id))
        .w_full()
        .min_w(0.0)
        .clip_rounded(look.round(10.0))
        .radius(look.round(10.0))
        .fill(card_surface(look))
        .border(1.0, panel_border(look))
        .child(header_row)
        .children(drawer_el)
}

fn layout_trigger(look: &KylverLook, layout: &LayoutPluginSummary, open: bool) -> El {
    let c = &look.kit.c;
    let backdrop = card_surface(look);
    let chevron_ink = readable_body_ink(look, backdrop, Color::TRANSPARENT, c.text_muted);
    let title_ink = if layout.enabled {
        readable_body_ink(look, backdrop, Color::TRANSPARENT, c.text_strong)
    } else {
        readable_body_ink(look, backdrop, Color::TRANSPARENT, c.text_base)
    };
    let desc_ink = readable_body_ink(look, backdrop, Color::TRANSPARENT, c.text_muted);
    let chevron = if open {
        IconName::ChevronDown
    } else {
        IconName::ChevronRight
    };

    let mut copy = col().grow(1.0).shrink().min_w(140.0).gap(3.0).child(
        text(layout.name.clone())
            .truncate()
            .font(row_title_font(look))
            .color(title_ink),
    );
    if !layout.description.trim().is_empty() {
        copy = copy.child(
            text(layout.description.clone())
                .font(row_desc_font(look))
                .color(desc_ink)
                .wrap(),
        );
    }

    row()
        .min_w(0.0)
        .pl(CARD_LEFT_INSET)
        .pr(12.0)
        .py(16.0)
        .gap(TRIGGER_GAP)
        .items_center()
        .hover(look.kit.alpha(c.bg_accent, 0.08))
        .press(c.pressed)
        .cursor(Cursor::Pointer)
        .focus_ring(2.0, -2.0, c.border_focus)
        .child(look.icon_el(chevron, CHEVRON_SIZE, chevron_ink))
        .child(layout_thumbnail(look, &layout.id, layout.enabled))
        .child(copy)
}

fn layout_enable_control(look: &KylverLook, layout: &LayoutPluginSummary) -> El {
    let backdrop = card_surface(look);
    let status_ink = readable_body_ink(look, backdrop, Color::TRANSPARENT, look.kit.c.text_muted);
    let status_text = if layout.enabled {
        "Enabled"
    } else {
        "Disabled"
    };
    let id = layout.id.clone();
    let toggle = switch_control(
        look,
        format!("layouts-toggle-{}", layout.id),
        &format!("Enable {}", layout.name),
        layout.enabled,
        false,
        move |s, on, _| s.set_layout_enabled(&id, on),
    );

    row()
        .key(format!("layouts-enable-{}", layout.id))
        .gap(10.0)
        .pl(THUMB_LEFT_INSET)
        .pr(CARD_RIGHT_INSET)
        .py(14.0)
        .items_center()
        .child(
            text(status_text)
                .key(format!("layouts-status-{}", layout.id))
                .font(small_medium_font(look))
                .color(status_ink)
                .a11y_hidden(),
        )
        .child(toggle)
}

fn inset_divider(look: &KylverLook, key: Option<String>) -> El {
    let mut rule = el().w_full().h(1.0).fill(panel_border(look));
    if let Some(k) = key {
        rule = rule.key(k);
    }
    col()
        .w_full()
        .min_w(0.0)
        .pl(THUMB_LEFT_INSET)
        .pr(CARD_RIGHT_INSET)
        .child(rule)
}

fn layout_drawer_body(
    state: &SettingsState,
    layout: &LayoutPluginSummary,
    query: &SearchQuery,
    menu_layer: &mut Vec<El>,
) -> El {
    let look = &state.look;
    let mut body = col().w_full().min_w(0.0).child(inset_divider(
        look,
        Some(format!("layouts-drawer-divider-{}", layout.id)),
    ));

    let option_rows = layout_option_rows(state, layout, query, menu_layer);
    if !option_rows.is_empty() {
        let mut options_block = col()
            .key(format!("layouts-options-{}", layout.id))
            .w_full()
            .min_w(0.0);
        for (idx, item) in option_rows.into_iter().enumerate() {
            if idx > 0 {
                options_block = options_block.child(inset_divider(look, None));
            }
            let aligned = col()
                .w_full()
                .min_w(0.0)
                .pl(THUMB_LEFT_INSET - SCHEMA_ROW_LEFT_INSET)
                .child(item);
            options_block = options_block.child(aligned);
        }
        body = body
            .child(options_block)
            .child(inset_divider(look, None))
            .child(layout_file_actions_row(look, layout));
    } else {
        body = body.child(layout_file_actions_row(look, layout));
    }
    body
}

fn layout_option_rows(
    state: &SettingsState,
    layout: &LayoutPluginSummary,
    query: &SearchQuery,
    menu_layer: &mut Vec<El>,
) -> Vec<El> {
    if layout.settings_schema.is_empty() {
        return Vec::new();
    }
    let layout_matches =
        query.is_empty() || query.matches_fields(&[&layout.name, &layout.id, &layout.description]);
    let visible_fields: Vec<&SettingFieldSchema> = layout
        .settings_schema
        .iter()
        .filter(|field| layout_matches || field_matches_query(field, query))
        .collect();
    if visible_fields.is_empty() {
        return Vec::new();
    }
    let values: BTreeMap<String, Value> = layout
        .defaults
        .keys()
        .filter_map(|k| layout.default_json(k).map(|v| (k.clone(), v)))
        .collect();
    let target = SchemaFormTarget::Layout(layout.id.clone());
    build_schema_rows(
        state,
        &state.look,
        &target,
        &visible_fields,
        &|key| values.get(key),
        Some(layout.script_target.clone()),
        menu_layer,
    )
    .into_iter()
    .flatten()
    .collect()
}

fn layout_file_actions_row(look: &KylverLook, layout: &LayoutPluginSummary) -> El {
    let c = &look.kit.c;
    let backdrop = card_surface(look);
    let title_ink = readable_body_ink(look, backdrop, Color::TRANSPARENT, c.text_strong);
    let meta_ink = readable_body_ink(look, backdrop, Color::TRANSPARENT, c.text_muted);
    let manifest_target = layout.manifest_target.clone();
    let script_target = layout.script_target.clone();
    let edit_script = action_button(
        look,
        format!("layouts-drawer-edit-script-{}", layout.id),
        format!("Edit {}", layout.entry_file),
        Some(IconName::Code),
        false,
        false,
        move |s, _| s.open_in_editor(&script_target),
    );
    let edit_manifest = action_button(
        look,
        format!("layouts-drawer-edit-manifest-{}", layout.id),
        "Edit manifest.toml",
        Some(IconName::FileText),
        false,
        false,
        move |s, _| s.open_in_editor(&manifest_target),
    );
    let file_actions = row()
        .gap(8.0)
        .flex_wrap()
        .min_w(0.0)
        .max_w_full()
        .items_center()
        .child(edit_script)
        .child(edit_manifest);

    let copy = col()
        .grow(1.0)
        .shrink()
        .min_w(180.0)
        .gap(3.0)
        .child(
            text("Layout files")
                .font(row_title_font(look))
                .color(title_ink),
        )
        .child(
            text(metadata_line(layout))
                .font(row_desc_font(look))
                .color(meta_ink)
                .wrap(),
        );

    row()
        .key(format!("layouts-files-{}", layout.id))
        .w_full()
        .min_w(0.0)
        .pl(THUMB_LEFT_INSET)
        .pr(CARD_RIGHT_INSET)
        .py(15.0)
        .flex_wrap()
        .gaps(10.0, look.space.lg)
        .items_center()
        .child(copy)
        .child(file_actions)
}

fn metadata_line(layout: &LayoutPluginSummary) -> String {
    let mut parts = vec![layout.id.as_str()];
    let version = if layout.version.trim().is_empty() {
        None
    } else {
        Some(format!("v{}", layout.version.trim()))
    };
    if let Some(ref v) = version {
        parts.push(v.as_str());
    }
    parts.push(source_label(layout));
    parts.join(" \u{00B7} ")
}

const fn source_label(layout: &LayoutPluginSummary) -> &'static str {
    match (layout.is_bundled, layout.is_override) {
        (true, true) => "Override",
        (true, false) => "Bundled",
        (false, _) => "User",
    }
}

const fn focus_policy_label(policy: FocusPolicy) -> &'static str {
    match policy {
        FocusPolicy::Hover => "Hover focus",
        FocusPolicy::Click => "Click focus",
    }
}
