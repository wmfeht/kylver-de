// SPDX-License-Identifier: MIT

use std::borrow::Cow;

use kylver_kit::{IconName, KylverLook};
use kylver_protocol::ipc::{HdrSaveScope, WindowSummary};
use kylver_services::DesktopApp;
use kylver_tokens::hdr::WindowHdrRule;
use rune::{
    Color, Cursor, El, Key, KeyEvent, TextEdit, TextStyle, Tx, col, el, row, text, text_input,
};
use rune_kit::headless::Disclosure;

use super::hdr_window_drawers::{rule_override_drawer, session_window_drawer};
use crate::controls::{
    BadgeTone, ChoiceOption, ChoiceSpec, action_button, badge_pill, card_surface, choice_menu,
    compact_font, control_border, danger_action_button, group_card, mix_srgb, option_row,
    panel_border, readable_body_ink, row_desc_font, row_title_font, scaled_font, search_field,
    small_medium_font, switch_control,
};
use crate::search::{SearchMeta, SearchQuery};
use crate::state::{HDR_DRAFT_APP_ID_EDIT_KEY, HDR_DRAFT_APP_ID_FIELD_KEY, SettingsState};

const MIN_BODY_CONTRAST: f32 = 4.5;
const HDR_DRAFT_TITLE_EDIT_KEY: &str = "hdr-draft-title";
const HDR_DRAFT_LABEL_EDIT_KEY: &str = "hdr-draft-label";
const HDR_DRAFT_SCOPE_KEY: &str = "hdr-draft-scope-output";

const WINDOWS_TOOLBAR_META: SearchMeta = SearchMeta::new(
    "hdr-windows-toolbar",
    "Per-Window HDR Profiles",
    "Filter window profiles. Add Window Profile. Open hdr.toml in Editor. Live Popover: Mod+H.",
    "hdr per-window profiles rules overrides session app title editor mod+h",
);
const ADD_INSTALLED_APP_META: SearchMeta = SearchMeta::new(
    "hdr-pick-installed-app",
    "Installed application",
    "Prefill app ID and label from an installed .desktop application.",
    "hdr window profile pick installed app",
);
const ADD_OUTPUT_SCOPED_META: SearchMeta = SearchMeta::new(
    "hdr-draft-scope-output",
    "Only on this display",
    "Scope this rule to the currently selected display.",
    "hdr window profile app id glob required optional window title display label create profile cancel quick-add open windows only on this display",
);

fn add_profile_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    state.hdr_add_profile_open
        && ((!state.hdr_installed_apps.is_empty() && ADD_INSTALLED_APP_META.matches(query))
            || ADD_OUTPUT_SCOPED_META.matches(query))
}

fn any_rule_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    state.hdr.window_rules.iter().any(|rule| {
        let title = rule.matcher.title.as_ref().map_or("", |t| t.as_str());
        let output = rule.matcher.output_name.as_deref().unwrap_or("");
        query.matches_fields(&[
            &rule.id,
            &rule.label,
            rule.matcher.app_id.as_str(),
            title,
            output,
        ])
    })
}

fn any_session_window_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    state.hdr.open_windows.iter().any(|win| {
        win.has_hdr_override
            && win.hdr_override_source == "session-override"
            && query.matches_fields(&[&win.app_id, &win.title, &win.output_name])
    })
}

pub(super) fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    WINDOWS_TOOLBAR_META.matches(query)
        || add_profile_matches(state, query)
        || any_rule_matches(state, query)
        || any_session_window_matches(state, query)
}

const MAX_INSTALLED_APP_PICKER_ITEMS: usize = 60;

struct AccordionShellSpec<'a> {
    disclosure_id: String,
    trigger_key: String,
    drawer_key: String,
    row_key: String,
    a11y_label: String,
    sub: &'a str,
    expanded: bool,
    header_title: El,
    trailing: El,
}

fn append_matching_rules(
    state: &SettingsState,
    look: &KylverLook,
    window_filter: &str,
    rows: &mut Vec<Option<El>>,
) -> bool {
    let mut matched = false;
    for rule in &state.hdr.window_rules {
        if rule_matches_query(rule, window_filter) {
            matched = true;
            rows.push(Some(saved_rule_accordion_row(state, look, rule)));
        }
    }
    matched
}

fn append_matching_session_windows(
    state: &SettingsState,
    look: &KylverLook,
    window_filter: &str,
    rows: &mut Vec<Option<El>>,
) -> bool {
    let mut matched = false;
    for win in &state.hdr.open_windows {
        let is_session = win.has_hdr_override && win.hdr_override_source == "session-override";
        if is_session && window_matches_query(win, window_filter) {
            matched = true;
            rows.push(Some(session_window_accordion_row(state, look, win)));
        }
    }
    matched
}

pub(super) fn windows_section(
    state: &SettingsState,
    query: &SearchQuery,
    compact: bool,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    if !matches_query(state, query) {
        return None;
    }
    let look = &state.look;
    let window_filter = state.hdr_windows_query.text.trim().to_ascii_lowercase();
    let mut rows = vec![Some(toolbar_row(state, look))];
    if state.hdr_add_profile_open {
        rows.push(Some(add_profile_panel(state, look, compact, menu_layer)));
    }
    let matched_rules = append_matching_rules(state, look, &window_filter, &mut rows);
    let matched_windows = append_matching_session_windows(state, look, &window_filter, &mut rows);
    if !matched_rules && !matched_windows {
        rows.push(Some(empty_profiles_row(look, !window_filter.is_empty())));
    }
    group_card(look, rows)
}

fn toolbar_row(state: &SettingsState, look: &KylverLook) -> El {
    let search = el().w(240.0).min_w(140.0).child(search_field(
        state,
        look,
        "hdr-windows-search",
        "Filter window profiles",
        |s| &s.hdr_windows_query,
        |s| &mut s.hdr_windows_query,
        None,
    ));
    let add_btn = action_button(
        look,
        "hdr-windows-add-btn".to_owned(),
        "Add Window Profile",
        Some(IconName::Plus),
        true,
        false,
        |s, tx| {
            s.toggle_hdr_add_profile_tx(tx);
        },
    );
    let edit_btn = action_button(
        look,
        "hdr-windows-open-editor".to_owned(),
        "Open hdr.toml in Editor",
        Some(IconName::FileCode),
        false,
        false,
        |s, _| s.open_hdr_config_in_editor(),
    );

    col()
        .key("hdr-windows-toolbar")
        .w_full()
        .px(18.0)
        .py(12.0)
        .gap(10.0)
        .child(
            row()
                .w_full()
                .gap(10.0)
                .items_center()
                .child(search)
                .child(el().grow(1.0))
                .child(badge_pill(look, "Live Popover: Mod+H", BadgeTone::Muted)),
        )
        .child(
            row()
                .w_full()
                .gap(8.0)
                .items_center()
                .child(add_btn)
                .child(edit_btn),
        )
}

fn open_window_quick_add_row(state: &SettingsState, look: &KylverLook, win: &WindowSummary) -> El {
    let win_clone = win.clone();
    let conn_pill = connector_hdr_badge(state, look, &win.output_name);
    let label = if win.title.trim().is_empty() {
        win.app_id.clone()
    } else {
        format!("{} ({})", win.title, win.app_id)
    };
    row()
        .w_full()
        .gap(8.0)
        .items_center()
        .child(look.icon_el(IconName::AppWindow, 14.0, look.kit.c.icon_accent))
        .child(
            text(label)
                .font(row_desc_font(look))
                .color(look.kit.c.text_base)
                .grow(1.0)
                .truncate(),
        )
        .child(conn_pill)
        .child(action_button(
            look,
            format!("hdr-add-open-win-{}", win.id),
            "Add",
            Some(IconName::Plus),
            false,
            false,
            move |s, _| s.add_hdr_profile_from_window(&win_clone, false),
        ))
}

struct DraftFieldSpec<'a> {
    edit_key: &'static str,
    label: &'a str,
    requirement: &'a str,
    placeholder: &'a str,
    error: Option<&'static str>,
    validate_on_blur: bool,
}

fn linear_luminance(c: Color) -> f32 {
    0.2126 * c.r.clamp(0.0, 1.0) + 0.7152 * c.g.clamp(0.0, 1.0) + 0.0722 * c.b.clamp(0.0, 1.0)
}

fn contrast_ratio(a: Color, b: Color) -> f32 {
    let l1 = linear_luminance(a);
    let l2 = linear_luminance(b);
    let (hi, lo) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
    (hi + 0.05) / (lo + 0.05)
}

fn composite_over(fg: Color, bg: Color) -> Color {
    let a = fg.a.clamp(0.0, 1.0);
    let blend = |f: f32, b: f32| {
        let out_srgb = rune::color::srgb_encode(f.clamp(0.0, 1.0)) * a
            + rune::color::srgb_encode(b.clamp(0.0, 1.0)) * (1.0 - a);
        rune::color::srgb_decode(out_srgb)
    };
    Color {
        r: blend(fg.r, bg.r),
        g: blend(fg.g, bg.g),
        b: blend(fg.b, bg.b),
        a: 1.0,
    }
}

fn readable_danger_ink(look: &KylverLook, surface: Color, preferred: Color) -> Color {
    let base_bg = look.transparency.opaque(look.kit.c.bg_base);
    let bg = composite_over(surface, base_bg);
    if contrast_ratio(composite_over(preferred, bg), bg) >= MIN_BODY_CONTRAST {
        return preferred;
    }
    let toward = if linear_luminance(bg) < 0.5 {
        Color::WHITE
    } else {
        Color::BLACK
    };
    for step in 1..=20 {
        let candidate = mix_srgb(preferred, toward, (step as f32) * 0.05);
        if contrast_ratio(composite_over(candidate, bg), bg) >= MIN_BODY_CONTRAST {
            return candidate;
        }
    }
    readable_body_ink(look, surface, Color::TRANSPARENT, preferred)
}

fn form_heading_font(look: &KylverLook) -> TextStyle {
    scaled_font(
        look,
        TextStyle {
            size: 14.0,
            weight: 700.0,
            ..look.ty.heading
        },
    )
}

fn input_well_fill(look: &KylverLook) -> Color {
    look.kit.c.bg_base
}

fn scope_subtitle(state: &SettingsState) -> String {
    let Some(connector) = state.selected_display_connector.as_deref() else {
        return "No display selected".to_owned();
    };
    crate::display_identity::display_identity_for(&state.display_draft_outputs, connector)
        .map_or_else(
            || connector.to_owned(),
            |id| format!("{} \u{00B7} {}", id.name, id.connector),
        )
}

fn add_profile_scope_row(state: &SettingsState, look: &KylverLook, _surface: Color) -> El {
    let c = &look.kit.c;
    let well_fill = input_well_fill(look);
    let title_ink = readable_body_ink(look, well_fill, Color::TRANSPARENT, c.text_strong);
    let sub_ink = readable_body_ink(look, well_fill, Color::TRANSPARENT, c.text_muted);
    let subtitle = scope_subtitle(state);

    row()
        .key(format!("settings-row-{HDR_DRAFT_SCOPE_KEY}"))
        .w_full()
        .min_w(0.0)
        .px(14.0)
        .py(12.0)
        .gap(12.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(well_fill)
        .child(look.icon_el(IconName::Monitor, 16.0, sub_ink))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text("Only on this display")
                        .font(row_title_font(look))
                        .color(title_ink),
                )
                .child(
                    text(subtitle)
                        .font(row_desc_font(look))
                        .color(sub_ink)
                        .truncate(),
                ),
        )
        .child(switch_control(
            look,
            format!("settings-switch-{HDR_DRAFT_SCOPE_KEY}"),
            "Only on this display",
            state.hdr_draft_output_scoped,
            false,
            |s, on, _| s.hdr_draft_output_scoped = on,
        ))
}

fn field_label_row(look: &KylverLook, surface: Color, label: &str, requirement: &str) -> El {
    let c = &look.kit.c;
    let label_ink = readable_body_ink(look, surface, Color::TRANSPARENT, c.text_strong);
    let req_ink = readable_body_ink(look, surface, Color::TRANSPARENT, c.text_muted);
    row()
        .w_full()
        .gap(8.0)
        .items_center()
        .child(
            text(label.to_owned())
                .font(row_title_font(look))
                .color(label_ink),
        )
        .child(
            text(requirement.to_owned())
                .font(row_desc_font(look))
                .color(req_ink),
        )
}

fn draft_input_frame(look: &KylverLook, focused: bool, has_error: bool, input: El) -> El {
    let c = &look.kit.c;
    let border_color = if has_error {
        c.danger.border
    } else if focused {
        c.border_focus
    } else {
        control_border(look)
    };
    let mut frame = row()
        .w_full()
        .min_w(0.0)
        .h(36.0)
        .px(12.0)
        .items_center()
        .radius(look.round(6.0))
        .fill(input_well_fill(look))
        .border(1.0, border_color)
        .child(input);
    if focused {
        frame = frame.outline(2.0, 1.0, c.border_focus);
    }
    frame
}

fn inline_error_row(look: &KylverLook, surface: Color, err_msg: &'static str) -> El {
    let err_ink = readable_danger_ink(look, surface, look.kit.c.danger.fg);
    row()
        .key("hdr-draft-app-id-error")
        .role("alert")
        .w_full()
        .gap(6.0)
        .items_center()
        .child(look.icon_el(IconName::Warning, 13.0, err_ink))
        .child(
            text(err_msg)
                .font(row_desc_font(look))
                .color(err_ink)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .wrap(),
        )
}

fn build_draft_input(look: &KylverLook, edit: &TextEdit, spec: &DraftFieldSpec<'_>) -> El {
    let edit_key = spec.edit_key;
    let kit = &look.kit;
    let c = &kit.c;
    let placeholder_ink = readable_body_ink(
        look,
        input_well_fill(look),
        Color::TRANSPARENT,
        c.text_muted,
    );
    let mut input = text_input(edit, compact_font(look))
        .single_line()
        .key(format!("settings-text-{edit_key}"))
        .label(spec.label.to_owned())
        .placeholder(spec.placeholder.to_owned(), placeholder_ink)
        .color(c.text_strong)
        .caret(c.text_accent, kit.selection())
        .spellcheck(false)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .on_edit(move |s: &mut SettingsState| {
            s.draft_edits
                .entry(edit_key.to_owned())
                .or_insert_with(|| TextEdit::new(""))
        })
        .on_input_key(|s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
            if ev.key == Key::Enter {
                s.add_custom_hdr_profile_tx(tx);
                return true;
            }
            false
        });
    if let Some(err_msg) = spec.error {
        input = input.description(err_msg.to_owned());
    }
    if spec.validate_on_blur {
        input = input
            .on_input_change(|s: &mut SettingsState, _tx: &mut Tx| {
                s.sync_hdr_draft_app_id_error();
            })
            .on_focus_change(|s: &mut SettingsState, now_focused: bool, _tx: &mut Tx| {
                if !now_focused && s.hdr_add_profile_open {
                    let _ = s.validate_hdr_draft_app_id();
                }
            });
    }
    input
}

fn draft_field_el(
    state: &SettingsState,
    look: &KylverLook,
    surface: Color,
    spec: DraftFieldSpec<'_>,
) -> El {
    let fallback = TextEdit::new("");
    let edit = state.draft_edits.get(spec.edit_key).unwrap_or(&fallback);
    let input = build_draft_input(look, edit, &spec);
    let mut field = col()
        .w_full()
        .min_w(0.0)
        .gap(6.0)
        .child(field_label_row(look, surface, spec.label, spec.requirement))
        .child(draft_input_frame(
            look,
            edit.focused,
            spec.error.is_some(),
            input,
        ));
    if spec.edit_key == HDR_DRAFT_APP_ID_EDIT_KEY {
        field = field.key(HDR_DRAFT_APP_ID_FIELD_KEY);
    }
    if let Some(err_msg) = spec.error {
        field = field.child(inline_error_row(look, surface, err_msg));
    }
    field
}

fn optional_fields_group(
    state: &SettingsState,
    look: &KylverLook,
    compact: bool,
    surface: Color,
) -> El {
    let title_field = draft_field_el(
        state,
        look,
        surface,
        DraftFieldSpec {
            edit_key: HDR_DRAFT_TITLE_EDIT_KEY,
            label: "Window title",
            requirement: "Optional",
            placeholder: "Match part of a title",
            error: None,
            validate_on_blur: false,
        },
    );
    let label_field = draft_field_el(
        state,
        look,
        surface,
        DraftFieldSpec {
            edit_key: HDR_DRAFT_LABEL_EDIT_KEY,
            label: "Display label",
            requirement: "Optional",
            placeholder: "Name this profile",
            error: None,
            validate_on_blur: false,
        },
    );

    if compact {
        col()
            .key("hdr-draft-optional-fields")
            .w_full()
            .min_w(0.0)
            .gap(12.0)
            .child(title_field)
            .child(label_field)
    } else {
        row()
            .key("hdr-draft-optional-fields")
            .w_full()
            .min_w(0.0)
            .gap(12.0)
            .items_start()
            .child(el().grow(1.0).shrink().min_w(0.0).child(title_field))
            .child(el().grow(1.0).shrink().min_w(0.0).child(label_field))
    }
}

fn add_profile_panel(
    state: &SettingsState,
    look: &KylverLook,
    compact: bool,
    menu_layer: &mut Vec<El>,
) -> El {
    let installed_apps = &state.hdr_installed_apps;
    let surface = card_surface(look);
    let c = &look.kit.c;
    let heading_ink = readable_body_ink(look, surface, Color::TRANSPARENT, c.text_strong);
    let mut panel = col()
        .key("hdr-add-profile-panel")
        .w_full()
        .min_w(0.0)
        .px(20.0)
        .py(18.0)
        .gap(16.0)
        .fill(surface)
        .child(
            text("New HDR window profile")
                .key("hdr-add-profile-heading")
                .font(form_heading_font(look))
                .color(heading_ink),
        );

    if !state.hdr.open_windows.is_empty() {
        let mut quick_add = col().w_full().gap(8.0).child(
            text("Quick-add from open windows")
                .font(row_desc_font(look))
                .color(readable_body_ink(
                    look,
                    surface,
                    Color::TRANSPARENT,
                    c.text_muted,
                )),
        );
        for win in &state.hdr.open_windows {
            quick_add = quick_add.child(open_window_quick_add_row(state, look, win));
        }
        panel = panel.child(quick_add);
    }

    if !installed_apps.is_empty() {
        panel = panel.child(installed_app_picker_row(
            state,
            look,
            installed_apps,
            menu_layer,
        ));
    }

    panel
        .child(draft_field_el(
            state,
            look,
            surface,
            DraftFieldSpec {
                edit_key: HDR_DRAFT_APP_ID_EDIT_KEY,
                label: "App ID or glob",
                requirement: "Required",
                placeholder: "e.g. mpv or steam_app_*",
                error: state.hdr_draft_app_id_error,
                validate_on_blur: true,
            },
        ))
        .child(optional_fields_group(state, look, compact, surface))
        .child(add_profile_scope_row(state, look, surface))
        .child(el().w_full().h(1.0).fill(panel_border(look)).a11y_hidden())
        .child(add_profile_actions(state, look, surface))
}

fn create_profile_button(look: &KylverLook, surface: Color, ready: bool) -> El {
    if ready {
        return action_button(
            look,
            "hdr-draft-create".to_owned(),
            "Create Profile",
            Some(IconName::Plus),
            true,
            false,
            |s, tx| s.add_custom_hdr_profile_tx(tx),
        );
    }
    let c = &look.kit.c;
    let fill = look.fill.muted;
    let ink = readable_body_ink(look, surface, fill, c.text_base);
    row()
        .key("hdr-draft-create")
        .role("button")
        .label("Create Profile")
        .min_h(30.0)
        .px(12.0)
        .py(5.0)
        .gap(6.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(fill)
        .border(1.0, control_border(look))
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .hover(c.hover)
        .press(c.pressed)
        .press_on_return()
        .on_press(|s: &mut SettingsState, tx: &mut Tx| s.add_custom_hdr_profile_tx(tx))
        .child(look.icon_el(IconName::Plus, 14.0, ink))
        .child(
            text("Create Profile")
                .font(small_medium_font(look))
                .color(ink)
                .a11y_hidden(),
        )
}

fn cancel_profile_button(look: &KylverLook, surface: Color) -> El {
    let c = &look.kit.c;
    let ink = readable_body_ink(look, surface, Color::TRANSPARENT, c.text_strong);
    row()
        .key("hdr-draft-cancel")
        .role("button")
        .label("Cancel")
        .min_h(30.0)
        .px(12.0)
        .py(5.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(Color::TRANSPARENT)
        .border(1.0, c.border_strong)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .hover(c.hover)
        .press(c.pressed)
        .press_on_return()
        .on_press(|s: &mut SettingsState| s.cancel_hdr_add_profile())
        .child(
            text("Cancel")
                .font(small_medium_font(look))
                .color(ink)
                .a11y_hidden(),
        )
}

fn add_profile_actions(state: &SettingsState, look: &KylverLook, surface: Color) -> El {
    let ready = !state
        .draft_edits
        .get(HDR_DRAFT_APP_ID_EDIT_KEY)
        .map_or("", |e| e.text.trim())
        .is_empty();
    row()
        .key("hdr-draft-actions")
        .w_full()
        .gap(8.0)
        .items_center()
        .child(el().grow(1.0))
        .child(cancel_profile_button(look, surface))
        .child(create_profile_button(look, surface, ready))
}

fn installed_app_picker_row(
    state: &SettingsState,
    look: &KylverLook,
    installed_apps: &[DesktopApp],
    menu_layer: &mut Vec<El>,
) -> El {
    let options: Vec<ChoiceOption> = installed_apps
        .iter()
        .take(MAX_INSTALLED_APP_PICKER_ITEMS)
        .map(|app| {
            let app_id = desktop_app_matcher_id(app);
            let label = app.name.clone();
            let menu_label = label.clone();
            ChoiceOption::new(menu_label, false, move |s, _| {
                s.prefill_hdr_draft(&app_id, &label);
            })
        })
        .collect();
    let picker = choice_menu(
        state,
        look,
        ChoiceSpec {
            id: Cow::Borrowed("hdr-pick-installed-app"),
            title: Cow::Borrowed("Pick installed application"),
            current: "Pick Installed App\u{2026}".to_owned(),
            disabled: false,
            options,
        },
        menu_layer,
    );
    option_row(look, ADD_INSTALLED_APP_META.row_spec(), picker)
}

fn desktop_app_matcher_id(app: &DesktopApp) -> String {
    app.startup_wm_class
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(
            || {
                app.desktop_id
                    .strip_suffix(".desktop")
                    .unwrap_or(&app.desktop_id)
                    .to_owned()
            },
            str::to_owned,
        )
}

fn saved_rule_accordion_row(state: &SettingsState, look: &KylverLook, rule: &WindowHdrRule) -> El {
    let row_key = format!("rule:{}", rule.id);
    let expanded = state.selected_hdr_rule_id.as_deref() == Some(row_key.as_str());
    let title_str = if rule.label.trim().is_empty() {
        rule.matcher.app_id.as_str().to_owned()
    } else {
        rule.label.clone()
    };
    let matcher_kind = match (&rule.matcher.title, rule.matcher.is_output_scoped()) {
        (Some(_), true) => "App + Title \u{00B7} Output",
        (Some(_), false) => "App + Title",
        (None, true) => "App \u{00B7} Output",
        (None, false) => "App",
    };
    let connector = rule.matcher.output_name.as_deref().unwrap_or("");
    let rule_id_toggle = rule.id.clone();
    let rule_id_del = rule.id.clone();
    let header_title = row()
        .gap(8.0)
        .items_center()
        .child(look.icon_el(IconName::AppWindow, 15.0, look.kit.c.icon_accent))
        .child(
            text(title_str.clone())
                .font(row_title_font(look))
                .color(look.kit.c.text_base)
                .shrink()
                .truncate(),
        )
        .child(badge_pill(look, matcher_kind, BadgeTone::Muted))
        .child(connector_hdr_badge(state, look, connector));

    let trailing = row()
        .gap(8.0)
        .items_center()
        .child(switch_control(
            look,
            format!("hdr-rule-enable-{}", rule.id),
            &format!("Enable HDR rule {title_str}"),
            rule.enabled,
            false,
            move |s, on, _| s.toggle_hdr_rule_enabled(&rule_id_toggle, on),
        ))
        .child(danger_action_button(
            look,
            format!("hdr-rule-delete-{}", rule.id),
            "Delete",
            Some(IconName::Trash),
            false,
            move |s, _| s.delete_hdr_rule(&rule_id_del),
        ));

    accordion_shell(
        look,
        AccordionShellSpec {
            disclosure_id: format!("hdr-row-{}", rule.id),
            trigger_key: format!("hdr-trigger-{}", rule.id),
            drawer_key: format!("hdr-rule-drawer-{}", rule.id),
            row_key,
            a11y_label: format!("{title_str} HDR overrides"),
            sub: rule.matcher.app_id.as_str(),
            expanded,
            header_title,
            trailing,
        },
        || rule_override_drawer(state, rule),
    )
}

fn session_window_accordion_row(
    state: &SettingsState,
    look: &KylverLook,
    win: &WindowSummary,
) -> El {
    let row_key = format!("win:{}", win.id);
    let expanded = state.selected_hdr_rule_id.as_deref() == Some(row_key.as_str());
    let title_str = if win.title.trim().is_empty() {
        win.app_id.clone()
    } else {
        win.title.clone()
    };
    let win_id = win.id;
    let header_title = row()
        .gap(8.0)
        .items_center()
        .child(look.icon_el(IconName::AppWindow, 15.0, look.kit.c.icon_accent))
        .child(
            text(title_str.clone())
                .font(row_title_font(look))
                .color(look.kit.c.text_base)
                .shrink()
                .truncate(),
        )
        .child(badge_pill(look, "Session", BadgeTone::Accent))
        .child(connector_hdr_badge(state, look, &win.output_name));

    let trailing = row()
        .gap(8.0)
        .items_center()
        .child(action_button(
            look,
            format!("hdr-win-save-{win_id}"),
            "Save",
            Some(IconName::Check),
            true,
            false,
            move |s, _| s.save_hdr_window(win_id, HdrSaveScope::App, None, false),
        ))
        .child(action_button(
            look,
            format!("hdr-win-reset-{win_id}"),
            "Reset",
            Some(IconName::Refresh),
            false,
            false,
            move |s, _| s.reset_hdr_window(win_id, false),
        ));

    accordion_shell(
        look,
        AccordionShellSpec {
            disclosure_id: format!("hdr-win-row-{win_id}"),
            trigger_key: format!("hdr-win-trigger-{win_id}"),
            drawer_key: format!("hdr-win-drawer-{win_id}"),
            row_key,
            a11y_label: format!("{title_str} session HDR overrides"),
            sub: &win.app_id,
            expanded,
            header_title,
            trailing,
        },
        || session_window_drawer(state, win_id),
    )
}

fn accordion_shell(
    look: &KylverLook,
    spec: AccordionShellSpec<'_>,
    content: impl FnOnce() -> El,
) -> El {
    let c = &look.kit.c;
    let chevron = if spec.expanded {
        IconName::ChevronDown
    } else {
        IconName::ChevronRight
    };
    let trigger = row()
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(12.0)
        .gap(10.0)
        .items_center()
        .hover(look.kit.alpha(c.bg_accent, 0.08))
        .cursor(Cursor::Pointer)
        .child(look.icon_el(chevron, 16.0, c.icon_accent))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(spec.header_title)
                .child(
                    text(spec.sub.to_owned())
                        .font(row_desc_font(look))
                        .color(c.text_muted)
                        .truncate(),
                ),
        )
        .child(spec.trailing);
    let key_for_toggle = spec.row_key;
    let (trig_el, content_el) = Disclosure::new(spec.disclosure_id, spec.expanded)
        .trigger_key(spec.trigger_key)
        .content_key(&spec.drawer_key)
        .label(spec.a11y_label)
        .trigger(trigger)
        .content_with(content)
        .on_toggle_tx(move |s: &mut SettingsState, _| s.toggle_hdr_accordion_row(&key_for_toggle))
        .build_parts();

    col()
        .w_full()
        .min_w(0.0)
        .clip_rounded(0.0)
        .fill(if spec.expanded {
            look.kit.alpha(c.bg_accent, 0.08)
        } else {
            Color::TRANSPARENT
        })
        .child(trig_el)
        .children(content_el)
}

fn connector_hdr_badge(state: &SettingsState, look: &KylverLook, connector: &str) -> El {
    if connector.trim().is_empty() {
        return badge_pill(look, "All outputs", BadgeTone::Muted);
    }
    let short_label =
        crate::display_identity::display_identity_for(&state.displays.outputs, connector)
            .map_or_else(|| connector.to_owned(), |id| id.short_label);
    let hdr_on = state
        .displays
        .outputs
        .iter()
        .find(|o| o.name == connector)
        .is_some_and(|o| o.enabled && o.hdr_enabled);
    if hdr_on {
        badge_pill(
            look,
            format!("{short_label} \u{00B7} HDR ON"),
            BadgeTone::Accent,
        )
    } else {
        badge_pill(
            look,
            format!("{short_label} \u{00B7} SDR"),
            BadgeTone::Muted,
        )
    }
}

fn empty_profiles_row(look: &KylverLook, filtered: bool) -> El {
    let msg = if filtered {
        "No HDR window profiles match your filter."
    } else {
        "No saved per-window HDR rules or active session overrides. Press Mod+H in any window or click Add Window Profile."
    };
    row().w_full().px(18.0).py(16.0).child(
        text(msg)
            .font(row_desc_font(look))
            .color(look.kit.c.text_muted)
            .wrap(),
    )
}

fn rule_matches_query(rule: &WindowHdrRule, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    rule.id.to_ascii_lowercase().contains(query)
        || rule.label.to_ascii_lowercase().contains(query)
        || rule
            .matcher
            .app_id
            .as_str()
            .to_ascii_lowercase()
            .contains(query)
        || rule
            .matcher
            .title
            .as_ref()
            .is_some_and(|t| t.as_str().to_ascii_lowercase().contains(query))
        || rule
            .matcher
            .output_name
            .as_deref()
            .is_some_and(|o| o.to_ascii_lowercase().contains(query))
}

fn window_matches_query(win: &WindowSummary, query: &str) -> bool {
    if query.is_empty() {
        return true;
    }
    win.app_id.to_ascii_lowercase().contains(query)
        || win.title.to_ascii_lowercase().contains(query)
        || win.output_name.to_ascii_lowercase().contains(query)
}
