// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook, resolve_app_icon};
use kylver_services::{AutostartEntry, AutostartSource, DesktopApp, NewAutostartSpec};
use rune::{Color, Cursor, El, TextEdit, col, el, row, text};

use crate::controls::{
    BadgeTone, RowSpec, action_button, badge_pill, body_font, card_surface, composite_srgb_over,
    control_border, danger_action_button, group_card, icon_button, keyed_draft_text_field_submit,
    middle_truncate, mono_font, option_row, panel_border, readable_accent_ink, readable_body_ink,
    readable_body_ink_for_fills, row_desc_font, row_title_font, section_heading, small_medium_font,
    switch_control, switch_row,
};
use crate::search::{SearchMeta, SearchQuery};
use crate::state::{SettingsState, StartupAddMode};

mod picker;
pub use picker::{StartupAppPickerState, app_matches_query};

pub const SEARCH_KEYWORDS: &str = "startup autostart login xdg applications apps desktop session launch add terminal user system overridden";

const TOOLBAR_META: SearchMeta = SearchMeta::new(
    "startup-toolbar",
    "Session Login Autostart",
    "Manage XDG autostart .desktop applications launched when you sign in.",
    "startup autostart login xdg applications apps desktop session launch terminal user system overridden",
);
const ADD_FORM_METAS: [SearchMeta; 5] = [
    SearchMeta::new(
        "startup-pick-installed-app",
        "Installed application",
        "Prefill name, command, and description from an installed .desktop application.",
        "startup autostart app picker desktop pick installed",
    ),
    SearchMeta::new(
        "startup-add-name",
        "Name",
        "Display name written to Name= in the autostart .desktop file.",
        "startup autostart add application name manual command",
    ),
    SearchMeta::new(
        "startup-add-exec",
        "Command",
        "Executable path and arguments written to Exec=.",
        "startup autostart add launch command exec manual",
    ),
    SearchMeta::new(
        "startup-add-comment",
        "Comment",
        "Optional description written to Comment=.",
        "startup autostart add comment description",
    ),
    SearchMeta::new(
        "startup-add-terminal",
        "Run in terminal",
        "Set Terminal=true so the command launches inside your terminal emulator.",
        "startup autostart add terminal",
    ),
];

const ADD_STARTUP_LABEL: &str = "Add Startup App";
const DRAFT_KEY_NAME: &str = "startup-name";
const DRAFT_KEY_EXEC: &str = "startup-exec";
const DRAFT_KEY_COMMENT: &str = "startup-comment";
const FIELD_BASE_WIDTH: f32 = 340.0;
const FIELD_ROW_INSET: f32 = 38.0;

pub(crate) fn is_draft_key(key: &str) -> bool {
    matches!(key, DRAFT_KEY_NAME | DRAFT_KEY_EXEC | DRAFT_KEY_COMMENT)
}

#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    matches_query(state, &SearchQuery::parse(needle))
}

fn toolbar_toggle_label(state: &SettingsState) -> &'static str {
    if state.startup.add_open {
        "Close Form"
    } else if state.has_startup_draft() {
        "Resume Draft"
    } else {
        ADD_STARTUP_LABEL
    }
}

fn toolbar_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    TOOLBAR_META.matches_with(query, &[toolbar_toggle_label(state)])
}

#[must_use]
pub fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    if query.is_empty() || toolbar_matches(state, query) {
        return true;
    }
    if state.startup.add_open && ADD_FORM_METAS.iter().any(|meta| meta.matches(query)) {
        return true;
    }
    state
        .autostart_entries
        .iter()
        .any(|entry| entry_matches_query(entry, query))
}

fn entry_matches_query(entry: &AutostartEntry, query: &SearchQuery) -> bool {
    query.matches_fields(&[
        &entry.name,
        &entry.exec,
        &entry.comment,
        &entry.id,
        source_pill_label(entry.source),
    ])
}

#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    build_for_width(state, crate::SETTINGS_WIDTH - 314.0, menu_layer)
}

#[must_use]
pub fn build_for_width(
    state: &SettingsState,
    content_width: f32,
    menu_layer: &mut Vec<El>,
) -> Vec<El> {
    let look = &state.look;
    let query = SearchQuery::parse(&state.search_query.text);
    if !matches_query(state, &query) {
        return Vec::new();
    }

    let mut out = Vec::new();
    out.push(header_toolbar_row(state, look));

    let mut first_section = true;
    if state.startup.add_open
        && let Some(add_card) = add_startup_app_card(state, look, content_width, menu_layer)
    {
        out.push(
            section_heading(look, "ADD STARTUP APPLICATION", first_section)
                .key("startup-add-heading"),
        );
        first_section = false;
        out.push(add_card.key("startup-add-card"));
    }

    if let Some(entries_card) = autostart_entries_card(state, look, &query) {
        out.push(
            section_heading(look, "AUTOSTART APPLICATIONS", first_section)
                .key("startup-entries-heading"),
        );
        out.push(entries_card.key("startup-entries-card"));
    }

    out
}

#[must_use]
pub const fn source_pill_label(source: AutostartSource) -> &'static str {
    match source {
        AutostartSource::User => "User",
        AutostartSource::System => "System",
        AutostartSource::SystemOverridden => "Overridden",
    }
}

#[must_use]
pub fn resolve_startup_icon(entry: &AutostartEntry) -> IconName {
    if entry.terminal {
        return IconName::Terminal;
    }
    let spec = resolve_app_icon(&entry.id, &entry.icon, &entry.name, false, false, false);
    if spec.name == IconName::AppWindow && entry.source == AutostartSource::System {
        IconName::Settings
    } else {
        spec.name
    }
}

pub fn apply_installed_app_to_draft(state: &mut SettingsState, app: &DesktopApp) {
    let name = app.name.trim().to_owned();
    let exec = app.exec.trim().to_owned();
    let comment = app.description().trim().to_owned();

    state.startup.draft_name.clone_from(&name);
    state.startup.draft_exec.clone_from(&exec);
    state.startup.draft_comment.clone_from(&comment);
    state.startup.draft_terminal = app.terminal;
    state.startup_app_picker.selected_label = (!name.is_empty()).then(|| name.clone());

    state
        .draft_edits
        .insert(DRAFT_KEY_NAME.to_owned(), TextEdit::new(name));
    state
        .draft_edits
        .insert(DRAFT_KEY_EXEC.to_owned(), TextEdit::new(exec));
    state
        .draft_edits
        .insert(DRAFT_KEY_COMMENT.to_owned(), TextEdit::new(comment));
}

pub fn submit_startup_add_form(state: &mut SettingsState) -> bool {
    let name = draft_text(state, DRAFT_KEY_NAME, &state.startup.draft_name)
        .trim()
        .to_owned();
    let exec = draft_text(state, DRAFT_KEY_EXEC, &state.startup.draft_exec)
        .trim()
        .to_owned();
    let comment = draft_text(state, DRAFT_KEY_COMMENT, &state.startup.draft_comment)
        .trim()
        .to_owned();

    let spec = NewAutostartSpec {
        name,
        exec,
        comment,
        icon: String::new(),
        terminal: state.startup.draft_terminal,
    };
    state.create_autostart(&spec)
}

fn draft_text<'a>(state: &'a SettingsState, key: &str, fallback: &'a str) -> &'a str {
    state
        .draft_edits
        .get(key)
        .map_or(fallback, |edit| edit.text.as_str())
}

fn header_toolbar_row(state: &SettingsState, look: &KylverLook) -> El {
    let c = &look.kit.c;
    let total = state.autostart_entries.len();
    let enabled = state.autostart_entries.iter().filter(|e| e.enabled).count();
    let summary = if total == 0 {
        "No startup apps".to_owned()
    } else {
        format!("{enabled}/{total} enabled")
    };

    let add_btn = action_button(
        look,
        "startup-add-toggle".to_owned(),
        toolbar_toggle_label(state),
        Some(if state.startup.add_open {
            IconName::Close
        } else {
            IconName::Plus
        }),
        !state.startup.add_open,
        false,
        |s, _| {
            if s.startup.add_open {
                s.hide_startup_add_form();
            } else {
                s.open_startup_add_form();
            }
        },
    );

    let controls = row()
        .gap(8.0)
        .flex_wrap()
        .min_w(0.0)
        .max_w_full()
        .items_center()
        .child(badge_pill(look, summary, BadgeTone::Accent))
        .child(add_btn);

    row()
        .key("startup-toolbar")
        .w_full()
        .min_w(0.0)
        .pb(8.0)
        .flex_wrap()
        .gaps(8.0, 10.0)
        .items_center()
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(250.0)
                .gap(2.0)
                .child(
                    text("Session Login Autostart")
                        .font(row_title_font(look))
                        .color(c.text_base),
                )
                .child(
                    text("Manage XDG autostart .desktop applications launched when you sign in.")
                        .font(row_desc_font(look))
                        .color(c.text_muted)
                        .wrap(),
                ),
        )
        .child(controls)
}

fn mode_segment_colors(look: &KylverLook, active: bool) -> (Color, Color, Color, Color) {
    let kit = &look.kit;
    let c = &kit.c;
    let base_bg = look.transparency.opaque(c.bg_base);
    let card = composite_srgb_over(card_surface(look), base_bg);
    let strip_bg = composite_srgb_over(look.fill.muted, card);
    if active {
        let fill = kit.alpha(c.bg_accent, 0.18);
        let hover = kit.alpha(c.bg_accent, 0.24);
        let ink = readable_body_ink_for_fills(look, strip_bg, &[fill, hover], c.text_accent);
        (fill, look.border_accent, ink, hover)
    } else {
        let ink = readable_body_ink_for_fills(
            look,
            strip_bg,
            &[Color::TRANSPARENT, c.hover],
            c.text_muted,
        );
        (Color::TRANSPARENT, Color::TRANSPARENT, ink, c.hover)
    }
}

struct ModeSegment {
    key: &'static str,
    label: &'static str,
    icon: IconName,
    target_mode: StartupAddMode,
}

fn mode_segment(look: &KylverLook, current_mode: StartupAddMode, spec: ModeSegment) -> El {
    let active = current_mode == spec.target_mode;
    let (fill, border, ink, hover) = mode_segment_colors(look, active);
    let target_mode = spec.target_mode;
    row()
        .key(spec.key)
        .role("button")
        .label(spec.label)
        .checked(active)
        .min_h(28.0)
        .px(10.0)
        .py(5.0)
        .gap(6.0)
        .items_center()
        .radius(look.round(6.0))
        .fill(fill)
        .border(1.0, border)
        .hover(hover)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .focus_ring(2.0, -2.0, look.kit.c.border_focus)
        .press_on_return()
        .on_press(move |s: &mut SettingsState| s.set_startup_add_mode(target_mode))
        .child(look.icon_el(spec.icon, 14.0, ink))
        .child(
            text(spec.label)
                .font(small_medium_font(look))
                .color(ink)
                .a11y_hidden(),
        )
}

fn add_mode_selector_row(state: &SettingsState, look: &KylverLook) -> El {
    let mode = state.startup.add_mode;
    let strip = row()
        .key("startup-add-mode-selector")
        .padding(2.0)
        .gap(2.0)
        .flex_wrap()
        .max_w_full()
        .items_center()
        .radius(look.round(8.0))
        .fill(look.fill.muted)
        .border(1.0, control_border(look))
        .child(mode_segment(
            look,
            mode,
            ModeSegment {
                key: "startup-add-mode-pick",
                label: "Pick Installed App",
                icon: IconName::LayoutGrid,
                target_mode: StartupAddMode::PickInstalledApp,
            },
        ))
        .child(mode_segment(
            look,
            mode,
            ModeSegment {
                key: "startup-add-mode-manual",
                label: "Manual Command",
                icon: IconName::Terminal,
                target_mode: StartupAddMode::ManualCommand,
            },
        ));

    row()
        .key("startup-add-mode-row")
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(12.0)
        .items_center()
        .child(strip)
}

fn show_startup_fields(state: &SettingsState) -> bool {
    state.startup.add_mode == StartupAddMode::ManualCommand
        || state.has_startup_draft()
        || state
            .draft_edits
            .iter()
            .any(|(key, ed)| is_draft_key(key) && ed.focused)
}

fn picker_empty_row(look: &KylverLook) -> El {
    let c = &look.kit.c;
    let ink = readable_body_ink(look, card_surface(look), Color::TRANSPARENT, c.text_muted);
    row()
        .key("startup-picker-empty")
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(14.0)
        .gap(10.0)
        .items_center()
        .child(look.icon_el(IconName::LayoutGrid, 16.0, ink))
        .child(
            text("No installed applications found. Switch to Manual Command to enter a command directly.")
                .font(row_desc_font(look))
                .color(ink)
                .wrap()
                .grow(1.0)
                .min_w(0.0),
        )
}

fn startup_field_width(look: &KylverLook, content_width: f32) -> f32 {
    let available = (content_width - FIELD_ROW_INSET).max(0.0);
    (FIELD_BASE_WIDTH * look.font_scale()).min(available)
}

fn picker_section_row(state: &SettingsState, look: &KylverLook, menu_layer: &mut Vec<El>) -> El {
    if state.startup_app_picker.apps.is_empty() {
        return picker_empty_row(look);
    }
    option_row(
        look,
        RowSpec::new(
            "startup-pick-installed-app",
            "Installed application",
            "Prefill name, command, and description from an installed .desktop application.",
        ),
        picker::build(state, look, menu_layer),
    )
}

fn terminal_switch_row(state: &SettingsState, look: &KylverLook) -> El {
    switch_row(
        look,
        RowSpec::new(
            "startup-add-terminal",
            "Run in terminal",
            "Set Terminal=true so the command launches inside your terminal emulator.",
        ),
        state.startup.draft_terminal,
        |s, on, _| {
            s.startup.draft_terminal = on;
            if !on && !s.has_startup_draft() {
                s.startup_app_picker.selected_label = None;
            }
        },
    )
}

fn add_startup_app_card(
    state: &SettingsState,
    look: &KylverLook,
    content_width: f32,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let mut rows: Vec<Option<El>> = Vec::new();
    rows.push(Some(add_mode_selector_row(state, look)));

    if state.startup.add_mode == StartupAddMode::PickInstalledApp {
        rows.push(Some(picker_section_row(state, look, menu_layer)));
    }

    if show_startup_fields(state) {
        let field_width = startup_field_width(look, content_width);
        rows.extend(startup_fields(state, look, field_width).map(Some));
        rows.push(Some(terminal_switch_row(state, look)));
    }

    rows.push(Some(startup_form_actions(state, look)));
    group_card(look, rows)
}

fn startup_fields(state: &SettingsState, look: &KylverLook, field_width: f32) -> [El; 3] {
    let field = |key: &str, label: &str, placeholder: &str| {
        keyed_draft_text_field_submit(
            state,
            look,
            key.to_owned(),
            label.to_owned(),
            placeholder.to_owned(),
            field_width,
            |s, _, _| {
                let _ = submit_startup_add_form(s);
            },
        )
    };
    [
        option_row(
            look,
            RowSpec::new(
                "startup-add-name",
                "Name",
                "Display name written to Name= in the autostart .desktop file.",
            ),
            field(DRAFT_KEY_NAME, "Application name", "e.g. Syncthing"),
        ),
        option_row(
            look,
            RowSpec::new(
                "startup-add-exec",
                "Command",
                "Executable path and arguments written to Exec=.",
            ),
            field(
                DRAFT_KEY_EXEC,
                "Launch command",
                "e.g. syncthing serve --no-browser",
            ),
        ),
        option_row(
            look,
            RowSpec::new(
                "startup-add-comment",
                "Comment",
                "Optional description written to Comment=.",
            ),
            field(
                DRAFT_KEY_COMMENT,
                "Comment (optional)",
                "Optional short description",
            ),
        ),
    ]
}

fn required_fields_filled(state: &SettingsState) -> bool {
    let has_name = !draft_text(state, DRAFT_KEY_NAME, &state.startup.draft_name)
        .trim()
        .is_empty();
    let has_exec = !draft_text(state, DRAFT_KEY_EXEC, &state.startup.draft_exec)
        .trim()
        .is_empty();
    has_name && has_exec
}

fn startup_form_hint(state: &SettingsState) -> Option<&'static str> {
    if required_fields_filled(state) {
        return None;
    }
    if state.startup.add_mode == StartupAddMode::PickInstalledApp
        && state.startup_app_picker.apps.is_empty()
    {
        return None;
    }
    Some("Name and command are required.")
}

fn startup_form_actions(state: &SettingsState, look: &KylverLook) -> El {
    let can_submit = required_fields_filled(state);
    let hint_ink = readable_body_ink(
        look,
        card_surface(look),
        Color::TRANSPARENT,
        look.kit.c.text_muted,
    );

    let cancel_btn = action_button(
        look,
        "startup-add-cancel".to_owned(),
        "Discard",
        None,
        false,
        false,
        |s, _| s.cancel_startup_add_form(),
    );
    let submit_btn = action_button(
        look,
        "startup-add-submit".to_owned(),
        ADD_STARTUP_LABEL,
        Some(IconName::Plus),
        true,
        !can_submit,
        |s, _| {
            let _ = submit_startup_add_form(s);
        },
    );

    let buttons = row()
        .gap(8.0)
        .flex_wrap()
        .items_center()
        .child(cancel_btn)
        .child(submit_btn);

    let mut actions = row()
        .key("startup-add-actions")
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(12.0)
        .flex_wrap()
        .gaps(8.0, 12.0)
        .items_center();

    if let Some(hint) = startup_form_hint(state) {
        actions = actions.child(
            text(hint)
                .key("startup-add-required-hint")
                .font(row_desc_font(look))
                .color(hint_ink)
                .wrap()
                .grow(1.0)
                .shrink()
                .min_w(180.0),
        );
    } else {
        actions = actions.justify_end();
    }

    actions.child(buttons)
}

fn autostart_entries_card(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let c = &look.kit.c;
    let generic_match = toolbar_matches(state, query);
    let add_form_match =
        state.startup.add_open && ADD_FORM_METAS.iter().any(|meta| meta.matches(query));
    let matching: Vec<&AutostartEntry> = state
        .autostart_entries
        .iter()
        .filter(|entry| generic_match || entry_matches_query(entry, query))
        .collect();

    if matching.is_empty() {
        if add_form_match {
            return None;
        }
        let empty_msg = if state.autostart_entries.is_empty() {
            "No startup applications configured yet. Click \"Add Startup App\" to launch an app when you sign in."
        } else {
            "No startup applications match your search."
        };
        return group_card(
            look,
            vec![Some(
                row()
                    .key("startup-empty-state")
                    .w_full()
                    .px(18.0)
                    .py(16.0)
                    .gap(10.0)
                    .items_center()
                    .child(look.icon_el(IconName::Rocket, 16.0, c.text_muted))
                    .child(
                        text(empty_msg)
                            .font(row_desc_font(look))
                            .color(c.text_muted)
                            .wrap()
                            .grow(1.0)
                            .min_w(0.0),
                    ),
            )],
        );
    }

    let rows: Vec<Option<El>> = matching
        .into_iter()
        .map(|entry| Some(autostart_entry_row(state, look, entry)))
        .collect();

    group_card(look, rows)
}

fn autostart_entry_row(state: &SettingsState, look: &KylverLook, entry: &AutostartEntry) -> El {
    let icon = resolve_startup_icon(entry);
    let icon_color = if entry.enabled {
        look.kit.c.icon_accent
    } else {
        look.kit.c.text_muted
    };
    let confirming_delete = entry.source == AutostartSource::User
        && state.startup.remove_confirm_id.as_deref() == Some(entry.id.as_str());

    let icon_tile = el()
        .size(30.0, 30.0)
        .center()
        .radius(look.round(8.0))
        .fill(look.fill.muted)
        .border(1.0, panel_border(look))
        .child(look.icon_el(icon, 16.0, icon_color))
        .a11y_hidden();

    let header = row()
        .grow(1.0)
        .shrink()
        .min_w(210.0)
        .gap(12.0)
        .items_center()
        .child(icon_tile)
        .child(entry_meta_col(look, entry));

    let main_row = row()
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .gaps(8.0, 12.0)
        .items_center()
        .child(header)
        .child(entry_actions(look, entry, confirming_delete));

    if !confirming_delete {
        return main_row
            .key(format!("startup-entry-{}", entry.id))
            .px(18.0)
            .py(12.0);
    }

    col()
        .key(format!("startup-entry-{}", entry.id))
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(12.0)
        .gap(10.0)
        .child(main_row)
        .child(delete_confirmation_bar(look, entry))
}

fn entry_meta_col(look: &KylverLook, entry: &AutostartEntry) -> El {
    let c = &look.kit.c;
    let exec_display = middle_truncate(&entry.exec, 48);

    let mut meta_col = col().grow(1.0).shrink().min_w(0.0).gap(2.0).child(
        text(entry.name.clone())
            .key(format!("startup-entry-{}-name", entry.id))
            .font(body_font(look))
            .color(c.text_base)
            .truncate(),
    );

    if !entry.comment.trim().is_empty() {
        meta_col = meta_col.child(
            text(entry.comment.clone())
                .key(format!("startup-entry-{}-comment", entry.id))
                .font(row_desc_font(look))
                .color(c.text_muted)
                .truncate(),
        );
    }

    meta_col.child(
        text(exec_display)
            .key(format!("startup-entry-{}-exec", entry.id))
            .font(mono_font(look))
            .color(c.text_muted)
            .truncate(),
    )
}

fn delete_confirmation_bar(look: &KylverLook, entry: &AutostartEntry) -> El {
    let c = &look.kit.c;
    let id_confirm = entry.id.clone();
    let prompt = format!(
        "Delete \u{201c}{}\u{201d}? Disabling only turns it off at login.",
        entry.name
    );

    row()
        .key(format!("startup-entry-{}-delete-confirm-bar", entry.id))
        .w_full()
        .min_w(0.0)
        .px(12.0)
        .py(8.0)
        .flex_wrap()
        .gaps(8.0, 12.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(c.danger.bg)
        .border(1.0, c.danger.border)
        .child(
            text(prompt)
                .font(row_desc_font(look))
                .color(c.danger.fg)
                .wrap()
                .grow(1.0)
                .shrink()
                .min_w(180.0),
        )
        .child(
            row()
                .gap(8.0)
                .flex_wrap()
                .items_center()
                .child(action_button(
                    look,
                    format!("startup-entry-{}-delete-cancel", entry.id),
                    "Cancel",
                    None,
                    false,
                    false,
                    |s, _| s.cancel_startup_remove(),
                ))
                .child(danger_action_button(
                    look,
                    format!("startup-entry-{}-delete-confirm", entry.id),
                    format!("Delete {}", entry.name),
                    Some(IconName::Trash),
                    false,
                    move |s, _| s.confirm_startup_remove(&id_confirm),
                )),
        )
}

fn entry_actions(look: &KylverLook, entry: &AutostartEntry, confirming_delete: bool) -> El {
    let id_toggle = entry.id.clone();
    let source_pill = render_source_pill(look, &entry.id, entry.source);

    let toggle = switch_control(
        look,
        format!("startup-entry-{}-toggle", entry.id),
        &format!("Toggle {}", entry.name),
        entry.enabled,
        false,
        move |s, on, _| s.set_autostart_enabled(&id_toggle, on),
    );

    let mut actions = row()
        .gap(10.0)
        .flex_wrap()
        .min_w(0.0)
        .max_w_full()
        .items_center()
        .child(source_pill)
        .child(toggle);

    if entry.source == AutostartSource::User && !confirming_delete {
        let id_delete = entry.id.clone();
        actions = actions.child(icon_button(
            look,
            format!("startup-entry-{}-delete", entry.id),
            format!("Delete {}", entry.name),
            IconName::Trash,
            false,
            move |s, _| s.arm_startup_remove(&id_delete),
        ));
    }

    actions
}

fn render_source_pill(look: &KylverLook, entry_id: &str, source: AutostartSource) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let (fill, border, preferred) = match source {
        AutostartSource::User => (
            kit.alpha(c.bg_accent, 0.16),
            kit.alpha(c.bg_accent, 0.45),
            c.text_accent,
        ),
        AutostartSource::System => (look.fill.muted, panel_border(look), c.text_muted),
        AutostartSource::SystemOverridden => (c.warning.bg, c.warning.border, c.warning.fg),
    };
    let ink = readable_accent_ink(look, card_surface(look), fill, preferred);

    row()
        .key(format!("startup-entry-{entry_id}-source"))
        .px(8.0)
        .py(2.0)
        .items_center()
        .radius(look.round(999.0).min(10.0))
        .fill(fill)
        .border(1.0, border)
        .child(
            text(source_pill_label(source))
                .font(small_medium_font(look))
                .color(ink),
        )
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_add_mode;
