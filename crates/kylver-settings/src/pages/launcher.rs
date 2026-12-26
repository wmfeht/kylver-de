// SPDX-License-Identifier: MIT

//! Page 3: Launcher — open windows, max recent files, automatic/custom top inset, enhanced
//! providers & safety controls, `pins.toml` management (drag-and-drop and keyboard reorder), and
//! provider reload.

use kylver_kit::{IconName, KylverLook};
use kylver_services::{MAX_RECENT_LIMIT, assign_pin_shortcut_slots, pin_slot_shortcut};
use rune::{Color, Cursor, Drag, El, Phase, Tx, col, el, row, text};

use crate::controls::{
    BadgeTone, Range, action_button, badge_pill, body_font, focus_parent_if_collapsed, group_card,
    icon_button, keyed_number_stepper, option_row, row_desc_font, section_heading, slider_field_el,
    switch_row,
};
use crate::host::PinnedItemSummary;
use crate::search::{SearchMeta, SearchQuery};
use crate::search_results::{HitSpec, ParentDependency, SearchResult, stepper_focus_key};
use crate::state::{SettingsPage, SettingsState};

mod drag;

pub use drag::{
    ActivePinnedItemDrag, PIN_DRAG_ACTIVATE_THRESHOLD_PX, PinDropTarget, PinnedItemDragState,
};

/// Searchable keywords for global settings search across the Launcher page.
pub const SEARCH_KEYWORDS: &str = "launcher open windows recent files max top inset auto custom pixels backdrop dim dimming scrim darken calculator math run program direct arguments command runner prefix confirm power safety history clear command-history.json pins.toml pin unpin reorder move drag reload providers apps desktop";

const OPEN_WINDOWS_META: SearchMeta = SearchMeta::new(
    "launcher-show-open-windows",
    "Show open windows",
    "Include live compositor windows in launcher search results for fast window switching.",
    "launcher show open windows search switch",
);
const RECENT_FILES_META: SearchMeta = SearchMeta::new(
    "launcher-max-recent",
    "Max recent files",
    "Maximum recently used files indexed from recently-used.xbel (0\u{2013}50).",
    "launcher max recent files history count",
);
const AUTO_INSET_META: SearchMeta = SearchMeta::new(
    "launcher-top-inset-auto",
    "Automatic top inset from bar",
    "Compute launcher top clearance automatically from the active status bar height.",
    "launcher automatic top inset bar height",
);
const CUSTOM_INSET_META: SearchMeta = SearchMeta::new(
    "launcher-top-inset-custom",
    "Custom top inset",
    "Manual vertical clearance below the top monitor edge when Auto inset is off (0\u{2013}120 px).",
    "launcher custom top inset pixels offset margin",
);
const MENU_DIM_META: SearchMeta = SearchMeta::new(
    "menu-backdrop-dim",
    "Menu backdrop dimming",
    "Dimming scrim intensity behind the launcher overlay (0\u{2013}100%).",
    "launcher menu backdrop dimming scrim darken overlay",
);
const CALCULATOR_META: SearchMeta = SearchMeta::new(
    "launcher-enable-calculator",
    "Inline Calculator",
    "Evaluate arithmetic expressions directly inside launcher search results.",
    "launcher inline calculator math expression evaluate providers",
);
const COMMAND_RUNNER_META: SearchMeta = SearchMeta::new(
    "launcher-enable-command-runner",
    "Run a program (> prefix)",
    "Directly launch a program with parsed arguments by prefixing queries with `>`. No shell is used, so pipes, redirection, and shell expansion are not applied automatically.",
    "launcher run program command runner prefix execute arguments direct path completions providers",
);
const CONFIRM_POWER_META: SearchMeta = SearchMeta::new(
    "launcher-confirm-power-actions",
    "Confirm Destructive Power Actions",
    "Require confirmation before executing Suspend, Log Out, Reboot, or Shut Down from the launcher. Lock runs immediately.",
    "launcher confirm destructive power actions suspend logout reboot shutdown safety",
);
const CLEAR_HISTORY_META: SearchMeta = SearchMeta::new(
    "launcher-clear-command-history",
    "Saved run history",
    "Stores up to 100 recently run program lines (arguments, terminal mode, run count, and last-run time) in command-history.json. Clearing removes all entries immediately.",
    "launcher clear saved run command runner history reset command-history.json",
);
const PINNED_ITEMS_META: SearchMeta = SearchMeta::new(
    "launcher-pinned-items",
    "Pinned items",
    "Manage pinned items in pins.toml: pin, unpin, reorder, move, drag shortcuts and apps.",
    "pinned items pins.toml pin unpin reorder move drag shortcuts apps launcher",
);
const RELOAD_PROVIDERS_META: SearchMeta = SearchMeta::new(
    "launcher-reload",
    "Reload launcher providers",
    "Re-scan .desktop applications, pins.toml, and recently-used.xbel immediately.",
    "reload providers desktop apps pins recent xbel refresh",
);

const STATIC_METAS: &[SearchMeta] = &[
    OPEN_WINDOWS_META,
    RECENT_FILES_META,
    AUTO_INSET_META,
    CUSTOM_INSET_META,
    MENU_DIM_META,
    CALCULATOR_META,
    COMMAND_RUNNER_META,
    CONFIRM_POWER_META,
    CLEAR_HISTORY_META,
    PINNED_ITEMS_META,
    RELOAD_PROVIDERS_META,
];

#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    matches_query(state, &SearchQuery::parse(needle))
}

#[must_use]
pub fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    if query.is_empty() || STATIC_METAS.iter().any(|meta| meta.matches(query)) {
        return true;
    }
    state
        .pinned_items
        .iter()
        .any(|item| pinned_item_matches(item, query))
}

fn pinned_item_matches(item: &PinnedItemSummary, query: &SearchQuery) -> bool {
    let status = if item.available {
        ""
    } else {
        "unavailable unresolved"
    };
    let original = item.original_label.as_deref().unwrap_or("");
    query.matches_fields(&[&item.id, &item.label, original, status])
}

#[must_use]
pub fn pin_shortcut_slots(items: &[PinnedItemSummary]) -> Vec<Option<u8>> {
    assign_pin_shortcut_slots(items.iter().map(|item| item.available))
}

#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let query = SearchQuery::parse(&state.search_query.text);

    let mut out = Vec::new();
    let mut first = true;

    if let Some(card) = layout_section(state, look, &query) {
        out.push(section_heading(
            look,
            "LAUNCHER LAYOUT & POSITIONING",
            first,
        ));
        first = false;
        out.push(card);
    }

    if let Some(card) = providers_safety_section(state, look, &query) {
        out.push(section_heading(look, "ENHANCED PROVIDERS & SAFETY", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = provider_diagnostics_section(state, look) {
        out.push(section_heading(look, "PROVIDER DIAGNOSTICS", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = pinned_items_section(state, look, &query, menu_layer) {
        out.push(section_heading(look, "PINNED ITEMS (pins.toml)", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = sources_section(look, &query) {
        out.push(section_heading(look, "MENU SOURCES", first));
        out.push(card);
    }

    out
}

fn launcher_hit(meta: SearchMeta, dest: &'static str, value: String, focus: &str) -> SearchResult {
    SearchResult::from_spec(HitSpec {
        id: meta.id.to_owned(),
        page: SettingsPage::Launcher,
        destination: dest.into(),
        title: meta.label.to_owned(),
        current_value: value,
        scroll_key: format!("settings-row-{}", meta.id),
        focus_key: focus.to_owned(),
    })
}

const CUSTOM_INSET_MAX_PX: f64 = 120.0;

#[must_use]
pub fn search_hits(state: &SettingsState, query: &SearchQuery) -> Vec<SearchResult> {
    if query.is_empty() {
        return Vec::new();
    }
    let mut hits = Vec::new();
    push_layout_hits(state, query, &mut hits);
    push_provider_hits(state, query, &mut hits);
    hits
}

fn push_layout_hits(state: &SettingsState, query: &SearchQuery, hits: &mut Vec<SearchResult>) {
    let cfg = &state.shell_config.launcher;
    if OPEN_WINDOWS_META.matches(query) {
        hits.push(launcher_hit(
            OPEN_WINDOWS_META,
            "Launcher \u{00B7} Layout",
            on_off(cfg.show_open_windows).to_owned(),
            "settings-switch-launcher-show-open-windows",
        ));
    }
    if RECENT_FILES_META.matches(query) {
        hits.push(launcher_hit(
            RECENT_FILES_META,
            "Launcher \u{00B7} Layout",
            cfg.max_recent.to_string(),
            &stepper_focus_key(
                "launcher-max-recent",
                cfg.max_recent as f64,
                MAX_RECENT_LIMIT as f64,
            ),
        ));
    }
    if AUTO_INSET_META.matches(query) {
        hits.push(launcher_hit(
            AUTO_INSET_META,
            "Launcher \u{00B7} Layout",
            on_off(cfg.top_inset_auto).to_owned(),
            "settings-switch-launcher-top-inset-auto",
        ));
    }
    if CUSTOM_INSET_META.matches(query) {
        let value = if cfg.top_inset_auto {
            format!("{:.0} px (Auto on)", cfg.top_inset_px)
        } else {
            format!("{:.0} px", cfg.top_inset_px)
        };
        hits.push(
            launcher_hit(
                CUSTOM_INSET_META,
                "Launcher \u{00B7} Layout",
                value,
                &stepper_focus_key(
                    "launcher-top-inset-px",
                    f64::from(cfg.top_inset_px),
                    CUSTOM_INSET_MAX_PX,
                ),
            )
            .with_parent(ParentDependency {
                label: "Automatic top inset from bar",
                satisfied: !cfg.top_inset_auto,
                state_label: crate::search_results::on_off(cfg.top_inset_auto).into(),
                reason: "Turn off Automatic top inset from bar to edit the manual inset.".into(),
                scroll_key: "settings-row-launcher-top-inset-auto".to_owned(),
                focus_key: "settings-switch-launcher-top-inset-auto".to_owned(),
            }),
        );
    }
    if MENU_DIM_META.matches(query) {
        hits.push(launcher_hit(
            MENU_DIM_META,
            "Launcher \u{00B7} Layout",
            format!("{}%", cfg.backdrop_dim),
            "launcher-menu-backdrop-dim",
        ));
    }
}

fn push_provider_hits(state: &SettingsState, query: &SearchQuery, hits: &mut Vec<SearchResult>) {
    let cfg = &state.shell_config.launcher;
    let switches = [
        (CALCULATOR_META, cfg.enable_calculator),
        (COMMAND_RUNNER_META, cfg.enable_command_runner),
        (
            CONFIRM_POWER_META,
            state.shell_config.power_confirm_policy().enabled,
        ),
    ];
    for (meta, enabled) in switches {
        if meta.matches(query) {
            hits.push(launcher_hit(
                meta,
                "Launcher \u{00B7} Providers",
                on_off(enabled).to_owned(),
                &format!("settings-switch-{}", meta.id),
            ));
        }
    }
    if CLEAR_HISTORY_META.matches(query) {
        hits.push(launcher_hit(
            CLEAR_HISTORY_META,
            "Launcher \u{00B7} Providers",
            "Action".to_owned(),
            "launcher-clear-command-history-btn",
        ));
    }
    if RELOAD_PROVIDERS_META.matches(query) {
        hits.push(launcher_hit(
            RELOAD_PROVIDERS_META,
            "Launcher \u{00B7} Sources",
            "Action".to_owned(),
            "launcher-reload-providers",
        ));
    }
}

fn layout_section(state: &SettingsState, look: &KylverLook, query: &SearchQuery) -> Option<El> {
    let mut rows = Vec::new();
    let cfg = &state.shell_config.launcher;

    if OPEN_WINDOWS_META.matches(query) {
        rows.push(Some(open_windows_row(look, cfg.show_open_windows)));
    }
    if RECENT_FILES_META.matches(query) {
        rows.push(Some(recent_files_row(look, cfg.max_recent)));
    }
    if AUTO_INSET_META.matches(query) || CUSTOM_INSET_META.matches(query) {
        rows.push(Some(auto_inset_row(look, cfg.top_inset_auto)));
    }
    if !cfg.top_inset_auto && CUSTOM_INSET_META.matches(query) {
        rows.push(Some(custom_inset_row(state)));
    }
    if MENU_DIM_META.matches(query) {
        rows.push(Some(menu_dimming_row(state)));
    }
    group_card(look, rows)
}

pub fn apply_menu_backdrop_dim(state: &mut SettingsState, percent: f64, _tx: &mut Tx) {
    let dim = (percent.round().clamp(0.0, 100.0)) as u8;
    state.update_shell_config(|cfg| cfg.launcher.backdrop_dim = dim);
}

fn menu_dimming_row(state: &SettingsState) -> El {
    let look = &state.look;
    let slider = slider_field_el(
        state,
        look,
        "launcher-menu-backdrop-dim",
        MENU_DIM_META.label,
        |s| &s.menu_backdrop_dim,
        |s| &mut s.menu_backdrop_dim,
        &[],
        false,
        apply_menu_backdrop_dim,
    );
    option_row(look, MENU_DIM_META.row_spec(), slider)
}

fn open_windows_row(look: &KylverLook, show_open_windows: bool) -> El {
    switch_row(
        look,
        OPEN_WINDOWS_META.row_spec(),
        show_open_windows,
        |s, on, _| {
            s.update_shell_config(|shell| shell.launcher.show_open_windows = on);
        },
    )
}

fn recent_files_row(look: &KylverLook, max_recent: usize) -> El {
    let ctrl = keyed_number_stepper(
        look,
        "launcher-max-recent".to_owned(),
        "Max recent files".to_owned(),
        max_recent as f64,
        Range::new(0.0, MAX_RECENT_LIMIT as f64, 1.0),
        "",
        false,
        |s, v, _| {
            let count = (v.round().max(0.0) as usize).min(MAX_RECENT_LIMIT);
            s.update_shell_config(|shell| shell.launcher.max_recent = count);
        },
    );
    option_row(look, RECENT_FILES_META.row_spec(), ctrl)
}

fn auto_inset_row(look: &KylverLook, top_inset_auto: bool) -> El {
    switch_row(
        look,
        AUTO_INSET_META.row_spec(),
        top_inset_auto,
        |s, auto, tx| {
            s.update_shell_config(|shell| shell.launcher.top_inset_auto = auto);
            if auto {
                let _ = focus_parent_if_collapsed(
                    tx,
                    "settings-switch-launcher-top-inset-auto",
                    &["launcher-top-inset-px"],
                );
            }
        },
    )
}

fn custom_inset_row(state: &SettingsState) -> El {
    let look = &state.look;
    let cfg = &state.shell_config.launcher;
    let disabled = cfg.top_inset_auto;
    let control = keyed_number_stepper(
        look,
        "launcher-top-inset-px".to_owned(),
        "Custom top inset".to_owned(),
        f64::from(cfg.top_inset_px),
        Range::new(0.0, CUSTOM_INSET_MAX_PX, 1.0),
        "px",
        disabled,
        |s, v, _| {
            s.update_shell_config(|shell| {
                shell.launcher.top_inset_auto = false;
                shell.launcher.top_inset_px = v.clamp(0.0, CUSTOM_INSET_MAX_PX) as f32;
            });
        },
    );
    let description = if disabled {
        "Requires Automatic top inset from bar to be turned off (0\u{2013}120 px)."
    } else {
        CUSTOM_INSET_META.description
    };
    let mut spec = CUSTOM_INSET_META.row_spec().indented().disabled(disabled);
    spec.description = description;
    option_row(look, spec, control)
}

struct DiagnosticRowSpec {
    key: String,
    icon: IconName,
    icon_color: Color,
    title: String,
    detail: String,
    badge: (&'static str, BadgeTone),
}

fn diagnostic_row(look: &KylverLook, spec: DiagnosticRowSpec) -> El {
    let kit = &look.kit;
    row()
        .key(spec.key)
        .role("status")
        .w_full()
        .px(14.0)
        .py(10.0)
        .gap(10.0)
        .items_center()
        .child(look.icon_el(spec.icon, 16.0, spec.icon_color))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(spec.title)
                        .font(body_font(look))
                        .color(kit.c.text_strong),
                )
                .child(
                    text(spec.detail)
                        .font(row_desc_font(look))
                        .color(kit.c.text_muted),
                ),
        )
        .child(badge_pill(look, spec.badge.0, spec.badge.1))
}

fn provider_diagnostics_section(state: &SettingsState, look: &KylverLook) -> Option<El> {
    let diag = state.host.launcher_provider_diagnostics();
    if diag.is_empty() {
        return None;
    }
    let kit = &look.kit;
    let mut rows = Vec::new();
    for conflict in &diag.conflicts {
        rows.push(Some(diagnostic_row(
            look,
            DiagnosticRowSpec {
                key: format!("settings-launcher-conflict-{}", conflict.predicate),
                icon: IconName::Warning,
                icon_color: kit.c.warning.icon,
                title: format!(
                    "Conflict on {} ({})",
                    conflict.display_trigger, conflict.predicate
                ),
                detail: format!(
                    "Claimed by {} · Using {}",
                    conflict.provider_ids.join(", "),
                    conflict.fallback.description()
                ),
                badge: ("CONFLICT", BadgeTone::Warning),
            },
        )));
    }
    for err in &diag.errors {
        rows.push(Some(diagnostic_row(
            look,
            DiagnosticRowSpec {
                key: format!("settings-launcher-error-{}", err.provider_id),
                icon: IconName::Error,
                icon_color: kit.c.danger.icon,
                title: format!("Provider error: {}", err.provider_id),
                detail: err.message.clone(),
                badge: ("ERROR", BadgeTone::Danger),
            },
        )));
    }
    group_card(look, rows)
}

fn pinned_items_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let generic_match = PINNED_ITEMS_META.matches(query);
    let slots = pin_shortcut_slots(&state.pinned_items);
    let matching: Vec<(usize, &PinnedItemSummary, Option<u8>)> = state
        .pinned_items
        .iter()
        .zip(slots)
        .enumerate()
        .filter(|(_, (item, _))| generic_match || pinned_item_matches(item, query))
        .map(|(idx, (item, slot))| (idx, item, slot))
        .collect();

    if !generic_match && matching.is_empty() {
        return None;
    }

    let rows = if matching.is_empty() {
        vec![Some(empty_pins_row(look))]
    } else {
        pinned_item_rows(state, look, &matching, generic_match)
    };

    if let Some(active) = state.pinned_item_drag.active.as_ref()
        && active.dragging
    {
        menu_layer.push(drag::drag_ghost_overlay(look, active));
    }

    group_card(look, rows)
}

fn empty_pins_row(look: &KylverLook) -> El {
    row().w_full().px(18.0).py(14.0).child(
        text("No pinned items yet. Use Pin, right-click, or Menu / Shift+F10 in Start Menu to pin an app.")
            .font(row_desc_font(look))
            .color(look.kit.c.text_muted),
    )
}

fn pinned_item_rows(
    state: &SettingsState,
    look: &KylverLook,
    matching: &[(usize, &PinnedItemSummary, Option<u8>)],
    drag_enabled: bool,
) -> Vec<Option<El>> {
    let active_drag = state.pinned_item_drag.active.as_ref();
    let is_any_dragging = active_drag.is_some_and(|a| a.dragging);
    let effective_target =
        active_drag.and_then(|a| a.is_effective_drop().then_some(a.drop_target.as_ref()?));

    matching
        .iter()
        .map(|&(idx, item, shortcut_slot)| {
            let (can_up, can_down) = pinned_move_bounds(&state.pinned_items, idx);
            let is_this_dragging =
                is_any_dragging && active_drag.is_some_and(|a| a.item_id == item.id);
            let drop_after =
                effective_target.and_then(|t| (t.target_id == item.id).then_some(t.after));
            Some(pinned_item_row(
                look,
                PinRowSpec {
                    item,
                    shortcut_slot,
                    can_up,
                    can_down,
                    drag_enabled,
                    is_this_dragging,
                    is_any_dragging,
                    drop_after,
                },
            ))
        })
        .collect()
}

#[must_use]
pub fn pinned_move_bounds(items: &[PinnedItemSummary], idx: usize) -> (bool, bool) {
    let Some(item) = items.get(idx) else {
        return (false, false);
    };
    match item.folder_id.as_deref() {
        Some(fid) => {
            let can_up = idx > 0 && items[idx - 1].folder_id.as_deref() == Some(fid);
            let can_down =
                idx + 1 < items.len() && items[idx + 1].folder_id.as_deref() == Some(fid);
            (can_up, can_down)
        }
        None => (idx > 0, idx + 1 < items.len()),
    }
}

pub fn pin_move_up_key(id: &str) -> String {
    format!("launcher-pin-move-up-{id}")
}

pub fn pin_move_down_key(id: &str) -> String {
    format!("launcher-pin-move-down-{id}")
}

struct PinRowSpec<'a> {
    item: &'a PinnedItemSummary,
    shortcut_slot: Option<u8>,
    can_up: bool,
    can_down: bool,
    drag_enabled: bool,
    is_this_dragging: bool,
    is_any_dragging: bool,
    drop_after: Option<bool>,
}

fn pinned_item_row(look: &KylverLook, spec: PinRowSpec<'_>) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let id = spec.item.id.clone();

    let mut item_row = row()
        .key(format!("launcher-pin-{id}"))
        .w_full()
        .pl(12.0)
        .pr(18.0)
        .py(4.0)
        .gap(8.0)
        .items_center()
        .fill(if spec.is_this_dragging {
            kit.alpha(c.bg_accent, 0.08)
        } else {
            Color::TRANSPARENT
        });

    if spec.drag_enabled {
        item_row =
            item_row.on_layout_tx(move |s: &mut SettingsState, rect: [f32; 4], tx: &mut Tx| {
                if !s.record_pinned_item_row_rect(&id, rect) {
                    tx.live_only();
                }
            });
    }

    item_row = item_row.child(pin_drag_handle(look, &spec));
    item_row = append_pin_badges(item_row, look, &spec);
    item_row = append_pin_actions(item_row, look, &spec);

    if spec.is_this_dragging {
        item_row = item_row.layer_opacity(0.45);
    }
    if let Some(after) = spec.drop_after {
        item_row = item_row.child(drag::drop_insertion_indicator(look, !after));
    }
    item_row
}

fn append_pin_badges(mut item_row: El, look: &KylverLook, spec: &PinRowSpec<'_>) -> El {
    if let Some(folder_name) = &spec.item.folder_name {
        item_row = item_row.child(badge_pill(look, folder_name.clone(), BadgeTone::Muted));
    }
    if !spec.item.available {
        item_row = item_row.child(badge_pill(look, "Unavailable", BadgeTone::Warning));
    } else if let Some(shortcut) = spec.shortcut_slot.and_then(pin_slot_shortcut) {
        item_row = item_row.child(badge_pill(look, shortcut, BadgeTone::Muted));
    } else {
        item_row = item_row.child(badge_pill(look, "Off-shelf", BadgeTone::Warning));
    }
    item_row
}

fn append_pin_actions(item_row: El, look: &KylverLook, spec: &PinRowSpec<'_>) -> El {
    let label = &spec.item.label;
    let id_up = spec.item.id.clone();
    let id_down = spec.item.id.clone();
    let id_unpin = spec.item.id.clone();
    item_row
        .child(icon_button(
            look,
            pin_move_up_key(&id_up),
            format!("Move {label} up"),
            IconName::ChevronUp,
            !spec.can_up,
            move |s, tx| s.move_pinned_item(&id_up, -1, Some(tx)),
        ))
        .child(icon_button(
            look,
            pin_move_down_key(&id_down),
            format!("Move {label} down"),
            IconName::ChevronDown,
            !spec.can_down,
            move |s, tx| s.move_pinned_item(&id_down, 1, Some(tx)),
        ))
        .child(icon_button(
            look,
            format!("launcher-unpin-{id_unpin}"),
            format!("Unpin {label}"),
            IconName::Close,
            false,
            move |s, _| s.unpin_launcher_item(&id_unpin),
        ))
}

struct PinDragSource {
    id: String,
    label: String,
    folder_id: Option<String>,
}

impl PinDragSource {
    fn handle(&self, s: &mut SettingsState, d: &mut Drag, tx: &mut Tx) {
        match d.phase {
            Phase::Down => {
                let grab_offset = [d.start_x.clamp(12.0, 120.0), d.start_y.clamp(8.0, 28.0)];
                let ghost_width = s
                    .pinned_item_drag
                    .row_rect(&self.id)
                    .map_or(d.w + 48.0, |r| r[2] * 0.65);
                let start_window = d.window_point();
                s.begin_pinned_item_drag(ActivePinnedItemDrag {
                    item_id: self.id.clone(),
                    label: self.label.clone(),
                    folder_id: self.folder_id.clone(),
                    start_window,
                    pointer_window: start_window,
                    grab_offset,
                    ghost_width,
                    dragging: false,
                    drop_target: None,
                });
            }
            Phase::Move => {
                if s.pinned_item_drag.active_item_id() != Some(&self.id) {
                    tx.live_only();
                    return;
                }
                if !s.update_pinned_item_drag(d.window_point()) {
                    tx.live_only();
                }
            }
            Phase::Up => {
                if s.pinned_item_drag.active_item_id() != Some(&self.id) {
                    tx.live_only();
                    return;
                }
                let _ = s.finish_pinned_item_drag(d.window_point(), d.cancelled());
            }
        }
    }
}

enum PinGlyphTarget {
    Emoji(String),
    Icon(kylver_kit::icons::AppIconSpec),
}

fn pin_glyph_target(item: &PinnedItemSummary) -> PinGlyphTarget {
    let override_icon = item
        .icon_override
        .as_deref()
        .and_then(kylver_services::AppIconOverride::parse);
    if let Some(kylver_services::AppIconOverride::Emoji(emoji)) = override_icon {
        return PinGlyphTarget::Emoji(emoji);
    }
    if let Some(kylver_services::AppIconOverride::Glyph(id)) = override_icon
        && let Some(name) = IconName::from_id(&id)
    {
        return PinGlyphTarget::Icon(kylver_kit::icons::AppIconSpec::new(name));
    }
    let app_id = item.id.strip_prefix("apps.").unwrap_or(&item.id);
    let label = item.original_label.as_deref().unwrap_or(&item.label);
    PinGlyphTarget::Icon(kylver_kit::icons::resolve_app_icon(
        &item.id, app_id, label, false, false, false,
    ))
}

fn resolved_pin_glyph(look: &KylverLook, item: &PinnedItemSummary, tint: Color) -> El {
    match pin_glyph_target(item) {
        PinGlyphTarget::Emoji(emoji) => text(emoji).font(body_font(look)),
        PinGlyphTarget::Icon(spec) => kylver_kit::icons::render_icon(spec.art, 14.0, tint),
    }
}

fn pin_handle_icon(look: &KylverLook, item: &PinnedItemSummary) -> Option<El> {
    let override_icon = item
        .icon_override
        .as_deref()
        .and_then(kylver_services::AppIconOverride::parse);
    let override_color = item
        .color_override
        .as_deref()
        .and_then(kylver_services::AppColorValue::parse)
        .map(|value| {
            let [r, g, b] = value.to_rgb();
            kylver_kit::to_rune_color(kylver_tokens::Rgba::from_rgb8(r, g, b))
        });
    if override_icon.is_none() && override_color.is_none() {
        return None;
    }
    let kit = &look.kit;
    let tint = override_color.unwrap_or(kit.c.icon_accent);
    let bg = kit.alpha(tint, 0.18);
    let glyph = resolved_pin_glyph(look, item, tint);
    Some(
        el().size(24.0, 24.0)
            .center()
            .radius(look.round(5.0))
            .fill(bg)
            .a11y_hidden()
            .child(glyph),
    )
}

fn pin_drag_handle(look: &KylverLook, spec: &PinRowSpec<'_>) -> El {
    let c = &look.kit.c;
    let item = spec.item;
    let icon = if spec.drag_enabled {
        IconName::GripVertical
    } else {
        IconName::Pin
    };
    let icon_color = if spec.is_this_dragging {
        c.icon_accent
    } else {
        c.text_muted
    };
    let mut handle = row()
        .key(format!("launcher-pin-drag-{}", item.id))
        .grow(1.0)
        .min_w(0.0)
        .px(6.0)
        .py(8.0)
        .gap(10.0)
        .items_center()
        .radius(look.round(6.0))
        .child(
            el().size(18.0, 22.0)
                .center()
                .a11y_hidden()
                .child(look.icon_el(icon, 15.0, icon_color)),
        );
    if let Some(badge) = pin_handle_icon(look, item) {
        handle = handle.child(badge);
    }
    handle = handle.child(pin_handle_caption(look, item));

    if spec.drag_enabled {
        let source = PinDragSource {
            id: item.id.clone(),
            label: item.label.clone(),
            folder_id: item.folder_id.clone(),
        };
        handle = handle
            .role("button")
            .label(format!("Drag {} to reorder pinned items", item.label))
            .cursor(if spec.is_this_dragging {
                Cursor::Grabbing
            } else {
                Cursor::Grab
            })
            .hover(if spec.is_any_dragging {
                Color::TRANSPARENT
            } else {
                c.hover
            })
            .on_drag(move |s: &mut SettingsState, d: &mut Drag, tx: &mut Tx| {
                source.handle(s, d, tx);
            });
    }
    handle
}

fn pin_handle_caption(look: &KylverLook, item: &PinnedItemSummary) -> El {
    let c = &look.kit.c;
    let label_color = if item.available {
        c.text_base
    } else {
        c.text_muted
    };
    let subtitle = match (item.available, item.original_label.as_deref()) {
        (true, Some(orig)) if !orig.is_empty() && orig != item.label => {
            format!("{orig} · {}", item.id)
        }
        (true, _) => item.id.clone(),
        (false, _) => format!("{} · Unavailable", item.id),
    };
    col()
        .grow(1.0)
        .min_w(0.0)
        .gap(2.0)
        .child(
            text(item.label.clone())
                .font(body_font(look))
                .color(label_color)
                .truncate(),
        )
        .child(
            text(subtitle)
                .font(row_desc_font(look))
                .color(c.text_muted)
                .truncate(),
        )
}

fn providers_safety_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let cfg = &state.shell_config.launcher;
    let mut rows = Vec::new();

    if CALCULATOR_META.matches(query) {
        rows.push(Some(switch_row(
            look,
            CALCULATOR_META.row_spec(),
            cfg.enable_calculator,
            |s, on, _| {
                s.update_shell_config(|shell| shell.launcher.enable_calculator = on);
            },
        )));
    }

    if COMMAND_RUNNER_META.matches(query) {
        rows.push(Some(switch_row(
            look,
            COMMAND_RUNNER_META.row_spec(),
            cfg.enable_command_runner,
            |s, on, _| {
                s.update_shell_config(|shell| shell.launcher.enable_command_runner = on);
            },
        )));
    }

    if CLEAR_HISTORY_META.matches(query) {
        rows.push(Some(clear_history_row(look)));
    }

    if CONFIRM_POWER_META.matches(query) {
        rows.push(Some(confirm_power_row(state, look)));
    }
    group_card(look, rows)
}

fn on_off(enabled: bool) -> &'static str {
    if enabled { "on" } else { "off" }
}

fn confirm_power_description(state: &SettingsState) -> String {
    let policy = state.shell_config.power_confirm_policy();
    if !policy.has_conflict {
        return CONFIRM_POWER_META.description.to_owned();
    }
    let overrides = policy
        .extension_overrides
        .iter()
        .map(|(ext_id, enabled)| format!("{ext_id}={}", on_off(*enabled)))
        .collect::<Vec<_>>()
        .join(", ");
    let effective = if policy.enabled { "On" } else { "Off" };
    let launcher_state = on_off(policy.launcher_enabled);
    format!(
        "{} Effective policy: {effective} (launcher={launcher_state}; extension overrides: {overrides}; toggling clears extension overrides).",
        CONFIRM_POWER_META.description
    )
}

fn confirm_power_row(state: &SettingsState, look: &KylverLook) -> El {
    let policy = state.shell_config.power_confirm_policy();
    let description = confirm_power_description(state);
    let mut spec = CONFIRM_POWER_META.row_spec();
    spec.description = &description;
    switch_row(look, spec, policy.enabled, |s, on, _| {
        s.update_shell_config(|shell| shell.set_confirm_power_actions(on));
    })
}

fn clear_history_row(look: &KylverLook) -> El {
    let btn = action_button(
        look,
        "launcher-clear-command-history-btn".to_owned(),
        "Clear Run History",
        Some(IconName::Trash),
        false,
        false,
        |s, _| s.clear_command_history(),
    );
    option_row(look, CLEAR_HISTORY_META.row_spec().indented(), btn)
}

fn sources_section(look: &KylverLook, query: &SearchQuery) -> Option<El> {
    if !RELOAD_PROVIDERS_META.matches(query) {
        return None;
    }
    let btn = action_button(
        look,
        "launcher-reload-providers".to_owned(),
        "Reload providers",
        Some(IconName::Refresh),
        true,
        false,
        |s, _| s.reload_launcher(),
    );
    group_card(
        look,
        vec![Some(option_row(
            look,
            RELOAD_PROVIDERS_META.row_spec(),
            btn,
        ))],
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kylver_protocol::shm_ring::PanelGlassSpec;
    use kylver_shell_core::CpuPanelRuntime;
    use rune::FontSmoothing;

    use super::*;
    use crate::host::{InMemorySettingsHost, KylverSettingsHost};
    use crate::state::{SettingsPage, SettingsState};
    use crate::{APP_ID, SETTINGS_HEIGHT, SETTINGS_WIDTH, view};

    #[test]
    fn providers_safety_switches_and_clear_command_history_persist() {
        let host = Arc::new(InMemorySettingsHost::new());
        let trait_host: Arc<dyn KylverSettingsHost> =
            Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
        let mut state = SettingsState::new(trait_host, SettingsPage::Launcher);

        assert!(state.shell_config.launcher.enable_calculator);
        assert!(state.shell_config.launcher.enable_command_runner);
        assert!(state.shell_config.launcher.confirm_power_actions);

        state.update_shell_config(|cfg| {
            cfg.launcher.enable_calculator = false;
            cfg.launcher.enable_command_runner = false;
            cfg.launcher.confirm_power_actions = false;
        });

        assert!(!state.shell_config.launcher.enable_calculator);
        assert!(!state.shell_config.launcher.enable_command_runner);
        assert!(!state.shell_config.launcher.confirm_power_actions);
        let saved = host.shell_config();
        assert!(!saved.launcher.enable_calculator);
        assert!(!saved.launcher.enable_command_runner);
        assert!(!saved.launcher.confirm_power_actions);

        state.clear_command_history();
        assert_eq!(host.command_history_clears(), 1);
        assert!(
            state
                .status_banner
                .as_deref()
                .is_some_and(|b| b.contains("command history"))
        );

        // Search matching covers all enhanced provider & safety keywords.
        for word in ["calculator", "command runner", "confirm", "history"] {
            assert!(matches_search(&state, word), "must match `{word}`");
            state.search_query.replace_text(word.to_owned());
            assert!(
                !build(&state, &mut Vec::new()).is_empty(),
                "must render for `{word}`"
            );
        }
        for word in SEARCH_KEYWORDS.split_whitespace() {
            assert!(matches_search(&state, word), "must match `{word}`");
            state.search_query.replace_text(word.to_owned());
            assert!(
                !build(&state, &mut Vec::new()).is_empty(),
                "must render for `{word}`"
            );
        }
    }

    #[test]
    fn confirm_power_description_shows_conflicts_and_resolves_via_set_helper() {
        let host = Arc::new(InMemorySettingsHost::new());
        let trait_host: Arc<dyn KylverSettingsHost> =
            Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
        let mut state = SettingsState::new(trait_host, SettingsPage::Launcher);

        state.update_shell_config(|cfg| {
            let _ = cfg.extensions.set_extension_setting(
                "kylver.menu-dialog",
                kylver_services::POWER_CONFIRM_SETTING_KEY,
                serde_json::json!(false),
            );
        });
        let policy = state.shell_config.power_confirm_policy();
        assert!(policy.enabled);
        assert!(policy.launcher_enabled);
        assert!(policy.has_conflict);
        let desc = confirm_power_description(&state);
        assert!(
            desc.contains(
                "Effective policy: On (launcher=on; extension overrides: kylver.menu-dialog=off; toggling clears extension overrides)."
            ),
            "desc={desc}"
        );

        state.update_shell_config(|cfg| {
            cfg.set_confirm_power_actions(false);
            let _ = cfg.extensions.set_extension_setting(
                "kylver.power",
                kylver_services::POWER_CONFIRM_SETTING_KEY,
                serde_json::json!(true),
            );
        });
        let ext_on_policy = state.shell_config.power_confirm_policy();
        assert!(ext_on_policy.enabled);
        assert!(!ext_on_policy.launcher_enabled);
        assert!(ext_on_policy.has_conflict);
        let ext_on_desc = confirm_power_description(&state);
        assert!(
            ext_on_desc.contains(
                "Effective policy: On (launcher=off; extension overrides: kylver.power=on; toggling clears extension overrides)."
            ),
            "desc={ext_on_desc}"
        );

        state.update_shell_config(|cfg| {
            cfg.set_confirm_power_actions(false);
        });
        let resolved = state.shell_config.power_confirm_policy();
        assert!(!resolved.enabled);
        assert!(!resolved.has_conflict);
        assert!(resolved.extension_overrides.is_empty());
        assert_eq!(
            confirm_power_description(&state),
            CONFIRM_POWER_META.description
        );

        assert!(matches_search(&state, "suspend"));
    }

    #[test]
    fn headless_cpu_panel_runtime_renders_updated_launcher_page() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let state = SettingsState::new(host, SettingsPage::Launcher);

        let mut rt =
            CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
                .expect("create CpuPanelRuntime for Launcher");
        assert_eq!(rt.font_smoothing(), FontSmoothing::Off);

        let commit = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("step Launcher page frame")
            .expect("Launcher page frame commit");
        assert!(commit.instance_count > 10);
        rt.on_frame_done(commit.slot_idx, commit.frame_seq);
    }

    #[test]
    fn stepper_hits_target_dec_button_at_max_value() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::Launcher);
        state.shell_config.launcher.top_inset_auto = false;
        state.shell_config.launcher.max_recent = MAX_RECENT_LIMIT - 1;
        state.shell_config.launcher.top_inset_px = CUSTOM_INSET_MAX_PX as f32 - 1.0;

        let recent_below = search_hits(&state, &SearchQuery::parse("recent"))
            .into_iter()
            .find(|r| r.id == RECENT_FILES_META.id)
            .expect("missing recent hit");
        let inset_below = search_hits(&state, &SearchQuery::parse("custom"))
            .into_iter()
            .find(|r| r.id == CUSTOM_INSET_META.id)
            .expect("missing custom inset hit");
        assert_eq!(recent_below.focus_key, "launcher-max-recent-inc");
        assert_eq!(inset_below.focus_key, "launcher-top-inset-px-inc");

        state.shell_config.launcher.max_recent = MAX_RECENT_LIMIT;
        state.shell_config.launcher.top_inset_px = CUSTOM_INSET_MAX_PX as f32;
        let recent_max = search_hits(&state, &SearchQuery::parse("recent"))
            .into_iter()
            .find(|r| r.id == RECENT_FILES_META.id)
            .expect("missing max recent hit");
        let inset_max = search_hits(&state, &SearchQuery::parse("custom"))
            .into_iter()
            .find(|r| r.id == CUSTOM_INSET_META.id)
            .expect("missing max custom inset hit");
        assert_eq!(recent_max.focus_key, "launcher-max-recent-dec");
        assert_eq!(inset_max.focus_key, "launcher-top-inset-px-dec");
    }

    #[test]
    fn run_a_program_description_explains_direct_exec_and_keeps_history_adjacent() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::Launcher);
        state.shell_config.launcher.enable_command_runner = false;

        assert_eq!(COMMAND_RUNNER_META.label, "Run a program (> prefix)");
        assert!(
            COMMAND_RUNNER_META
                .description
                .contains("Directly launch a program with parsed arguments")
        );
        assert!(COMMAND_RUNNER_META.description.contains("No shell"));
        assert!(COMMAND_RUNNER_META.description.contains("pipes"));
        assert!(COMMAND_RUNNER_META.description.contains("redirection"));
        assert!(COMMAND_RUNNER_META.description.contains("shell expansion"));

        assert!(CLEAR_HISTORY_META.description.contains("100"));
        assert!(
            CLEAR_HISTORY_META
                .description
                .contains("command-history.json")
        );
        assert!(CLEAR_HISTORY_META.description.contains("arguments"));
        assert!(CLEAR_HISTORY_META.description.contains("terminal mode"));
        assert!(CLEAR_HISTORY_META.description.contains("run count"));
        assert!(CLEAR_HISTORY_META.description.contains("last-run time"));

        let mut rt =
            CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
                .expect("create CpuPanelRuntime for Launcher");
        let commit = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("step Launcher page frame")
            .expect("Launcher page frame commit");
        let layout = rt.runtime();
        let runner_pos = layout
            .find("settings-row-launcher-enable-command-runner")
            .expect("run a program row");
        let history_pos = layout
            .find("settings-row-launcher-clear-command-history")
            .expect("saved run history row must stay visible when disabled");
        let confirm_pos = layout
            .find("settings-row-launcher-confirm-power-actions")
            .expect("confirm power row");
        assert!(
            runner_pos.1 < history_pos.1 && history_pos.1 < confirm_pos.1,
            "history row ({history_pos:?}) must sit directly below Run a program ({runner_pos:?}) and above confirm power ({confirm_pos:?})"
        );
        rt.on_frame_done(commit.slot_idx, commit.frame_seq);
    }

    #[test]
    fn pin_glyph_falls_back_to_resolved_app_icon_before_placeholder() {
        let color_only = PinnedItemSummary {
            id: "apps.foot".to_owned(),
            label: "Projects".to_owned(),
            original_label: Some("Foot Terminal".to_owned()),
            icon_override: None,
            color_override: Some("gold".to_owned()),
            folder_id: None,
            folder_name: None,
            available: true,
        };
        assert!(matches!(
            pin_glyph_target(&color_only),
            PinGlyphTarget::Icon(spec) if spec.name == IconName::Terminal
        ));

        let missing_glyph = PinnedItemSummary {
            icon_override: Some("missing-glyph-xyz".to_owned()),
            ..color_only.clone()
        };
        assert!(matches!(
            pin_glyph_target(&missing_glyph),
            PinGlyphTarget::Icon(spec) if spec.name == IconName::Terminal
        ));

        let unknown_app = PinnedItemSummary {
            id: "apps.totally-unknown-tool".to_owned(),
            label: "Mystery".to_owned(),
            original_label: Some("Mystery".to_owned()),
            icon_override: Some("missing-glyph-xyz".to_owned()),
            color_override: Some("#12ab34".to_owned()),
            folder_id: None,
            folder_name: None,
            available: true,
        };
        assert!(matches!(
            pin_glyph_target(&unknown_app),
            PinGlyphTarget::Icon(spec) if spec.name == IconName::AppWindow
        ));

        let valid_glyph = PinnedItemSummary {
            icon_override: Some("git-branch".to_owned()),
            ..color_only.clone()
        };
        assert!(matches!(
            pin_glyph_target(&valid_glyph),
            PinGlyphTarget::Icon(spec) if spec.name == IconName::GitBranch
        ));

        let emoji = PinnedItemSummary {
            icon_override: Some("emoji:🚀".to_owned()),
            ..color_only
        };
        assert!(matches!(
            pin_glyph_target(&emoji),
            PinGlyphTarget::Emoji(g) if g == "🚀"
        ));
    }

    #[test]
    fn provider_diagnostics_section_renders_conflicts_and_runtime_errors() {
        let host = InMemorySettingsHost::new();
        let pred = kylver_luau::NormalizedPredicate::prefix("@").expect("valid");
        let mut diag = kylver_services::LauncherProviderDiagnostics::default();
        diag.upsert_conflict(kylver_services::ProviderConflictDiagnostic::new(
            &pred,
            vec!["user.alpha".to_owned(), "user.beta".to_owned()],
            kylver_services::ConflictFallback::BuiltIn {
                provider_id: "kylver.open-windows".to_owned(),
            },
        ));
        diag.record_error("user.broken", "budget exceeded");
        host.set_launcher_provider_diagnostics(diag);

        let state = SettingsState::new(Arc::new(host), SettingsPage::Launcher);
        let mut menu_layer = Vec::new();
        let section = provider_diagnostics_section(&state, &state.look);
        assert!(section.is_some());
        let elems = build(&state, &mut menu_layer);
        assert!(elems.len() >= 2);
    }
}
