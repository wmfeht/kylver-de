//! Page 2: Bar — edge position, background style, height scale, floating margins, bar border,
//! behavior toggles, and interactive 5-zone widget layout builder.

use std::borrow::Cow;
use std::rc::Rc;

use kylver_kit::{IconName, KylverLook};
use kylver_services::{
    BarBackgroundMode, BarDisplayMode, BarPosition, BarZone, primary_output_summary,
};
use kylver_tokens::SurfaceEffectsOverride;
use rune::{El, Tx, col, row, text};

use crate::controls::{
    BadgeTone, ChoiceOption, ChoiceSpec, PickHandler, Range, RowSpec, action_button, badge_pill,
    body_font, choice_menu, group_card, icon_button, keyed_number_stepper, option_row,
    panel_border, row_desc_font, row_title_font, section_heading, segmented_toggles,
    slider_field_el, switch_row,
};
use crate::state::SettingsState;

const SCALE_SNAPS: &[f64] = &[1.0];

/// Searchable keywords for global settings search across the Bar page.
pub const SEARCH_KEYWORDS: &str = "bar position edge top bottom left right background opaque glassy transparent height scale floating margin border show status bar monitors monitor display displays single primary specific output target screen multi-monitor clock window title fullscreen passthrough display cutouts notch layout zones left center begin end right widgets add remove reorder move reset";

/// Returns `true` if `needle` (already lowercased) matches any bar setting, connected/target
/// monitor connector, or placed widget ID.
#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    if needle.is_empty() || SEARCH_KEYWORDS.contains(needle) {
        return true;
    }
    if state
        .displays
        .outputs
        .iter()
        .any(|o| o.name.to_ascii_lowercase().contains(needle))
        || state
            .shell_config
            .bar
            .display_output
            .as_deref()
            .is_some_and(|name| name.to_ascii_lowercase().contains(needle))
    {
        return true;
    }
    let layout = state.effective_bar_layout();
    BarZone::ALL.into_iter().any(|zone| {
        layout
            .zone(zone)
            .iter()
            .any(|id| id.to_ascii_lowercase().contains(needle))
    })
}

/// Applies `[bar] bar_height_scale` (`0.50..=2.00×`) to `shell.toml`.
pub fn apply_bar_height_scale(state: &mut SettingsState, scale: f64, _tx: &mut Tx) {
    let clamped = scale.clamp(0.5, 2.0) as f32;
    state.update_shell_config(|cfg| cfg.bar.bar_height_scale = clamped);
}

/// Builds all visible Bar page sections filtered by `state.search_query`.
#[must_use]
pub fn build(state: &SettingsState, menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let needle = state.search_query.text.trim().to_ascii_lowercase();
    let matches = |keywords: &str| needle.is_empty() || keywords.contains(&needle);

    let mut out = Vec::new();
    let mut first = true;

    if let Some(card) = placement_section(state, look, &matches) {
        out.push(section_heading(look, "PLACEMENT & CHROME", first));
        first = false;
        out.push(card);
    }

    if let Some(card) = behavior_section(state, look, &matches, &needle, menu_layer) {
        out.push(section_heading(look, "BEHAVIOR & DISPLAYS", first));
        first = false;
        out.push(card);
    }

    let layout_cards = zone_builder_sections(state, look, &needle, menu_layer);
    if !layout_cards.is_empty() {
        out.push(section_heading(look, "BAR LAYOUT (5 ZONES)", first));
        out.extend(layout_cards);
    }

    out
}

fn placement_section(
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
            vec![
                (
                    "Top",
                    pos == BarPosition::Top,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_bar_position(BarPosition::Top);
                    }) as PickHandler,
                ),
                (
                    "Bottom",
                    pos == BarPosition::Bottom,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_bar_position(BarPosition::Bottom);
                    }),
                ),
                (
                    "Left",
                    pos == BarPosition::Left,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_bar_position(BarPosition::Left);
                    }),
                ),
                (
                    "Right",
                    pos == BarPosition::Right,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_bar_position(BarPosition::Right);
                    }),
                ),
            ],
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
            vec![
                (
                    "Opaque",
                    bg == BarBackgroundMode::Opaque,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_bar_background(BarBackgroundMode::Opaque);
                    }) as PickHandler,
                ),
                (
                    "Glassy",
                    bg == BarBackgroundMode::Glassy,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_bar_background(BarBackgroundMode::Glassy);
                    }),
                ),
                (
                    "Transparent",
                    bg == BarBackgroundMode::Transparent,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_bar_background(BarBackgroundMode::Transparent);
                    }),
                ),
            ],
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

    group_card(look, rows)
}

fn format_output_choice_label(connector: &str, is_primary: bool, enabled: bool) -> String {
    match (is_primary, enabled) {
        (true, true) => format!("{connector} (Primary)"),
        (true, false) => format!("{connector} (Primary, Disabled)"),
        (false, true) => connector.to_owned(),
        (false, false) => format!("{connector} (Disabled)"),
    }
}

fn behavior_section(
    state: &SettingsState,
    look: &KylverLook,
    matches: &impl Fn(&str) -> bool,
    needle: &str,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    let mut rows = Vec::new();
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
            vec![
                (
                    "All monitors",
                    mode == BarDisplayMode::All,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_bar_display_mode(BarDisplayMode::All);
                    }) as PickHandler,
                ),
                (
                    "Primary",
                    mode == BarDisplayMode::Primary,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_bar_display_mode(BarDisplayMode::Primary);
                    }),
                ),
                (
                    "Specific",
                    mode == BarDisplayMode::Output,
                    Rc::new(|s: &mut SettingsState, _: &mut Tx| {
                        s.set_bar_display_mode(BarDisplayMode::Output);
                    }),
                ),
            ],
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

    let output_matches_needle = !needle.is_empty()
        && (state
            .displays
            .outputs
            .iter()
            .any(|o| o.name.to_ascii_lowercase().contains(needle))
            || bar
                .display_output
                .as_deref()
                .is_some_and(|o| o.to_ascii_lowercase().contains(needle)));
    if output_matches_needle
        || matches("bar target monitor specific output display connector screen single primary")
    {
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

        let current_label = match saved_target {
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
        };

        let control = if state.displays.outputs.is_empty() {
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
        };

        let desc = if !disabled && target_disconnected {
            "Selected display is currently unavailable — falling back to the primary monitor until reconnected."
        } else {
            "Monitor connector that hosts the status bar in Specific mode (falls back to primary if disconnected)."
        };
        rows.push(Some(option_row(
            look,
            RowSpec::new("bar-display-output", "Target monitor", desc)
                .indented()
                .disabled(disabled),
            control,
        )));
    }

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

    group_card(look, rows)
}

fn zone_builder_sections(
    state: &SettingsState,
    look: &KylverLook,
    needle: &str,
    menu_layer: &mut Vec<El>,
) -> Vec<El> {
    let kit = &look.kit;
    let c = &kit.c;
    let layout = state.effective_bar_layout();

    let installed_widgets: Vec<(String, String)> = state
        .extensions
        .iter()
        .filter(|ext| ext.is_bar_widget)
        .map(|ext| (ext.id.clone(), ext.name.clone()))
        .collect();

    let mut cards = Vec::new();
    let generic_match = needle.is_empty()
        || "bar layout zone zones widget widgets add remove reorder move reset".contains(needle);

    for zone in BarZone::ALL {
        let entries = layout.zone(zone);
        let zone_label = zone.label();
        let zone_key = zone.key();

        let zone_matches = generic_match
            || zone_label.to_ascii_lowercase().contains(needle)
            || entries
                .iter()
                .any(|id| id.to_ascii_lowercase().contains(needle));
        if !zone_matches {
            continue;
        }

        let mut zone_rows: Vec<Option<El>> = Vec::new();

        let add_options: Vec<ChoiceOption> = installed_widgets
            .iter()
            .filter(|(ext_id, _)| layout.contains(ext_id).is_none())
            .map(|(ext_id, ext_name)| {
                let target_id = ext_id.clone();
                ChoiceOption::new(format!("{ext_name} ({ext_id})"), false, move |s, _| {
                    let _ = s.add_widget_to_zone(zone, &target_id);
                })
            })
            .collect();

        let add_control = if installed_widgets.is_empty() {
            badge_pill(look, "No bar widgets", BadgeTone::Muted)
        } else if add_options.is_empty() {
            badge_pill(look, "All placed", BadgeTone::Muted)
        } else {
            choice_menu(
                state,
                look,
                ChoiceSpec {
                    id: Cow::Owned(format!("bar-zone-add-{zone_key}")),
                    title: Cow::Owned(format!("Add widget to {zone_label}")),
                    current: "+ Add widget".to_owned(),
                    disabled: false,
                    options: add_options,
                },
                menu_layer,
            )
        };

        let count_text = if entries.len() == 1 {
            "1 widget".to_owned()
        } else {
            format!("{} widgets", entries.len())
        };

        let header = row()
            .key(format!("bar-zone-header-{zone_key}"))
            .w_full()
            .px(18.0)
            .py(12.0)
            .gap(look.space.md)
            .items_center()
            .child(
                row()
                    .grow(1.0)
                    .gap(look.space.sm)
                    .items_center()
                    .child(
                        text(zone_label.to_owned())
                            .font(row_title_font(look))
                            .color(c.text_base),
                    )
                    .child(badge_pill(look, count_text, BadgeTone::Muted)),
            )
            .child(add_control);
        zone_rows.push(Some(header));

        if entries.is_empty() {
            zone_rows.push(Some(
                row().w_full().px(18.0).py(10.0).child(
                    text("No widgets placed in this zone.")
                        .font(row_desc_font(look))
                        .color(c.text_muted),
                ),
            ));
        } else {
            let total = entries.len();
            for (idx, widget_id) in entries.iter().enumerate() {
                let ext_label = state
                    .extensions
                    .iter()
                    .find(|e| e.id == *widget_id)
                    .map_or_else(|| widget_id.clone(), |e| e.name.clone());
                let has_ext = state.extensions.iter().any(|e| e.id == *widget_id);

                let move_options: Vec<ChoiceOption> = BarZone::ALL
                    .into_iter()
                    .filter(|&dest| dest != zone)
                    .map(|dest| {
                        let id_move = widget_id.clone();
                        ChoiceOption::new(dest.label(), false, move |s, _| {
                            let _ = s.move_widget_to_zone(&id_move, dest);
                        })
                    })
                    .collect();

                let move_picker = choice_menu(
                    state,
                    look,
                    ChoiceSpec {
                        id: Cow::Owned(format!("bar-zone-move-{zone_key}-{idx}")),
                        title: Cow::Owned(format!("Move {ext_label} to zone")),
                        current: "Move\u{2026}".to_owned(),
                        disabled: false,
                        options: move_options,
                    },
                    menu_layer,
                );

                let id_up = widget_id.clone();
                let up_btn = icon_button(
                    look,
                    format!("bar-zone-{zone_key}-{idx}-up"),
                    format!("Move {ext_label} up"),
                    IconName::ChevronUp,
                    idx == 0,
                    move |s, _| {
                        let _ = s.move_widget_in_zone(zone, &id_up, -1);
                    },
                );
                let id_down = widget_id.clone();
                let down_btn = icon_button(
                    look,
                    format!("bar-zone-{zone_key}-{idx}-down"),
                    format!("Move {ext_label} down"),
                    IconName::ChevronDown,
                    idx + 1 >= total,
                    move |s, _| {
                        let _ = s.move_widget_in_zone(zone, &id_down, 1);
                    },
                );
                let id_settings = widget_id.clone();
                let settings_btn = icon_button(
                    look,
                    format!("bar-zone-{zone_key}-{idx}-settings"),
                    format!("Configure {ext_label}"),
                    IconName::Settings,
                    !has_ext,
                    move |s, _| {
                        s.open_extension_settings(&id_settings);
                    },
                );
                let id_remove = widget_id.clone();
                let remove_btn = icon_button(
                    look,
                    format!("bar-zone-{zone_key}-{idx}-remove"),
                    format!("Remove {ext_label}"),
                    IconName::Trash,
                    false,
                    move |s, _| {
                        let _ = s.remove_widget_from_zone(zone, &id_remove);
                    },
                );

                let item_row = row()
                    .key(format!("bar-zone-{zone_key}-item-{idx}-{widget_id}"))
                    .w_full()
                    .pl(28.0)
                    .pr(18.0)
                    .py(10.0)
                    .gap(8.0)
                    .items_center()
                    .border_sides([0.0, 0.0, 0.0, 0.0], panel_border(look))
                    .child(
                        col()
                            .grow(1.0)
                            .min_w(0.0)
                            .gap(2.0)
                            .child(
                                text(ext_label)
                                    .font(body_font(look))
                                    .color(c.text_base)
                                    .truncate(),
                            )
                            .child(
                                text(widget_id.clone())
                                    .font(row_desc_font(look))
                                    .color(c.text_muted)
                                    .truncate(),
                            ),
                    )
                    .child(move_picker)
                    .child(up_btn)
                    .child(down_btn)
                    .child(settings_btn)
                    .child(remove_btn);
                zone_rows.push(Some(item_row));
            }
        }

        if let Some(card) = group_card(look, zone_rows) {
            cards.push(col().w_full().pb(12.0).child(card));
        }
    }

    if !cards.is_empty() {
        let reset_row = row().w_full().pt(4.0).justify_end().child(action_button(
            look,
            "bar-layout-reset".to_owned(),
            "Reset bar layout to defaults",
            Some(IconName::Refresh),
            false,
            false,
            |s, _| s.reset_defaults(Some("bar")),
        ));
        cards.push(reset_row);
    }

    cards
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kylver_protocol::ipc::OutputSummary;
    use kylver_protocol::shm_ring::PanelGlassSpec;
    use kylver_shell_core::CpuPanelRuntime;
    use rune::FontSmoothing;

    use super::*;
    use crate::host::{InMemorySettingsHost, KylverSettingsHost};
    use crate::state::{SettingsPage, SettingsState};
    use crate::{APP_ID, SETTINGS_HEIGHT, SETTINGS_WIDTH, view};

    #[test]
    fn bar_display_mode_controls_update_and_persist_shell_config() {
        let host = Arc::new(InMemorySettingsHost::new());
        let trait_host: Arc<dyn KylverSettingsHost> =
            Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
        let mut state = SettingsState::new(trait_host, SettingsPage::Bar);

        // Seed two connected monitors with eDP-1 as primary at (0, 0).
        state.displays.outputs = vec![
            OutputSummary {
                name: "eDP-1".to_owned(),
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
                enabled: true,
                ..OutputSummary::default()
            },
            OutputSummary {
                name: "HDMI-A-1".to_owned(),
                x: 1920,
                y: 0,
                width: 2560,
                height: 1440,
                enabled: true,
                ..OutputSummary::default()
            },
        ];

        assert_eq!(state.shell_config.bar.display_mode, BarDisplayMode::All);
        assert_eq!(state.shell_config.bar.display_output, None);

        // Switch to Primary mode.
        state.set_bar_display_mode(BarDisplayMode::Primary);
        assert_eq!(state.shell_config.bar.display_mode, BarDisplayMode::Primary);
        assert_eq!(
            host.shell_config().bar.display_mode,
            BarDisplayMode::Primary
        );

        // Switch to Specific mode with no prior connector -> auto-seeds primary connected output.
        state.set_bar_display_mode(BarDisplayMode::Output);
        assert_eq!(state.shell_config.bar.display_mode, BarDisplayMode::Output);
        assert_eq!(
            state.shell_config.bar.display_output.as_deref(),
            Some("eDP-1")
        );
        assert_eq!(
            host.shell_config().bar.display_output.as_deref(),
            Some("eDP-1")
        );

        // Select a specific external connector -> updates both display_mode and display_output.
        state.set_bar_display_output("  HDMI-A-1  ");
        assert_eq!(state.shell_config.bar.display_mode, BarDisplayMode::Output);
        assert_eq!(
            state.shell_config.bar.display_output.as_deref(),
            Some("HDMI-A-1")
        );
        assert_eq!(
            host.shell_config().bar.display_output.as_deref(),
            Some("HDMI-A-1")
        );

        // Switching to All preserves the saved output choice if the user toggles back later.
        state.set_bar_display_mode(BarDisplayMode::All);
        assert_eq!(state.shell_config.bar.display_mode, BarDisplayMode::All);
        assert_eq!(host.shell_config().bar.display_mode, BarDisplayMode::All);

        // Search keywords & connector names match and render cleanly.
        for word in ["monitors", "primary", "specific", "hdmi-a-1", "target"] {
            assert!(matches_search(&state, word), "must match `{word}`");
            state.search_query.replace_text(word.to_owned());
            let mut menu_layer = Vec::new();
            assert!(!build(&state, &mut menu_layer).is_empty());
        }
    }

    #[test]
    fn headless_cpu_panel_runtime_renders_bar_page_across_display_modes() {
        for (mode, output, with_displays) in [
            (BarDisplayMode::All, None, true),
            (BarDisplayMode::Primary, None, true),
            (BarDisplayMode::Output, Some("HDMI-A-1"), true),
            (BarDisplayMode::Output, Some("DP-9"), true),
            (BarDisplayMode::Output, Some("DP-9"), false),
        ] {
            let host = Arc::new(InMemorySettingsHost::new());
            let trait_host: Arc<dyn KylverSettingsHost> =
                Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
            let mut state = SettingsState::new(trait_host, SettingsPage::Bar);
            if !with_displays {
                state.displays.outputs.clear();
            }
            state.update_shell_config(|cfg| {
                cfg.bar.display_mode = mode;
                cfg.bar.display_output = output.map(str::to_owned);
            });

            let mut rt =
                CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
                    .expect("create CpuPanelRuntime for Bar");
            assert_eq!(rt.font_smoothing(), FontSmoothing::Off);

            let commit = rt
                .step_frame(0.0, PanelGlassSpec::default())
                .expect("step Bar page frame")
                .expect("Bar page frame commit");
            assert!(commit.instance_count > 10);
            rt.on_frame_done(commit.slot_idx, commit.frame_seq);
        }
    }
}
