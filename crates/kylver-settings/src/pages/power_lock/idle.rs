// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use kylver_services::{AppInhibitor, IdleConfig};
use rune::{El, col, row, text};

use crate::controls::{
    DISABLED_OPACITY, Range, RowSpec, action_button, card_surface, control_border,
    focus_parent_if_collapsed, group_card, keyed_slider_control, option_row, panel_border,
    readable_accent_ink, row_desc_font, small_medium_font, switch_row,
};

use crate::search::{SearchMeta, SearchQuery};
use crate::state::SettingsState;

use super::{format_idle_stage_duration, idle_pipeline_ordering_warnings};

const VISIBLE_INHIBITOR_LIMIT: usize = 4;

const STAY_AWAKE_META: SearchMeta = SearchMeta::new(
    "power-stay-awake",
    "Stay awake",
    "Inhibit automatic screen dimming, display power-off, locking, and suspend.",
    "power idle stay awake inhibit inhibitor caffeine sleep",
);
const PIPELINE_META: SearchMeta = SearchMeta::new(
    "power-idle-pipeline",
    "Idle pipeline",
    "Dim screen, screensaver, DPMS display off, lock, and suspend timeout progression.",
    "power idle pipeline dim screensaver dpms display off lock suspend sleep timeout",
);
const DIM_META: SearchMeta = SearchMeta::new(
    "power-idle-dim-secs",
    "Dim screen",
    "Dim display brightness after idle timeout seconds.",
    "power idle pipeline dim screen screensaver timeout seconds",
);
const DPMS_META: SearchMeta = SearchMeta::new(
    "power-idle-dpms-secs",
    "Display power off (DPMS)",
    "Turn displays off via DPMS after idle timeout seconds.",
    "power idle pipeline dpms display power off blank timeout seconds",
);
const LOCK_META: SearchMeta = SearchMeta::new(
    "power-idle-lock-secs",
    "Lock screen",
    "Lock the session automatically after idle timeout seconds.",
    "power idle pipeline lock screen timeout seconds",
);
const SUSPEND_META: SearchMeta = SearchMeta::new(
    "power-idle-suspend-secs",
    "Auto-suspend",
    "Suspend the system automatically after idle timeout seconds.",
    "power idle pipeline auto suspend sleep timeout seconds",
);
const SUSPEND_BATTERY_ONLY_META: SearchMeta = SearchMeta::new(
    "power-idle-suspend-battery-only",
    "Auto-suspend only on battery",
    "Skip automatic idle suspend while connected to AC power.",
    "power idle auto suspend battery ac power",
);

const IDLE_METAS: &[SearchMeta] = &[
    STAY_AWAKE_META,
    PIPELINE_META,
    DIM_META,
    DPMS_META,
    LOCK_META,
    SUSPEND_META,
];

fn suspend_battery_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    state.power_lock.power.battery.is_present && SUSPEND_BATTERY_ONLY_META.matches(query)
}

pub(super) fn search_hits(
    state: &SettingsState,
    query: &SearchQuery,
) -> Vec<crate::search_results::SearchResult> {
    use crate::search_results::{HitSpec, ParentDependency, SearchResult, on_off};
    use crate::state::SettingsPage;

    let mut hits = Vec::new();
    let idle = &state.shell_config.idle;
    if suspend_battery_matches(state, query) {
        let enabled = idle.suspend_secs > 0;
        let value = if enabled {
            on_off(idle.suspend_on_battery_only)
        } else {
            "Off (Auto-suspend off)"
        };
        hits.push(
            SearchResult::from_spec(HitSpec {
                id: SUSPEND_BATTERY_ONLY_META.id.to_owned(),
                page: SettingsPage::PowerLock,
                destination: "Power & Lock \u{00B7} Idle".into(),
                title: SUSPEND_BATTERY_ONLY_META.label.to_owned(),
                current_value: value.to_owned(),
                scroll_key: "settings-row-power-idle-suspend-battery-only".to_owned(),
                focus_key: "settings-switch-power-idle-suspend-battery-only".to_owned(),
            })
            .with_parent(ParentDependency {
                label: "Auto-suspend",
                satisfied: enabled,
                state_label: on_off(enabled).into(),
                reason: "Set Auto-suspend timeout above 0 to limit suspend to battery.".into(),
                scroll_key: "settings-row-power-idle-suspend-secs".to_owned(),
                focus_key: "power-idle-suspend-secs-slider".to_owned(),
            }),
        );
    }
    hits
}

pub(super) fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    IDLE_METAS.iter().any(|meta| meta.matches(query))
        || suspend_battery_matches(state, query)
        || inhibitor_matches(state, query)
}

fn matches_inhibitor(inh: &AppInhibitor, query: &SearchQuery) -> bool {
    !query.is_empty() && query.matches_fields(&[&inh.app, &inh.reason])
}

pub(super) fn inhibitor_matches(state: &SettingsState, query: &SearchQuery) -> bool {
    state
        .power_lock
        .active_inhibitors
        .iter()
        .any(|inh| matches_inhibitor(inh, query))
}

#[derive(Debug, PartialEq, Eq)]
struct InhibitorEntry<'a> {
    idx: usize,
    inhibitor: &'a AppInhibitor,
    matched: bool,
}

#[derive(Debug, PartialEq, Eq)]
struct InhibitorWindow<'a> {
    entries: Vec<InhibitorEntry<'a>>,
    omitted: usize,
    total: usize,
}

fn inhibitor_window<'a>(
    inhibitors: &'a [AppInhibitor],
    query: &SearchQuery,
    expanded: bool,
) -> InhibitorWindow<'a> {
    let mut matched = Vec::new();
    let mut rest = Vec::new();
    for (idx, inhibitor) in inhibitors.iter().enumerate() {
        let is_match = matches_inhibitor(inhibitor, query);
        let entry = InhibitorEntry {
            idx,
            inhibitor,
            matched: is_match,
        };
        if is_match {
            matched.push(entry);
        } else {
            rest.push(entry);
        }
    }
    let match_count = matched.len();
    let total = inhibitors.len();
    matched.extend(rest);
    let limit = if expanded {
        total
    } else {
        VISIBLE_INHIBITOR_LIMIT.max(match_count)
    };
    let omitted = total.saturating_sub(limit);
    matched.truncate(limit);
    InhibitorWindow {
        entries: matched,
        omitted,
        total,
    }
}

pub(super) fn section(state: &SettingsState, look: &KylverLook, query: &SearchQuery) -> Option<El> {
    let idle = &state.shell_config.idle;
    let mut rows = Vec::new();

    let inhibitor_match = !query.is_empty() && inhibitor_matches(state, query);
    if STAY_AWAKE_META.matches(query) || inhibitor_match {
        stay_awake_rows(state, look, query, &mut rows);
    }

    if PIPELINE_META.matches(query) {
        rows.push(Some(idle_progression_row(look, idle)));
    }

    timeout_rows(state, query, &mut rows);
    group_card(look, rows)
}

fn stay_awake_rows(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
    rows: &mut Vec<Option<El>>,
) {
    let pl = &state.power_lock;
    rows.push(Some(switch_row(
        look,
        STAY_AWAKE_META.row_spec(),
        pl.stay_awake,
        |s, on, _| s.power_set_stay_awake(on),
    )));

    if !pl.active_inhibitors.is_empty() {
        rows.push(Some(inhibitors(state, look, query)));
    }
}

fn inhibitor_label(inh: &AppInhibitor) -> String {
    if inh.reason.trim().is_empty() {
        inh.app.clone()
    } else {
        format!("{} · {}", inh.app, inh.reason)
    }
}

fn accent_pill_colors(look: &KylverLook) -> (rune::Color, rune::Color, rune::Color) {
    let c = &look.kit.c;
    let fill = look.kit.alpha(c.bg_accent, 0.14);
    let border = look.kit.alpha(c.bg_accent, 0.40);
    let ink = readable_accent_ink(look, card_surface(look), fill, c.text_accent);
    (fill, border, ink)
}

fn inhibitor_badge(look: &KylverLook, entry: InhibitorEntry<'_>) -> El {
    let (pill_fill, pill_border, pill_ink) = if entry.matched {
        accent_pill_colors(look)
    } else {
        (look.fill.muted, panel_border(look), look.kit.c.text_muted)
    };
    row()
        .key(format!("power-inhibitor-app-{}", entry.idx))
        .px(8.0)
        .py(2.0)
        .items_center()
        .radius(look.round(999.0).min(10.0))
        .fill(pill_fill)
        .border(1.0, pill_border)
        .child(
            text(inhibitor_label(entry.inhibitor))
                .font(small_medium_font(look))
                .color(pill_ink),
        )
}

fn inhibitors(state: &SettingsState, look: &KylverLook, query: &SearchQuery) -> El {
    let pl = &state.power_lock;
    let expanded = state.power_inhibitors_expanded;
    let window = inhibitor_window(&pl.active_inhibitors, query, expanded);
    let count_label = if window.total == 1 {
        "1 active inhibitor".to_owned()
    } else {
        format!("{} active inhibitors", window.total)
    };
    let (fill, border, ink) = accent_pill_colors(look);

    let mut header_controls = row().gap(8.0).items_center().child(
        row()
            .key("power-inhibitor-count-pill")
            .px(8.0)
            .py(2.0)
            .items_center()
            .radius(look.round(999.0).min(10.0))
            .fill(fill)
            .border(1.0, border)
            .child(text(count_label).font(small_medium_font(look)).color(ink)),
    );

    if let Some(toggle_label) = toggle_label(&window, expanded) {
        header_controls = header_controls.child(action_button(
            look,
            "power-inhibitors-toggle".to_owned(),
            toggle_label,
            None,
            false,
            false,
            |s, _| s.toggle_power_inhibitors_expanded(),
        ));
    }

    let mut badges = row()
        .key("power-inhibitor-badges")
        .w_full()
        .flex_wrap()
        .gap(6.0)
        .items_center();
    for entry in window.entries {
        badges = badges.child(inhibitor_badge(look, entry));
    }

    col()
        .key("power-active-inhibitors-group")
        .w_full()
        .child(option_row(
            look,
            RowSpec::new(
                "power-active-inhibitors",
                "Active app inhibitors",
                "Applications currently holding org.freedesktop.ScreenSaver inhibit leases.",
            )
            .indented(),
            header_controls,
        ))
        .child(row().w_full().pl(44.0).pr(18.0).pb(15.0).child(badges))
}

fn toggle_label(window: &InhibitorWindow<'_>, expanded: bool) -> Option<String> {
    if window.omitted > 0 {
        Some(format!("Show {} more", window.omitted))
    } else if expanded && window.total > VISIBLE_INHIBITOR_LIMIT {
        Some("Show fewer".to_owned())
    } else {
        None
    }
}

struct Timeout {
    key: &'static str,
    title: &'static str,
    action: &'static str,
    secs: u64,
    range: Range,
    apply: fn(&mut SettingsState, u64),
}

impl Timeout {
    fn row(self, state: &SettingsState) -> El {
        let desc = if self.secs == 0 {
            format!(
                "{} after inactivity (currently Disabled; 0 = Disabled).",
                self.action
            )
        } else {
            format!(
                "{} after {} of inactivity (0 = Disabled).",
                self.action,
                format_idle_stage_duration(self.secs)
            )
        };
        let parent_key = format!("{}-slider", self.key);
        let collapse_child = (self.key == "power-idle-suspend-secs")
            .then_some("settings-switch-power-idle-suspend-battery-only");
        let slider = keyed_slider_control(
            state,
            &state.look,
            self.key.to_owned(),
            self.title.to_owned(),
            self.secs as f64,
            self.range,
            "s",
            move |s, v, tx| {
                let secs = v.round().max(0.0) as u64;
                (self.apply)(s, secs);
                if secs == 0
                    && let Some(child_key) = collapse_child
                {
                    let _ = focus_parent_if_collapsed(tx, &parent_key, &[child_key]);
                }
            },
        );
        option_row(
            &state.look,
            RowSpec::new(self.key, self.title, &desc),
            slider,
        )
    }
}

fn timeout_rows(state: &SettingsState, query: &SearchQuery, rows: &mut Vec<Option<El>>) {
    let idle = &state.shell_config.idle;
    if DIM_META.matches(query) {
        rows.push(Some(
            Timeout {
                key: "power-idle-dim-secs",
                title: "Dim screen",
                action: "Dim display brightness",
                secs: idle.screensaver_secs,
                range: Range::new(0.0, 3600.0, 15.0),
                apply: SettingsState::set_screensaver_timeout_secs,
            }
            .row(state),
        ));
    }
    if DPMS_META.matches(query) {
        rows.push(Some(
            Timeout {
                key: "power-idle-dpms-secs",
                title: "Display power off (DPMS)",
                action: "Turn displays off via DPMS",
                secs: idle.dpms_secs,
                range: Range::new(0.0, 3600.0, 15.0),
                apply: SettingsState::set_dpms_timeout_secs,
            }
            .row(state),
        ));
    }
    if LOCK_META.matches(query) {
        rows.push(Some(
            Timeout {
                key: "power-idle-lock-secs",
                title: "Lock screen",
                action: "Lock the session automatically",
                secs: idle.lock_secs,
                range: Range::new(0.0, 7200.0, 30.0),
                apply: SettingsState::set_lock_timeout_secs,
            }
            .row(state),
        ));
    }
    let show_suspend_battery = suspend_battery_matches(state, query);
    let show_suspend =
        SUSPEND_META.matches(query) || (show_suspend_battery && idle.suspend_secs == 0);
    if show_suspend || show_suspend_battery {
        suspend_rows(state, show_suspend, show_suspend_battery, rows);
    }
}

fn suspend_rows(
    state: &SettingsState,
    show_suspend: bool,
    show_suspend_battery: bool,
    rows: &mut Vec<Option<El>>,
) {
    let look = &state.look;
    let idle = &state.shell_config.idle;
    if show_suspend {
        rows.push(Some(
            Timeout {
                key: "power-idle-suspend-secs",
                title: "Auto-suspend",
                action: "Suspend the system automatically",
                secs: idle.suspend_secs,
                range: Range::new(0.0, 14_400.0, 60.0),
                apply: SettingsState::set_suspend_timeout_secs,
            }
            .row(state),
        ));
    }
    if show_suspend_battery && idle.suspend_secs > 0 {
        rows.push(Some(switch_row(
            look,
            SUSPEND_BATTERY_ONLY_META.row_spec().indented(),
            idle.suspend_on_battery_only,
            |s, on, _| s.set_suspend_on_battery_only(on),
        )));
    }
}

fn idle_progression_row(look: &KylverLook, idle: &IdleConfig) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let strip = progression_strip(look, idle);
    let mut container = col()
        .key("power-idle-progression-row")
        .w_full()
        .px(18.0)
        .py(12.0)
        .gap(8.0)
        .child(
            text("Idle progression")
                .key("power-idle-progression-label")
                .font(small_medium_font(look))
                .color(c.text_muted),
        )
        .child(strip);

    let warnings = idle_pipeline_ordering_warnings(idle);
    if !warnings.is_empty() {
        let warn_ink = readable_accent_ink(look, card_surface(look), c.warning.bg, c.warning.fg);
        container = container.child(
            row()
                .key("power-idle-order-warning")
                .w_full()
                .px(12.0)
                .py(8.0)
                .gap(8.0)
                .items_center()
                .radius(look.round(8.0))
                .fill(c.warning.bg)
                .border(1.0, c.warning.border)
                .child(look.icon_el(IconName::Warning, 14.0, warn_ink))
                .child(
                    text(warnings.join(" "))
                        .font(row_desc_font(look))
                        .color(warn_ink)
                        .wrap()
                        .grow(1.0)
                        .min_w(0.0),
                ),
        );
    }

    container
}

fn progression_strip(look: &KylverLook, idle: &IdleConfig) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let stages = [
        ("Dim", idle.screensaver_secs),
        ("Display Off", idle.dpms_secs),
        ("Lock", idle.lock_secs),
        ("Suspend", idle.suspend_secs),
    ];

    let active_fill = kit.alpha(c.bg_accent, 0.16);
    let active_border = kit.alpha(c.bg_accent, 0.45);
    let active_ink = readable_accent_ink(look, card_surface(look), active_fill, c.text_accent);

    let stage_pill = |idx: usize, stage_label: &str, secs: u64| {
        let enabled = secs > 0;
        let pill_text = if enabled {
            format!("{stage_label} {}", format_idle_stage_duration(secs))
        } else {
            format!("{stage_label} Off")
        };
        let mut pill = row()
            .key(format!("power-idle-stage-{idx}"))
            .px(8.0)
            .py(3.0)
            .items_center()
            .radius(look.round(999.0).min(10.0))
            .fill(if enabled {
                active_fill
            } else {
                look.fill.muted
            })
            .border(
                1.0,
                if enabled {
                    active_border
                } else {
                    control_border(look)
                },
            )
            .child(
                text(pill_text)
                    .font(small_medium_font(look))
                    .color(if enabled { active_ink } else { c.text_muted }),
            );
        if !enabled {
            pill = pill.layer_opacity(DISABLED_OPACITY);
        }
        pill
    };
    let mut strip = row()
        .key("power-idle-progression-strip")
        .gap(6.0)
        .items_center();

    for (idx, (stage_label, secs)) in stages.iter().enumerate() {
        if idx > 0 {
            strip = strip.child(
                text("\u{2192}")
                    .key(format!("power-idle-stage-arrow-{idx}"))
                    .font(small_medium_font(look))
                    .color(c.text_muted),
            );
        }
        strip = strip.child(stage_pill(idx, stage_label, *secs));
    }
    strip
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kylver_protocol::shm_ring::PanelGlassSpec;
    use kylver_services::AppInhibitor;
    use kylver_shell_core::CpuPanelRuntime;

    use super::*;
    use crate::host::{InMemorySettingsHost, KylverSettingsHost};
    use crate::state::SettingsPage;
    use crate::{APP_ID, SETTINGS_HEIGHT, SETTINGS_WIDTH};

    fn sample_inhibitors(count: usize) -> Vec<AppInhibitor> {
        let presets = [
            ("Firefox", "Playing video"),
            ("Steam", "Running game"),
            ("Zoom", "Video meeting"),
            ("Discord", "Screen sharing"),
            ("OBS Studio", "Recording capture"),
            ("mpv", "Playing video"),
        ];
        presets
            .into_iter()
            .take(count)
            .map(|(app, reason)| AppInhibitor {
                app: app.to_owned(),
                reason: reason.to_owned(),
            })
            .collect()
    }

    fn live_elements(rt: &CpuPanelRuntime<SettingsState>) -> Vec<rune::ElementInfo> {
        rt.runtime()
            .elements()
            .into_iter()
            .filter(|el| !el.exiting)
            .collect()
    }

    fn texts_in_key(els: &[rune::ElementInfo], key: &str) -> Vec<String> {
        let Some(container) = els.iter().find(|el| el.key.as_deref() == Some(key)) else {
            return Vec::new();
        };
        let [x, y, w, h] = container.rect;
        let mut inside: Vec<_> = els
            .iter()
            .filter(|el| el.text.is_some())
            .filter(|el| {
                let [lx, ly, lw, lh] = el.rect;
                let cx = lx + lw * 0.5;
                let cy = ly + lh * 0.5;
                cx >= x && cx <= x + w && cy >= y && cy <= y + h
            })
            .collect();
        inside.sort_by(|a, b| {
            a.rect[1]
                .total_cmp(&b.rect[1])
                .then_with(|| a.rect[0].total_cmp(&b.rect[0]))
        });
        inside
            .into_iter()
            .filter_map(|el| el.text.clone())
            .collect()
    }

    #[test]
    fn inhibitor_window_prioritizes_matches_and_expands_full_list() {
        let five = sample_inhibitors(5);

        let collapsed = inhibitor_window(&five, &SearchQuery::parse(""), false);
        assert_eq!(collapsed.total, 5);
        assert_eq!(collapsed.omitted, 1);
        assert_eq!(collapsed.entries.len(), 4);
        assert_eq!(
            toggle_label(&collapsed, false).as_deref(),
            Some("Show 1 more")
        );
        assert!(collapsed.entries.iter().all(|e| !e.matched));
        assert_eq!(collapsed.entries[0].inhibitor.app, "Firefox");

        let by_name = inhibitor_window(&five, &SearchQuery::parse("obs"), false);
        assert_eq!(by_name.total, 5);
        assert_eq!(by_name.omitted, 1);
        assert_eq!(by_name.entries.len(), 4);
        assert_eq!(by_name.entries[0].idx, 4);
        assert_eq!(by_name.entries[0].inhibitor.app, "OBS Studio");
        assert!(by_name.entries[0].matched);

        let by_reason = inhibitor_window(&five, &SearchQuery::parse("recording capture"), false);
        assert_eq!(by_reason.entries[0].idx, 4);
        assert_eq!(by_reason.entries[0].inhibitor.reason, "Recording capture");
        assert!(by_reason.entries[0].matched);

        let expanded = inhibitor_window(&five, &SearchQuery::parse(""), true);
        assert_eq!(expanded.total, 5);
        assert_eq!(expanded.omitted, 0);
        assert_eq!(expanded.entries.len(), 5);
        assert_eq!(expanded.entries[4].inhibitor.app, "OBS Studio");
        assert_eq!(toggle_label(&expanded, true).as_deref(), Some("Show fewer"));

        let six = sample_inhibitors(6);
        let all_six_match = inhibitor_window(&six, &SearchQuery::parse("i"), false);
        assert_eq!(all_six_match.entries.len(), 6);
        assert_eq!(all_six_match.omitted, 0);
        assert_eq!(toggle_label(&all_six_match, false), None);

        let four = sample_inhibitors(4);
        let small = inhibitor_window(&four, &SearchQuery::parse(""), true);
        assert_eq!(small.entries.len(), 4);
        assert_eq!(small.omitted, 0);
        assert_eq!(toggle_label(&small, true), None);
    }

    fn power_lock_page_view(state: &SettingsState, _cx: &mut rune::Cx<SettingsState>) -> rune::El {
        let mut menu_layer = Vec::new();
        let content = crate::pages::power_lock::build(state, &mut menu_layer);
        rune::col()
            .w_full()
            .h_full()
            .children(content)
            .children(menu_layer)
    }

    #[test]
    fn fifth_inhibitor_is_visible_on_search_and_via_expand_toggle() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::PowerLock);
        state.power_lock.active_inhibitors = sample_inhibitors(5);

        let mut rt = CpuPanelRuntime::new(
            APP_ID,
            state,
            power_lock_page_view,
            (SETTINGS_WIDTH, SETTINGS_HEIGHT),
            1.0,
        )
        .expect("create CpuPanelRuntime for inhibitor test");

        let commit = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("step initial frame")
            .expect("initial frame commit");
        rt.on_frame_done(commit.slot_idx, commit.frame_seq);

        let els = live_elements(&rt);
        let badge_texts = texts_in_key(&els, "power-inhibitor-badges");
        assert_eq!(
            badge_texts.len(),
            4,
            "collapsed view must show 4 inhibitors: {badge_texts:?}"
        );
        assert!(badge_texts.iter().all(|t| !t.contains("OBS Studio")));
        assert!(
            els.iter()
                .any(|el| el.key.as_deref() == Some("power-inhibitors-toggle"))
        );

        let _ = rt.update_state(|s, _| {
            s.search_query.replace_text("recording capture".to_owned());
            true
        });
        let search_commit = rt
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("step search frame")
            .expect("search frame commit");
        rt.on_frame_done(search_commit.slot_idx, search_commit.frame_seq);

        let search_els = live_elements(&rt);
        let search_badges = texts_in_key(&search_els, "power-inhibitor-badges");
        assert_eq!(
            search_badges.first().map(String::as_str),
            Some("OBS Studio · Recording capture"),
            "matching 5th inhibitor must render first: {search_badges:?}"
        );

        let _ = rt.update_state(|s, _| {
            s.search_query.replace_text(String::new());
            s.toggle_power_inhibitors_expanded();
            true
        });
        let expanded_commit = rt
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("step expanded frame")
            .expect("expanded frame commit");
        rt.on_frame_done(expanded_commit.slot_idx, expanded_commit.frame_seq);

        let expanded_els = live_elements(&rt);
        let expanded_badges = texts_in_key(&expanded_els, "power-inhibitor-badges");
        assert_eq!(
            expanded_badges.len(),
            5,
            "expanded view must show all 5 inhibitors: {expanded_badges:?}"
        );
        assert!(
            expanded_badges
                .iter()
                .any(|t| t == "OBS Studio · Recording capture")
        );
    }
}
