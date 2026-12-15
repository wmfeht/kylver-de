//! Page 6: Extensions & Scripts — programmatic Luau layout & decoration script selectors with
//! 1-click editor handoff, installed shell extensions list with health badges & collapsible error
//! tracebacks, and schema-driven native settings controls for the selected extension.

use std::borrow::Cow;

use kylver_kit::{IconName, KylverLook};
use kylver_luau::SettingFieldSchema;
use kylver_services::EditorTarget;
use rune::{Color, Cursor, El, col, row, text};

use crate::controls::{
    BadgeTone, ChoiceOption, ChoiceSpec, RowSpec, action_button, badge_pill, choice_menu,
    group_card, icon_button, mono_font, option_row, row_desc_font, row_title_font, section_heading,
    switch_control,
};
use crate::host::{ExtensionHealth, ExtensionSettingsDescriptor, format_theme_display_name};
use crate::schema_form::{
    SchemaFormTarget, build_schema_rows, field_matches_needle, schema_matches_search,
};
use crate::state::SettingsState;

/// Searchable keywords for global settings search across the Extensions & Scripts page.
pub const SEARCH_KEYWORDS: &str = "extensions scripts luau plugins layouts decorations master dwindle scroll floating reload edit schema settings error traceback";

/// Returns `true` if `needle` (already lowercased) matches any script, layout, decoration,
/// extension, or schema field on this page.
#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    if needle.is_empty() || SEARCH_KEYWORDS.contains(needle) {
        return true;
    }
    if layout_matches(state, needle) || decoration_matches(state, needle) {
        return true;
    }
    state
        .extensions
        .iter()
        .any(|ext| extension_matches(ext, needle))
}

fn layout_matches(state: &SettingsState, needle: &str) -> bool {
    state
        .diagnostics
        .available_layouts
        .iter()
        .any(|l| l.to_ascii_lowercase().contains(needle))
}

fn decoration_matches(state: &SettingsState, needle: &str) -> bool {
    state.decorations.iter().any(|d| {
        d.id.to_ascii_lowercase().contains(needle) || d.name.to_ascii_lowercase().contains(needle)
    })
}

fn extension_matches(ext: &ExtensionSettingsDescriptor, needle: &str) -> bool {
    needle.is_empty()
        || [&ext.id, &ext.name, &ext.description]
            .into_iter()
            .any(|field| field.to_ascii_lowercase().contains(needle))
        || schema_matches_search(&ext.settings_schema, needle)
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

/// Builds all visible Extensions & Scripts page sections filtered by `state.search_query`.
#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    let matches = |keywords: &str| needle.is_empty() || keywords.contains(&needle);

    let mut out = Vec::new();
    if let Some(card) = scripts_section(state, &needle, &matches, menu_layer) {
        out.push(section_heading(look, "PROGRAMMATIC LUAU SCRIPTS", true));
        out.push(card);
    }

    let ext_list_matches = matches(
        "installed shell extensions plugins luau enable disable reload error traceback schema settings",
    );
    let visible_extensions: Vec<_> = state
        .extensions
        .iter()
        .filter(|ext| ext_list_matches || extension_matches(ext, &needle))
        .collect();

    if let Some(card) = extensions_list_section(state, ext_list_matches, &visible_extensions) {
        out.push(section_heading(
            look,
            "INSTALLED SHELL EXTENSIONS",
            out.is_empty(),
        ));
        out.push(card);
    }

    // An empty query includes every extension in its original order.
    let selected = state
        .selected_extension_id
        .as_deref()
        .and_then(|id| visible_extensions.iter().copied().find(|ext| ext.id == id))
        .or_else(|| visible_extensions.first().copied());

    if let Some(ext) = selected.filter(|ext| settings_match(ext, &needle, ext_list_matches))
        && let Some(card) = selected_extension_settings_section(state, ext, &needle, menu_layer)
    {
        out.push(section_heading(
            look,
            &format!("{} SETTINGS", ext.name.to_ascii_uppercase()),
            out.is_empty(),
        ));
        out.push(card);
    }

    out
}

fn settings_match(ext: &ExtensionSettingsDescriptor, needle: &str, list_matches: bool) -> bool {
    needle.is_empty()
        || list_matches
        || extension_matches(ext, needle)
        || "schema settings".contains(needle)
}

fn scripts_section(
    state: &SettingsState,
    needle: &str,
    matches: &impl Fn(&str) -> bool,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let mut rows = Vec::new();

    if matches("programmatic luau scripts window layouts master dwindle scroll floating folder")
        || layout_matches(state, needle)
    {
        rows.push(Some(layout_row(state, menu_layer)));
    }
    if matches("programmatic luau scripts window decorations pack chrome ssd reload")
        || decoration_matches(state, needle)
    {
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
        .gap(8.0)
        .items_center()
        .child(picker)
        .child(edit_btn)
        .child(folder_btn);

    option_row(
        look,
        RowSpec::new(
            "extensions-window-layouts",
            "Window Layouts",
            "Select the active workspace tiling algorithm or edit its layout.luau script.",
        ),
        controls,
    )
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
        .gap(8.0)
        .items_center()
        .child(picker)
        .child(edit_btn)
        .child(reload_btn);

    option_row(
        look,
        RowSpec::new(
            "extensions-window-decorations",
            "Window Decorations",
            "Switch native Rune SSD decoration packs or edit decoration.luau directly.",
        ),
        controls,
    )
}

fn extensions_list_section(
    state: &SettingsState,
    show_empty: bool,
    extensions: &[&ExtensionSettingsDescriptor],
) -> Option<El> {
    let look = &state.look;
    if !show_empty && extensions.is_empty() {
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

    let rows: Vec<Option<El>> = extensions
        .iter()
        .map(|ext| Some(extension_master_row(state, look, ext)))
        .collect();

    group_card(look, rows)
}

fn extension_info(look: &KylverLook, ext: &ExtensionSettingsDescriptor, is_selected: bool) -> El {
    let c = &look.kit.c;

    let (health_label, health_tone) = match &ext.health {
        ExtensionHealth::Active => ("Active", BadgeTone::Accent),
        ExtensionHealth::Disabled => ("Disabled", BadgeTone::Muted),
        ExtensionHealth::Error(_) => ("Error", BadgeTone::Danger),
    };

    let mut header_badges = row().gap(6.0).items_center().child(
        text(ext.name.clone())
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
    header_badges = header_badges.child(badge_pill(look, health_label, health_tone));

    let select_id = ext.id.clone();
    let info_col = col()
        .key(format!("extensions-select-{}", ext.id))
        .role("button")
        .label(format!("Select {} extension", ext.name))
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(3.0)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .press_on_return()
        .on_press_tx(move |s: &mut SettingsState, _| s.select_extension(&select_id))
        .child(header_badges);

    let desc_line = if ext.description.trim().is_empty() {
        ext.id.clone()
    } else {
        format!("{} · {}", ext.description.trim(), ext.id)
    };
    info_col.child(
        text(desc_line)
            .font(row_desc_font(look))
            .color(c.text_muted)
            .wrap(),
    )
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

    let mut controls = row().gap(8.0).items_center();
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

fn extension_master_row(
    state: &SettingsState,
    look: &KylverLook,
    ext: &ExtensionSettingsDescriptor,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let is_selected = state.selected_extension_id.as_deref() == Some(ext.id.as_str());
    let expanded = state.expanded_tracebacks.contains(&ext.id);
    let info_col = extension_info(look, ext, is_selected);
    let controls = extension_controls(state, ext, expanded);

    let main_row = row()
        .w_full()
        .min_w(0.0)
        .gap(look.space.lg)
        .items_center()
        .child(info_col)
        .child(controls);

    let mut wrapper = col()
        .key(format!("extensions-row-{}", ext.id))
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(14.0)
        .gap(10.0)
        .fill(if is_selected {
            kit.alpha(c.bg_accent, 0.10)
        } else {
            Color::TRANSPARENT
        })
        .child(main_row);

    if let ExtensionHealth::Error(msg) = &ext.health
        && expanded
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

    wrapper
}

fn selected_extension_settings_section(
    state: &SettingsState,
    ext: &ExtensionSettingsDescriptor,
    needle: &str,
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

    let ext_matches = needle.is_empty()
        || ext.name.to_ascii_lowercase().contains(needle)
        || ext.id.to_ascii_lowercase().contains(needle)
        || SEARCH_KEYWORDS.contains(needle);
    let visible_fields: Vec<&SettingFieldSchema> = ext
        .settings_schema
        .iter()
        .filter(|field| ext_matches || field_matches_needle(field, needle))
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
