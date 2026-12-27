// SPDX-License-Identifier: MIT

use kylver_kit::KylverLook;
use kylver_services::AppInhibitor;
use rune::{Color, El, col, row, text};

use crate::controls::{
    RowSpec, action_button, card_surface, option_row, panel_border, readable_accent_ink,
    readable_body_ink, small_medium_font,
};
use crate::search::SearchQuery;
use crate::state::SettingsState;

const VISIBLE_INHIBITOR_LIMIT: usize = 4;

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

fn inhibitor_label(inh: &AppInhibitor) -> String {
    if inh.reason.trim().is_empty() {
        inh.app.clone()
    } else {
        format!("{} \u{00B7} {}", inh.app, inh.reason)
    }
}

fn accent_pill_colors(look: &KylverLook) -> (Color, Color, Color) {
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
        (
            look.fill.muted,
            panel_border(look),
            readable_body_ink(
                look,
                card_surface(look),
                look.fill.muted,
                look.kit.c.text_muted,
            ),
        )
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

fn toggle_label(window: &InhibitorWindow<'_>, expanded: bool) -> Option<String> {
    if window.omitted > 0 {
        Some(format!("Show {} more", window.omitted))
    } else if expanded && window.total > VISIBLE_INHIBITOR_LIMIT {
        Some("Show fewer".to_owned())
    } else {
        None
    }
}

pub(super) fn section_row(state: &SettingsState, look: &KylverLook, query: &SearchQuery) -> El {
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

    if let Some(label) = toggle_label(&window, expanded) {
        header_controls = header_controls.child(action_button(
            look,
            "power-inhibitors-toggle".to_owned(),
            label,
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
            ),
            header_controls,
        ))
        .child(row().w_full().pl(18.0).pr(18.0).pb(14.0).child(badges))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kylver_protocol::shm_ring::PanelGlassSpec;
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

    fn power_lock_page_view(state: &SettingsState, _cx: &mut rune::Cx<SettingsState>) -> El {
        let mut menu_layer = Vec::new();
        let content = crate::pages::power_lock::build(state, &mut menu_layer);
        col()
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
            Some("OBS Studio \u{00B7} Recording capture"),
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
                .any(|t| t == "OBS Studio \u{00B7} Recording capture")
        );
    }
}
