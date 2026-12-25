// SPDX-License-Identifier: MIT

use std::borrow::Cow;
use std::collections::BTreeMap;

use kylver_kit::{IconName, KylverLook};
use kylver_luau::{DefaultValue, FocusPolicy, SettingFieldSchema};
use kylver_services::EditorTarget;
use rune::{El, col, row, text};
use serde_json::Value;

use crate::controls::{
    BadgeTone, ChoiceOption, ChoiceSpec, RowSpec, action_button, badge_pill, choice_menu,
    group_card, icon_button, mono_font, option_row, row_desc_font, row_title_font,
};
use crate::host::LayoutPluginSummary;
use crate::pages::plugin_drawer::{PluginRow, expanded_id};
use crate::schema_form::{
    SchemaFormTarget, build_schema_rows, field_matches_query, schema_matches_query,
};
use crate::search::{SearchMeta, SearchQuery};
use crate::state::SettingsState;

pub(super) const LAYOUTS_LIST_META: SearchMeta = SearchMeta::new(
    "extensions-layouts-list",
    "Installed Layouts",
    "Browse bundled and user-installed compositor layout plugins, focus policy, and defaults.",
    "layouts installed layout plugins master dwindle scroll floating bundled user override focus policy hover click manifest.toml layout.luau reload defaults schema",
);

pub(super) const WORKSPACE_LAYOUTS_META: SearchMeta = SearchMeta::new(
    "extensions-workspace-layouts",
    "Per-Workspace Layouts",
    "Persist default layout plugin assignments per workspace in layouts.toml.",
    "per workspace layouts.toml assignment default workspace 1 2 3 4 5 override",
);

pub(super) fn any_layout_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    LAYOUTS_LIST_META.matches(query) || state.layouts.iter().any(|l| layout_entry_matches(l, query))
}

fn layout_entry_matches(layout: &LayoutPluginSummary, query: &SearchQuery) -> bool {
    let focus_label = focus_policy_label(layout.focus_policy);
    let source_label = source_badge(layout).0;
    query.matches_fields(&[
        &layout.id,
        &layout.name,
        &layout.description,
        layout.icon.as_deref().unwrap_or(""),
        focus_label,
        source_label,
    ]) || schema_matches_query(&layout.settings_schema, query)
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
        return group_card(
            look,
            vec![
                Some(reload_layouts_row(state)),
                Some(
                    row()
                        .key("layouts-empty-state")
                        .w_full()
                        .px(18.0)
                        .py(18.0)
                        .child(
                            text("No layout plugins found. Place custom layouts in ~/.config/kylver/layouts/ and click Reload Layouts.")
                                .font(row_desc_font(look))
                                .color(look.kit.c.text_muted)
                                .wrap(),
                        ),
                ),
            ],
        );
    }

    let expanded = expanded_id(
        visible.iter().map(|layout| layout.id.as_str()),
        state.selected_layout_id.as_deref(),
        &state.search_query,
        state.collapsed_layout_search,
    );
    let empty_query = SearchQuery::default();
    let filter = if list_matches { &empty_query } else { query };
    let mut rows = vec![Some(reload_layouts_row(state))];
    rows.extend(visible.into_iter().map(|layout| {
        let open = expanded == Some(layout.id.as_str());
        Some(layout_plugin_row(state, layout, open, || {
            layout_drawer_card(state, layout, filter, menu_layer)
        }))
    }));

    group_card(look, rows)
}

fn reload_layouts_row(state: &SettingsState) -> El {
    let look = &state.look;
    let folder_target = EditorTarget::Directory(state.diagnostics.layouts_dir.clone());
    let reload_btn = action_button(
        look,
        "layouts-reload-button".to_owned(),
        "Reload Layouts",
        Some(IconName::Refresh),
        false,
        false,
        |s, _| s.reload_layouts(),
    );
    let folder_btn = icon_button(
        look,
        "layouts-open-folder-button".to_owned(),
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
        .child(reload_btn)
        .child(folder_btn);
    option_row(
        look,
        RowSpec::new(
            "layouts-reload-row",
            "Reload Layouts",
            "Rescan ~/.config/kylver/layouts/ and reload active plugins with state preserved.",
        ),
        controls,
    )
}

pub(super) fn workspace_layouts_section(
    state: &SettingsState,
    query: &SearchQuery,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    if !WORKSPACE_LAYOUTS_META.matches(query) {
        return None;
    }
    let look = &state.look;
    let max_assigned = state
        .workspace_layouts
        .workspaces
        .keys()
        .copied()
        .max()
        .unwrap_or(0);
    let count = state
        .shell_config
        .workspace_count
        .max(max_assigned)
        .clamp(1, 10);

    let rows: Vec<Option<El>> = (1..=count)
        .map(|ws| Some(workspace_layout_row(state, look, ws, menu_layer)))
        .collect();
    group_card(look, rows)
}

fn workspace_layout_row(
    state: &SettingsState,
    look: &KylverLook,
    workspace: u32,
    menu_layer: &mut Vec<El>,
) -> El {
    let assigned = state.workspace_layouts.workspaces.get(&workspace).cloned();
    let current_label = assigned
        .as_deref()
        .map_or_else(|| "Default".to_owned(), |id| layout_display_name(state, id));

    let mut options = vec![ChoiceOption::new(
        "Default",
        assigned.is_none(),
        move |s, _| s.set_workspace_layout_assignment(workspace, None),
    )];
    for layout in &state.layouts {
        let id = layout.id.clone();
        let selected = assigned.as_deref() == Some(id.as_str());
        options.push(ChoiceOption::new(
            layout.name.clone(),
            selected,
            move |s, _| {
                s.set_workspace_layout_assignment(workspace, Some(&id));
            },
        ));
    }

    let picker = choice_menu(
        state,
        look,
        ChoiceSpec {
            id: Cow::Owned(format!("workspace-layout-{workspace}")),
            title: Cow::Owned(format!("Workspace {workspace} layout")),
            current: current_label,
            disabled: false,
            options,
        },
        menu_layer,
    );

    let key = format!("extensions-workspace-layout-{workspace}");
    let title = format!("Workspace {workspace}");
    let desc = assigned.as_deref().map_or_else(
        || "Uses compositor default layout.".to_owned(),
        |id| format!("Assigned to {id}."),
    );
    option_row(look, RowSpec::new(&key, &title, &desc), picker)
}

fn layout_plugin_row(
    state: &SettingsState,
    layout: &LayoutPluginSummary,
    open: bool,
    drawer_content: impl FnOnce() -> Option<El>,
) -> El {
    let look = &state.look;
    let is_active = state.diagnostics.active_layout == layout.id;
    let (trigger, drawer) = PluginRow {
        target: SchemaFormTarget::Layout(layout.id.clone()),
        name: &layout.name,
        description: &layout.description,
        expanded: open,
    }
    .parts(
        look,
        layout_header(look, layout, is_active, open),
        drawer_content,
    );

    let main_row = row()
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .gaps(0.0, 0.0)
        .items_center()
        .child(trigger.grow(1.0).shrink().min_w(210.0))
        .child(layout_controls(state, layout, is_active));

    PluginRow::container(look, open)
        .key(format!("layouts-row-{}", layout.id))
        .child(main_row)
        .children(drawer)
}

fn layout_header(
    look: &KylverLook,
    layout: &LayoutPluginSummary,
    is_active: bool,
    is_selected: bool,
) -> El {
    let c = &look.kit.c;
    let (source_label, source_tone) = source_badge(layout);

    let mut header = row().gap(6.0).flex_wrap().items_center().child(
        text(layout.name.clone())
            .truncate()
            .font(row_title_font(look))
            .color(if is_selected {
                c.text_accent
            } else {
                c.text_base
            }),
    );

    header = header.child(badge_pill(look, layout.id.clone(), BadgeTone::Muted));
    if !layout.version.trim().is_empty() {
        header = header.child(badge_pill(
            look,
            format!("v{}", layout.version.trim()),
            BadgeTone::Muted,
        ));
    }
    header = header.child(badge_pill(look, source_label, source_tone));
    header = header.child(badge_pill(
        look,
        focus_policy_label(layout.focus_policy),
        BadgeTone::Muted,
    ));
    if let Some(icon) = layout.icon.as_deref().filter(|s| !s.trim().is_empty()) {
        header = header.child(badge_pill(look, icon, BadgeTone::Muted));
    }
    if is_active {
        header = header.child(badge_pill(look, "Active", BadgeTone::Accent));
    }
    header
}

fn layout_controls(state: &SettingsState, layout: &LayoutPluginSummary, is_active: bool) -> El {
    let look = &state.look;
    let id = layout.id.clone();
    let use_btn = action_button(
        look,
        format!("layouts-use-{}", layout.id),
        if is_active { "Active" } else { "Use" },
        None,
        is_active,
        is_active,
        move |s, _| s.set_layout(&id),
    );

    let script_target = layout.script_target.clone();
    let edit_btn = icon_button(
        look,
        format!("layouts-edit-script-{}", layout.id),
        format!("Edit {} {}", layout.name, layout.entry_file),
        IconName::Code,
        false,
        move |s, _| s.open_in_editor(&script_target),
    );

    row()
        .gap(8.0)
        .pl(18.0)
        .pr(18.0)
        .py(10.0)
        .flex_wrap()
        .min_w(0.0)
        .max_w_full()
        .items_center()
        .child(use_btn)
        .child(edit_btn)
}

fn layout_drawer_card(
    state: &SettingsState,
    layout: &LayoutPluginSummary,
    query: &SearchQuery,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let look = &state.look;
    let mut rows: Vec<Option<El>> = vec![Some(layout_file_actions_row(look, layout))];
    rows.extend(layout_detail_rows(state, layout, query, menu_layer));
    group_card(look, rows)
}

fn layout_file_actions_row(look: &KylverLook, layout: &LayoutPluginSummary) -> El {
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
        Some(IconName::ExternalLink),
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
    let files_key = format!("layouts-files-{}", layout.id);
    let has_copy_on_edit = matches!(layout.manifest_target, EditorTarget::BundledPlugin { .. })
        || matches!(layout.script_target, EditorTarget::BundledPlugin { .. });
    let desc = if has_copy_on_edit {
        "Bundled layout files are copied into ~/.config/kylver/layouts/ on edit."
    } else {
        "Opens layout plugin files directly in your configured editor."
    };
    option_row(
        look,
        RowSpec::new(&files_key, "Plugin Files", desc),
        file_actions,
    )
}

fn layout_detail_rows(
    state: &SettingsState,
    layout: &LayoutPluginSummary,
    query: &SearchQuery,
    menu_layer: &mut Vec<El>,
) -> Vec<Option<El>> {
    let look = &state.look;
    if !layout.settings_schema.is_empty() {
        let layout_matches = query.is_empty()
            || query.matches_fields(&[&layout.name, &layout.id, &layout.description]);
        let visible_fields: Vec<&SettingFieldSchema> = layout
            .settings_schema
            .iter()
            .filter(|field| layout_matches || field_matches_query(field, query))
            .collect();
        let values: BTreeMap<String, Value> = layout
            .defaults
            .keys()
            .filter_map(|k| layout.default_json(k).map(|v| (k.clone(), v)))
            .collect();
        let target = SchemaFormTarget::Layout(layout.id.clone());
        return build_schema_rows(
            state,
            look,
            &target,
            &visible_fields,
            &|key| values.get(key),
            Some(layout.script_target.clone()),
            menu_layer,
        );
    }
    if !layout.defaults.is_empty() {
        return vec![Some(defaults_summary_row(look, layout))];
    }
    let no_schema_key = format!("layouts-no-schema-{}", layout.id);
    vec![Some(option_row(
        look,
        RowSpec::new(
            &no_schema_key,
            "No declarative settings",
            "This layout exposes no settings_schema fields. Customize its behavior in manifest.toml or Luau.",
        ),
        row(),
    ))]
}

fn defaults_summary_row(look: &KylverLook, layout: &LayoutPluginSummary) -> El {
    let mut list = col().w_full().min_w(0.0).gap(4.0).px(18.0).py(12.0);
    list = list.child(
        text("Manifest [defaults] (edit manifest.toml to customize)")
            .font(row_desc_font(look))
            .color(look.kit.c.text_muted),
    );
    for (key, value) in &layout.defaults {
        list = list.child(
            text(format!("{key} = {}", format_default_value(value)))
                .font(mono_font(look))
                .color(look.kit.c.text_base)
                .wrap(),
        );
    }
    list
}

fn format_default_value(value: &DefaultValue) -> String {
    match value {
        DefaultValue::Bool(b) => b.to_string(),
        DefaultValue::Int(i) => i.to_string(),
        DefaultValue::Float(f) => format!("{f}"),
        DefaultValue::String(s) => format!("{s:?}"),
    }
}

fn layout_display_name(state: &SettingsState, id: &str) -> String {
    state
        .layouts
        .iter()
        .find(|l| l.id == id)
        .map_or_else(|| id.to_owned(), |l| l.name.clone())
}

const fn source_badge(layout: &LayoutPluginSummary) -> (&'static str, BadgeTone) {
    match (layout.is_bundled, layout.is_override) {
        (true, true) => ("Override", BadgeTone::Warning),
        (true, false) => ("Bundled", BadgeTone::Muted),
        (false, _) => ("User", BadgeTone::Accent),
    }
}

const fn focus_policy_label(policy: FocusPolicy) -> &'static str {
    match policy {
        FocusPolicy::Hover => "Hover focus",
        FocusPolicy::Click => "Click focus",
    }
}
