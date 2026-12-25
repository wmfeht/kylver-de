// SPDX-License-Identifier: MIT

use std::borrow::Cow;

use kylver_kit::{IconName, KylverLook};
use rune::{Cursor, El, Tx, col, row, text};

use crate::controls::{
    BadgeTone, badge_pill, group_card, row_desc_font, row_title_font, section_heading,
};
use crate::pages;
use crate::search::SearchQuery;
use crate::state::{NAV_GROUPS, NavSection, SettingsPage, SettingsState};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParentDependency {
    pub label: &'static str,
    pub satisfied: bool,
    pub state_label: Cow<'static, str>,
    pub reason: Cow<'static, str>,
    pub scroll_key: String,
    pub focus_key: String,
}

pub struct HitSpec {
    pub id: String,
    pub page: SettingsPage,
    pub destination: Cow<'static, str>,
    pub title: String,
    pub current_value: String,
    pub scroll_key: String,
    pub focus_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchResult {
    pub id: String,
    pub page: SettingsPage,
    pub destination: Cow<'static, str>,
    pub title: String,
    pub current_value: String,
    pub scroll_key: String,
    pub focus_key: String,
    pub connector: Option<String>,
    pub extension_id: Option<String>,
    pub layout_id: Option<String>,
    pub parent: Option<ParentDependency>,
    pub unavailable: Option<Cow<'static, str>>,
}

impl SearchResult {
    #[must_use]
    pub fn from_spec(spec: HitSpec) -> Self {
        Self {
            id: spec.id,
            page: spec.page,
            destination: spec.destination,
            title: spec.title,
            current_value: spec.current_value,
            scroll_key: spec.scroll_key,
            focus_key: spec.focus_key,
            connector: None,
            extension_id: None,
            layout_id: None,
            parent: None,
            unavailable: None,
        }
    }

    #[must_use]
    pub fn with_parent(mut self, parent: ParentDependency) -> Self {
        if !parent.satisfied {
            self.focus_key.clone_from(&parent.focus_key);
        }
        self.parent = Some(parent);
        self
    }

    #[must_use]
    pub fn with_unavailable(mut self, guidance: impl Into<Cow<'static, str>>) -> Self {
        self.unavailable = Some(guidance.into());
        self
    }

    #[must_use]
    pub fn with_connector(mut self, connector: impl Into<String>) -> Self {
        self.connector = Some(connector.into());
        self
    }

    #[must_use]
    pub fn with_extension(mut self, ext_id: impl Into<String>) -> Self {
        self.extension_id = Some(ext_id.into());
        self
    }

    #[must_use]
    pub fn with_layout(mut self, layout_id: impl Into<String>) -> Self {
        self.layout_id = Some(layout_id.into());
        self
    }

    fn make_target(&self, scroll_key: &str, focus_key: &str) -> SearchResultTarget {
        SearchResultTarget {
            id: self.id.clone(),
            page: self.page,
            scroll_key: scroll_key.to_owned(),
            focus_key: focus_key.to_owned(),
            connector: self.connector.clone(),
            extension_id: self.extension_id.clone(),
            layout_id: self.layout_id.clone(),
        }
    }

    #[must_use]
    pub fn parent_target(&self) -> Option<SearchResultTarget> {
        let parent = self.parent.as_ref()?;
        Some(self.make_target(&parent.scroll_key, &parent.focus_key))
    }

    #[must_use]
    pub fn target(&self) -> SearchResultTarget {
        self.make_target(&self.scroll_key, &self.focus_key)
    }

    fn blocked_parent(&self) -> Option<&ParentDependency> {
        self.parent.as_ref().filter(|p| !p.satisfied)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchResultTarget {
    pub id: String,
    pub page: SettingsPage,
    pub scroll_key: String,
    pub focus_key: String,
    pub connector: Option<String>,
    pub extension_id: Option<String>,
    pub layout_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchReturnState {
    pub page: SettingsPage,
    pub query: String,
    pub focus_key: Option<String>,
}

#[must_use]
pub fn on_off(enabled: bool) -> &'static str {
    if enabled { "On" } else { "Off" }
}

#[must_use]
pub fn stepper_focus_key(key: &str, value: f64, max: f64) -> String {
    let suffix = if value >= max - 1e-9 { "dec" } else { "inc" };
    format!("{key}-{suffix}")
}

#[must_use]
pub fn collect_search_results(state: &SettingsState, query: &SearchQuery) -> Vec<SearchResult> {
    if query.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for page in SettingsPage::ALL {
        let hits = page_search_hits(state, page, query);
        if !hits.is_empty() {
            out.extend(hits);
        } else if state.page_matches_search(page) {
            out.push(fallback_page_result(page));
        }
    }
    out
}

fn page_search_hits(
    state: &SettingsState,
    page: SettingsPage,
    query: &SearchQuery,
) -> Vec<SearchResult> {
    match page {
        SettingsPage::Appearance => pages::appearance::search_hits(state, query),
        SettingsPage::AppSync => pages::app_sync::search_hits(state, query),
        SettingsPage::Bar => pages::bar::search_hits(state, query),
        SettingsPage::Launcher => pages::launcher::search_hits(state, query),
        SettingsPage::Notifications => pages::notifications::search_hits(state, query),
        SettingsPage::Windows => pages::windows::search_hits(state, query),
        SettingsPage::Extensions => pages::extensions::search_hits(state, query),
        SettingsPage::Displays => pages::displays::search_hits(state, query),
        SettingsPage::Input => pages::input::search_hits(state, query),
        SettingsPage::Audio => pages::audio::search_hits(state, query),
        SettingsPage::Bluetooth => pages::bluetooth::search_hits(state, query),
        SettingsPage::PowerLock => pages::power_lock::search_hits(state, query),
        SettingsPage::Keybinds
        | SettingsPage::Network
        | SettingsPage::Startup
        | SettingsPage::System
        | SettingsPage::About => Vec::new(),
    }
}

fn fallback_page_result(page: SettingsPage) -> SearchResult {
    SearchResult::from_spec(HitSpec {
        id: format!("page-{}", page.key()),
        page,
        destination: Cow::Borrowed(page.title()),
        title: page.title().to_owned(),
        current_value: "Open section".to_owned(),
        scroll_key: format!("settings-page-body-{}", page.key()),
        focus_key: format!("settings-nav-{}", page.key()),
    })
}

#[must_use]
pub fn first_result_target(
    state: &SettingsState,
    query: &SearchQuery,
) -> Option<SearchResultTarget> {
    collect_search_results(state, query)
        .into_iter()
        .next()
        .map(|item| item.target())
}

#[must_use]
pub fn results_panel(state: &SettingsState, look: &KylverLook, query: &SearchQuery) -> Option<El> {
    results_panel_with_page_match(state, look, query).0
}

pub(crate) fn results_panel_with_page_match(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> (Option<El>, bool) {
    if query.is_empty() {
        return (None, false);
    }
    let results = collect_search_results(state, query);
    if results.is_empty() {
        return (None, false);
    }
    let matched_current_page = results.iter().any(|r| r.page == state.page);
    let mut inner = col()
        .key(format!(
            "settings-search-query-{}",
            query.tokens().join("\u{1f}")
        ))
        .w_full()
        .min_w(0.0);
    let mut first = true;
    for group in NAV_GROUPS {
        let grouped: Vec<&SearchResult> = results
            .iter()
            .filter(|r| r.page.section() == group.section)
            .collect();
        if grouped.is_empty() {
            continue;
        }
        inner = inner.child(section_heading(
            look,
            &task_group_heading(group.section, grouped.len()),
            first,
        ));
        first = false;
        let rows: Vec<Option<El>> = grouped
            .into_iter()
            .map(|item| Some(result_row(look, item, state.page == item.page)))
            .collect();
        if let Some(card) = group_card(look, rows) {
            inner = inner.child(card);
        }
    }
    let panel = col()
        .key("settings-search-results")
        .w_full()
        .min_w(0.0)
        .pb(20.0)
        .child(inner);
    (Some(panel), matched_current_page)
}

fn task_group_heading(section: NavSection, count: usize) -> String {
    let noun = if count == 1 { "MATCH" } else { "MATCHES" };
    format!("{} \u{00B7} {count} {noun}", section.title())
}

fn value_badge_tone(item: &SearchResult) -> BadgeTone {
    if item.unavailable.is_some() || item.blocked_parent().is_some() {
        BadgeTone::Warning
    } else {
        BadgeTone::Muted
    }
}

fn result_meta_pills(look: &KylverLook, item: &SearchResult, on_current_page: bool) -> El {
    let dest_tone = if on_current_page {
        BadgeTone::Accent
    } else {
        BadgeTone::Muted
    };
    row()
        .gap(6.0)
        .flex_wrap()
        .items_center()
        .child(badge_pill(
            look,
            item.destination.clone().into_owned(),
            dest_tone,
        ))
        .child(badge_pill(
            look,
            item.current_value.clone(),
            value_badge_tone(item),
        ))
}

fn result_body(look: &KylverLook, item: &SearchResult, on_current_page: bool) -> El {
    let c = &look.kit.c;
    let mut body = col().grow(1.0).shrink().min_w(180.0).gap(4.0).child(
        row()
            .w_full()
            .min_w(0.0)
            .gap(8.0)
            .flex_wrap()
            .items_center()
            .child(
                text(item.title.clone())
                    .font(row_title_font(look))
                    .color(c.text_base)
                    .shrink()
                    .min_w(0.0)
                    .truncate(),
            )
            .child(result_meta_pills(look, item, on_current_page)),
    );
    if let Some(parent) = item.blocked_parent() {
        body = body.child(
            text(format!(
                "Requires {} ({}) \u{2014} {}",
                parent.label, parent.state_label, parent.reason
            ))
            .font(row_desc_font(look))
            .color(c.text_muted)
            .wrap(),
        );
    }
    if let Some(guidance) = &item.unavailable {
        body = body.child(
            text(guidance.clone().into_owned())
                .font(row_desc_font(look))
                .color(c.warning.fg)
                .wrap(),
        );
    }
    body
}

fn result_trailing(look: &KylverLook, item: &SearchResult) -> El {
    let mut trailing = row().gap(8.0).items_center().shrink();
    if let Some(parent) = item.blocked_parent()
        && let Some(parent_target) = item.parent_target()
    {
        trailing = trailing.child(parent_jump_chip(
            look,
            &item.id,
            parent.label,
            parent_target,
        ));
    }
    trailing.child(look.icon_el(IconName::ChevronRight, 14.0, look.kit.c.icon_muted))
}

fn result_row(look: &KylverLook, item: &SearchResult, on_current_page: bool) -> El {
    let c = &look.kit.c;
    let target = item.target();
    let label = format!(
        "{}, {}, {}",
        item.title, item.destination, item.current_value
    );
    row()
        .key(format!("settings-search-result-{}", item.id))
        .role("button")
        .label(label)
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(12.0)
        .gap(12.0)
        .items_center()
        .hover(c.hover)
        .press(c.pressed)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(move |s: &mut SettingsState, tx: &mut Tx| {
            s.open_search_result(target.clone(), tx);
        })
        .child(result_body(look, item, on_current_page))
        .child(result_trailing(look, item))
}

fn parent_jump_chip(
    look: &KylverLook,
    item_id: &str,
    parent_label: &'static str,
    target: SearchResultTarget,
) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    row()
        .key(format!("settings-search-parent-{item_id}"))
        .role("button")
        .label(format!("Go to {parent_label}"))
        .px(8.0)
        .py(4.0)
        .radius(look.round(6.0))
        .fill(kit.alpha(c.bg_accent, 0.12))
        .border(1.0, kit.alpha(c.bg_accent, 0.35))
        .hover(kit.alpha(c.bg_accent, 0.22))
        .press(c.pressed)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .press_on_return()
        .on_press(move |s: &mut SettingsState, tx: &mut Tx| {
            s.open_search_result(target.clone(), tx);
        })
        .child(
            text(format!("Go to {parent_label}"))
                .font(row_desc_font(look))
                .color(c.text_accent)
                .a11y_hidden(),
        )
}
