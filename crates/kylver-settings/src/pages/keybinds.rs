// SPDX-License-Identifier: MIT

//! Page 5: Keybinds — declarative chord rebinding (`keybinds.toml`), live conflict badges,
//! window resize step stepper, `keybinds.luau` editor handoff & reload, and reset-all action.

use std::fmt::Write as _;
use std::rc::Rc;

use kylver_kit::{IconName, KylverLook};
use kylver_luau::{
    DEFAULT_RESIZE_STEP_PX, KeybindCategory, LockscreenKeybindPolicy, MAX_RESIZE_STEP_PX,
    MIN_RESIZE_STEP_PX,
};
use kylver_services::EditorTarget;
use rune::{Cursor, El, KeyEvent, Tx, col, row, text};

use crate::controls::{
    BadgeTone, KeycapSpec, Range, RowSpec, action_button, badge_pill, conflict_link_pill,
    control_border, group_card, icon_button, keybind_capture_keycap, keyed_number_stepper,
    mono_font, option_row, row_desc_font, section_heading, segmented_toggles_owned,
    small_medium_font, switch_row,
};
use crate::host::KeybindEntry;
use crate::search::{SearchMeta, SearchQuery};
use crate::shortcut_conflicts::{
    ConflictTarget, LAYOUT_SWITCH_CONFLICT_ID, LAYOUT_SWITCH_TITLE, active_layout_switch_chord,
    canonical_chord, format_display_chord, keybind_conflict_targets, keybind_matches_chord,
    layout_switch_conflicts, layout_switch_matches_chord,
};
use crate::state::{KeybindFilter, PageTarget, SettingsPage, SettingsState};

/// Searchable keywords for global settings search across the Keybinds page.
pub const SEARCH_KEYWORDS: &str = "keybinds shortcuts hotkeys chords rebind resize step pixels keybinds.toml keybinds.luau workflow shell apps windows layout workspaces session conflict reset reload hardware media audio volume mute mic brightness keyboard backlight system overlays lock lockscreen clipboard emoji theme power menu bar toggle notifications dnd cheatsheet universal copy paste cut super terminal layout switch";

const PAGE_WIDE_KEYWORDS: &str = "keybinds shortcuts hotkeys chords rebind conflict";

const LOCKSCREEN_ROW_KEY: &str = "settings-row-keybinds-lockscreen-hardware-keys";
const WORKFLOWS_SECTION_KEY: &str = "keybinds-section-workflows";

const RESIZE_STEP_META: SearchMeta = SearchMeta::new(
    "keybinds-resize-step",
    "Window resize step",
    "Logical pixel increment applied per keyboard resize step (16\u{2013}160 px).",
    "windows layout resize step pixels incremental width height keybinds.toml",
);
const NUMBERED_WORKSPACES_META: SearchMeta = SearchMeta::new(
    "keybinds-numbered-workspaces",
    "Numbered workspaces (1\u{2013}10)",
    "Mod+1\u{2013}0 switches workspace. Add Shift to move a window or, on scroll, Ctrl to move a column.",
    "workspaces numbered switch move mod+1 mod+9 mod+0 mod+10 mod+shift+1 mod+shift+0 session",
);
const LOCKSCREEN_KEYS_META: SearchMeta = SearchMeta::new(
    "keybinds-lockscreen-hardware-keys",
    "Lock-screen key permissions",
    "Manage Volume & mute, Playback, and Brightness keys while locked in Power & Lock. Reset all keybinds restores all three to allowed.",
    "hardware media audio volume mute mic brightness keyboard backlight lock screen lockscreen allow keys keybinds.toml power",
);
const UNIVERSAL_COPY_PASTE_META: SearchMeta = SearchMeta::new(
    "keybinds-universal-copy-paste",
    "Universal Super+C / Super+V copy & paste",
    "Translate Super+C/V/X to Ctrl+Shift+C/V in terminals and Ctrl+C/V/X in other apps. Excluded VMs and remote viewers receive raw Super chords.",
    "system overlays universal copy paste cut super clipboard terminal exclusions keybinds.toml",
);
const WORKFLOWS_META: SearchMeta = SearchMeta::new(
    "keybinds-workflow-script",
    "workflows/keybinds/keybinds.luau",
    "Programmatic keybind handlers, conditional macros, and custom Luau workflow logic.",
    "advanced luau workflows keybinds.luau custom script editor reload override bundled",
);
const RESET_ALL_META: SearchMeta = SearchMeta::new(
    "keybinds-reset-all",
    "Reset all keybinds",
    "Restore keybinds, resize step, universal copy/paste, and lock-screen Volume & mute, Playback, and Brightness permissions to defaults (all allowed) in keybinds.toml.",
    "reset all keybinds defaults restore keybinds.toml lockscreen volume playback brightness",
);

const STATIC_METAS: &[SearchMeta] = &[
    RESIZE_STEP_META,
    NUMBERED_WORKSPACES_META,
    LOCKSCREEN_KEYS_META,
    UNIVERSAL_COPY_PASTE_META,
    WORKFLOWS_META,
    RESET_ALL_META,
];

struct ViewFilter<'a> {
    query: &'a SearchQuery,
    filter: KeybindFilter,
    search_chord: Option<&'a str>,
    any_conflicts: bool,
}

impl ViewFilter<'_> {
    fn has_active_list_filter(&self) -> bool {
        self.filter != KeybindFilter::All || self.search_chord.is_some()
    }

    fn matches_entry(&self, kb: &KeybindEntry) -> bool {
        if self.filter == KeybindFilter::Changed && !kb.overridden {
            return false;
        }
        if self.filter == KeybindFilter::Conflicting && kb.conflict_with.is_empty() {
            return false;
        }
        if let Some(chord) = self.search_chord
            && !keybind_matches_chord(kb, chord)
        {
            return false;
        }
        keybind_matches(kb, self.query, self.any_conflicts)
    }

    fn matches_static(&self, meta: SearchMeta, overridden: bool) -> bool {
        if self.search_chord.is_some() || self.filter == KeybindFilter::Conflicting {
            return false;
        }
        if self.filter == KeybindFilter::Changed && !overridden {
            return false;
        }
        meta.matches(self.query)
    }
}

const fn category_section_key(category: KeybindCategory) -> &'static str {
    match category {
        KeybindCategory::ShellApps => "keybinds-section-shell-apps",
        KeybindCategory::WindowsLayout => "keybinds-section-windows-layout",
        KeybindCategory::WorkspacesSession => "keybinds-section-workspaces-session",
        KeybindCategory::HardwareMedia => "keybinds-section-hardware-media",
        KeybindCategory::SystemOverlays => "keybinds-section-system-overlays",
    }
}

const fn category_jump_key(category: KeybindCategory) -> &'static str {
    match category {
        KeybindCategory::ShellApps => "keybinds-jump-shell-apps",
        KeybindCategory::WindowsLayout => "keybinds-jump-windows-layout",
        KeybindCategory::WorkspacesSession => "keybinds-jump-workspaces-session",
        KeybindCategory::HardwareMedia => "keybinds-jump-hardware-media",
        KeybindCategory::SystemOverlays => "keybinds-jump-system-overlays",
    }
}

#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    matches_query(state, &SearchQuery::parse(needle))
}

#[must_use]
pub fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    if query.is_empty() || STATIC_METAS.iter().any(|meta| meta.matches(query)) {
        return true;
    }
    let any_conflicts = state.keybinds.iter().any(|kb| !kb.conflict_with.is_empty());
    if !layout_switch_conflicts(&state.keybinds, &state.input_config.config.keyboard).is_empty()
        && query.matches_fields(&[LAYOUT_SWITCH_TITLE, "super+space mod+space conflict"])
    {
        return true;
    }
    state
        .keybinds
        .iter()
        .any(|kb| keybind_matches(kb, query, any_conflicts))
}

fn query_as_canonical_chord(query: &SearchQuery) -> Option<String> {
    let tokens = query.tokens();
    if tokens.is_empty() {
        return None;
    }
    let joined = tokens.join(" ");
    joined.contains('+').then(|| canonical_chord(&joined))?
}

fn keybind_matches(kb: &KeybindEntry, query: &SearchQuery, any_conflicts: bool) -> bool {
    if query.is_empty() {
        return true;
    }
    if query.tokens() == ["conflict"] && any_conflicts {
        return !kb.conflict_with.is_empty();
    }
    if query.matches_text(PAGE_WIDE_KEYWORDS) {
        return true;
    }
    if let Some(target_chord) = query_as_canonical_chord(query)
        && keybind_matches_chord(kb, &target_chord)
    {
        return true;
    }
    let display_current = format_display_chord(&kb.current_chord);
    let display_default = format_display_chord(&kb.default_chord);
    let mut fields: Vec<&str> = vec![
        &kb.label,
        &kb.id,
        &kb.description,
        &kb.current_chord,
        &kb.default_chord,
        &display_current,
        &display_default,
        kb.category.label(),
    ];
    fields.extend(kb.active_aliases.iter().map(String::as_str));
    fields.extend(kb.default_aliases.iter().map(String::as_str));
    query.matches_fields(&fields)
}

struct ToolbarContext {
    visible_categories: Vec<KeybindCategory>,
    show_lock_jump: bool,
    show_workflows_jump: bool,
}

impl ToolbarContext {
    fn has_jumps(&self) -> bool {
        !self.visible_categories.is_empty() || self.show_lock_jump || self.show_workflows_jump
    }
}

fn make_view_filter<'a>(state: &'a SettingsState, query: &'a SearchQuery) -> ViewFilter<'a> {
    let any_conflicts = state.keybinds.iter().any(|kb| !kb.conflict_with.is_empty());
    let search = state.keybind_search_state();
    ViewFilter {
        query,
        filter: search.filter,
        search_chord: search.chord.as_deref(),
        any_conflicts,
    }
}

fn has_visible_entries(state: &SettingsState, view_filter: &ViewFilter<'_>) -> bool {
    let any_section = KeybindCategory::ALL
        .into_iter()
        .any(|cat| category_has_rows(state, cat, view_filter));
    let (is_wf_override, _) = workflow_script(state);
    let any_wf = view_filter.matches_static(WORKFLOWS_META, is_wf_override);
    let show_reset =
        !view_filter.has_active_list_filter() && RESET_ALL_META.matches(view_filter.query);
    let kb = &state.input_config.config.keyboard;
    let has_switch_card = active_layout_switch_chord(kb).is_some()
        && should_show_layout_switch_card(
            state,
            view_filter,
            !layout_switch_conflicts(&state.keybinds, kb).is_empty(),
        );
    any_section || any_wf || has_switch_card || show_reset
}

fn category_has_rows(
    state: &SettingsState,
    category: KeybindCategory,
    view_filter: &ViewFilter<'_>,
) -> bool {
    let has_kb = state
        .keybinds
        .iter()
        .any(|kb| kb.category == category && view_filter.matches_entry(kb));
    if has_kb {
        return true;
    }
    match category {
        KeybindCategory::WindowsLayout => view_filter.matches_static(
            RESIZE_STEP_META,
            state.resize_step_px != DEFAULT_RESIZE_STEP_PX,
        ),
        KeybindCategory::WorkspacesSession => {
            view_filter.matches_static(NUMBERED_WORKSPACES_META, false)
        }
        KeybindCategory::HardwareMedia => view_filter.matches_static(
            LOCKSCREEN_KEYS_META,
            !state.lockscreen_keybind_policy.is_default(),
        ),
        KeybindCategory::SystemOverlays => view_filter.matches_static(
            UNIVERSAL_COPY_PASTE_META,
            !state.universal_copy_paste_policy.is_default(),
        ),
        KeybindCategory::ShellApps => false,
    }
}

#[must_use]
pub fn toolbar_bar(state: &SettingsState) -> Option<El> {
    let look = &state.look;
    let query = SearchQuery::parse(&state.search_query.text);
    let view_filter = make_view_filter(state, &query);
    if !view_filter.has_active_list_filter() && !has_visible_entries(state, &view_filter) {
        return None;
    }
    let (is_wf_override, _) = workflow_script(state);
    let toolbar_ctx = ToolbarContext {
        visible_categories: KeybindCategory::ALL
            .into_iter()
            .filter(|&cat| category_has_rows(state, cat, &view_filter))
            .collect(),
        show_lock_jump: view_filter.matches_static(
            LOCKSCREEN_KEYS_META,
            !state.lockscreen_keybind_policy.is_default(),
        ),
        show_workflows_jump: view_filter.matches_static(WORKFLOWS_META, is_wf_override),
    };
    Some(
        col()
            .key("keybinds-toolbar-bar")
            .w_full()
            .min_w(0.0)
            .px(look.space.xl)
            .pt(look.space.sm)
            .pb(look.space.sm)
            .fill(look.kit.c.bg_base)
            .border_sides([0.0, 0.0, 1.0, 0.0], crate::controls::panel_border(look))
            .child(toolbar(state, look, &toolbar_ctx)),
    )
}

#[must_use]
pub fn build(state: &SettingsState) -> Vec<El> {
    let look = &state.look;
    let query = SearchQuery::parse(&state.search_query.text);
    let view_filter = make_view_filter(state, &query);
    let sections: Vec<(KeybindCategory, El)> = KeybindCategory::ALL
        .into_iter()
        .filter_map(|cat| category_section(state, cat, &view_filter).map(|card| (cat, card)))
        .collect();
    let workflows_card = workflows_section(state, look, &view_filter);
    let layout_switch_banner = layout_switch_cross_page_card(state, look, &view_filter);
    let show_reset = !view_filter.has_active_list_filter() && RESET_ALL_META.matches(&query);

    let mut out = Vec::new();
    if let Some(card) = layout_switch_banner {
        out.push(card);
    }
    let section_count = push_rendered_sections(&mut out, look, sections, workflows_card);
    if section_count == 0 && view_filter.has_active_list_filter() {
        out.push(empty_filter_card(look));
    }
    if show_reset {
        out.push(reset_all_row(state));
    }
    out
}

const fn category_card_key(category: KeybindCategory) -> &'static str {
    match category {
        KeybindCategory::ShellApps => "keybinds-card-shell-apps",
        KeybindCategory::WindowsLayout => "keybinds-card-windows-layout",
        KeybindCategory::WorkspacesSession => "keybinds-card-workspaces-session",
        KeybindCategory::HardwareMedia => "keybinds-card-hardware-media",
        KeybindCategory::SystemOverlays => "keybinds-card-system-overlays",
    }
}

fn push_rendered_sections(
    out: &mut Vec<El>,
    look: &KylverLook,
    sections: Vec<(KeybindCategory, El)>,
    workflows_card: Option<El>,
) -> usize {
    let mut section_count = 0usize;
    for (category, card) in sections {
        let heading = section_heading(
            look,
            &category.label().to_ascii_uppercase(),
            section_count == 0,
        )
        .key(category_section_key(category));
        out.push(heading);
        out.push(card.key(category_card_key(category)));
        section_count += 1;
    }
    if let Some(card) = workflows_card {
        let heading = section_heading(look, "ADVANCED LUAU WORKFLOWS", section_count == 0)
            .key(WORKFLOWS_SECTION_KEY);
        out.push(heading);
        out.push(card.key("keybinds-card-workflows"));
        section_count += 1;
    }
    section_count
}

fn changed_entry_count(state: &SettingsState) -> usize {
    let keybinds = state.keybinds.iter().filter(|kb| kb.overridden).count();
    let (is_wf_override, _) = workflow_script(state);
    let statics = usize::from(state.resize_step_px != DEFAULT_RESIZE_STEP_PX)
        + usize::from(!state.lockscreen_keybind_policy.is_default())
        + usize::from(!state.universal_copy_paste_policy.is_default())
        + usize::from(is_wf_override);
    keybinds + statics
}

fn toolbar(state: &SettingsState, look: &KylverLook, ctx: &ToolbarContext) -> El {
    let changed_count = changed_entry_count(state);
    let conflict_count = state
        .keybinds
        .iter()
        .filter(|kb| !kb.conflict_with.is_empty())
        .count();
    let active_filter = state.keybind_search_state().filter;
    let filter_strip = segmented_toggles_owned(
        look,
        "keybinds-filter",
        vec![
            (
                "All".to_owned(),
                active_filter == KeybindFilter::All,
                Rc::new(|s: &mut SettingsState, _| s.set_keybind_filter(KeybindFilter::All)),
            ),
            (
                format!("Changed ({changed_count})"),
                active_filter == KeybindFilter::Changed,
                Rc::new(|s: &mut SettingsState, _| s.set_keybind_filter(KeybindFilter::Changed)),
            ),
            (
                format!("Conflicting ({conflict_count})"),
                active_filter == KeybindFilter::Conflicting,
                Rc::new(|s: &mut SettingsState, _| {
                    s.set_keybind_filter(KeybindFilter::Conflicting);
                }),
            ),
        ],
    );

    let filter_row = row()
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .gaps(8.0, 10.0)
        .items_center()
        .child(filter_strip)
        .child(search_capture_control(state, look));

    let mut container = col()
        .key("keybinds-toolbar")
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .child(filter_row);

    if ctx.has_jumps() {
        container = container.child(category_jump_row(look, ctx));
    }
    container
}

fn capture_button_label(recording: bool, active_chord: Option<&str>) -> String {
    if recording {
        "Press keys\u{2026}".to_owned()
    } else if let Some(chord) = active_chord {
        format!("Shortcut: {}", format_display_chord(chord))
    } else {
        "Find by shortcut".to_owned()
    }
}

fn search_capture_style(
    look: &KylverLook,
    recording: bool,
    has_chord: bool,
) -> (rune::Color, rune::Color, rune::Color, rune::Color) {
    let kit = &look.kit;
    let c = &kit.c;
    if recording || has_chord {
        let hover = if recording {
            kit.alpha(c.bg_accent, 0.28)
        } else {
            c.hover
        };
        (
            kit.alpha(c.bg_accent, 0.18),
            look.border_accent,
            c.text_accent,
            hover,
        )
    } else {
        (look.fill.muted, control_border(look), c.text_base, c.hover)
    }
}

fn search_capture_control(state: &SettingsState, look: &KylverLook) -> El {
    let search = state.keybind_search_state();
    let recording = search.recording;
    let active_chord = search.chord.as_deref();
    let has_chord = active_chord.is_some();
    let display = capture_button_label(recording, active_chord);
    let (fill, border, ink, hover) = search_capture_style(look, recording, has_chord);
    let label_font = if has_chord && !recording {
        mono_font(look)
    } else {
        small_medium_font(look)
    };
    let mut btn = row()
        .key("keybinds-search-capture")
        .role("button")
        .label("Filter by shortcut")
        .description(display.clone())
        .min_h(30.0)
        .px(10.0)
        .py(4.0)
        .gap(6.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(fill)
        .border(if recording { 1.5 } else { 1.0 }, border)
        .focusable(true)
        .focus_ring(2.0, -2.0, look.kit.c.border_focus)
        .cursor(Cursor::Pointer)
        .hover(hover)
        .press(look.kit.c.pressed)
        .on_press(|s: &mut SettingsState| s.start_recording_keybind_search())
        .child(look.icon_el(IconName::Keyboard, 13.0, ink))
        .child(text(display).font(label_font).color(ink).a11y_hidden());

    btn = if recording {
        btn.outline(2.0, -2.0, look.border_accent)
            .on_key(|s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| s.handle_key(ev, tx))
    } else {
        btn.press_on_return()
    };
    if !has_chord || recording {
        return btn;
    }
    row().gap(6.0).items_center().child(btn).child(icon_button(
        look,
        "keybinds-search-capture-clear".to_owned(),
        "Clear shortcut filter",
        IconName::Close,
        false,
        |s, _| s.set_keybind_search_chord(None),
    ))
}

fn category_jump_row(look: &KylverLook, ctx: &ToolbarContext) -> El {
    let mut jumps = row()
        .key("keybinds-category-jumps")
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .gaps(6.0, 6.0)
        .items_center();
    for &category in &ctx.visible_categories {
        let target_key = category_section_key(category);
        jumps = jumps.child(jump_pill(
            look,
            category_jump_key(category),
            category.label(),
            target_key,
        ));
    }
    if ctx.show_lock_jump {
        jumps = jumps.child(jump_pill(
            look,
            "keybinds-jump-lockscreen-keys",
            "Lock-screen keys",
            LOCKSCREEN_ROW_KEY,
        ));
    }
    if ctx.show_workflows_jump {
        jumps = jumps.child(jump_pill(
            look,
            "keybinds-jump-workflows",
            "Workflows",
            WORKFLOWS_SECTION_KEY,
        ));
    }
    jumps
}

fn jump_pill(
    look: &KylverLook,
    key: &'static str,
    label: &'static str,
    target_key: &'static str,
) -> El {
    let c = &look.kit.c;
    row()
        .key(key)
        .role("button")
        .label(format!("Jump to {label}"))
        .min_h(24.0)
        .px(9.0)
        .py(3.0)
        .items_center()
        .radius(look.round(999.0).min(10.0))
        .fill(look.fill.muted)
        .border(1.0, control_border(look))
        .hover(c.hover)
        .press(c.pressed)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(move |s: &mut SettingsState, tx: &mut Tx| {
            s.cancel_recording_keybind();
            tx.scroll_into_view_in("settings-page-scroll", target_key);
        })
        .child(
            text(label.to_owned())
                .font(small_medium_font(look))
                .color(c.text_muted)
                .a11y_hidden(),
        )
}

fn should_show_layout_switch_card(
    state: &SettingsState,
    view_filter: &ViewFilter<'_>,
    has_conflicts: bool,
) -> bool {
    if view_filter.filter == KeybindFilter::Changed {
        return false;
    }
    if view_filter.filter == KeybindFilter::Conflicting && !has_conflicts {
        return false;
    }
    let matches_text = view_filter.query.is_empty()
        || view_filter.query.matches_fields(&[
            LAYOUT_SWITCH_TITLE,
            "layout switch super+space mod+space conflict",
        ]);
    if !matches_text {
        return false;
    }
    let kb = &state.input_config.config.keyboard;
    match view_filter.search_chord {
        Some(needle) => layout_switch_matches_chord(kb, needle),
        None => has_conflicts,
    }
}

fn layout_switch_summary(
    chord: &str,
    conflicts: &[crate::shortcut_conflicts::LayoutSwitchConflict],
) -> String {
    let display = format_display_chord(chord);
    if conflicts.is_empty() {
        return format!("Configured on Input page as {display}.");
    }
    let names: Vec<String> = conflicts
        .iter()
        .map(|c| {
            if c.via_alias {
                format!("{} (alias)", c.label)
            } else {
                c.label.clone()
            }
        })
        .collect();
    format!(
        "Configured on Input page as {display}. Conflicts with {}.",
        names.join(", ")
    )
}

fn layout_switch_cross_page_card(
    state: &SettingsState,
    look: &KylverLook,
    view_filter: &ViewFilter<'_>,
) -> Option<El> {
    let kb = &state.input_config.config.keyboard;
    let (_, chord) = active_layout_switch_chord(kb)?;
    let conflicts = layout_switch_conflicts(&state.keybinds, kb);
    if !should_show_layout_switch_card(state, view_filter, !conflicts.is_empty()) {
        return None;
    }
    let desc = layout_switch_summary(&chord, &conflicts);
    let mut controls = row().gap(8.0).flex_wrap().items_center();
    if !conflicts.is_empty() {
        controls = controls.child(badge_pill(look, "Conflict", BadgeTone::Danger));
    }
    controls = controls
        .child(keycap_pill(look, &format_display_chord(&chord)))
        .child(action_button(
            look,
            "keybinds-open-input-layout-switch".to_owned(),
            "Input",
            Some(IconName::ArrowRight),
            false,
            false,
            |s, tx| s.open_input_layout_switch(tx),
        ));
    let card = group_card(
        look,
        vec![Some(option_row(
            look,
            RowSpec::new("keybinds-layout-switch-row", LAYOUT_SWITCH_TITLE, &desc).overridden(true),
            controls,
        ))],
    )?;
    Some(
        col()
            .key("keybinds-layout-switch-card")
            .w_full()
            .pb(look.space.md)
            .child(card),
    )
}

fn empty_filter_card(look: &KylverLook) -> El {
    group_card(
        look,
        vec![Some(option_row(
            look,
            RowSpec::new(
                "keybinds-empty-filters",
                "No shortcuts match these filters",
                "Clear the active filter or captured shortcut to see all bindings.",
            ),
            action_button(
                look,
                "keybinds-clear-filters".to_owned(),
                "Clear filters",
                Some(IconName::Close),
                false,
                false,
                |s, _| s.clear_keybind_filters(),
            ),
        ))],
    )
    .expect("empty filter card has one row")
    .key("keybinds-empty-filters-card")
}

fn reset_all_row(state: &SettingsState) -> El {
    let look = &state.look;
    let has_overrides = state.keybinds.iter().any(|kb| kb.overridden)
        || state.resize_step_px != DEFAULT_RESIZE_STEP_PX
        || !state.lockscreen_keybind_policy.is_default()
        || !state.universal_copy_paste_policy.is_default();
    let note = col().grow(1.0).shrink().min_w(220.0).child(
        text(RESET_ALL_META.description)
            .key("keybinds-reset-all-description")
            .font(row_desc_font(look))
            .color(look.kit.c.text_muted)
            .wrap(),
    );
    row()
        .key("keybinds-reset-all-row")
        .w_full()
        .pt(look.space.md)
        .flex_wrap()
        .gaps(10.0, look.space.xl)
        .items_center()
        .child(note)
        .child(action_button(
            look,
            "keybinds-reset-all".to_owned(),
            "Reset all keybinds to defaults",
            Some(IconName::Refresh),
            false,
            !has_overrides,
            |s, _| s.reset_all_keybinds(),
        ))
}

fn category_section(
    state: &SettingsState,
    category: KeybindCategory,
    view_filter: &ViewFilter<'_>,
) -> Option<El> {
    let look = &state.look;
    let mut rows: Vec<_> = state
        .keybinds
        .iter()
        .filter(|kb| kb.category == category)
        .filter(|kb| view_filter.matches_entry(kb))
        .map(|entry| Some(keybind_row(state, look, entry)))
        .collect();
    let extra = match category {
        KeybindCategory::WindowsLayout => view_filter
            .matches_static(
                RESIZE_STEP_META,
                state.resize_step_px != DEFAULT_RESIZE_STEP_PX,
            )
            .then(|| resize_step_row(state)),
        KeybindCategory::WorkspacesSession => view_filter
            .matches_static(NUMBERED_WORKSPACES_META, false)
            .then(|| numbered_workspaces_row(look)),
        KeybindCategory::HardwareMedia => view_filter
            .matches_static(
                LOCKSCREEN_KEYS_META,
                !state.lockscreen_keybind_policy.is_default(),
            )
            .then(|| lockscreen_keys_row(state)),
        KeybindCategory::SystemOverlays => view_filter
            .matches_static(
                UNIVERSAL_COPY_PASTE_META,
                !state.universal_copy_paste_policy.is_default(),
            )
            .then(|| universal_copy_paste_row(state)),
        _ => None,
    };
    if extra.is_some() {
        rows.push(extra);
    }
    group_card(look, rows)
}

fn resize_step_row(state: &SettingsState) -> El {
    let look = &state.look;
    let overridden = state.resize_step_px != DEFAULT_RESIZE_STEP_PX;
    let stepper = keyed_number_stepper(
        look,
        "keybinds-resize-step".to_owned(),
        "Window resize step".to_owned(),
        f64::from(state.resize_step_px),
        Range::new(
            f64::from(MIN_RESIZE_STEP_PX),
            f64::from(MAX_RESIZE_STEP_PX),
            8.0,
        ),
        "px",
        false,
        |s, val, _| {
            s.cancel_recording_keybind();
            s.set_resize_step_px(val.round() as i32);
        },
    );
    option_row(
        look,
        RESIZE_STEP_META.row_spec().overridden(overridden),
        stepper,
    )
}

fn numbered_workspaces_row(look: &KylverLook) -> El {
    let summary = row()
        .gap(6.0)
        .items_center()
        .child(keycap_pill(look, "Mod + 1..9, 0"))
        .child(keycap_pill(look, "Mod + Shift + 1..9, 0"));
    option_row(look, NUMBERED_WORKSPACES_META.row_spec(), summary)
}

#[must_use]
pub fn format_lockscreen_keys_summary(policy: LockscreenKeybindPolicy) -> String {
    format!("{} of 3 allowed", policy.allowed_count())
}

fn lockscreen_keys_row(state: &SettingsState) -> El {
    let look = &state.look;
    let policy = state.lockscreen_keybind_policy;
    let summary = format_lockscreen_keys_summary(policy);
    let tone = if policy.is_default() {
        BadgeTone::Muted
    } else {
        BadgeTone::Accent
    };
    let controls = row()
        .gap(8.0)
        .items_center()
        .child(badge_pill(look, &summary, tone).key("keybinds-lockscreen-keys-summary"))
        .child(action_button(
            look,
            "keybinds-open-power-lock".to_owned(),
            "Power & Lock",
            Some(IconName::ArrowRight),
            false,
            false,
            |s, tx| {
                s.cancel_recording_keybind();
                s.apply_page_target(&PageTarget {
                    page: SettingsPage::PowerLock,
                    section: Some("lock-keys".to_owned()),
                    connector: None,
                });
                s.flush_pending_page_scroll(tx);
            },
        ));
    option_row(
        look,
        LOCKSCREEN_KEYS_META
            .row_spec()
            .overridden(!policy.is_default()),
        controls,
    )
}

fn universal_copy_paste_row(state: &SettingsState) -> El {
    let look = &state.look;
    let policy = &state.universal_copy_paste_policy;
    switch_row(
        look,
        UNIVERSAL_COPY_PASTE_META
            .row_spec()
            .overridden(!policy.is_default()),
        policy.enabled,
        |s, enabled, _| {
            s.cancel_recording_keybind();
            s.set_universal_copy_paste_enabled(enabled);
        },
    )
}

fn format_chord(chord: &str) -> String {
    format_display_chord(chord)
}

fn format_chords<'a>(chords: impl IntoIterator<Item = &'a str>) -> String {
    chords
        .into_iter()
        .map(format_chord)
        .collect::<Vec<_>>()
        .join(", ")
}

fn active_keybind_description(entry: &KeybindEntry) -> String {
    if entry.active_aliases.is_empty() {
        entry.description.clone()
    } else {
        format!(
            "{} Also: {}.",
            entry.description,
            format_chords(entry.active_aliases.iter().map(String::as_str))
        )
    }
}

fn push_disabled_aliases(out: &mut String, disabled_aliases: &[&str]) {
    let noun = if disabled_aliases.len() == 1 {
        "alias"
    } else {
        "aliases"
    };
    write!(
        out,
        " Disabled {noun}: {}.",
        format_chords(disabled_aliases.iter().copied())
    )
    .ok();
}

fn keybind_description(entry: &KeybindEntry) -> String {
    let disabled_aliases = entry.disabled_aliases();
    let disabled_default = entry.disabled_default_chord();
    if disabled_aliases.is_empty() && disabled_default.is_none() {
        return active_keybind_description(entry);
    }
    let mut out = entry.description.clone();
    if let Some(default_chord) = disabled_default {
        write!(out, " Disabled default: {}.", format_chord(default_chord)).ok();
    }
    if !disabled_aliases.is_empty() {
        push_disabled_aliases(&mut out, &disabled_aliases);
    }
    out
}

fn disabled_badge_label(
    disabled_aliases: &[&str],
    disabled_default: Option<&str>,
) -> Option<&'static str> {
    match (disabled_aliases.len(), disabled_default.is_some()) {
        (0, false) => None,
        (0, true) => Some("Default disabled"),
        (1, _) => Some("Alias disabled"),
        _ => Some("Aliases disabled"),
    }
}

fn reset_button_label(entry: &KeybindEntry) -> String {
    if entry.default_aliases.is_empty() {
        format!("Reset {} to default ({})", entry.label, entry.default_chord)
    } else {
        format!(
            "Reset {} to default ({}, {})",
            entry.label,
            entry.default_chord,
            entry.default_aliases.join(", ")
        )
    }
}

fn keybind_row(state: &SettingsState, look: &KylverLook, entry: &KeybindEntry) -> El {
    let recording = state.recording_keybind.as_deref() == Some(entry.id.as_str());
    let targets =
        keybind_conflict_targets(entry, &state.keybinds, &state.input_config.config.keyboard);
    let disabled_aliases = entry.disabled_aliases();
    let disabled_default = entry.disabled_default_chord();

    let capture_id = entry.id.clone();
    let capture = keybind_capture_keycap(
        look,
        KeycapSpec {
            key: format!("keybind-capture-{}", entry.id),
            action_label: &entry.label,
            chord: &entry.current_chord,
            recording,
            conflicted: !targets.is_empty(),
        },
        move |s, _| s.start_recording_keybind(&capture_id),
    );

    let reset_id = entry.id.clone();
    let reset_btn = icon_button(
        look,
        format!("keybind-reset-{}", entry.id),
        reset_button_label(entry),
        IconName::Refresh,
        !entry.overridden,
        move |s, _| s.reset_keybind(&reset_id),
    );

    let mut controls = row().gap(8.0).items_center();
    if let Some(badge) = disabled_badge_label(&disabled_aliases, disabled_default) {
        controls = controls.child(
            badge_pill(look, badge, BadgeTone::Warning)
                .key(format!("keybind-disabled-badge-{}", entry.id)),
        );
    }
    controls = controls.child(capture).child(reset_btn);

    let description = keybind_description(entry);
    let row_el = option_row(
        look,
        RowSpec::new(&entry.id, &entry.label, &description).overridden(entry.overridden),
        controls,
    );
    if targets.is_empty() {
        return row_el;
    }
    col()
        .key(format!("keybind-row-wrap-{}", entry.id))
        .w_full()
        .min_w(0.0)
        .child(row_el)
        .child(conflict_links_strip(look, &entry.id, &targets))
}

fn conflict_links_strip(look: &KylverLook, entry_id: &str, targets: &[ConflictTarget]) -> El {
    let mut strip = row()
        .key(format!("keybind-conflicts-{entry_id}"))
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .pb(12.0)
        .flex_wrap()
        .gaps(6.0, 8.0)
        .items_center()
        .child(badge_pill(look, "Conflicts with", BadgeTone::Danger));
    for target in targets {
        strip = strip.child(conflict_target_link(look, entry_id, target));
    }
    strip
}

fn conflict_target_link(look: &KylverLook, entry_id: &str, target: &ConflictTarget) -> El {
    match target {
        ConflictTarget::LayoutSwitch { label, .. } => conflict_link_pill(
            look,
            format!("keybind-conflict-link-{entry_id}-{LAYOUT_SWITCH_CONFLICT_ID}"),
            format!("Input: {label}"),
            |s, tx| s.open_input_layout_switch(tx),
        ),
        ConflictTarget::Keybind {
            id,
            label,
            via_alias,
            ..
        } => {
            let link_key = format!("keybind-conflict-link-{entry_id}-{id}");
            let link_label = if *via_alias {
                format!("{label} (alias)")
            } else {
                label.clone()
            };
            let target_id = id.clone();
            conflict_link_pill(look, link_key, link_label, move |s, tx| {
                s.open_keybind_action(&target_id, tx);
            })
        }
    }
}

fn workflows_section(
    state: &SettingsState,
    look: &KylverLook,
    view_filter: &ViewFilter<'_>,
) -> Option<El> {
    let (is_override, target) = workflow_script(state);
    if !view_filter.matches_static(WORKFLOWS_META, is_override) {
        return None;
    }

    let controls = workflow_controls(look, is_override, target);
    group_card(
        look,
        vec![Some(option_row(
            look,
            WORKFLOWS_META.row_spec().overridden(is_override),
            controls,
        ))],
    )
}

fn workflow_script(state: &SettingsState) -> (bool, EditorTarget) {
    let entry = state
        .luau_configs
        .iter()
        .find(|cfg| cfg.id == "kylver.keybinds");
    let is_override = entry.is_some_and(|e| e.is_user_override);
    let target = entry.map_or_else(
        || {
            EditorTarget::File(
                state
                    .diagnostics
                    .workflows_dir
                    .join("keybinds/keybinds.luau"),
            )
        },
        |e| e.target.clone(),
    );

    (is_override, target)
}

fn workflow_controls(look: &KylverLook, is_override: bool, target: EditorTarget) -> El {
    let status_pill = if is_override {
        badge_pill(look, "User override", BadgeTone::Accent)
    } else {
        badge_pill(look, "Bundled default", BadgeTone::Muted)
    };

    let open_btn = action_button(
        look,
        "keybinds-open-luau".to_owned(),
        "Open in Editor",
        Some(IconName::ExternalLink),
        false,
        false,
        move |s, _| {
            s.cancel_recording_keybind();
            s.open_in_editor(&target);
        },
    );

    let reload_btn = icon_button(
        look,
        "keybinds-reload-workflows".to_owned(),
        "Reload workflows",
        IconName::Refresh,
        false,
        |s, _| {
            s.cancel_recording_keybind();
            s.reload_workflows();
        },
    );

    row()
        .gap(8.0)
        .items_center()
        .child(status_pill)
        .child(open_btn)
        .child(reload_btn)
}

fn keycap_pill(look: &KylverLook, label: &str) -> El {
    let c = &look.kit.c;
    row()
        .px(8.0)
        .py(3.0)
        .items_center()
        .radius(look.round(6.0))
        .fill(look.fill.muted)
        .border(1.0, control_border(look))
        .child(
            text(label.to_owned())
                .font(mono_font(look))
                .color(c.text_muted),
        )
}
