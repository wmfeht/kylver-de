// SPDX-License-Identifier: MIT

use std::rc::Rc;

use kylver_kit::{IconName, KylverLook};
use kylver_luau::{DEFAULT_RESIZE_STEP_PX, KeybindCategory, MAX_RESIZE_STEP_PX};
use rune::{
    Color, Cursor, El, Key, KeyEvent, Spring, TextBoxOver, TextBoxTrim, TextBoxUnder, Transition,
    Tx, col, row, text, text_input,
};

use super::{
    LOCKSCREEN_KEYS_META, LOCKSCREEN_ROW_KEY, NUMBERED_WORKSPACES_META,
    NUMBERED_WORKSPACES_ROW_KEY, RESIZE_STEP_META, RESIZE_STEP_ROW_KEY, UNIVERSAL_COPY_PASTE_META,
    UNIVERSAL_COPY_PASTE_ROW_KEY, ViewFilter, WORKFLOWS_META, WORKFLOWS_ROW_KEY,
    WORKFLOWS_SECTION_KEY, category_jump_key, category_section_key, has_visible_entries,
    make_view_filter, workflow_script,
};
use crate::controls::{
    compact_font, composite_srgb_over, control_border, icon_button, mono_font, readable_body_ink,
    readable_body_ink_for_fills, segmented_toggles_owned, small_medium_font,
};
use crate::search::SearchQuery;
use crate::shortcut_conflicts::format_display_chord;
use crate::state::{KeybindFilter, SettingsState};

pub const KEYBIND_SEARCH_KEY: &str = "keybinds-search";
const KEYBIND_SEARCH_WIDTH: f32 = 200.0;
const JUMP_ROW_COLUMNS: usize = 4;
const JUMP_CHECK_SLOT: f32 = 13.0;
const FIRST_HEADING_SCROLL_OFFSET: f32 = 24.0;
const INLINE_ROW_SCROLL_OFFSET: f32 = 16.0;

#[derive(Clone)]
struct JumpItem {
    key: &'static str,
    label: &'static str,
    scroll_key: String,
    scroll_offset: f32,
    reveal_row_key: String,
    focus_key: Option<String>,
}

struct ToolbarContext {
    jumps: Vec<JumpItem>,
    active_jump: Option<&'static str>,
    wide_jumps: bool,
}

impl ToolbarContext {
    fn has_jumps(&self) -> bool {
        !self.jumps.is_empty()
    }
}

fn category_first_target(
    state: &SettingsState,
    category: KeybindCategory,
    view_filter: &ViewFilter<'_>,
) -> Option<(String, Option<String>)> {
    if let Some(entry) = state
        .keybinds
        .iter()
        .find(|kb| kb.category == category && view_filter.matches_entry(kb))
    {
        return Some((
            format!("settings-row-{}", entry.id),
            Some(format!("keybind-capture-{}", entry.id)),
        ));
    }
    static_category_first_target(state, category, view_filter)
}

fn static_category_first_target(
    state: &SettingsState,
    category: KeybindCategory,
    view_filter: &ViewFilter<'_>,
) -> Option<(String, Option<String>)> {
    match category {
        KeybindCategory::WindowsLayout
            if view_filter.matches_static(
                RESIZE_STEP_META,
                state.resize_step_px != DEFAULT_RESIZE_STEP_PX,
            ) =>
        {
            let focus = crate::search_results::stepper_focus_key(
                "keybinds-resize-step",
                f64::from(state.resize_step_px),
                f64::from(MAX_RESIZE_STEP_PX),
            );
            Some((RESIZE_STEP_ROW_KEY.to_owned(), Some(focus)))
        }
        KeybindCategory::WorkspacesSession
            if view_filter.matches_static(NUMBERED_WORKSPACES_META, false) =>
        {
            Some((NUMBERED_WORKSPACES_ROW_KEY.to_owned(), None))
        }
        KeybindCategory::HardwareMedia
            if view_filter.matches_static(
                LOCKSCREEN_KEYS_META,
                !state.lockscreen_keybind_policy.is_default(),
            ) =>
        {
            Some((
                LOCKSCREEN_ROW_KEY.to_owned(),
                Some("keybinds-open-power-lock".to_owned()),
            ))
        }
        KeybindCategory::SystemOverlays
            if view_filter.matches_static(
                UNIVERSAL_COPY_PASTE_META,
                !state.universal_copy_paste_policy.is_default(),
            ) =>
        {
            Some((
                UNIVERSAL_COPY_PASTE_ROW_KEY.to_owned(),
                Some("settings-switch-keybinds-universal-copy-paste".to_owned()),
            ))
        }
        _ => None,
    }
}

fn section_scroll_offset(section_count: usize) -> f32 {
    if section_count == 0 {
        FIRST_HEADING_SCROLL_OFFSET
    } else {
        0.0
    }
}

fn collect_jump_items(state: &SettingsState, view_filter: &ViewFilter<'_>) -> Vec<JumpItem> {
    let mut jumps = Vec::new();
    let mut section_count = 0usize;
    for category in KeybindCategory::ALL {
        let Some((reveal_row_key, focus_key)) = category_first_target(state, category, view_filter)
        else {
            continue;
        };
        jumps.push(JumpItem {
            key: category_jump_key(category),
            label: category.label(),
            scroll_key: category_section_key(category).to_owned(),
            scroll_offset: section_scroll_offset(section_count),
            reveal_row_key,
            focus_key,
        });
        section_count += 1;
    }
    if view_filter.matches_static(
        LOCKSCREEN_KEYS_META,
        !state.lockscreen_keybind_policy.is_default(),
    ) {
        jumps.push(JumpItem {
            key: "keybinds-jump-lockscreen-keys",
            label: "Lock-screen keys",
            scroll_key: LOCKSCREEN_ROW_KEY.to_owned(),
            scroll_offset: INLINE_ROW_SCROLL_OFFSET,
            reveal_row_key: LOCKSCREEN_ROW_KEY.to_owned(),
            focus_key: Some("keybinds-open-power-lock".to_owned()),
        });
    }
    let (is_wf_override, _) = workflow_script(state);
    if view_filter.matches_static(WORKFLOWS_META, is_wf_override) {
        jumps.push(JumpItem {
            key: "keybinds-jump-workflows",
            label: "Workflows",
            scroll_key: WORKFLOWS_SECTION_KEY.to_owned(),
            scroll_offset: section_scroll_offset(section_count),
            reveal_row_key: WORKFLOWS_ROW_KEY.to_owned(),
            focus_key: Some("keybinds-open-luau".to_owned()),
        });
        section_count += 1;
    }
    if view_filter.matches_static(
        super::app_shortcuts::APP_SHORTCUTS_META,
        super::app_shortcuts::has_app_shortcuts(state),
    ) {
        jumps.push(JumpItem {
            key: "keybinds-jump-app-shortcuts",
            label: "App shortcuts",
            scroll_key: super::app_shortcuts::APP_SHORTCUTS_SECTION_KEY.to_owned(),
            scroll_offset: section_scroll_offset(section_count),
            reveal_row_key: super::app_shortcuts::APP_SHORTCUTS_CARD_KEY.to_owned(),
            focus_key: None,
        });
    }
    jumps
}

#[must_use]
pub fn toolbar_bar(state: &SettingsState) -> Option<El> {
    toolbar_bar_for(state, state.nav.rail.compact, false)
}

#[must_use]
pub fn toolbar_bar_for(state: &SettingsState, compact_pad: bool, wide_jumps: bool) -> Option<El> {
    let look = &state.look;
    let query = SearchQuery::parse(&state.search_query.text);
    let local_query = SearchQuery::parse(&state.keybind_query().text);
    let view_filter = make_view_filter(state, &query, &local_query);
    if !view_filter.has_active_list_filter() && !has_visible_entries(state, &view_filter) {
        return None;
    }
    let jumps = collect_jump_items(state, &view_filter);
    let active_jump = state
        .keybind_search_state()
        .active_jump
        .filter(|active| jumps.iter().any(|item| item.key == *active));
    let toolbar_ctx = ToolbarContext {
        jumps,
        active_jump,
        wide_jumps,
    };
    let h_pad = if compact_pad { 20.0 } else { 32.0 };
    Some(
        col()
            .key("keybinds-toolbar-bar")
            .w_full()
            .min_w(0.0)
            .px(h_pad)
            .pt(look.space.sm)
            .pb(look.space.sm)
            .fill(look.kit.c.bg_base)
            .border_sides([0.0, 0.0, 1.0, 0.0], crate::controls::panel_border(look))
            .items_center()
            .child(
                toolbar(state, look, &toolbar_ctx).max_w(crate::view::STANDARD_CONTENT_MAX_WIDTH),
            ),
    )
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

    let controls_right = row()
        .min_w(0.0)
        .max_w_full()
        .flex_wrap()
        .gaps(8.0, 10.0)
        .items_center()
        .child(keybind_search_field(state, look))
        .child(search_capture_control(state, look));

    let filter_row = row()
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .justify_between()
        .gaps(8.0, 10.0)
        .items_center()
        .child(filter_strip)
        .child(controls_right);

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

fn keybind_search_clear_button(look: &KylverLook) -> El {
    let c = &look.kit.c;
    row()
        .key("keybinds-search-clear")
        .role("button")
        .label("Clear keybind search")
        .size(24.0, 24.0)
        .center()
        .radius(look.round(5.0))
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .hover(c.hover)
        .press(c.pressed)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(|s: &mut SettingsState, tx: &mut Tx| s.clear_keybind_search(tx))
        .child(look.icon_el(IconName::Close, 12.0, c.icon_muted))
}

fn keybind_search_field(state: &SettingsState, look: &KylverLook) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let edit = state.keybind_query();
    let placeholder_ink = readable_body_ink(look, c.bg_base, look.fill.muted, c.text_muted);
    let input = text_input(edit, compact_font(look))
        .single_line()
        .key(KEYBIND_SEARCH_KEY)
        .label("Search keybinds")
        .placeholder("Search keybinds", placeholder_ink)
        .color(c.text_base)
        .caret(c.text_accent, kit.selection())
        .spellcheck(false)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .on_edit(|s: &mut SettingsState| s.keybind_query_mut())
        .on_input_change(|s: &mut SettingsState, _tx: &mut Tx| s.reset_keybind_jump())
        .on_input_key(|s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
            if ev.key == Key::Escape && !s.keybind_query().text.is_empty() {
                s.clear_keybind_search(tx);
                return true;
            }
            false
        });

    let mut box_el = row()
        .key("keybinds-search-box")
        .w(KEYBIND_SEARCH_WIDTH)
        .max_w_full()
        .h(32.0)
        .px(10.0)
        .gap(8.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(look.fill.muted)
        .border(
            1.0,
            if edit.focused {
                c.border_focus
            } else {
                control_border(look)
            },
        )
        .child(look.icon_el(IconName::Search, 14.0, c.icon_muted))
        .child(input);
    if !edit.text.is_empty() {
        box_el = box_el.child(keybind_search_clear_button(look));
    }
    box_el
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
) -> (Color, Color, Color, Color) {
    let kit = &look.kit;
    let c = &kit.c;
    if recording || has_chord {
        let fill = kit.alpha(c.bg_accent, 0.18);
        let hover = if recording {
            kit.alpha(c.bg_accent, 0.28)
        } else {
            c.hover
        };
        let ink = readable_body_ink(look, c.bg_base, fill, c.text_accent);
        (fill, look.border_accent, ink, hover)
    } else {
        let fill = look.fill.muted;
        let ink = readable_body_ink(look, c.bg_base, fill, c.text_base);
        (fill, control_border(look), ink, c.hover)
    }
}

fn search_capture_control(state: &SettingsState, look: &KylverLook) -> El {
    let search = state.keybind_search_state();
    let recording = search.recording;
    let active_chord = search.chord.as_deref();
    let has_chord = active_chord.is_some();
    let display = capture_button_label(recording, active_chord);
    let (fill, border, ink, hover) = search_capture_style(look, recording, has_chord);
    let is_chord = has_chord && !recording;
    let label_font = if is_chord {
        mono_font(look)
    } else {
        small_medium_font(look)
    };
    let description = display.clone();
    let mut label_el = text(display).font(label_font).color(ink).a11y_hidden();
    if is_chord {
        label_el = label_el
            .text_box_trim(TextBoxTrim::Both)
            .text_box_edge(TextBoxOver::Cap, TextBoxUnder::Alphabetic);
    }
    let mut btn = row()
        .key("keybinds-search-capture")
        .role("button")
        .label("Filter by shortcut")
        .description(description)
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
        .child(label_el);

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
    if ctx.wide_jumps && ctx.jumps.len() > JUMP_ROW_COLUMNS {
        let mut grid = col()
            .key("keybinds-category-jumps")
            .w_full()
            .min_w(0.0)
            .gap(6.0);
        for chunk in ctx.jumps.chunks(JUMP_ROW_COLUMNS) {
            let mut line = row().w_full().min_w(0.0).gap(12.0).items_center();
            for item in chunk {
                let active = ctx.active_jump == Some(item.key);
                line = line.child(
                    row()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0)
                        .items_center()
                        .child(jump_button(look, item, active)),
                );
            }
            for _ in chunk.len()..JUMP_ROW_COLUMNS {
                line = line.child(row().grow(1.0).shrink().min_w(0.0));
            }
            grid = grid.child(line);
        }
        return grid;
    }

    let mut jumps = row()
        .key("keybinds-category-jumps")
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .gaps(6.0, 8.0)
        .items_center()
        .motion(Spring::NONE);
    for item in &ctx.jumps {
        let active = ctx.active_jump == Some(item.key);
        jumps = jumps.child(jump_button(look, item, active));
    }
    jumps
}

struct JumpButtonPalette {
    fill: Color,
    border: Color,
    hover: Color,
    hover_border: Color,
    ink: Color,
}

fn jump_button_palette(look: &KylverLook, active: bool) -> JumpButtonPalette {
    let kit = &look.kit;
    let c = &kit.c;
    let (fill, border, hover, hover_border, preferred_ink) = if active {
        (
            kit.alpha(c.bg_accent, 0.18),
            look.border_accent,
            kit.alpha(c.bg_accent, 0.24),
            look.border_accent,
            c.text_accent,
        )
    } else {
        (
            Color::TRANSPARENT,
            Color::TRANSPARENT,
            c.hover,
            c.border_hover,
            c.text_muted,
        )
    };
    let base = look.transparency.opaque(c.bg_base);
    let rest_surface = composite_srgb_over(fill, base);
    let hover_surface = composite_srgb_over(hover, rest_surface);
    let ink = readable_body_ink_for_fills(
        look,
        c.bg_base,
        &[rest_surface, hover_surface],
        preferred_ink,
    );
    JumpButtonPalette {
        fill,
        border,
        hover,
        hover_border,
        ink,
    }
}

fn jump_button(look: &KylverLook, item: &JumpItem, active: bool) -> El {
    let c = &look.kit.c;
    let palette = jump_button_palette(look, active);
    let jump_key = item.key;
    let scroll_key = item.scroll_key.clone();
    let scroll_offset = item.scroll_offset;
    let reveal_row_key = item.reveal_row_key.clone();
    let focus_key = item.focus_key.clone();

    let mut btn = row()
        .key(jump_key)
        .role("button")
        .label(format!("Jump to {}", item.label))
        .checked(active)
        .min_h(26.0)
        .px(10.0)
        .py(4.0)
        .gap(6.0)
        .items_center()
        .radius(look.round(6.0))
        .fill(palette.fill)
        .border(1.0, palette.border)
        .hover(palette.hover)
        .hover_border(palette.hover_border)
        .press(c.pressed)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .motion(Spring::NONE)
        .instant_changes()
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(move |s: &mut SettingsState, tx: &mut Tx| {
            s.mark_keybind_jump(jump_key, &reveal_row_key);
            tx.scroll_key_to(&scroll_key, scroll_offset);
            if let Some(focus) = focus_key.as_deref() {
                tx.focus(focus, true);
            }
        });
    if active {
        btn = btn.child(
            look.icon_el(IconName::Check, JUMP_CHECK_SLOT, palette.ink)
                .key("check")
                .motion(Spring::NONE)
                .transition(Transition::none()),
        );
    }
    btn.child(
        text(item.label.to_owned())
            .key("label")
            .font(small_medium_font(look))
            .color(palette.ink)
            .motion(Spring::NONE)
            .a11y_hidden(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::controls::{MIN_BODY_CONTRAST, composite_srgb_over, linear_contrast_ratio};
    use kylver_tokens::bundled_presets;

    fn contrast_over(fg: Color, bg: Color) -> f32 {
        linear_contrast_ratio(composite_srgb_over(fg, bg), bg)
    }

    fn lerp_color(a: Color, b: Color, t: f32) -> Color {
        Color {
            r: a.r + (b.r - a.r) * t,
            g: a.g + (b.g - a.g) * t,
            b: a.b + (b.b - a.b) * t,
            a: a.a + (b.a - a.a) * t,
        }
    }

    fn check_preset_jump_contrast(
        preset: &kylver_tokens::SemanticTokens,
        failures: &mut Vec<String>,
    ) {
        let look = KylverLook::from_tokens(preset);
        let base = look.transparency.opaque(look.kit.c.bg_base);
        for active in [false, true] {
            let p = jump_button_palette(&look, active);
            let rest_surface = composite_srgb_over(p.fill, base);
            let hover_surface = composite_srgb_over(p.hover, rest_surface);
            let mid_surface = lerp_color(rest_surface, hover_surface, 0.5);
            let phases = [
                ("rest", rest_surface),
                ("mid-hover", mid_surface),
                ("hover", hover_surface),
            ];
            for (phase, surface) in phases {
                let ratio = contrast_over(p.ink, surface);
                if ratio < MIN_BODY_CONTRAST {
                    failures.push(format!(
                        "{} active={active} {phase}: {ratio:.2}:1 (ink={:?}, surface={:?})",
                        preset.name, p.ink, surface
                    ));
                }
            }
        }
    }

    #[test]
    fn jump_button_rest_and_hover_meet_wcag_aa_across_bundled_presets() {
        let mut failures = Vec::new();
        for preset in bundled_presets() {
            check_preset_jump_contrast(&preset, &mut failures);
        }
        assert!(
            failures.is_empty(),
            "jump_button WCAG AA failures:\n{}",
            failures.join("\n")
        );
    }

    #[test]
    fn jump_button_palette_gives_distinct_hover_border_and_overlay() {
        let preset = bundled_presets()
            .into_iter()
            .next()
            .expect("bundled preset");
        let look = KylverLook::from_tokens(&preset);

        let inactive = jump_button_palette(&look, false);
        assert_eq!(inactive.fill, Color::TRANSPARENT);
        assert_eq!(inactive.border, Color::TRANSPARENT);
        assert!(inactive.hover.a > 0.0);
        assert!(inactive.hover_border.a > 0.5);

        let active = jump_button_palette(&look, true);
        let composed_hover_a = active.hover.a + active.fill.a * (1.0 - active.hover.a);
        assert!(active.fill.a > 0.15);
        assert!(active.border.a > 0.5);
        assert_eq!(active.hover_border, active.border);
        assert!(
            composed_hover_a - active.fill.a >= 0.15,
            "active hover overlay delta too small: rest={} composed={composed_hover_a}",
            active.fill.a
        );
    }
}
