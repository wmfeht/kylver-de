// SPDX-License-Identifier: MIT

//! Strata-modeled searchable virtualized font family picker popover supporting both Interface
//! (`sans`) and Monospace (`mono`) typography slots.

use std::collections::HashSet;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;

use kylver_kit::{DEFAULT_MONO_FONT_FAMILY, DEFAULT_UI_FONT_FAMILY, IconName, KylverLook};
use rune::{
    Color, Cursor, El, GrowthSpec, Key, KeyEvent, ScrollSpec, TextEdit, Tx, col, el, row, text,
    text_input,
};
use rune_kit::{Placement, popover};

use crate::controls::{body_font, compact_font, control_border, row_desc_font};
use crate::state::SettingsState;

const DEFAULT_LABEL: &str = "Default";
const POPOVER_WIDTH: f32 = 260.0;
const LIST_MAX_HEIGHT: f32 = 320.0;

/// Selects which typography slot a [`FontPickerState`] targets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FontSlot {
    /// Proportional UI font (`typography.sans`).
    Sans,
    /// Monospace font (`typography.mono`).
    Mono,
}

impl FontSlot {
    const fn prefix(self) -> &'static str {
        match self {
            Self::Sans => "settings-choice-sans-font",
            Self::Mono => "settings-choice-mono-font",
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Sans => "Interface font",
            Self::Mono => "Monospace font",
        }
    }

    const fn default_family(self) -> &'static str {
        match self {
            Self::Sans => DEFAULT_UI_FONT_FAMILY,
            Self::Mono => DEFAULT_MONO_FONT_FAMILY,
        }
    }

    fn toggle_key(self) -> String {
        format!("{}-toggle", self.prefix())
    }

    fn popover_key(self) -> String {
        format!("{}-menu", self.prefix())
    }

    fn search_key(self) -> String {
        format!("{}-search", self.prefix())
    }

    fn clear_key(self) -> String {
        format!("{}-clear", self.prefix())
    }

    fn scroll_key(self) -> String {
        format!("{}-scroll", self.prefix())
    }

    fn rows_key(self) -> String {
        format!("{}-rows", self.prefix())
    }

    fn empty_key(self) -> String {
        format!("{}-empty", self.prefix())
    }

    fn option_key(self, idx: usize) -> String {
        format!("{}-opt-{idx}", self.prefix())
    }

    fn current_custom(self, state: &SettingsState) -> Option<&str> {
        let raw = match self {
            Self::Sans => state.theme_snapshot.tokens.typography.sans.trim(),
            Self::Mono => state.theme_snapshot.tokens.typography.mono.trim(),
        };
        if raw.is_empty() || raw.eq_ignore_ascii_case(self.default_family()) {
            None
        } else {
            Some(raw)
        }
    }

    fn picker(self, state: &SettingsState) -> &FontPickerState {
        match self {
            Self::Sans => &state.font_picker_sans,
            Self::Mono => &state.font_picker_mono,
        }
    }

    fn picker_mut(self, state: &mut SettingsState) -> &mut FontPickerState {
        match self {
            Self::Sans => &mut state.font_picker_sans,
            Self::Mono => &mut state.font_picker_mono,
        }
    }
}

/// State for a searchable font family dropdown picker.
pub struct FontPickerState {
    slot: FontSlot,
    open: bool,
    loading: bool,
    loaded: bool,
    installed: Vec<String>,
    query: TextEdit,
    active: Option<usize>,
    loaded_rx: Option<Receiver<Vec<String>>>,
}

impl FontPickerState {
    /// Creates a closed [`FontPickerState`] targeting `slot`.
    #[must_use]
    pub fn new(slot: FontSlot) -> Self {
        Self {
            slot,
            open: false,
            loading: false,
            loaded: false,
            installed: Vec::new(),
            query: TextEdit::new(""),
            active: None,
            loaded_rx: None,
        }
    }

    /// Returns `true` when the font picker popover is open.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.open
    }

    /// Returns `true` when the font picker's inline search input holds keyboard focus.
    #[must_use]
    pub const fn query_focused(&self) -> bool {
        self.query.focused
    }

    /// Closes the popover without returning keyboard focus.
    pub fn close(&mut self) {
        self.open = false;
        self.query.focused = false;
    }

    /// Closes the popover if open and returns focus to the trigger button.
    pub fn close_open_popover(&mut self, return_focus_ring: bool, tx: &mut Tx) -> bool {
        if !self.open {
            return false;
        }
        self.close();
        tx.focus(self.slot.toggle_key(), return_focus_ring);
        true
    }

    /// Pre-populates installed font families directly (useful for deterministic headless tests).
    pub fn set_installed_families(&mut self, families: Vec<String>) {
        self.installed = normalize_font_choices(families);
        self.loaded = true;
        self.loading = false;
        self.loaded_rx = None;
    }
}

/// Normalizes, deduplicates (case-insensitively), and sorts a list of installed font family names.
#[must_use]
pub fn normalize_font_choices(raw: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for name in raw {
        let trimmed = name.trim();
        if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
            continue;
        }
        if seen.insert(trimmed.to_ascii_lowercase()) {
            out.push(trimmed.to_owned());
        }
    }
    out.sort_by_key(|a| a.to_ascii_lowercase());
    out
}

/// Builds the full picker option list: `Default` (`None`) first, then case-insensitively sorted
/// installed families, preserving any uninstalled saved custom family in sorted order.
#[must_use]
pub fn build_options(installed: &[String], current: Option<&str>) -> Vec<Option<String>> {
    let mut families: Vec<String> = installed.to_vec();
    if let Some(custom) = current.map(str::trim).filter(|s| !s.is_empty()) {
        let custom_lower = custom.to_ascii_lowercase();
        let already_present = families
            .iter()
            .any(|name| name.to_ascii_lowercase() == custom_lower);
        if !already_present {
            let pos = families.partition_point(|name| name.to_ascii_lowercase() < custom_lower);
            families.insert(pos, custom.to_owned());
        }
    }
    std::iter::once(None)
        .chain(families.into_iter().map(Some))
        .collect()
}

/// Filters font options by case-insensitive substring match, testing `default_label` for `None`.
#[must_use]
pub fn filter_options(
    options: &[Option<String>],
    query: &str,
    default_label: &str,
) -> Vec<Option<String>> {
    let needle = query.trim().to_ascii_lowercase();
    options
        .iter()
        .filter(|entry| {
            if needle.is_empty() {
                return true;
            }
            let label = entry.as_deref().unwrap_or(default_label);
            label.to_ascii_lowercase().contains(&needle)
        })
        .cloned()
        .collect()
}

fn is_selected_option(current: Option<&str>, option: Option<&str>) -> bool {
    match (current, option) {
        (None, None) => true,
        (Some(cur), Some(opt)) => cur.eq_ignore_ascii_case(opt),
        _ => false,
    }
}

fn selected_index(options: &[Option<String>], current: Option<&str>) -> Option<usize> {
    options
        .iter()
        .position(|opt| is_selected_option(current, opt.as_deref()))
        .or_else(|| (!options.is_empty()).then_some(0))
}

fn current_filtered(state: &SettingsState, slot: FontSlot) -> Vec<Option<String>> {
    let current = slot.current_custom(state);
    let picker = slot.picker(state);
    let options = build_options(&picker.installed, current);
    filter_options(&options, &picker.query.text, DEFAULT_LABEL)
}

fn open_popover(state: &mut SettingsState, slot: FontSlot, tx: &mut Tx) {
    state.open_choice = None;
    state.startup_app_picker.close();
    match slot {
        FontSlot::Sans => state.font_picker_mono.close(),
        FontSlot::Mono => state.font_picker_sans.close(),
    }

    let current = slot.current_custom(state).map(str::to_owned);
    let picker = slot.picker_mut(state);
    picker.query.replace_text("");
    picker.open = true;
    let options = build_options(&picker.installed, current.as_deref());
    let initial = selected_index(&options, current.as_deref());
    picker.active = initial;
    let already_loaded = picker.loaded;
    ensure_loaded(picker);
    tx.focus_when_shown(slot.search_key(), true);
    if already_loaded && let Some(idx) = initial.filter(|&i| i > 0) {
        tx.scroll_into_view_in(slot.scroll_key(), slot.option_key(idx));
    }
}

fn toggle_popover(state: &mut SettingsState, slot: FontSlot, tx: &mut Tx) {
    if slot.picker(state).open {
        let return_ring = tx.focus_visible() || tx.by_keys();
        slot.picker_mut(state).close_open_popover(return_ring, tx);
    } else {
        open_popover(state, slot, tx);
    }
}

fn load_installed_families() -> Vec<String> {
    let raw = rune::text::installed_families()
        .iter()
        .map(|family| family.name().to_owned());
    normalize_font_choices(raw)
}

fn ensure_loaded(picker: &mut FontPickerState) {
    if picker.loaded || picker.loading {
        return;
    }
    picker.loading = true;
    let (tx_chan, rx_chan) = mpsc::channel();
    picker.loaded_rx = Some(rx_chan);

    thread::spawn(move || {
        let families = load_installed_families();
        let _ = tx_chan.send(families);
    });
}

/// Drains finished background font discovery into `state.font_picker_sans` and
/// `state.font_picker_mono`.
pub(crate) fn drain_loaded(state: &mut SettingsState, tx: &mut Tx) -> bool {
    let sans_changed = drain_slot(state, FontSlot::Sans, tx);
    let mono_changed = drain_slot(state, FontSlot::Mono, tx);
    sans_changed || mono_changed
}

fn drain_slot(state: &mut SettingsState, slot: FontSlot, tx: &mut Tx) -> bool {
    let recv_result = match slot.picker(state).loaded_rx.as_ref() {
        Some(rx) => rx.try_recv(),
        None => return false,
    };

    match recv_result {
        Ok(families) => {
            slot.picker_mut(state).loaded_rx = None;
            apply_loaded_families(state, slot, families, tx)
        }
        Err(TryRecvError::Disconnected) => {
            let picker = slot.picker_mut(state);
            picker.loaded_rx = None;
            picker.loading = false;
            picker.open
        }
        Err(TryRecvError::Empty) => false,
    }
}

fn apply_loaded_families(
    state: &mut SettingsState,
    slot: FontSlot,
    families: Vec<String>,
    tx: &mut Tx,
) -> bool {
    let current = slot.current_custom(state).map(str::to_owned);
    let picker = slot.picker_mut(state);
    picker.installed = families;
    picker.loaded = true;
    picker.loading = false;
    if !picker.open {
        return false;
    }
    let options = build_options(&picker.installed, current.as_deref());
    let filtered = filter_options(&options, &picker.query.text, DEFAULT_LABEL);
    if picker.query.text.trim().is_empty() {
        let next = selected_index(&filtered, current.as_deref());
        picker.active = next;
        if let Some(idx) = next.filter(|&i| i > 0) {
            tx.scroll_into_view_in(slot.scroll_key(), slot.option_key(idx));
        }
    } else {
        picker.active = (!filtered.is_empty()).then_some(0);
    }
    true
}

struct FontChoice {
    slot: FontSlot,
    family: Option<String>,
}

fn select_font(
    state: &mut SettingsState,
    choice: FontChoice,
    return_focus_ring: bool,
    tx: &mut Tx,
) {
    let FontChoice { slot, family } = choice;
    let next = family
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| slot.default_family().to_owned());
    match slot {
        FontSlot::Sans => state.set_sans_font(next, tx),
        FontSlot::Mono => state.set_mono_font(next, tx),
    }
    slot.picker_mut(state).close();
    tx.focus(slot.toggle_key(), return_focus_ring);
}

fn on_query_changed(state: &mut SettingsState, slot: FontSlot, tx: &mut Tx) {
    let filtered = current_filtered(state, slot);
    let current = slot.current_custom(state).map(str::to_owned);
    let picker = slot.picker_mut(state);
    picker.active = if picker.query.text.trim().is_empty() {
        selected_index(&filtered, current.as_deref())
    } else {
        (!filtered.is_empty()).then_some(0)
    };
    tx.scroll_to_instant(slot.scroll_key(), 0.0, 0.0);
}

fn step_active(state: &mut SettingsState, slot: FontSlot, delta: isize, tx: &mut Tx) {
    let filtered = current_filtered(state, slot);
    if filtered.is_empty() {
        slot.picker_mut(state).active = None;
        return;
    }
    let len = filtered.len();
    let picker = slot.picker_mut(state);
    let next = match picker.active.filter(|&i| i < len) {
        Some(i) => (i.cast_signed() + delta)
            .rem_euclid(len.cast_signed())
            .cast_unsigned(),
        None if delta >= 0 => 0,
        None => len - 1,
    };
    picker.active = Some(next);
    tx.scroll_into_view_in(slot.scroll_key(), slot.option_key(next));
}

fn activate_highlighted(state: &mut SettingsState, slot: FontSlot, tx: &mut Tx) {
    let filtered = current_filtered(state, slot);
    if filtered.is_empty() {
        return;
    }
    let idx = slot
        .picker(state)
        .active
        .filter(|&i| i < filtered.len())
        .unwrap_or(0);
    let choice = FontChoice {
        slot,
        family: filtered[idx].clone(),
    };
    select_font(state, choice, true, tx);
}

fn has_shortcut_modifier(ev: &KeyEvent) -> bool {
    let m = ev.mods;
    m.ctrl || m.alt || m.cmd || m.logo
}

fn navigation_step(ev: &KeyEvent) -> Option<isize> {
    match ev.key {
        Key::Down if !ev.mods.shift => Some(1),
        Key::Up if !ev.mods.shift => Some(-1),
        Key::Tab => Some(if ev.mods.shift { -1 } else { 1 }),
        _ => None,
    }
}

fn handle_key(state: &mut SettingsState, slot: FontSlot, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if slot.picker(state).query.is_composing() {
        return false;
    }
    if ev.key == Key::Escape && !tx.key_repeat() {
        slot.picker_mut(state).close_open_popover(true, tx);
        return true;
    }
    if has_shortcut_modifier(ev) {
        return false;
    }
    if let Some(delta) = navigation_step(ev) {
        step_active(state, slot, delta, tx);
        return true;
    }
    handle_enter(state, slot, ev, tx)
}

fn handle_enter(state: &mut SettingsState, slot: FontSlot, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if ev.key != Key::Enter || ev.mods.shift {
        return false;
    }
    if tx.focused() == Some(slot.clear_key().as_str()) {
        return false;
    }
    activate_highlighted(state, slot, tx);
    true
}

/// Builds the font picker toggle button for `slot` and pushes its anchored popover into
/// `menu_layer` when open.
#[must_use]
pub fn build(
    state: &SettingsState,
    look: &KylverLook,
    slot: FontSlot,
    menu_layer: &mut Vec<El>,
) -> El {
    let is_open = slot.picker(state).open;
    let current_custom = slot.current_custom(state);
    let current_label = current_custom.unwrap_or(DEFAULT_LABEL);
    let toggle = toggle_button(look, slot, current_label, is_open);
    if is_open {
        menu_layer.push(build_popover(state, look, slot, current_custom));
    }
    toggle
}

fn opens_picker(ev: &KeyEvent) -> bool {
    ev.key == Key::Down && !ev.mods.shift && !has_shortcut_modifier(ev)
}

fn toggle_button(look: &KylverLook, slot: FontSlot, current: &str, is_open: bool) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let (fill, border, ink) = if is_open {
        (look.fill.highlight, c.border_active, c.text_accent)
    } else {
        (look.fill.muted, control_border(look), c.text_base)
    };

    row()
        .key(slot.toggle_key())
        .role("button")
        .label(slot.label())
        .description(current.to_owned())
        .checked(is_open)
        .min_w(200.0)
        .max_w(240.0)
        .min_h(32.0)
        .px(12.0)
        .py(6.0)
        .gap(8.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(fill)
        .border(1.0, border)
        .focus_ring(2.0, -2.0, c.border_focus)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .hover(c.hover)
        .press(look.fill.highlight)
        .press_on_return()
        .on_press(move |s: &mut SettingsState, tx: &mut Tx| toggle_popover(s, slot, tx))
        .on_key(move |s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
            if !slot.picker(s).open && opens_picker(ev) {
                open_popover(s, slot, tx);
                return true;
            }
            false
        })
        .child(
            el().grow(1.0).shrink().min_w(0.0).center().child(
                text(current.to_owned())
                    .font(body_font(look))
                    .color(ink)
                    .truncate()
                    .a11y_hidden(),
            ),
        )
        .child(look.icon_el(IconName::ChevronDown, 14.0, ink))
}

fn build_popover(
    state: &SettingsState,
    look: &KylverLook,
    slot: FontSlot,
    current_font: Option<&str>,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let picker = slot.picker(state);
    let options = build_options(&picker.installed, current_font);
    let filtered = filter_options(&options, &picker.query.text, DEFAULT_LABEL);
    let active = picker.active.filter(|&i| i < filtered.len());
    let active_key = active.map(|i| slot.option_key(i));

    let content = if filtered.is_empty() {
        empty_state(look, slot)
    } else {
        font_list(
            state,
            look,
            slot,
            FontListSpec {
                filtered,
                current_font,
                active,
            },
        )
    };

    let body = col()
        .key(slot.popover_key())
        .role("dialog")
        .label(slot.label())
        .w(POPOVER_WIDTH)
        .focus_return(slot.toggle_key())
        .on_key(move |s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
            handle_key(s, slot, ev, tx)
        })
        .modal_tx(true, move |s: &mut SettingsState, tx: &mut Tx| {
            slot.picker_mut(s).close_open_popover(false, tx);
        })
        .modal_wheel_outside(true)
        .child(search_bar(look, slot, &picker.query, active_key))
        .child(content);

    let mut surface = popover::raised(kit, body, kit.radius.md);
    if look.transparency.enabled {
        surface = surface
            .fill(look.transparency.overlay_color(look.bg_overlay))
            .border(
                1.0,
                look.transparency
                    .frosted_border(kit.alpha(c.std_border, 0.5)),
            );
    } else {
        surface = surface.fill(look.bg_overlay).border(1.0, c.border_base);
    }

    popover::anchored(
        kit,
        surface,
        &slot.toggle_key(),
        Placement::Bottom,
        look.space.xs,
    )
}

fn search_bar(
    look: &KylverLook,
    slot: FontSlot,
    edit: &TextEdit,
    active_key: Option<String>,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let divider = kit.alpha(c.std_border, c.std_border.a * 0.35);
    let has_text = !edit.text.is_empty();

    let mut field = text_input(edit, compact_font(look))
        .single_line()
        .key(slot.search_key())
        .label("Search fonts")
        .placeholder("Search fonts", c.text_weak)
        .color(c.text_base)
        .caret(c.text_accent, kit.selection())
        .spellcheck(false)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .on_edit(move |s: &mut SettingsState| &mut slot.picker_mut(s).query)
        .on_input_change(move |s: &mut SettingsState, tx: &mut Tx| on_query_changed(s, slot, tx))
        .on_input_key(move |s: &mut SettingsState, ev: &KeyEvent, tx: &mut Tx| {
            handle_key(s, slot, ev, tx)
        });
    if let Some(key) = active_key {
        field = field.active_descendant(key);
    }

    let mut input_box = row()
        .h(32.0)
        .w_full()
        .min_w(0.0)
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
        .child(field);

    if has_text {
        input_box = input_box.child(clear_search_button(look, slot));
    }

    row()
        .w_full()
        .padding(look.space.sm)
        .items_center()
        .border_sides([0.0, 0.0, 1.0, 0.0], divider)
        .child(input_box)
}

fn clear_search_button(look: &KylverLook, slot: FontSlot) -> El {
    let c = &look.kit.c;
    row()
        .key(slot.clear_key())
        .role("button")
        .label("Clear search")
        .size(20.0, 20.0)
        .center()
        .radius(look.round(4.0))
        .hover(c.hover)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .press_on_return()
        .on_press(move |s: &mut SettingsState, tx: &mut Tx| {
            slot.picker_mut(s).query.replace_text("");
            on_query_changed(s, slot, tx);
            tx.focus(slot.search_key(), true);
        })
        .child(look.icon_el(IconName::Close, 12.0, c.icon_muted))
}

fn empty_state(look: &KylverLook, slot: FontSlot) -> El {
    text("No fonts match")
        .key(slot.empty_key())
        .font(row_desc_font(look))
        .color(look.kit.c.text_muted)
        .w_full()
        .px(look.space.lg)
        .py(look.space.lg)
        .wrap()
}

struct FontListSpec<'a> {
    filtered: Vec<Option<String>>,
    current_font: Option<&'a str>,
    active: Option<usize>,
}

struct FontListData {
    look: KylverLook,
    slot: FontSlot,
    items: Vec<Option<String>>,
    current_font: Option<String>,
    active: Option<usize>,
    row_height: f32,
}

fn font_list(
    state: &SettingsState,
    look: &KylverLook,
    slot: FontSlot,
    spec: FontListSpec<'_>,
) -> El {
    let picker = slot.picker(state);
    let count = spec.filtered.len();
    let row_height = 32.0;
    let pad_y = look.space.xs;
    #[expect(
        clippy::cast_precision_loss,
        reason = "font family count fits cleanly in f32 viewport height calculation"
    )]
    let viewport_h = (count as f32 * row_height + pad_y * 2.0).min(LIST_MAX_HEIGHT);

    let data = Rc::new(FontListData {
        look: look.clone(),
        slot,
        items: spec.filtered,
        current_font: spec.current_font.map(str::to_owned),
        active: spec.active,
        row_height,
    });
    let version = (
        picker.loaded,
        picker.installed.len(),
        picker.query.text.as_str(),
        spec.current_font,
        spec.active,
        look.name.as_str(),
    );

    let rows = col()
        .key(slot.rows_key())
        .w_full()
        .min_w(0.0)
        .px(look.space.xs)
        .py(pad_y)
        .growth(GrowthSpec::default())
        .virtual_rows(
            count,
            row_height,
            move |_: &SettingsState, i| slot.option_key(i).into(),
            move |_: &SettingsState, i| build_option_row(&data, i),
        )
        .virtual_rows_version(version);

    col()
        .key(slot.scroll_key())
        .role("listbox")
        .label(slot.label())
        .w_full()
        .h(viewport_h)
        .shrink()
        .min_h(0.0)
        .scroll(ScrollSpec {
            stick_bottom: false,
        })
        .preserve_focus_on_press(true)
        .child(rows)
}

fn build_option_row(data: &FontListData, idx: usize) -> El {
    let look = &data.look;
    let kit = &look.kit;
    let c = &kit.c;
    let slot = data.slot;
    let family = data.items.get(idx).cloned().flatten();
    let label = family.clone().unwrap_or_else(|| DEFAULT_LABEL.to_owned());
    let selected = is_selected_option(data.current_font.as_deref(), family.as_deref());
    let is_active = data.active == Some(idx);
    let fill = if is_active {
        look.fill.highlight
    } else {
        Color::TRANSPARENT
    };

    let mut item = row()
        .w_full()
        .h(data.row_height)
        .px(look.space.sm)
        .gap(10.0)
        .items_center()
        .radius(kit.radius.sm)
        .fill(fill)
        .hover(c.hover)
        .press(c.pressed)
        .cursor(Cursor::Pointer)
        .preserve_focus_on_press(true)
        .role("option")
        .label(label.clone())
        .checked(selected)
        .focus_selected(is_active)
        .on_press(move |s: &mut SettingsState, tx: &mut Tx| {
            select_font(
                s,
                FontChoice {
                    slot,
                    family: family.clone(),
                },
                tx.focus_visible() || tx.by_keys(),
                tx,
            );
        })
        .child(
            text(label)
                .font(body_font(look))
                .color(c.text_base)
                .truncate()
                .grow(1.0)
                .min_w(0.0)
                .a11y_hidden(),
        )
        .children(selected.then(|| look.icon_el(IconName::Check, 15.0, c.icon_accent)));

    if is_active {
        item = item.outline(1.0, -1.0, c.border_focus);
    }
    item
}
