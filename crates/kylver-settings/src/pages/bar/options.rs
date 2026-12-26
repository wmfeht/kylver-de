// SPDX-License-Identifier: MIT

use std::borrow::Cow;
use std::rc::Rc;

use kylver_kit::KylverLook;
use kylver_services::{BarBackgroundMode, BarDisplayMode, BarPosition, primary_output_summary};
use kylver_tokens::SurfaceEffectsOverride;
use rune::El;

use crate::controls::{
    BadgeTone, ChoiceOption, ChoiceSpec, PickHandler, Range, RowSpec, badge_pill, choice_menu,
    focus_parent_if_collapsed, group_card, keyed_number_stepper, option_row, segmented_toggles,
    slider_field_el, switch_row,
};
use crate::pages::linked::{self, LinkTarget, SummaryBadge};
use crate::search::{SearchMeta, SearchQuery};
use crate::search_results::{HitSpec, ParentDependency, SearchResult, on_off, stepper_focus_key};
use crate::state::{SettingRowLink, SettingsPage, SettingsState};

const BAR_POSITION_META: SearchMeta = SearchMeta::new(
    "bar-position",
    "Edge position",
    "Screen edge where the status bar attaches and reserves exclusive space.",
    "bar position edge top bottom left right dock",
);
const BAR_BACKGROUND_META: SearchMeta = SearchMeta::new(
    "bar-background",
    "Background style",
    "Choose solid opaque fill, frosted glassy bar, or fully transparent chrome.",
    "bar background style opaque glassy transparent chrome",
);
const BAR_HEIGHT_SCALE_META: SearchMeta = SearchMeta::new(
    "bar-height-scale",
    "Bar height scale",
    "Multiplier applied to the theme's base status bar height (0.50\u{2013}2.00\u{00D7}).",
    "bar height scale thickness size multiplier",
);
const BAR_FLOATING_META: SearchMeta = SearchMeta::new(
    "bar-floating",
    "Floating bar",
    "Detach the bar from the screen edge as a floating island with outer margins.",
    "bar floating island mode detached",
);
const BAR_MARGIN_X_META: SearchMeta = SearchMeta::new(
    "bar-floating-mx",
    "Floating horizontal margin",
    "Horizontal inset applied on both ends when floating mode is active (0\u{2013}48 px).",
    "bar floating horizontal margin x spacing",
);
const BAR_MARGIN_Y_META: SearchMeta = SearchMeta::new(
    "bar-floating-my",
    "Floating vertical margin",
    "Outer edge offset applied when floating mode is active (0\u{2013}32 px).",
    "bar floating vertical margin y spacing",
);
const BAR_BORDER_META: SearchMeta = SearchMeta::new(
    "bar-border",
    "Bar border",
    "Draw a 1px border along the bar's inner edge when docked, or all sides when floating.",
    "bar border chrome edge outline",
);
const BAR_DECO_EFFECTS_META: SearchMeta = SearchMeta::new(
    "bar-decoration-effects",
    "Inherit decoration shadow & glow",
    "Apply drop shadow and glow effects from the active window decoration pack to docked and floating bars.",
    "bar decoration drop shadow glow effects inherit window pack chrome",
);
const BAR_GLOW_META: SearchMeta = SearchMeta::new(
    "bar-glow",
    "Apply glow to bar",
    "Extend accent glow to the docked or floating status bar when decoration effects are not inherited.",
    "bar glow effects apply accent aura chrome",
);
const BAR_SHADOW_META: SearchMeta = SearchMeta::new(
    "bar-shadow",
    "Apply shadow to bar",
    "Cast a soft drop shadow beneath the status bar when decoration effects are not inherited.",
    "bar drop shadow effects apply elevation chrome",
);
const BAR_VISIBLE_META: SearchMeta = SearchMeta::new(
    "bar-visible",
    "Show status bar",
    "Toggle status bar visibility and exclusive-zone reservation across outputs.",
    "show status bar visibility hide toggle",
);
const BAR_DISPLAY_MODE_META: SearchMeta = SearchMeta::new(
    "bar-display-mode",
    "Display on monitors",
    "Show the status bar on every connected monitor, only the primary monitor, or a single selected display.",
    "bar display displays monitors monitor all single primary specific output target screen multi-monitor",
);
const BAR_TARGET_MONITOR_META: SearchMeta = SearchMeta::new(
    "bar-target-monitor",
    "Target monitor",
    "Specific output display connector for the status bar.",
    "bar target monitor specific output display connector screen single primary",
);
const SHOW_CLOCK_META: SearchMeta = SearchMeta::new(
    "bar-show-clock",
    "Show center clock",
    "Display the live time and date widget in the bar's center section.",
    "show center clock time date",
);
const SHOW_TITLE_META: SearchMeta = SearchMeta::new(
    "bar-show-window-title",
    "Show focused window title",
    "Display the active window's title beside workspaces in the status bar.",
    "show focused window title app",
);
const FULLSCREEN_PASSTHROUGH_META: SearchMeta = SearchMeta::new(
    "bar-fullscreen-passthrough",
    "Fullscreen click passthrough",
    "Forward pointer input through the bar region while a fullscreen window is active.",
    "fullscreen click passthrough pointer input",
);
const DISPLAY_CUTOUTS_META: SearchMeta = SearchMeta::new(
    "bar-display-cutouts",
    "Adapt for display cutouts",
    "Automatically adjust bar height and center alignment around display notches.",
    "adapt display cutouts notch camera height",
);

const OPTION_METAS: &[SearchMeta] = &[
    BAR_POSITION_META,
    BAR_BACKGROUND_META,
    BAR_HEIGHT_SCALE_META,
    BAR_FLOATING_META,
    BAR_MARGIN_X_META,
    BAR_MARGIN_Y_META,
    BAR_BORDER_META,
    BAR_DECO_EFFECTS_META,
    BAR_GLOW_META,
    BAR_SHADOW_META,
    BAR_VISIBLE_META,
    BAR_DISPLAY_MODE_META,
    BAR_TARGET_MONITOR_META,
    SHOW_CLOCK_META,
    SHOW_TITLE_META,
    FULLSCREEN_PASSTHROUGH_META,
    DISPLAY_CUTOUTS_META,
];

fn bar_hit(meta: SearchMeta, dest: &'static str, value: String, focus: &str) -> SearchResult {
    SearchResult::from_spec(HitSpec {
        id: meta.id.to_owned(),
        page: SettingsPage::Bar,
        destination: dest.into(),
        title: meta.label.to_owned(),
        current_value: value,
        scroll_key: format!("settings-row-{}", meta.id),
        focus_key: focus.to_owned(),
    })
}

const BAR_MARGIN_X_MAX: f64 = 48.0;
const BAR_MARGIN_Y_MAX: f64 = 32.0;

struct MarginHitSpec {
    meta: SearchMeta,
    px: f32,
    floating: bool,
    focus: String,
    reason: &'static str,
}

fn margin_hit(spec: MarginHitSpec) -> SearchResult {
    let value = if spec.floating {
        format!("{:.0} px", spec.px)
    } else {
        format!("{:.0} px (Docked)", spec.px)
    };
    bar_hit(spec.meta, "Bar \u{00B7} Placement", value, &spec.focus).with_parent(ParentDependency {
        label: "Floating bar",
        satisfied: spec.floating,
        state_label: on_off(spec.floating).into(),
        reason: spec.reason.into(),
        scroll_key: "settings-row-bar-floating".to_owned(),
        focus_key: "settings-switch-bar-floating".to_owned(),
    })
}

pub(super) fn search_hits(state: &SettingsState, query: &SearchQuery) -> Vec<SearchResult> {
    let mut hits = Vec::new();
    let bar = &state.shell_config.bar;
    if BAR_FLOATING_META.matches(query) {
        let mode = if bar.floating { "Floating" } else { "Docked" };
        hits.push(bar_hit(
            BAR_FLOATING_META,
            "Bar \u{00B7} Placement",
            mode.to_owned(),
            "settings-switch-bar-floating",
        ));
    }
    if BAR_MARGIN_X_META.matches(query) {
        hits.push(margin_hit(MarginHitSpec {
            meta: BAR_MARGIN_X_META,
            px: bar.floating_margin_x,
            floating: bar.floating,
            focus: stepper_focus_key(
                "bar-floating-margin-x",
                f64::from(bar.floating_margin_x),
                BAR_MARGIN_X_MAX,
            ),
            reason: "Turn on Floating bar to edit horizontal margin.",
        }));
    }
    if BAR_MARGIN_Y_META.matches(query) {
        hits.push(margin_hit(MarginHitSpec {
            meta: BAR_MARGIN_Y_META,
            px: bar.floating_margin_y,
            floating: bar.floating,
            focus: stepper_focus_key(
                "bar-floating-margin-y",
                f64::from(bar.floating_margin_y),
                BAR_MARGIN_Y_MAX,
            ),
            reason: "Turn on Floating bar to edit vertical margin.",
        }));
    }
    push_chrome_hits(state, query, &mut hits);
    push_other_bar_hits(state, query, &mut hits);
    hits
}

fn transparent_parent_dep() -> ParentDependency {
    ParentDependency {
        label: "Background style",
        satisfied: false,
        state_label: "Transparent".into(),
        reason: "Choose Opaque or Glassy to configure bar border, shadow, and glow.".into(),
        scroll_key: "settings-row-bar-background".to_owned(),
        focus_key: "settings-bar-background-0".to_owned(),
    }
}

fn push_chrome_hits(state: &SettingsState, query: &SearchQuery, hits: &mut Vec<SearchResult>) {
    let transparent = linked::bar_is_transparent(state);
    let fx = &state.look.effects;
    let items = [
        (
            BAR_BORDER_META,
            linked::bar_border_effective(state).0.to_owned(),
            "settings-switch-bar-border",
        ),
        (
            BAR_DECO_EFFECTS_META,
            linked::bar_deco_effective(state).0.to_owned(),
            "settings-switch-bar-decoration-effects",
        ),
        (
            BAR_GLOW_META,
            linked::bar_effect_effective(state, fx.glow_on, "Element glow", fx.bar_glow).0,
            "settings-switch-bar-glow",
        ),
        (
            BAR_SHADOW_META,
            linked::bar_effect_effective(state, fx.shadow_on, "Drop shadow", fx.bar_shadow).0,
            "settings-switch-bar-shadow",
        ),
    ];
    for (meta, value, focus) in items {
        if !meta.matches(query) {
            continue;
        }
        let mut hit = bar_hit(meta, "Bar \u{00B7} Placement", value, focus);
        if transparent {
            hit.scroll_key = "settings-row-bar-background".to_owned();
            hit = hit.with_parent(transparent_parent_dep());
        }
        hits.push(hit);
    }
}

const fn bar_position_focus_key(pos: BarPosition) -> &'static str {
    match pos {
        BarPosition::Top => "settings-bar-position-0",
        BarPosition::Bottom => "settings-bar-position-1",
        BarPosition::Left => "settings-bar-position-2",
        BarPosition::Right => "settings-bar-position-3",
    }
}

const fn bar_display_mode_focus_key(mode: BarDisplayMode) -> &'static str {
    match mode {
        BarDisplayMode::All => "settings-bar-display-mode-0",
        BarDisplayMode::Primary => "settings-bar-display-mode-1",
        BarDisplayMode::Output => "settings-bar-display-mode-2",
    }
}

const fn bar_display_mode_label(mode: BarDisplayMode) -> &'static str {
    match mode {
        BarDisplayMode::All => "All monitors",
        BarDisplayMode::Primary => "Primary",
        BarDisplayMode::Output => "Specific",
    }
}

fn push_other_bar_hits(state: &SettingsState, query: &SearchQuery, hits: &mut Vec<SearchResult>) {
    let bar = &state.shell_config.bar;
    if BAR_POSITION_META.matches(query) {
        hits.push(bar_hit(
            BAR_POSITION_META,
            "Bar \u{00B7} Placement",
            format!("{:?}", bar.position),
            bar_position_focus_key(bar.position),
        ));
    }
    if BAR_VISIBLE_META.matches(query) {
        hits.push(bar_hit(
            BAR_VISIBLE_META,
            "Bar \u{00B7} Behavior",
            on_off(!state.diagnostics.bar_hidden).to_owned(),
            "settings-switch-bar-visible",
        ));
    }
    if BAR_TARGET_MONITOR_META.matches(query) || output_matches(state, query) {
        let specific = bar.display_mode == BarDisplayMode::Output;
        let value = bar
            .display_output
            .clone()
            .unwrap_or_else(|| "Primary".to_owned());
        let focus_key = if specific && state.displays.outputs.is_empty() {
            String::new()
        } else {
            "settings-choice-settings-bar-display-output-toggle".to_owned()
        };
        hits.push(
            SearchResult::from_spec(HitSpec {
                id: BAR_TARGET_MONITOR_META.id.to_owned(),
                page: SettingsPage::Bar,
                destination: "Bar \u{00B7} Behavior".into(),
                title: BAR_TARGET_MONITOR_META.label.to_owned(),
                current_value: value,
                scroll_key: "settings-row-bar-display-output".to_owned(),
                focus_key,
            })
            .with_parent(ParentDependency {
                label: "Display on monitors",
                satisfied: specific,
                state_label: bar_display_mode_label(bar.display_mode).into(),
                reason: "Choose Specific to select a target monitor.".into(),
                scroll_key: "settings-row-bar-display-mode".to_owned(),
                focus_key: bar_display_mode_focus_key(bar.display_mode).to_owned(),
            }),
        );
    }
}

pub(super) fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    OPTION_METAS.iter().any(|meta| meta.matches(query)) || output_matches(state, query)
}

use super::{apply_bar_height_scale, output_matches};

const SCALE_SNAPS: &[f64] = &[1.0];

fn choices<T: Copy + PartialEq + 'static>(
    current: T,
    values: &[(&'static str, T)],
    apply: fn(&mut SettingsState, T),
) -> Vec<(&'static str, bool, PickHandler)> {
    values
        .iter()
        .map(|&(label, value)| {
            let handler: PickHandler = Rc::new(move |s, _| apply(s, value));
            (label, current == value, handler)
        })
        .collect()
}

pub(super) fn placement_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let mut rows = Vec::new();
    let bar = &state.shell_config.bar;

    if BAR_POSITION_META.matches(query) {
        let pos = bar.position;
        let control = segmented_toggles(
            look,
            "settings-bar-position",
            choices(
                pos,
                &[
                    ("Top", BarPosition::Top),
                    ("Bottom", BarPosition::Bottom),
                    ("Left", BarPosition::Left),
                    ("Right", BarPosition::Right),
                ],
                SettingsState::set_bar_position,
            ),
        );
        rows.push(Some(option_row(
            look,
            BAR_POSITION_META.row_spec(),
            control,
        )));
    }

    if BAR_BACKGROUND_META.matches(query) {
        let bg = bar.background;
        let control = segmented_toggles(
            look,
            "settings-bar-background",
            choices(
                bg,
                &[
                    ("Opaque", BarBackgroundMode::Opaque),
                    ("Glassy", BarBackgroundMode::Glassy),
                    ("Transparent", BarBackgroundMode::Transparent),
                ],
                SettingsState::set_bar_background,
            ),
        );
        rows.push(Some(option_row(
            look,
            BAR_BACKGROUND_META.row_spec(),
            control,
        )));
    }

    size_rows(state, query, &mut rows);
    margin_rows(state, query, &mut rows);
    decoration_rows(state, query, &mut rows);
    group_card(look, rows)
}

fn show_floating_switch(query: &SearchQuery) -> bool {
    [BAR_FLOATING_META, BAR_MARGIN_X_META, BAR_MARGIN_Y_META]
        .iter()
        .any(|meta| meta.matches(query))
}

fn size_rows(state: &SettingsState, query: &SearchQuery, rows: &mut Vec<Option<El>>) {
    let look = &state.look;
    let bar = &state.shell_config.bar;
    if BAR_HEIGHT_SCALE_META.matches(query) {
        let slider = slider_field_el(
            state,
            look,
            "settings-bar-height-scale",
            "Bar height scale",
            |s| &s.bar_height_scale,
            |s| &mut s.bar_height_scale,
            SCALE_SNAPS,
            false,
            apply_bar_height_scale,
        );
        rows.push(Some(option_row(
            look,
            BAR_HEIGHT_SCALE_META.row_spec(),
            slider,
        )));
    }

    if show_floating_switch(query) {
        rows.push(Some(switch_row(
            look,
            BAR_FLOATING_META.row_spec(),
            bar.floating,
            |s, on, tx| {
                s.update_shell_config(|cfg| cfg.bar.floating = on);
                if !on {
                    let _ = focus_parent_if_collapsed(
                        tx,
                        "settings-switch-bar-floating",
                        &["bar-floating-margin-x", "bar-floating-margin-y"],
                    );
                }
            },
        )));
    }
}

struct MarginSpec {
    meta: SearchMeta,
    key: &'static str,
    value: f32,
    max: f64,
    disabled_desc: &'static str,
    apply: fn(&mut SettingsState, f64, &mut rune::Tx),
}

fn margin_row(state: &SettingsState, spec: MarginSpec) -> El {
    let look = &state.look;
    let disabled = !state.shell_config.bar.floating;
    let desc = if disabled {
        spec.disabled_desc
    } else {
        spec.meta.description
    };
    let ctrl = keyed_number_stepper(
        look,
        spec.key.to_owned(),
        spec.meta.label.to_owned(),
        f64::from(spec.value),
        Range::new(0.0, spec.max, 2.0),
        "px",
        disabled,
        spec.apply,
    );
    let mut row_spec = spec.meta.row_spec().indented().disabled(disabled);
    row_spec.description = desc;
    option_row(look, row_spec, ctrl)
}

fn margin_rows(state: &SettingsState, query: &SearchQuery, rows: &mut Vec<Option<El>>) {
    let bar = &state.shell_config.bar;
    if !bar.floating {
        return;
    }
    if BAR_MARGIN_X_META.matches(query) {
        rows.push(Some(margin_row(
            state,
            MarginSpec {
                meta: BAR_MARGIN_X_META,
                key: "bar-floating-margin-x",
                value: bar.floating_margin_x,
                max: BAR_MARGIN_X_MAX,
                disabled_desc: "Requires Floating bar to be turned on (0\u{2013}48 px).",
                apply: |s, v, _| s.update_shell_config(|cfg| cfg.bar.floating_margin_x = v as f32),
            },
        )));
    }
    if BAR_MARGIN_Y_META.matches(query) {
        rows.push(Some(margin_row(
            state,
            MarginSpec {
                meta: BAR_MARGIN_Y_META,
                key: "bar-floating-margin-y",
                value: bar.floating_margin_y,
                max: BAR_MARGIN_Y_MAX,
                disabled_desc: "Requires Floating bar to be turned on (0\u{2013}32 px).",
                apply: |s, v, _| s.update_shell_config(|cfg| cfg.bar.floating_margin_y = v as f32),
            },
        )));
    }
}

fn decoration_rows(state: &SettingsState, query: &SearchQuery, rows: &mut Vec<Option<El>>) {
    let any_chrome_match = [
        BAR_BORDER_META,
        BAR_DECO_EFFECTS_META,
        BAR_GLOW_META,
        BAR_SHADOW_META,
    ]
    .iter()
    .any(|meta| meta.matches(query));
    if !any_chrome_match {
        return;
    }

    if linked::bar_is_transparent(state) {
        rows.push(Some(transparent_bar_notice(&state.look)));
        return;
    }

    let inherits = linked::bar_inherits_shell_decorations(state);
    if inherits {
        rows.push(Some(shell_inherit_notice(&state.look)));
    }
    push_bar_border_row(state, query, inherits, rows);
    push_bar_deco_row(state, query, inherits, rows);
    bar_theme_effect_rows(state, query, rows);
}

fn transparent_bar_notice(look: &KylverLook) -> El {
    option_row(
        look,
        RowSpec::new(
            "bar-effects-transparent-notice",
            "Bar chrome & effects",
            "Bar border, shadow, and glow are hidden while Background style is Transparent.",
        ),
        badge_pill(look, "Hidden (Transparent)", BadgeTone::Muted),
    )
}

fn shell_inherit_notice(look: &KylverLook) -> El {
    linked::summary_row(
        look,
        RowSpec::new(
            "bar-shell-inherit-notice",
            "Floating bar inherits shell effects",
            "Shell surface decoration inheritance is enabled in Appearance, so this floating bar inherits borders, glow, and drop shadow from the active decoration pack.",
        ),
        SummaryBadge::new("Inherited", BadgeTone::Accent),
        LinkTarget {
            row: SettingRowLink {
                page: SettingsPage::Appearance,
                scroll_key: "settings-row-shell-inherit-decorations",
                focus_key: "settings-switch-shell-inherit-decorations",
            },
            button_key: "bar-open-shell-inherit",
            button_label: "Open in Appearance",
        },
    )
}

fn push_bar_border_row(
    state: &SettingsState,
    query: &SearchQuery,
    inherits: bool,
    rows: &mut Vec<Option<El>>,
) {
    if !BAR_BORDER_META.matches(query) {
        return;
    }
    let mut spec = BAR_BORDER_META.row_spec();
    if inherits {
        spec.description = "Floating bar inherits its border from the active decoration pack while shell inheritance is on in Appearance.";
    }
    rows.push(Some(switch_row(
        &state.look,
        spec,
        state.theme_snapshot.tokens.effects.bar_border,
        |s, on, _| {
            s.patch_effects(SurfaceEffectsOverride {
                bar_border: Some(on),
                ..SurfaceEffectsOverride::default()
            });
        },
    )));
}

fn push_bar_deco_row(
    state: &SettingsState,
    query: &SearchQuery,
    inherits: bool,
    rows: &mut Vec<Option<El>>,
) {
    if !BAR_DECO_EFFECTS_META.matches(query) {
        return;
    }
    let mut spec = BAR_DECO_EFFECTS_META.row_spec();
    if inherits {
        spec.description = "Effective state: On (inherited from Appearance while floating). Turning this off affects only docked bars.";
    }
    rows.push(Some(switch_row(
        &state.look,
        spec,
        state.theme_snapshot.tokens.effects.bar_decoration_effects,
        |s, on, _| {
            s.patch_effects(SurfaceEffectsOverride {
                bar_decoration_effects: Some(on),
                ..SurfaceEffectsOverride::default()
            });
        },
    )));
}

struct BarThemeEffectRow {
    meta: SearchMeta,
    parent_on: bool,
    checked: bool,
    parent_off_desc: &'static str,
    overridden: bool,
    patch: fn(bool) -> SurfaceEffectsOverride,
}

fn push_theme_effect_row(
    look: &KylverLook,
    query: &SearchQuery,
    row_spec: BarThemeEffectRow,
    rows: &mut Vec<Option<El>>,
) {
    if !row_spec.meta.matches(query) {
        return;
    }
    let mut spec = row_spec.meta.row_spec().disabled(!row_spec.parent_on);
    if row_spec.overridden {
        spec.description = "Overridden while decoration shadow & glow are active on the bar.";
    } else if !row_spec.parent_on {
        spec.description = row_spec.parent_off_desc;
    }
    let patch = row_spec.patch;
    rows.push(Some(switch_row(
        look,
        spec,
        row_spec.checked,
        move |s, on, _| s.patch_effects(patch(on)),
    )));
}

fn bar_theme_effect_rows(state: &SettingsState, query: &SearchQuery, rows: &mut Vec<Option<El>>) {
    let look = &state.look;
    let fx = &look.effects;
    let overridden = linked::bar_decoration_override_active(state);

    push_theme_effect_row(
        look,
        query,
        BarThemeEffectRow {
            meta: BAR_GLOW_META,
            parent_on: fx.glow_on,
            checked: fx.bar_glow,
            parent_off_desc: "Turn on Element glow in Appearance to apply glow to the bar.",
            overridden,
            patch: |on| SurfaceEffectsOverride {
                bar_glow: Some(on),
                ..SurfaceEffectsOverride::default()
            },
        },
        rows,
    );
    push_theme_effect_row(
        look,
        query,
        BarThemeEffectRow {
            meta: BAR_SHADOW_META,
            parent_on: fx.shadow_on,
            checked: fx.bar_shadow,
            parent_off_desc: "Turn on Drop shadow in Appearance to apply shadow to the bar.",
            overridden,
            patch: |on| SurfaceEffectsOverride {
                bar_shadow: Some(on),
                ..SurfaceEffectsOverride::default()
            },
        },
        rows,
    );
}

fn display_mode_row(state: &SettingsState, mode: BarDisplayMode) -> El {
    let look = &state.look;
    let pick = |target: BarDisplayMode| -> PickHandler {
        Rc::new(move |s: &mut SettingsState, tx: &mut rune::Tx| {
            s.set_bar_display_mode(target);
            if target != BarDisplayMode::Output {
                let _ = focus_parent_if_collapsed(
                    tx,
                    bar_display_mode_focus_key(target),
                    &["settings-choice-settings-bar-display-output-toggle"],
                );
            }
        })
    };
    let control = segmented_toggles(
        look,
        "settings-bar-display-mode",
        vec![
            (
                "All monitors",
                mode == BarDisplayMode::All,
                pick(BarDisplayMode::All),
            ),
            (
                "Primary",
                mode == BarDisplayMode::Primary,
                pick(BarDisplayMode::Primary),
            ),
            (
                "Specific",
                mode == BarDisplayMode::Output,
                pick(BarDisplayMode::Output),
            ),
        ],
    );
    let mut spec = BAR_DISPLAY_MODE_META.row_spec();
    if mode == BarDisplayMode::Output && state.displays.outputs.is_empty() {
        spec.description = "Specific mode selected, but no displays are currently detected.";
    }
    option_row(look, spec, control)
}

fn should_show_target_monitor(state: &SettingsState, query: &SearchQuery) -> bool {
    (!query.is_empty() && output_matches(state, query)) || BAR_TARGET_MONITOR_META.matches(query)
}

pub(super) fn behavior_section(
    state: &SettingsState,
    query: &SearchQuery,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let mut rows = Vec::new();
    let look = &state.look;
    let bar = &state.shell_config.bar;

    if BAR_VISIBLE_META.matches(query) {
        rows.push(Some(switch_row(
            look,
            BAR_VISIBLE_META.row_spec(),
            !state.diagnostics.bar_hidden,
            |s, visible, _| s.set_bar_visible(visible),
        )));
    }

    let show_target_monitor = should_show_target_monitor(state, query);
    if BAR_DISPLAY_MODE_META.matches(query) || show_target_monitor {
        rows.push(Some(display_mode_row(state, bar.display_mode)));
    }
    if bar.display_mode == BarDisplayMode::Output && show_target_monitor {
        rows.push(Some(target_monitor(state, menu_layer)));
    }
    behavior_toggles(state, query, &mut rows);
    group_card(look, rows)
}

fn behavior_toggles(state: &SettingsState, query: &SearchQuery, rows: &mut Vec<Option<El>>) {
    let look = &state.look;
    let bar = &state.shell_config.bar;
    if SHOW_CLOCK_META.matches(query) {
        rows.push(Some(switch_row(
            look,
            SHOW_CLOCK_META.row_spec(),
            bar.show_clock,
            |s, on, _| {
                s.update_shell_config(|cfg| cfg.bar.show_clock = on);
            },
        )));
    }

    if SHOW_TITLE_META.matches(query) {
        rows.push(Some(switch_row(
            look,
            SHOW_TITLE_META.row_spec(),
            bar.show_window_title,
            |s, on, _| {
                s.update_shell_config(|cfg| cfg.bar.show_window_title = on);
            },
        )));
    }

    if FULLSCREEN_PASSTHROUGH_META.matches(query) {
        rows.push(Some(switch_row(
            look,
            FULLSCREEN_PASSTHROUGH_META.row_spec(),
            bar.fullscreen_passthrough,
            |s, on, _| {
                s.update_shell_config(|cfg| cfg.bar.fullscreen_passthrough = on);
            },
        )));
    }

    if DISPLAY_CUTOUTS_META.matches(query) {
        rows.push(Some(switch_row(
            look,
            DISPLAY_CUTOUTS_META.row_spec(),
            bar.display_cutouts_enabled,
            |s, on, _| {
                s.update_shell_config(|cfg| cfg.bar.display_cutouts_enabled = on);
            },
        )));
    }
}

fn target_monitor(state: &SettingsState, menu_layer: &mut Vec<El>) -> El {
    let look = &state.look;
    let bar = &state.shell_config.bar;
    let disabled = bar.display_mode != BarDisplayMode::Output;
    let primary_name = primary_output_summary(&state.displays.outputs).map(|o| o.name.as_str());
    let saved_target = bar.display_output.as_deref();
    let target_connected = saved_target.is_some_and(|target| {
        state
            .displays
            .outputs
            .iter()
            .any(|o| o.name == target && o.enabled && o.mirror_of.is_none())
    });
    let target_disconnected = saved_target.is_some() && !target_connected;

    let current_label = output_label(state, saved_target, primary_name);
    let control = output_control(state, primary_name, current_label, menu_layer);
    let desc = if disabled {
        "Requires Display on monitors set to Specific."
    } else if target_disconnected {
        "Selected display is currently unavailable — falling back to the primary monitor until reconnected."
    } else {
        "Monitor connector that hosts the status bar in Specific mode (falls back to primary if disconnected)."
    };
    option_row(
        look,
        RowSpec::new("bar-display-output", "Target monitor", desc)
            .indented()
            .disabled(disabled),
        control,
    )
}

fn output_label(
    state: &SettingsState,
    saved_target: Option<&str>,
    primary_name: Option<&str>,
) -> String {
    let identities = crate::display_identity::display_identities(&state.displays.outputs);
    match saved_target {
        Some(target) => {
            if let Some((found, id)) = state
                .displays
                .outputs
                .iter()
                .zip(&identities)
                .find(|(o, _)| o.name == target)
            {
                id.label_with_status(found, primary_name == Some(found.name.as_str()))
            } else {
                format!("{target} (disconnected)")
            }
        }
        None => primary_name
            .and_then(|p| identities.iter().find(|id| id.connector == p))
            .map(|id| format!("{} (Primary)", id.full_label))
            .unwrap_or_else(|| "Primary monitor".to_owned()),
    }
}

fn output_control(
    state: &SettingsState,
    primary_name: Option<&str>,
    current_label: String,
    menu_layer: &mut Vec<El>,
) -> El {
    let look = &state.look;
    let bar = &state.shell_config.bar;
    let disabled = bar.display_mode != BarDisplayMode::Output;
    let saved_target = bar.display_output.as_deref();
    if state.displays.outputs.is_empty() {
        badge_pill(
            look,
            saved_target.map_or_else(
                || "No displays detected".to_owned(),
                |target| format!("{target} (disconnected)"),
            ),
            BadgeTone::Muted,
        )
    } else {
        let identities = crate::display_identity::display_identities(&state.displays.outputs);
        let options: Vec<ChoiceOption> = state
            .displays
            .outputs
            .iter()
            .zip(&identities)
            .map(|(out, id)| {
                let conn = out.name.clone();
                let label = id.label_with_status(out, primary_name == Some(out.name.as_str()));
                let selected = saved_target == Some(out.name.as_str());
                ChoiceOption::new(label, selected, move |s, _| {
                    s.set_bar_display_output(&conn);
                })
            })
            .collect();
        choice_menu(
            state,
            look,
            ChoiceSpec {
                id: Cow::Borrowed("settings-bar-display-output"),
                title: Cow::Borrowed("Target monitor"),
                current: current_label,
                disabled,
                options,
            },
            menu_layer,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::InMemorySettingsHost;
    use std::sync::Arc;

    #[test]
    fn margin_hits_target_dec_button_at_max_value() {
        let host = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::Bar);
        state.shell_config.bar.floating = true;
        state.shell_config.bar.floating_margin_x = BAR_MARGIN_X_MAX as f32 - 2.0;
        state.shell_config.bar.floating_margin_y = BAR_MARGIN_Y_MAX as f32 - 2.0;

        let below_hits = search_hits(&state, &SearchQuery::parse("floating margin"));
        let below_x = below_hits
            .iter()
            .find(|r| r.id == BAR_MARGIN_X_META.id)
            .expect("missing margin x hit");
        let below_y = below_hits
            .iter()
            .find(|r| r.id == BAR_MARGIN_Y_META.id)
            .expect("missing margin y hit");
        assert_eq!(below_x.focus_key, "bar-floating-margin-x-inc");
        assert_eq!(below_y.focus_key, "bar-floating-margin-y-inc");

        state.shell_config.bar.floating_margin_x = BAR_MARGIN_X_MAX as f32;
        state.shell_config.bar.floating_margin_y = BAR_MARGIN_Y_MAX as f32;
        let max_hits = search_hits(&state, &SearchQuery::parse("floating margin"));
        let max_x = max_hits
            .iter()
            .find(|r| r.id == BAR_MARGIN_X_META.id)
            .expect("missing max margin x hit");
        let max_y = max_hits
            .iter()
            .find(|r| r.id == BAR_MARGIN_Y_META.id)
            .expect("missing max margin y hit");
        assert_eq!(max_x.focus_key, "bar-floating-margin-x-dec");
        assert_eq!(max_y.focus_key, "bar-floating-margin-y-dec");
    }
}
