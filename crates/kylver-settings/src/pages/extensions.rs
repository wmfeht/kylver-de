//! Page 6: Extensions & Scripts — programmatic Luau layout & decoration script selectors with
//! 1-click editor handoff, installed shell extensions list with health badges & collapsible error
//! tracebacks, and schema-driven native settings controls for the selected extension.

use std::borrow::Cow;
use std::rc::Rc;

use kylver_kit::{IconName, KylverLook};
use kylver_luau::{SettingFieldKind, SettingFieldSchema};
use kylver_services::EditorTarget;
use rune::{Color, Cursor, El, Tx, col, row, text};
use serde_json::{Number, Value};

use crate::controls::{
    BadgeTone, ChoiceOption, ChoiceSpec, OwnedSegmentChoice, PickHandler, Range, RowSpec,
    action_button, badge_pill, choice_menu, control_border, group_card, icon_button,
    keyed_apply_text_field, keyed_draft_text_field_submit, keyed_number_stepper,
    keyed_slider_control, mono_font, option_row, panel_border, row_desc_font, row_title_font,
    section_heading, segmented_toggles_owned, small_medium_font, switch_control, switch_row,
};
use crate::host::{ExtensionHealth, ExtensionSettingsDescriptor, format_theme_display_name};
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
    if state
        .diagnostics
        .available_layouts
        .iter()
        .any(|l| l.to_ascii_lowercase().contains(needle))
    {
        return true;
    }
    if state.decorations.iter().any(|d| {
        d.id.to_ascii_lowercase().contains(needle) || d.name.to_ascii_lowercase().contains(needle)
    }) {
        return true;
    }
    state
        .extensions
        .iter()
        .any(|ext| extension_matches(ext, needle))
}

fn extension_matches(ext: &ExtensionSettingsDescriptor, needle: &str) -> bool {
    if needle.is_empty()
        || ext.id.to_ascii_lowercase().contains(needle)
        || ext.name.to_ascii_lowercase().contains(needle)
        || ext.description.to_ascii_lowercase().contains(needle)
    {
        return true;
    }
    ext.settings_schema.iter().any(|field| {
        field.key.to_ascii_lowercase().contains(needle)
            || field.label.to_ascii_lowercase().contains(needle)
            || field
                .description
                .as_deref()
                .is_some_and(|d| d.to_ascii_lowercase().contains(needle))
    })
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
    let mut first = true;

    if let Some(card) = scripts_section(state, look, &needle, &matches, menu_layer) {
        out.push(section_heading(look, "PROGRAMMATIC LUAU SCRIPTS", first));
        first = false;
        out.push(card);
    }

    let ext_list_matches = matches(
        "installed shell extensions plugins luau enable disable reload error traceback schema settings",
    );
    let visible_extensions: Vec<&ExtensionSettingsDescriptor> = if ext_list_matches {
        state.extensions.iter().collect()
    } else {
        state
            .extensions
            .iter()
            .filter(|ext| extension_matches(ext, &needle))
            .collect()
    };

    if (ext_list_matches || !visible_extensions.is_empty())
        && let Some(card) = extensions_list_section(state, look, &visible_extensions)
    {
        out.push(section_heading(look, "INSTALLED SHELL EXTENSIONS", first));
        first = false;
        out.push(card);
    }

    let selected = if needle.is_empty() {
        state
            .selected_extension_id
            .as_deref()
            .and_then(|id| state.extensions.iter().find(|ext| ext.id == id))
            .or_else(|| state.extensions.first())
    } else {
        state
            .selected_extension_id
            .as_deref()
            .and_then(|id| visible_extensions.iter().copied().find(|ext| ext.id == id))
            .or_else(|| visible_extensions.first().copied())
    };

    if let Some(ext) = selected
        && (needle.is_empty()
            || ext_list_matches
            || extension_matches(ext, &needle)
            || matches("schema settings"))
        && let Some(card) =
            selected_extension_settings_section(state, look, ext, &needle, menu_layer)
    {
        out.push(section_heading(
            look,
            &format!("{} SETTINGS", ext.name.to_ascii_uppercase()),
            first,
        ));
        out.push(card);
    }

    out
}

fn scripts_section(
    state: &SettingsState,
    look: &KylverLook,
    needle: &str,
    matches: &impl Fn(&str) -> bool,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let mut rows = Vec::new();

    let layout_matches =
        matches("programmatic luau scripts window layouts master dwindle scroll floating folder")
            || (!needle.is_empty()
                && state
                    .diagnostics
                    .available_layouts
                    .iter()
                    .any(|l| l.to_ascii_lowercase().contains(needle)));

    if layout_matches {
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

        let picker = choice_menu(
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
        );

        let layout_slug = active_layout
            .strip_prefix("kylver.")
            .unwrap_or(&active_layout);
        let edit_target = state
            .luau_configs
            .iter()
            .find(|cfg| {
                cfg.kind == "layout"
                    && (cfg.id == active_layout || cfg.id == format!("kylver.{layout_slug}"))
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
            );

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

        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "extensions-window-layouts",
                "Window Layouts",
                "Select the active workspace tiling algorithm or edit its layout.luau script.",
            ),
            controls,
        )));
    }

    let deco_matches =
        matches("programmatic luau scripts window decorations pack chrome ssd reload")
            || (!needle.is_empty()
                && state.decorations.iter().any(|d| {
                    d.id.to_ascii_lowercase().contains(needle)
                        || d.name.to_ascii_lowercase().contains(needle)
                }));

    if deco_matches {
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

        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "extensions-window-decorations",
                "Window Decorations",
                "Switch native Rune SSD decoration packs or edit decoration.luau directly.",
            ),
            controls,
        )));
    }

    group_card(look, rows)
}

fn extensions_list_section(
    state: &SettingsState,
    look: &KylverLook,
    extensions: &[&ExtensionSettingsDescriptor],
) -> Option<El> {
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

fn extension_master_row(
    state: &SettingsState,
    look: &KylverLook,
    ext: &ExtensionSettingsDescriptor,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let is_selected = state.selected_extension_id.as_deref() == Some(ext.id.as_str());
    let expanded = state.expanded_tracebacks.contains(&ext.id);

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
    let mut info_col = col()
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
    info_col = info_col.child(
        text(desc_line)
            .font(row_desc_font(look))
            .color(c.text_muted)
            .wrap(),
    );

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
    controls = controls.child(edit_btn).child(reload_btn).child(toggle);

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
    look: &KylverLook,
    ext: &ExtensionSettingsDescriptor,
    needle: &str,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    if ext.settings_schema.is_empty() {
        let target = extension_editor_target(state, ext);
        let open_btn = action_button(
            look,
            format!("extensions-empty-schema-open-{}", ext.id),
            "Open in Editor",
            Some(IconName::ExternalLink),
            false,
            false,
            move |s, _| s.open_in_editor(&target),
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

    let mut rows = Vec::new();
    for field in &ext.settings_schema {
        let field_matches = needle.is_empty()
            || ext.name.to_ascii_lowercase().contains(needle)
            || ext.id.to_ascii_lowercase().contains(needle)
            || field.key.to_ascii_lowercase().contains(needle)
            || field.label.to_ascii_lowercase().contains(needle)
            || field
                .description
                .as_deref()
                .is_some_and(|d| d.to_ascii_lowercase().contains(needle))
            || SEARCH_KEYWORDS.contains(needle);
        if !field_matches {
            continue;
        }
        rows.push(Some(schema_field_row(state, look, ext, field, menu_layer)));
    }

    group_card(look, rows)
}

fn schema_field_row(
    state: &SettingsState,
    look: &KylverLook,
    ext: &ExtensionSettingsDescriptor,
    field: &SettingFieldSchema,
    menu_layer: &mut Vec<El>,
) -> El {
    let ext_id = ext.id.clone();
    let key = field.key.clone();
    let row_key = format!("ext-{}-{}", ext.id, field.key);
    let desc = field.description.as_deref().unwrap_or("");
    let current_val = ext.values.get(&field.key);

    match &field.kind {
        SettingFieldKind::Bool => {
            let checked = current_val.and_then(Value::as_bool).unwrap_or(false);
            switch_row(
                look,
                RowSpec::new(&row_key, &field.label, desc),
                checked,
                move |s, on, _| s.update_extension_setting(&ext_id, &key, Value::Bool(on)),
            )
        }
        SettingFieldKind::Int {
            min,
            max,
            step,
            unit,
        } => {
            let val = current_val
                .and_then(Value::as_i64)
                .or_else(|| {
                    current_val
                        .and_then(Value::as_f64)
                        .map(|f| f.round() as i64)
                })
                .unwrap_or_else(|| min.unwrap_or(0));
            let step_f = step.filter(|&s| s > 0).unwrap_or(1) as f64;
            let unit_str = unit.as_deref().unwrap_or("");
            let control = if let (Some(lo), Some(hi)) = (*min, *max) {
                let (lo, hi) = if lo <= hi { (lo, hi) } else { (hi, lo) };
                keyed_slider_control(
                    state,
                    look,
                    row_key.clone(),
                    field.label.clone(),
                    val as f64,
                    Range::new(lo as f64, hi as f64, step_f),
                    unit_str,
                    move |s, v, _| {
                        s.update_extension_setting(
                            &ext_id,
                            &key,
                            Value::Number(Number::from(v.round() as i64)),
                        );
                    },
                )
            } else {
                let (lo, hi) = unbounded_int_range(*min, *max, val);
                keyed_number_stepper(
                    look,
                    row_key.clone(),
                    field.label.clone(),
                    val as f64,
                    Range::new(lo as f64, hi as f64, step_f),
                    unit_str,
                    false,
                    move |s, v, _| {
                        s.update_extension_setting(
                            &ext_id,
                            &key,
                            Value::Number(Number::from(v.round() as i64)),
                        );
                    },
                )
            };
            option_row(look, RowSpec::new(&row_key, &field.label, desc), control)
        }
        SettingFieldKind::Float {
            min,
            max,
            step,
            unit,
        } => {
            let finite_min = min.filter(|v| v.is_finite());
            let finite_max = max.filter(|v| v.is_finite());
            let val = current_val
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite())
                .unwrap_or_else(|| finite_min.unwrap_or(0.0));
            let step_f = step
                .filter(|&v| v.is_finite() && v > 0.0)
                .unwrap_or(0.1)
                .max(0.001);
            let unit_str = unit.as_deref().unwrap_or("");
            let control = if let (Some(lo), Some(hi)) = (finite_min, finite_max) {
                let (lo, hi) = if lo <= hi { (lo, hi) } else { (hi, lo) };
                keyed_slider_control(
                    state,
                    look,
                    row_key.clone(),
                    field.label.clone(),
                    val,
                    Range::new(lo, hi, step_f),
                    unit_str,
                    move |s, v, _| {
                        if let Some(num) = Number::from_f64(v) {
                            s.update_extension_setting(&ext_id, &key, Value::Number(num));
                        }
                    },
                )
            } else {
                let (lo, hi) = unbounded_float_range(finite_min, finite_max, val);
                keyed_number_stepper(
                    look,
                    row_key.clone(),
                    field.label.clone(),
                    val,
                    Range::new(lo, hi, step_f),
                    unit_str,
                    false,
                    move |s, v, _| {
                        if let Some(num) = Number::from_f64(v) {
                            s.update_extension_setting(&ext_id, &key, Value::Number(num));
                        }
                    },
                )
            };
            option_row(look, RowSpec::new(&row_key, &field.label, desc), control)
        }
        SettingFieldKind::Enum { options } => {
            let current = current_val
                .and_then(Value::as_str)
                .or_else(|| options.first().map(|o| o.value.as_str()))
                .unwrap_or("");
            let control = if options.len() <= 3 {
                let choices: Vec<OwnedSegmentChoice> = options
                    .iter()
                    .map(|opt| {
                        let ext_id = ext_id.clone();
                        let key = key.clone();
                        let val = opt.value.clone();
                        let active = opt.value == current;
                        (
                            opt.label.clone(),
                            active,
                            Rc::new(move |s: &mut SettingsState, _: &mut Tx| {
                                s.update_extension_setting(
                                    &ext_id,
                                    &key,
                                    Value::String(val.clone()),
                                );
                            }) as PickHandler,
                        )
                    })
                    .collect();
                segmented_toggles_owned(look, &row_key, choices)
            } else {
                let current_label = options
                    .iter()
                    .find(|o| o.value == current)
                    .map_or_else(|| current.to_owned(), |o| o.label.clone());
                let menu_opts: Vec<ChoiceOption> = options
                    .iter()
                    .map(|opt| {
                        let ext_id = ext_id.clone();
                        let key = key.clone();
                        let val = opt.value.clone();
                        let selected = opt.value == current;
                        ChoiceOption::new(opt.label.clone(), selected, move |s, _| {
                            s.update_extension_setting(&ext_id, &key, Value::String(val.clone()));
                        })
                    })
                    .collect();
                choice_menu(
                    state,
                    look,
                    ChoiceSpec {
                        id: Cow::Owned(row_key.clone()),
                        title: Cow::Owned(field.label.clone()),
                        current: current_label,
                        disabled: menu_opts.is_empty(),
                        options: menu_opts,
                    },
                    menu_layer,
                )
            };
            option_row(look, RowSpec::new(&row_key, &field.label, desc), control)
        }
        SettingFieldKind::String { placeholder, .. } => {
            let current = current_val.and_then(Value::as_str).unwrap_or("");
            let ph = placeholder
                .clone()
                .unwrap_or_else(|| format!("Enter {}", field.label.to_ascii_lowercase()));
            let control = keyed_apply_text_field(
                state,
                look,
                row_key.clone(),
                field.label.clone(),
                ph,
                current,
                200.0,
                move |s, text_val, _| {
                    s.update_extension_setting(&ext_id, &key, Value::String(text_val));
                },
            );
            option_row(look, RowSpec::new(&row_key, &field.label, desc), control)
        }
        SettingFieldKind::StringList => {
            string_list_schema_row(state, look, &row_key, &ext_id, &key, field, current_val)
        }
        SettingFieldKind::ObjectList { .. } => {
            let count = current_val.and_then(Value::as_array).map_or(0, Vec::len);
            let count_label = if count == 1 {
                "1 item".to_owned()
            } else {
                format!("{count} items")
            };
            let target = extension_editor_target(state, ext);
            let open_btn = action_button(
                look,
                format!("settings-objlist-open-{row_key}"),
                "Open extension in Editor",
                Some(IconName::ExternalLink),
                false,
                false,
                move |s, _| s.open_in_editor(&target),
            );
            let control = row()
                .gap(8.0)
                .items_center()
                .child(badge_pill(look, count_label, BadgeTone::Muted))
                .child(open_btn);
            option_row(look, RowSpec::new(&row_key, &field.label, desc), control)
        }
    }
}

fn string_list_schema_row(
    state: &SettingsState,
    look: &KylverLook,
    row_key: &str,
    ext_id: &str,
    key: &str,
    field: &SettingFieldSchema,
    current_val: Option<&Value>,
) -> El {
    let c = &look.kit.c;
    let items: Vec<String> = current_val
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();

    let mut chips = row().w_full().wrap().gap(6.0).items_center();
    if items.is_empty() {
        chips = chips.child(
            text("No items configured.")
                .font(row_desc_font(look))
                .color(c.text_muted),
        );
    } else {
        for (idx, item) in items.into_iter().enumerate() {
            let rm_ext = ext_id.to_owned();
            let rm_key = key.to_owned();
            let chip = row()
                .key(format!("settings-strlist-{row_key}-chip-{idx}"))
                .px(8.0)
                .py(4.0)
                .gap(6.0)
                .items_center()
                .radius(look.round(999.0).min(12.0))
                .fill(look.fill.muted)
                .border(1.0, control_border(look))
                .child(
                    text(item.clone())
                        .font(small_medium_font(look))
                        .color(c.text_base),
                )
                .child(
                    row()
                        .key(format!("settings-strlist-{row_key}-rm-{idx}"))
                        .role("button")
                        .label(format!("Remove {item}"))
                        .size(16.0, 16.0)
                        .center()
                        .radius(look.round(4.0))
                        .hover(c.hover)
                        .cursor(Cursor::Pointer)
                        .focusable(true)
                        .press_on_return()
                        .on_press_tx(move |s: &mut SettingsState, _| {
                            s.remove_extension_string_list_item(&rm_ext, &rm_key, idx);
                        })
                        .child(look.icon_el(IconName::Close, 11.0, c.text_muted)),
                );
            chips = chips.child(chip);
        }
    }

    let draft_key = format!("strlist-draft-{row_key}");
    let add_ext_enter = ext_id.to_owned();
    let add_key_enter = key.to_owned();
    let draft_key_enter = draft_key.clone();
    let input = keyed_draft_text_field_submit(
        state,
        look,
        draft_key.clone(),
        format!("Add item to {}", field.label),
        "Add item\u{2026}".to_owned(),
        200.0,
        move |s, raw, _| {
            if !raw.trim().is_empty() {
                s.add_extension_string_list_item(&add_ext_enter, &add_key_enter, &raw);
                if let Some(ed) = s.draft_edits.get_mut(&draft_key_enter) {
                    ed.clear();
                }
            }
        },
    );

    let add_ext_btn = ext_id.to_owned();
    let add_key_btn = key.to_owned();
    let draft_key_btn = draft_key;
    let add_btn = action_button(
        look,
        format!("settings-strlist-{row_key}-add"),
        "Add",
        Some(IconName::Plus),
        false,
        false,
        move |s, _| {
            let raw = s
                .draft_edits
                .get(&draft_key_btn)
                .map(|ed| ed.text.clone())
                .unwrap_or_default();
            if !raw.trim().is_empty() {
                s.add_extension_string_list_item(&add_ext_btn, &add_key_btn, &raw);
                if let Some(ed) = s.draft_edits.get_mut(&draft_key_btn) {
                    ed.clear();
                }
            }
        },
    );

    let mut body = col()
        .key(format!("settings-row-{row_key}"))
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(15.0)
        .gap(10.0)
        .child(
            text(field.label.clone())
                .font(row_title_font(look))
                .color(c.text_base),
        );

    if let Some(desc) = field.description.as_deref()
        && !desc.is_empty()
    {
        body = body.child(
            text(desc.to_owned())
                .font(row_desc_font(look))
                .color(c.text_muted)
                .wrap(),
        );
    }

    body.child(chips).child(
        row()
            .w_full()
            .pt(2.0)
            .gap(8.0)
            .items_center()
            .border_sides([0.0, 0.0, 0.0, 0.0], panel_border(look))
            .child(input)
            .child(add_btn),
    )
}

fn format_layout_label(id: &str) -> String {
    let short = id.strip_prefix("kylver.").unwrap_or(id);
    format_theme_display_name(short)
}

fn unbounded_int_range(min: Option<i64>, max: Option<i64>, val: i64) -> (i64, i64) {
    const SPAN: i64 = 10_000;
    match (min, max) {
        (Some(lo), None) => (lo, lo.saturating_add(SPAN).max(val)),
        (None, Some(hi)) => (hi.saturating_sub(SPAN).min(val), hi),
        (None, None) => (val.min(-SPAN), val.max(SPAN)),
        (Some(lo), Some(hi)) => {
            if lo <= hi {
                (lo, hi)
            } else {
                (hi, lo)
            }
        }
    }
}

fn unbounded_float_range(min: Option<f64>, max: Option<f64>, val: f64) -> (f64, f64) {
    const SPAN: f64 = 10_000.0;
    let v = if val.is_finite() { val } else { 0.0 };
    match (min, max) {
        (Some(lo), None) => {
            let hi = if (lo + SPAN).is_finite() {
                (lo + SPAN).max(v)
            } else {
                lo.max(v)
            };
            (lo, hi)
        }
        (None, Some(hi)) => {
            let lo = if (hi - SPAN).is_finite() {
                (hi - SPAN).min(v)
            } else {
                hi.min(v)
            };
            (lo, hi)
        }
        (None, None) => (v.min(-SPAN), v.max(SPAN)),
        (Some(lo), Some(hi)) => {
            if lo <= hi {
                (lo, hi)
            } else {
                (hi, lo)
            }
        }
    }
}
