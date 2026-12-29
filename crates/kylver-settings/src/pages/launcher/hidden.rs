// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use rune::{Color, El, col, row, text};

use crate::controls::{
    ActionButton, BadgeTone, badge_pill, card_surface, group_card, mono_font, readable_accent_ink,
    readable_body_ink, row_desc_font, row_title_font, section_heading_font,
};
use crate::search::{SearchMeta, SearchQuery};
use crate::state::{HiddenLauncherItemSummary, SettingsState};

pub(super) const HIDDEN_ITEMS_META: SearchMeta = SearchMeta::new(
    "launcher-hidden-items",
    "Hidden items",
    "Restore hidden desktop applications to the launcher and search results.",
    "hidden items apps desktop restore unhide show launcher search shell.toml",
);

pub(super) fn hidden_item_matches(item: &HiddenLauncherItemSummary, query: &SearchQuery) -> bool {
    let status = if item.available { "" } else { "uninstalled" };
    query.matches_fields(&[&item.desktop_id, &item.label, status])
}

pub(super) fn hidden_items_heading(state: &SettingsState, look: &KylverLook, first: bool) -> El {
    let c = &look.kit.c;
    let mut header = row()
        .key("launcher-hidden-header")
        .w_full()
        .min_w(0.0)
        .px(4.0)
        .pt(if first { 0.0 } else { 24.0 })
        .pb(10.0)
        .flex_wrap()
        .gaps(8.0, look.space.md)
        .items_center()
        .justify_between()
        .child(
            row()
                .gap(look.space.md)
                .items_center()
                .child(
                    text("HIDDEN ITEMS")
                        .font(section_heading_font(look))
                        .color(c.text_muted),
                )
                .child(
                    text("shell.toml")
                        .font(row_desc_font(look))
                        .color(c.text_muted),
                ),
        );

    if !state.launcher_ui.hidden_items.is_empty() {
        header = header.child(
            ActionButton::new("launcher-restore-all-hidden".to_owned(), "Restore all")
                .a11y_label("Restore all hidden items")
                .icon(IconName::RotateCcw)
                .build(look, |s, tx| {
                    s.restore_all_hidden_launcher_items(Some(tx));
                }),
        );
    }

    header
}

pub(super) fn hidden_items_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let static_match = HIDDEN_ITEMS_META.matches(query);
    let matching: Vec<&HiddenLauncherItemSummary> = state
        .launcher_ui
        .hidden_items
        .iter()
        .filter(|item| static_match || hidden_item_matches(item, query))
        .collect();

    if !static_match && matching.is_empty() {
        return None;
    }

    if state.launcher_ui.hidden_items.is_empty() {
        return group_card(look, vec![Some(hidden_empty_row(look))]);
    }

    let rows = matching
        .into_iter()
        .map(|item| Some(hidden_item_row(look, item)))
        .collect();
    group_card(look, rows)
}

fn hidden_empty_row(look: &KylverLook) -> El {
    let c = &look.kit.c;
    let surface = card_surface(look);
    let icon_ink = readable_accent_ink(look, surface, Color::TRANSPARENT, c.text_muted);
    let title_ink = readable_body_ink(look, surface, Color::TRANSPARENT, c.text_strong);
    let desc_ink = readable_body_ink(look, surface, Color::TRANSPARENT, c.text_muted);

    row()
        .key("launcher-hidden-empty")
        .role("status")
        .label("No hidden items")
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(14.0)
        .gap(12.0)
        .items_center()
        .radius(look.round(8.0))
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .child(look.icon_el(IconName::EyeOff, 16.0, icon_ink))
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text("No hidden items")
                        .font(row_title_font(look))
                        .color(title_ink),
                )
                .child(
                    text("Right-click an app in the launcher or press Ctrl+Shift+H to hide it.")
                        .font(row_desc_font(look))
                        .color(desc_ink)
                        .wrap(),
                ),
        )
}

fn hidden_item_row(look: &KylverLook, item: &HiddenLauncherItemSummary) -> El {
    let c = &look.kit.c;
    let surface = card_surface(look);
    let title_ink = readable_body_ink(look, surface, Color::TRANSPARENT, c.text_strong);
    let desc_ink = readable_body_ink(look, surface, Color::TRANSPARENT, c.text_muted);
    let icon_ink = readable_accent_ink(look, surface, Color::TRANSPARENT, c.text_muted);
    let id_for_restore = item.desktop_id.clone();

    let mut title_line = row()
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .items_center()
        .flex_wrap()
        .child(
            text(item.label.clone())
                .font(if item.available {
                    row_title_font(look)
                } else {
                    mono_font(look)
                })
                .color(title_ink)
                .wrap(),
        );
    if !item.available {
        title_line = title_line.child(badge_pill(look, "Uninstalled", BadgeTone::Muted));
    }

    let mut copy = col()
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(2.0)
        .child(title_line);
    if item.available {
        copy = copy.child(
            text(item.desktop_id.clone())
                .font(mono_font(look))
                .color(desc_ink)
                .wrap(),
        );
    }

    row()
        .key(format!("settings-row-launcher-hidden-{}", item.desktop_id))
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(12.0)
        .flex_wrap()
        .gaps(10.0, look.space.lg)
        .items_center()
        .child(
            row()
                .grow(1.0)
                .shrink()
                .min_w(200.0)
                .gap(12.0)
                .items_center()
                .child(look.icon_el(IconName::EyeOff, 16.0, icon_ink))
                .child(copy),
        )
        .child(
            ActionButton::new(format!("launcher-restore-{}", item.desktop_id), "Restore")
                .a11y_label(format!("Restore {}", item.label))
                .icon(IconName::RotateCcw)
                .build(look, move |s, tx| {
                    s.restore_hidden_launcher_item(&id_for_restore, Some(tx));
                }),
        )
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;

    use kylver_protocol::shm_ring::PanelGlassSpec;
    use kylver_services::{AppBadge, DesktopApp, ShellConfig};
    use kylver_shell_core::CpuPanelRuntime;
    use rune::rune_a11y::Role;

    use crate::host::{InMemorySettingsHost, KylverSettingsHost};
    use crate::state::{SettingsPage, SettingsState};
    use crate::{APP_ID, SETTINGS_HEIGHT, SETTINGS_WIDTH, view};

    fn sample_app(desktop_id: &str, name: &str) -> DesktopApp {
        DesktopApp {
            id: format!("apps.{desktop_id}"),
            desktop_id: desktop_id.to_owned(),
            name: name.to_owned(),
            generic_name: String::new(),
            comment: String::new(),
            exec: desktop_id.to_owned(),
            raw_exec: desktop_id.to_owned(),
            icon_name: desktop_id.to_owned(),
            icon_path: None,
            keywords: Vec::new(),
            categories: Vec::new(),
            terminal: false,
            prefers_non_default_gpu: false,
            startup_wm_class: None,
            badge: AppBadge::None,
            desktop_file: PathBuf::from(format!("/usr/share/applications/{desktop_id}.desktop")),
        }
    }

    fn launcher_runtime(host: Arc<InMemorySettingsHost>) -> CpuPanelRuntime<SettingsState> {
        let state = SettingsState::new(host, SettingsPage::Launcher);
        let mut rt =
            CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
                .expect("create runtime");
        let commit = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("step frame")
            .expect("frame commit");
        rt.on_frame_done(commit.slot_idx, commit.frame_seq);
        rt
    }

    #[test]
    fn empty_state_hides_restore_all_and_search_finds_section() {
        let host = Arc::new(InMemorySettingsHost::new());
        let rt = launcher_runtime(host);
        let layout = rt.runtime();
        assert!(layout.find("launcher-hidden-empty").is_some());
        assert!(layout.find("launcher-restore-all-hidden").is_none());
        let a11y = layout.accessibility_tree();
        let empty_node = a11y
            .nodes
            .iter()
            .find(|(_, node)| node.author_id() == Some("launcher-hidden-empty"))
            .map(|(_, node)| node)
            .expect("empty hidden items a11y node");
        assert!(empty_node.supports_action(rune::rune_a11y::Action::Focus));

        let query = crate::search::SearchQuery::parse("hidden");
        let hits = crate::pages::launcher::search_hits(&layout.state, &query);
        assert!(hits.iter().any(|h| h.id == "launcher-hidden-items"));
    }

    #[test]
    fn renders_installed_and_uninstalled_items_with_a11y_labels_and_restores() {
        let host = Arc::new(InMemorySettingsHost::new());
        host.set_installed_apps(vec![sample_app("foot", "Foot Terminal")]);
        let mut cfg = ShellConfig::default();
        cfg.launcher.hidden_apps = vec!["foot".to_owned(), "gone.app".to_owned()];
        host.save_shell_config(&cfg).expect("seed hidden apps");

        let mut rt = launcher_runtime(Arc::clone(&host));
        assert_eq!(rt.runtime().state.launcher_ui.hidden_items.len(), 2);
        assert_eq!(
            rt.runtime().state.launcher_ui.hidden_items[0].label,
            "Foot Terminal"
        );
        assert!(rt.runtime().state.launcher_ui.hidden_items[0].available);
        assert_eq!(
            rt.runtime().state.launcher_ui.hidden_items[1].label,
            "gone.app"
        );
        assert!(!rt.runtime().state.launcher_ui.hidden_items[1].available);

        let a11y = rt.runtime().accessibility_tree();
        let node_label = |key: &str| {
            a11y.nodes
                .iter()
                .find(|(_, node)| node.author_id() == Some(key))
                .map(|(_, node)| (node.role(), node.label().map(str::to_owned)))
        };
        assert_eq!(
            node_label("launcher-restore-foot"),
            Some((Role::Button, Some("Restore Foot Terminal".to_owned())))
        );
        assert_eq!(
            node_label("launcher-restore-gone.app"),
            Some((Role::Button, Some("Restore gone.app".to_owned())))
        );
        assert_eq!(
            node_label("launcher-restore-all-hidden"),
            Some((Role::Button, Some("Restore all hidden items".to_owned())))
        );

        rt.update_state(|s, _| {
            s.restore_hidden_launcher_item("foot", None);
            true
        });
        assert_eq!(
            host.shell_config().launcher.hidden_apps,
            vec!["gone.app".to_owned()]
        );
        assert_eq!(rt.runtime().state.launcher_ui.hidden_items.len(), 1);

        rt.update_state(|s, _| {
            s.restore_all_hidden_launcher_items(None);
            true
        });
        assert!(host.shell_config().launcher.hidden_apps.is_empty());
        assert!(rt.runtime().state.launcher_ui.hidden_items.is_empty());
    }
}
