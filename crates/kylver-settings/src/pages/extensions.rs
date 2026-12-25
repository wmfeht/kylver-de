// SPDX-License-Identifier: MIT

//! Page 6: Extensions & Scripts — programmatic Luau layout & decoration script selectors with
//! 1-click editor handoff, installed shell extensions list with health badges & collapsible error
//! tracebacks, and schema-driven native settings controls in each extension's drawer.

mod layouts;

use std::borrow::Cow;

use kylver_kit::{IconName, KylverLook};
use kylver_luau::SettingFieldSchema;
use kylver_services::EditorTarget;
use rune::{El, col, row, text};

use super::plugin_drawer::{PluginRow, expanded_id};
use crate::controls::{
    BadgeTone, ChoiceOption, ChoiceSpec, RowSpec, action_button, badge_pill, choice_menu,
    group_card, icon_button, mono_font, option_row, row_desc_font, row_title_font, section_heading,
    switch_control,
};
use crate::host::{ExtensionHealth, ExtensionSettingsDescriptor, format_theme_display_name};
use crate::schema_form::{
    SchemaFormTarget, build_schema_rows, field_matches_query, schema_matches_query,
};
use crate::search::{SearchMeta, SearchQuery};
use crate::search_results::{HitSpec, SearchResult};
use crate::state::{SettingsPage, SettingsState};

/// Searchable keywords for global settings search across the Extensions & Scripts page.
pub const SEARCH_KEYWORDS: &str = "extensions scripts luau plugins layouts decorations master dwindle scroll floating reload edit schema settings error traceback bundled user override focus policy hover click workspace layouts.toml manifest.toml";

const WINDOW_LAYOUTS_META: SearchMeta = SearchMeta::new(
    "extensions-window-layouts",
    "Window Layouts",
    "Select the active workspace tiling algorithm or edit its layout.luau script.",
    "programmatic luau scripts window layout layouts tiling master dwindle scroll floating folder edit active layout open layouts folder extensions scripts",
);
const WINDOW_DECORATIONS_META: SearchMeta = SearchMeta::new(
    "extensions-window-decorations",
    "Window Decorations",
    "Switch native Rune SSD decoration packs or edit decoration.luau directly.",
    "programmatic luau scripts window decorations pack chrome ssd reload edit active pack decoration.luau",
);
const EXTENSIONS_LIST_META: SearchMeta = SearchMeta::new(
    "extensions-list",
    "Installed Shell Extensions",
    "No shell extensions found. Place Luau extensions in ~/.config/kylver/extensions/ to extend the desktop.",
    "installed shell extensions plugins luau enable disable reload error traceback schema settings",
);

#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    matches_query(state, &SearchQuery::parse(needle))
}

#[must_use]
pub fn search_hits(state: &SettingsState, query: &SearchQuery) -> Vec<SearchResult> {
    if query.is_empty() {
        return Vec::new();
    }
    let mut hits = Vec::new();
    if layout_matches(state, query) {
        let active_label = format_layout_label(&state.diagnostics.active_layout);
        hits.push(SearchResult::from_spec(HitSpec {
            id: WINDOW_LAYOUTS_META.id.to_owned(),
            page: SettingsPage::Extensions,
            destination: "Extensions \u{00B7} Layouts".into(),
            title: WINDOW_LAYOUTS_META.label.to_owned(),
            current_value: active_label,
            scroll_key: "settings-row-extensions-window-layouts".to_owned(),
            focus_key: "settings-choice-extensions-active-layout-toggle".to_owned(),
        }));
    }
    if decoration_matches(state, query) {
        let active_deco = state.diagnostics.active_decoration.as_str();
        let deco_label = state
            .decorations
            .iter()
            .find(|d| d.id == active_deco)
            .map_or_else(|| format_layout_label(active_deco), |d| d.name.clone());
        hits.push(SearchResult::from_spec(HitSpec {
            id: WINDOW_DECORATIONS_META.id.to_owned(),
            page: SettingsPage::Extensions,
            destination: "Extensions \u{00B7} Decorations".into(),
            title: WINDOW_DECORATIONS_META.label.to_owned(),
            current_value: deco_label,
            scroll_key: "settings-row-extensions-window-decorations".to_owned(),
            focus_key: "settings-choice-extensions-active-decoration-toggle".to_owned(),
        }));
    }
    for ext in &state.extensions {
        if extension_matches(ext, query) {
            hits.push(
                SearchResult::from_spec(HitSpec {
                    id: format!("extension-{}", ext.id),
                    page: SettingsPage::Extensions,
                    destination: "Extensions \u{00B7} Plugins".into(),
                    title: ext.name.clone(),
                    current_value: if ext.enabled { "Enabled" } else { "Disabled" }.to_owned(),
                    scroll_key: format!("extensions-row-{}", ext.id),
                    focus_key: format!("extensions-toggle-{}", ext.id),
                })
                .with_extension(ext.id.clone()),
            );
        }
    }
    hits
}

fn any_layout_section_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    layout_matches(state, query)
        || layouts::any_layout_matches(state, query)
        || layouts::WORKSPACE_LAYOUTS_META.matches(query)
}

#[must_use]
pub fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    if query.is_empty() {
        return true;
    }
    if any_layout_section_matches(state, query) || decoration_matches(state, query) {
        return true;
    }
    EXTENSIONS_LIST_META.matches(query)
        || state
            .extensions
            .iter()
            .any(|ext| extension_matches(ext, query))
}

fn layout_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    let active_id = state.diagnostics.active_layout.as_str();
    let active_label = format_layout_label(active_id);
    if WINDOW_LAYOUTS_META.matches_with(query, &[active_id, &active_label]) {
        return true;
    }
    state.diagnostics.available_layouts.iter().any(|id| {
        let label = format_layout_label(id);
        WINDOW_LAYOUTS_META.matches_with(query, &[id.as_str(), &label])
    })
}

fn decoration_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    if WINDOW_DECORATIONS_META.matches(query) {
        return true;
    }
    state
        .decorations
        .iter()
        .any(|d| WINDOW_DECORATIONS_META.matches_with(query, &[&d.id, &d.name]))
}

fn extension_matches(ext: &ExtensionSettingsDescriptor, query: &SearchQuery) -> bool {
    query.matches_fields(&[&ext.id, &ext.name, &ext.description])
        || schema_matches_query(&ext.settings_schema, query)
}

/// Resolves the safe copy-on-edit [`EditorTarget`] for a shell extension's entry `.luau` script.
#[must_use]
pub fn extension_editor_target(
    state: &SettingsState,
    ext: &ExtensionSettingsDescriptor,
) -> EditorTarget {
    let entry = if ext.entry_file.trim().is_empty() {
        "init.luau".to_owned()
    } else {
        ext.entry_file.clone()
    };

    if let Some(user_dir) = &ext.user_dir {
        let user_file = user_dir.join(&entry);
        if user_file.is_file() || ext.bundled_dir.is_none() {
            return EditorTarget::File(user_file);
        }
        if let Some(bundled_dir) = &ext.bundled_dir {
            return EditorTarget::BundledPlugin {
                bundled_dir: bundled_dir.clone(),
                user_dir: user_dir.clone(),
                entry_file: entry,
            };
        }
    }

    if let Some(bundled_dir) = &ext.bundled_dir {
        return EditorTarget::BundledPlugin {
            bundled_dir: bundled_dir.clone(),
            user_dir: state.diagnostics.extensions_dir.join(&ext.id),
            entry_file: entry,
        };
    }

    EditorTarget::File(state.diagnostics.extensions_dir.join(&ext.id).join(entry))
}

#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let query = SearchQuery::parse(&state.search_query.text);

    let mut out = Vec::new();
    if let Some(card) = scripts_section(state, &query, menu_layer) {
        out.push(section_heading(look, "PROGRAMMATIC LUAU SCRIPTS", true).key("scripts-heading"));
        out.push(card.key("scripts-card"));
    }

    let layouts_list_matches = layouts::LAYOUTS_LIST_META.matches(&query);
    if let Some(card) =
        layouts::layouts_list_section(state, layouts_list_matches, &query, menu_layer)
    {
        out.push(section_heading(look, "INSTALLED LAYOUTS", out.is_empty()).key("layouts-heading"));
        out.push(card.key("layouts-card"));
    }

    if let Some(card) = layouts::workspace_layouts_section(state, &query, menu_layer) {
        out.push(
            section_heading(look, "PER-WORKSPACE LAYOUTS", out.is_empty())
                .key("workspace-layouts-heading"),
        );
        out.push(card.key("workspace-layouts-card"));
    }

    let ext_list_matches = EXTENSIONS_LIST_META.matches(&query);
    if let Some(card) = extensions_list_section(state, ext_list_matches, &query, menu_layer) {
        out.push(
            section_heading(look, "INSTALLED SHELL EXTENSIONS", out.is_empty())
                .key("extensions-heading"),
        );
        out.push(card.key("extensions-card"));
    }

    out
}

fn scripts_section(
    state: &SettingsState,
    query: &SearchQuery,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let mut rows = Vec::new();

    if layout_matches(state, query) {
        rows.push(Some(layout_row(state, menu_layer)));
    }
    if decoration_matches(state, query) {
        rows.push(Some(decoration_row(state, menu_layer)));
    }
    group_card(&state.look, rows)
}

fn layout_picker(state: &SettingsState, menu_layer: &mut Vec<El>) -> El {
    let look = &state.look;
    let active_layout = state.diagnostics.active_layout.clone();
    let active_display = format_layout_label(&active_layout);

    let options: Vec<ChoiceOption> = state
        .diagnostics
        .available_layouts
        .iter()
        .map(|id| {
            let layout_id = id.clone();
            let selected = *id == active_layout;
            ChoiceOption::new(format_layout_label(id), selected, move |s, _| {
                s.set_layout(&layout_id);
            })
        })
        .collect();

    choice_menu(
        state,
        look,
        ChoiceSpec {
            id: Cow::Borrowed("extensions-active-layout"),
            title: Cow::Borrowed("Window layout"),
            current: active_display,
            disabled: options.is_empty(),
            options,
        },
        menu_layer,
    )
}

fn layout_target(state: &SettingsState) -> EditorTarget {
    let active_layout = &state.diagnostics.active_layout;
    let layout_slug = active_layout
        .strip_prefix("kylver.")
        .unwrap_or(active_layout);
    state
        .luau_configs
        .iter()
        .find(|cfg| {
            cfg.kind == "layout"
                && (cfg.id == *active_layout || cfg.id == format!("kylver.{layout_slug}"))
        })
        .map_or_else(
            || {
                EditorTarget::File(
                    state
                        .diagnostics
                        .layouts_dir
                        .join(layout_slug)
                        .join("layout.luau"),
                )
            },
            |cfg| cfg.target.clone(),
        )
}

fn layout_row(state: &SettingsState, menu_layer: &mut Vec<El>) -> El {
    let look = &state.look;
    let picker = layout_picker(state, menu_layer);
    let edit_target = layout_target(state);
    let edit_btn = action_button(
        look,
        "extensions-edit-active-layout".to_owned(),
        "Edit Active Layout",
        Some(IconName::Code),
        false,
        false,
        move |s, _| s.open_in_editor(&edit_target),
    );

    let folder_target = EditorTarget::Directory(state.diagnostics.layouts_dir.clone());
    let folder_btn = icon_button(
        look,
        "extensions-open-layouts-folder".to_owned(),
        "Open Layouts Folder",
        IconName::FolderOpen,
        false,
        move |s, _| s.open_in_editor(&folder_target),
    );

    let controls = row()
        .gaps(6.0, 8.0)
        .flex_wrap()
        .min_w(0.0)
        .max_w_full()
        .items_center()
        .child(picker)
        .child(edit_btn)
        .child(folder_btn);

    option_row(look, WINDOW_LAYOUTS_META.row_spec(), controls)
}

fn decoration_picker(state: &SettingsState, menu_layer: &mut Vec<El>) -> (El, EditorTarget) {
    let look = &state.look;
    let active_deco = state.diagnostics.active_decoration.clone();
    let active_pack = state.decorations.iter().find(|d| d.id == active_deco);
    let active_label = active_pack.map_or_else(
        || format_layout_label(&active_deco),
        |pack| pack.name.clone(),
    );

    let options: Vec<ChoiceOption> = state
        .decorations
        .iter()
        .map(|pack| {
            let pack_id = pack.id.clone();
            let selected = pack.id == active_deco;
            let label = if pack.is_custom {
                format!("{} (Custom)", pack.name)
            } else {
                pack.name.clone()
            };
            ChoiceOption::new(label, selected, move |s, _| s.set_decoration(&pack_id))
        })
        .collect();

    let picker = choice_menu(
        state,
        look,
        ChoiceSpec {
            id: Cow::Borrowed("extensions-active-decoration"),
            title: Cow::Borrowed("Window decoration pack"),
            current: active_label,
            disabled: options.is_empty(),
            options,
        },
        menu_layer,
    );

    let deco_target = active_pack.map_or_else(
        || {
            let slug = active_deco.strip_prefix("kylver.").unwrap_or(&active_deco);
            EditorTarget::File(
                state
                    .diagnostics
                    .decorations_dir
                    .join(slug)
                    .join("decoration.luau"),
            )
        },
        |pack| pack.editor_target.clone(),
    );

    (picker, deco_target)
}

fn decoration_row(state: &SettingsState, menu_layer: &mut Vec<El>) -> El {
    let look = &state.look;
    let (picker, deco_target) = decoration_picker(state, menu_layer);
    let edit_btn = action_button(
        look,
        "extensions-edit-active-decoration".to_owned(),
        "Edit Active Pack",
        Some(IconName::Code),
        false,
        false,
        move |s, _| s.open_in_editor(&deco_target),
    );

    let reload_btn = icon_button(
        look,
        "extensions-reload-decorations".to_owned(),
        "Reload decoration packs",
        IconName::Refresh,
        false,
        |s, _| s.reload_decorations(),
    );

    let controls = row()
        .gaps(6.0, 8.0)
        .flex_wrap()
        .min_w(0.0)
        .max_w_full()
        .items_center()
        .child(picker)
        .child(edit_btn)
        .child(reload_btn);

    option_row(look, WINDOW_DECORATIONS_META.row_spec(), controls)
}

fn extensions_list_section(
    state: &SettingsState,
    list_matches: bool,
    query: &SearchQuery,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let look = &state.look;
    let extensions: Vec<_> = state
        .extensions
        .iter()
        .filter(|ext| list_matches || extension_matches(ext, query))
        .collect();
    if !list_matches && extensions.is_empty() {
        return None;
    }
    if extensions.is_empty() {
        return group_card(
            look,
            vec![Some(
                row()
                    .key("extensions-empty-state")
                    .w_full()
                    .px(18.0)
                    .py(18.0)
                    .child(
                        text("No shell extensions found. Place Luau extensions in ~/.config/kylver/extensions/ to extend the desktop.")
                            .font(row_desc_font(look))
                            .color(look.kit.c.text_muted)
                            .wrap(),
                    ),
            )],
        );
    }

    let expanded = expanded_id(
        extensions.iter().map(|ext| ext.id.as_str()),
        state.selected_extension_id.as_deref(),
        &state.search_query,
        state.collapsed_extension_search,
    );
    let empty_query = SearchQuery::default();
    let filter = if list_matches { &empty_query } else { query };
    let rows = extensions
        .into_iter()
        .map(|ext| {
            let open = expanded == Some(ext.id.as_str());
            Some(extension_row(state, ext, open, || {
                settings_card(state, ext, filter, menu_layer)
            }))
        })
        .collect();

    group_card(look, rows)
}

fn extension_header(look: &KylverLook, ext: &ExtensionSettingsDescriptor, is_selected: bool) -> El {
    let c = &look.kit.c;

    let (health_label, health_tone) = match &ext.health {
        ExtensionHealth::Active => ("Active", BadgeTone::Accent),
        ExtensionHealth::Configured => ("Configured", BadgeTone::Warning),
        ExtensionHealth::Disabled => ("Disabled", BadgeTone::Muted),
        ExtensionHealth::Error(_) => ("Error", BadgeTone::Danger),
    };

    let mut header_badges = row().gap(6.0).flex_wrap().items_center().child(
        text(ext.name.clone())
            .truncate()
            .font(row_title_font(look))
            .color(if is_selected {
                c.text_accent
            } else {
                c.text_base
            }),
    );

    if !ext.version.trim().is_empty() {
        header_badges = header_badges.child(badge_pill(
            look,
            format!("v{}", ext.version.trim()),
            BadgeTone::Muted,
        ));
    }
    header_badges.child(badge_pill(look, health_label, health_tone))
}

fn extension_controls(
    state: &SettingsState,
    ext: &ExtensionSettingsDescriptor,
    expanded: bool,
) -> El {
    let look = &state.look;
    let edit_target = extension_editor_target(state, ext);
    let edit_btn = icon_button(
        look,
        format!("extensions-edit-{}", ext.id),
        format!("Edit {} .luau source", ext.name),
        IconName::Code,
        false,
        move |s, _| s.open_in_editor(&edit_target),
    );

    let reload_id = ext.id.clone();
    let reload_btn = icon_button(
        look,
        format!("extensions-reload-{}", ext.id),
        format!("Reload {}", ext.name),
        IconName::Refresh,
        false,
        move |s, _| s.reload_extension(&reload_id),
    );

    let toggle_id = ext.id.clone();
    let toggle = switch_control(
        look,
        format!("extensions-toggle-{}", ext.id),
        &format!("Enable {}", ext.name),
        ext.enabled,
        false,
        move |s, on, _| s.set_extension_enabled(&toggle_id, on),
    );

    let mut controls = row()
        .gap(8.0)
        .pl(18.0)
        .pr(18.0)
        .py(10.0)
        .flex_wrap()
        .min_w(0.0)
        .max_w_full()
        .items_center();
    if matches!(&ext.health, ExtensionHealth::Error(_)) {
        let tb_id = ext.id.clone();
        controls = controls.child(action_button(
            look,
            format!("extensions-traceback-toggle-{}", ext.id),
            if expanded { "Hide error" } else { "Show error" },
            Some(if expanded {
                IconName::ChevronUp
            } else {
                IconName::ChevronDown
            }),
            false,
            false,
            move |s, _| s.toggle_extension_traceback(&tb_id),
        ));
    }
    controls.child(edit_btn).child(reload_btn).child(toggle)
}

fn extension_row(
    state: &SettingsState,
    ext: &ExtensionSettingsDescriptor,
    open: bool,
    settings: impl FnOnce() -> Option<El>,
) -> El {
    let look = &state.look;
    let c = &look.kit.c;
    let traceback = state.expanded_tracebacks.contains(&ext.id);
    let (trigger, drawer) = PluginRow {
        target: SchemaFormTarget::Extension(ext.id.clone()),
        name: &ext.name,
        description: &ext.description,
        expanded: open,
    }
    .parts(look, extension_header(look, ext, open), settings);

    let main_row = row()
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .gaps(0.0, 0.0)
        .items_center()
        .child(trigger.grow(1.0).shrink().min_w(210.0))
        .child(extension_controls(state, ext, traceback));

    let mut wrapper = PluginRow::container(look, open)
        .key(format!("extensions-row-{}", ext.id))
        .child(main_row);

    if let ExtensionHealth::Error(msg) = &ext.health
        && traceback
    {
        wrapper = wrapper.child(
            col()
                .key(format!("extensions-traceback-box-{}", ext.id))
                .w_full()
                .min_w(0.0)
                .px(12.0)
                .py(10.0)
                .radius(look.round(8.0))
                .fill(c.danger.bg)
                .border(1.0, c.danger.border)
                .child(
                    text(msg.clone())
                        .font(mono_font(look))
                        .color(c.danger.fg)
                        .wrap(),
                ),
        );
    }

    wrapper.children(drawer)
}

fn settings_card(
    state: &SettingsState,
    ext: &ExtensionSettingsDescriptor,
    query: &SearchQuery,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let look = &state.look;
    let editor_target = extension_editor_target(state, ext);
    if ext.settings_schema.is_empty() {
        let open_btn = action_button(
            look,
            format!("extensions-empty-schema-open-{}", ext.id),
            "Open in Editor",
            Some(IconName::ExternalLink),
            false,
            false,
            move |s, _| s.open_in_editor(&editor_target),
        );
        return group_card(
            look,
            vec![Some(option_row(
                look,
                RowSpec::new(
                    "extensions-no-schema",
                    "No declarative settings",
                    "This extension exposes no settings_schema fields. Customize its behavior directly in Luau.",
                ),
                open_btn,
            ))],
        );
    }

    let ext_matches =
        query.is_empty() || query.matches_fields(&[&ext.name, &ext.id, &ext.description]);
    let visible_fields: Vec<&SettingFieldSchema> = ext
        .settings_schema
        .iter()
        .filter(|field| ext_matches || field_matches_query(field, query))
        .collect();

    let target = SchemaFormTarget::Extension(ext.id.clone());
    let rows = build_schema_rows(
        state,
        look,
        &target,
        &visible_fields,
        &|key| ext.values.get(key),
        Some(editor_target),
        menu_layer,
    );
    group_card(look, rows)
}

fn format_layout_label(id: &str) -> String {
    let short = id.strip_prefix("kylver.").unwrap_or(id);
    format_theme_display_name(short)
}
