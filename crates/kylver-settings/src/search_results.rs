// SPDX-License-Identifier: MIT

use std::borrow::Cow;

use crate::pages;
use crate::search::SearchQuery;
use crate::state::{SettingsPage, SettingsState};

mod view;

pub use view::results_panel;
pub(crate) use view::{results_footer, results_panel_for};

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
    pub reveal_key: Option<String>,
    pub connector: Option<String>,
    pub extension_id: Option<String>,
    pub layout_id: Option<String>,
    pub parent: Option<ParentDependency>,
    pub unavailable: Option<Cow<'static, str>>,
    pub is_fallback: bool,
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
            reveal_key: None,
            connector: None,
            extension_id: None,
            layout_id: None,
            parent: None,
            unavailable: None,
            is_fallback: false,
        }
    }

    #[must_use]
    pub fn with_parent(mut self, parent: ParentDependency) -> Self {
        if !parent.satisfied {
            if self.reveal_key.is_none() {
                self.reveal_key = Some(self.scroll_key.clone());
            }
            self.scroll_key.clone_from(&parent.scroll_key);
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
            reveal_key: self.reveal_key.clone(),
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
    pub reveal_key: Option<String>,
    pub connector: Option<String>,
    pub extension_id: Option<String>,
    pub layout_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SearchReturnState {
    pub page: SettingsPage,
    pub query: String,
    pub selected_index: usize,
    pub focus_key: Option<String>,
    pub scroll_offset: f32,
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
    let mut direct = Vec::new();
    let mut fallback = Vec::new();
    for page in SettingsPage::ALL {
        let hits = page_search_hits(state, page, query);
        if !hits.is_empty() {
            direct.extend(hits);
        } else if state.page_matches_search(page) {
            fallback.push(fallback_page_result(page));
        }
    }
    direct.extend(fallback);
    direct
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
        SettingsPage::WindowStyles => pages::window_styles::search_hits(state, query),
        SettingsPage::Windows => pages::windows::search_hits(state, query),
        SettingsPage::Extensions => pages::extensions::search_hits(state, query),
        SettingsPage::Displays => pages::displays::search_hits(state, query),
        SettingsPage::Input => pages::input::search_hits(state, query),
        SettingsPage::Audio => pages::audio::search_hits(state, query),
        SettingsPage::Bluetooth => pages::bluetooth::search_hits(state, query),
        SettingsPage::PowerLock => pages::power_lock::search_hits(state, query),
        SettingsPage::Updates => pages::updates::search_hits(state, query),
        SettingsPage::System => pages::system::search_hits(state, query),
        SettingsPage::Keybinds | SettingsPage::Network | SettingsPage::Startup => Vec::new(),
    }
}

fn fallback_page_result(page: SettingsPage) -> SearchResult {
    let mut item = SearchResult::from_spec(HitSpec {
        id: format!("page-{}", page.key()),
        page,
        destination: Cow::Borrowed(page.section().display_name()),
        title: page.title().to_owned(),
        current_value: String::new(),
        scroll_key: format!("settings-page-body-{}", page.key()),
        focus_key: format!("settings-nav-{}", page.key()),
    });
    item.is_fallback = true;
    item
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
pub fn selected_result_target(
    state: &SettingsState,
    query: &SearchQuery,
) -> Option<SearchResultTarget> {
    let results = collect_search_results(state, query);
    let idx = state.active_search_index(results.len())?;
    results.into_iter().nth(idx).map(|item| item.target())
}
