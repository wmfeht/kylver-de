// SPDX-License-Identifier: MIT

use std::borrow::Cow;
use std::rc::Rc;

use kylver_kit::KylverLook;
use kylver_services::{
    BarBackgroundMode, BarDisplayMode, BarPosition, DEFAULT_WORKSPACE_COUNT, MAX_WORKSPACE_COUNT,
    MIN_WORKSPACE_COUNT, clamp_workspace_count, primary_output_summary,
};
use kylver_tokens::SurfaceEffectsOverride;
use rune::El;

use crate::controls::{
    BadgeTone, ChoiceOption, ChoiceSpec, PickHandler, Range, RowSpec, badge_pill, choice_menu,
    group_card, keyed_number_stepper, option_row, segmented_toggles, slider_field_el, switch_row,
};
use crate::state::SettingsState;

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
    matches: &impl Fn(&str) -> bool,
) -> Option<El> {
    let mut rows = Vec::new();
    let bar = &state.shell_config.bar;

    if matches("bar position edge top bottom left right dock") {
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
            RowSpec::new(
                "bar-position",
                "Edge position",
                "Screen edge where the status bar attaches and reserves exclusive space.",
            ),
            control,
        )));
    }

    if matches("bar background style opaque glassy transparent chrome") {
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
            RowSpec::new(
                "bar-background",
                "Background style",
                "Choose solid opaque fill, frosted glassy bar, or fully transparent chrome.",
            ),
            control,
        )));
    }

    size_rows(state, matches, &mut rows);
    margin_rows(state, matches, &mut rows);
    decoration_rows(state, matches, &mut rows);
    group_card(look, rows)
}

fn size_rows(state: &SettingsState, matches: &impl Fn(&str) -> bool, rows: &mut Vec<Option<El>>) {
    let look = &state.look;
    let bar = &state.shell_config.bar;
    if matches("bar height scale thickness size multiplier") {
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
            RowSpec::new(
                "bar-height-scale",
                "Bar height scale",
                "Multiplier applied to the theme's base status bar height (0.50–2.00×).",
            ),
            slider,
        )));
    }

    if matches("bar floating island mode detached") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "bar-floating",
                "Floating bar",
                "Detach the bar from the screen edge as a floating island with outer margins.",
            ),
            bar.floating,
            |s, on, _| {
                s.update_shell_config(|cfg| cfg.bar.floating = on);
            },
        )));
    }
}

fn margin_rows(state: &SettingsState, matches: &impl Fn(&str) -> bool, rows: &mut Vec<Option<El>>) {
    let look = &state.look;
    let bar = &state.shell_config.bar;
    if matches("bar floating horizontal margin x spacing") {
        let disabled = !bar.floating;
        let ctrl = keyed_number_stepper(
            look,
            "bar-floating-margin-x".to_owned(),
            "Floating horizontal margin".to_owned(),
            f64::from(bar.floating_margin_x),
            Range::new(0.0, 48.0, 2.0),
            "px",
            disabled,
            |s, v, _| {
                s.update_shell_config(|cfg| cfg.bar.floating_margin_x = v as f32);
            },
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "bar-floating-mx",
                "Floating horizontal margin",
                "Horizontal inset applied on both ends when floating mode is active (0–48 px).",
            )
            .indented()
            .disabled(disabled),
            ctrl,
        )));
    }

    if matches("bar floating vertical margin y spacing") {
        let disabled = !bar.floating;
        let ctrl = keyed_number_stepper(
            look,
            "bar-floating-margin-y".to_owned(),
            "Floating vertical margin".to_owned(),
            f64::from(bar.floating_margin_y),
            Range::new(0.0, 32.0, 2.0),
            "px",
            disabled,
            |s, v, _| {
                s.update_shell_config(|cfg| cfg.bar.floating_margin_y = v as f32);
            },
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "bar-floating-my",
                "Floating vertical margin",
                "Outer edge offset applied when floating mode is active (0–32 px).",
            )
            .indented()
            .disabled(disabled),
            ctrl,
        )));
    }
}

fn decoration_rows(
    state: &SettingsState,
    matches: &impl Fn(&str) -> bool,
    rows: &mut Vec<Option<El>>,
) {
    let look = &state.look;
    if matches("bar border chrome edge outline") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "bar-border",
                "Bar border",
                "Draw a 1px border along the bar's inner edge when docked, or all sides when floating.",
            ),
            state.theme_snapshot.tokens.effects.bar_border,
            |s, on, _| {
                s.patch_effects(SurfaceEffectsOverride {
                    bar_border: Some(on),
                    ..SurfaceEffectsOverride::default()
                });
            },
        )));
    }

    if matches("bar decoration drop shadow glow effects inherit window pack chrome") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "bar-decoration-effects",
                "Inherit decoration shadow & glow",
                "Apply drop shadow and glow effects from the active window decoration pack to docked and floating bars.",
            ),
            state.theme_snapshot.tokens.effects.bar_decoration_effects,
            |s, on, _| {
                s.patch_effects(SurfaceEffectsOverride {
                    bar_decoration_effects: Some(on),
                    ..SurfaceEffectsOverride::default()
                });
            },
        )));
    }
}

fn format_output_choice_label(connector: &str, is_primary: bool, enabled: bool) -> String {
    match (is_primary, enabled) {
        (true, true) => format!("{connector} (Primary)"),
        (true, false) => format!("{connector} (Primary, Disabled)"),
        (false, true) => connector.to_owned(),
        (false, false) => format!("{connector} (Disabled)"),
    }
}

pub(super) fn behavior_section(
    state: &SettingsState,
    matches: &impl Fn(&str) -> bool,
    needle: &str,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let mut rows = Vec::new();
    let look = &state.look;
    let bar = &state.shell_config.bar;

    if matches("show status bar visibility hide toggle") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "bar-visible",
                "Show status bar",
                "Toggle status bar visibility and exclusive-zone reservation across outputs.",
            ),
            !state.diagnostics.bar_hidden,
            |s, visible, _| s.set_bar_visible(visible),
        )));
    }

    if matches(
        "bar display displays monitors monitor all single primary specific output target screen multi-monitor",
    ) {
        let mode = bar.display_mode;
        let control = segmented_toggles(
            look,
            "settings-bar-display-mode",
            choices(
                mode,
                &[
                    ("All monitors", BarDisplayMode::All),
                    ("Primary", BarDisplayMode::Primary),
                    ("Specific", BarDisplayMode::Output),
                ],
                SettingsState::set_bar_display_mode,
            ),
        );
        rows.push(Some(option_row(
            look,
            RowSpec::new(
                "bar-display-mode",
                "Display on monitors",
                "Show the status bar on every connected monitor, only the primary monitor, or a single selected display.",
            ),
            control,
        )));
    }

    let output_matches_needle = !needle.is_empty() && output_matches(state, needle);
    if output_matches_needle
        || matches("bar target monitor specific output display connector screen single primary")
    {
        rows.push(Some(target_monitor(state, menu_layer)));
    }
    if matches("workspaces workspace count slots number bar strip overview") {
        rows.push(Some(workspace_count(state)));
    }
    if matches("workspaces workspace switching linked independent monitor per-monitor sync") {
        rows.push(Some(workspace_switching(state)));
    }
    behavior_toggles(state, matches, &mut rows);
    group_card(look, rows)
}

fn behavior_toggles(
    state: &SettingsState,
    matches: &impl Fn(&str) -> bool,
    rows: &mut Vec<Option<El>>,
) {
    let look = &state.look;
    let bar = &state.shell_config.bar;
    if matches("show center clock time date") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "bar-show-clock",
                "Show center clock",
                "Display the live time and date widget in the bar's center section.",
            ),
            bar.show_clock,
            |s, on, _| {
                s.update_shell_config(|cfg| cfg.bar.show_clock = on);
            },
        )));
    }

    if matches("show focused window title app") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "bar-show-window-title",
                "Show focused window title",
                "Display the active window's title beside workspaces in the status bar.",
            ),
            bar.show_window_title,
            |s, on, _| {
                s.update_shell_config(|cfg| cfg.bar.show_window_title = on);
            },
        )));
    }

    if matches("fullscreen click passthrough pointer input") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "bar-fullscreen-passthrough",
                "Fullscreen click passthrough",
                "Forward pointer input through the bar region while a fullscreen window is active.",
            ),
            bar.fullscreen_passthrough,
            |s, on, _| {
                s.update_shell_config(|cfg| cfg.bar.fullscreen_passthrough = on);
            },
        )));
    }

    if matches("adapt display cutouts notch camera height") {
        rows.push(Some(switch_row(
            look,
            RowSpec::new(
                "bar-display-cutouts",
                "Adapt for display cutouts",
                "Automatically adjust bar height and center alignment around display notches.",
            ),
            bar.display_cutouts_enabled,
            |s, on, _| {
                s.update_shell_config(|cfg| cfg.bar.display_cutouts_enabled = on);
            },
        )));
    }
}

fn workspace_count(state: &SettingsState) -> El {
    let look = &state.look;
    let count = clamp_workspace_count(state.shell_config.workspace_count);
    let ctrl = keyed_number_stepper(
        look,
        "bar-workspace-count".to_owned(),
        "Workspaces".to_owned(),
        f64::from(count),
        Range::new(
            f64::from(MIN_WORKSPACE_COUNT),
            f64::from(MAX_WORKSPACE_COUNT),
            1.0,
        ),
        "",
        false,
        |s, v, _| {
            s.set_workspace_count(v.round().max(1.0) as u32);
        },
    );
    option_row(
            look,
            RowSpec::new(
                "bar-workspace-count",
                "Workspaces",
                "Number of workspace slots shown in the status bar and compositor workspace list (1–10). Windows on higher workspaces remain accessible.",
            )
            .overridden(count != DEFAULT_WORKSPACE_COUNT),
            ctrl,
        )
}

fn workspace_switching(state: &SettingsState) -> El {
    let look = &state.look;
    let linked =
        state.shell_config.workspace_switching == kylver_services::WorkspaceSwitchingMode::Linked;
    switch_row(
        look,
        RowSpec::new(
            "bar-workspace-switching",
            "Link workspaces across monitors",
            "When enabled, switching workspaces moves all independent monitors to the same index together.",
        )
        .overridden(linked),
        linked,
        |s, on, _| {
            let mode = if on {
                kylver_services::WorkspaceSwitchingMode::Linked
            } else {
                kylver_services::WorkspaceSwitchingMode::Independent
            };
            s.set_workspace_switching(mode);
        },
    )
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
    let desc = if !disabled && target_disconnected {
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
    match saved_target {
        Some(target) => {
            if let Some(found) = state.displays.outputs.iter().find(|o| o.name == target) {
                format_output_choice_label(
                    &found.name,
                    primary_name == Some(found.name.as_str()),
                    found.enabled,
                )
            } else {
                format!("{target} (disconnected)")
            }
        }
        None => primary_name
            .map(|p| format!("{p} (Primary)"))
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
        let options: Vec<ChoiceOption> = state
            .displays
            .outputs
            .iter()
            .map(|out| {
                let conn = out.name.clone();
                let label = format_output_choice_label(
                    &out.name,
                    primary_name == Some(out.name.as_str()),
                    out.enabled,
                );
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
