// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};

pub const MAX_SEARCH_ROWS: usize = 64;
pub const MAX_SEARCH_TEXT_BYTES: usize = 1024;
pub const MAX_SEARCH_SPANS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchMatchSpan {
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FzfMatchOutput {
    pub score: i32,
    pub ranges: Vec<SearchMatchSpan>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum SearchActionOutput {
    LaunchApp {
        app_id: String,
        exec: String,
        #[serde(default)]
        terminal: bool,
    },
    FocusWindow {
        window_id: u64,
    },
    OpenFile {
        path: String,
    },
    SwitchTheme {
        preset: String,
    },
    OpenModal {
        modal_id: String,
    },
    OpenSettings {
        #[serde(default)]
        page: Option<String>,
    },
    PowerAction {
        action: String,
    },
    Submenu {
        target: String,
    },
    BuiltInRoute {
        route: String,
    },
    CopyText {
        value: String,
        feedback: String,
    },
    RunCommand {
        command: String,
        #[serde(default)]
        terminal: bool,
    },
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchMenuItemInput {
    pub id: String,
    pub parent: String,
    pub kind: String,
    pub badge: String,
    pub icon: String,
    pub app_icon: String,
    pub icon_path: Option<String>,
    pub app_id: String,
    pub label: String,
    pub original_label: String,
    pub icon_override: Option<String>,
    pub color_override: Option<String>,
    pub title: String,
    pub target: String,
    pub path: String,
    pub parent_path: String,
    pub description: String,
    pub child_count: usize,
    pub aliases: Vec<String>,
    pub search_terms: Vec<String>,
    pub order: usize,
    pub pinned: bool,
    pub action: SearchActionOutput,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchWindowInput {
    pub window_id: u64,
    pub item_id: String,
    pub app_id: String,
    pub title: String,
    pub label: String,
    pub detail: String,
    pub workspace_id: u32,
    pub focused: bool,
    pub floating: bool,
    pub fullscreen: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchRecentFileInput {
    pub path: String,
    pub name: String,
    pub parent_display: String,
    pub is_dir: bool,
    pub modified_unix: i64,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchIndexedFileInput {
    pub path: String,
    pub name: String,
    pub parent_display: String,
    pub is_dir: bool,
    pub score: i64,
    pub match_ranges: Vec<SearchMatchSpan>,
    pub detail_match_ranges: Vec<SearchMatchSpan>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchCalcEvalOutput {
    pub ok: bool,
    pub display: Option<String>,
    pub raw_value: Option<String>,
    pub expression: String,
    pub is_conversion: bool,
    pub error_message: Option<String>,
    pub error_hint: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchCommandHistoryInput {
    pub command: String,
    pub terminal: bool,
    pub run_count: u32,
    pub last_used_unix: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchFeaturesInput {
    pub show_open_windows: bool,
    pub enable_calculator: bool,
    pub enable_command_runner: bool,
    pub max_recent: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchQueryInput {
    pub query: String,
    pub raw_query: String,
    pub scope: String,
    pub generation: u64,
    pub limit: usize,
    pub predicate: Option<String>,
    pub now_unix: u64,
    pub features: SearchFeaturesInput,
    #[serde(default)]
    pub settings: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResultRowOutput {
    pub id: String,
    #[serde(default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub badge: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub app_icon: Option<String>,
    #[serde(default)]
    pub icon_path: Option<String>,
    #[serde(default)]
    pub app_id: Option<String>,
    pub label: String,
    #[serde(default)]
    pub original_label: Option<String>,
    #[serde(default)]
    pub icon_override: Option<String>,
    #[serde(default)]
    pub color_override: Option<String>,
    #[serde(default)]
    pub target: Option<String>,
    #[serde(default)]
    pub detail: Option<String>,
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub child_count: Option<usize>,
    #[serde(default)]
    pub pinned: Option<bool>,
    pub score: i64,
    #[serde(default)]
    pub section: Option<String>,
    #[serde(default)]
    pub match_ranges: Vec<SearchMatchSpan>,
    #[serde(default)]
    pub detail_match_ranges: Vec<SearchMatchSpan>,
    #[serde(default)]
    pub last_launched: Option<u64>,
    pub action: SearchActionOutput,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchResponseOutput {
    pub rows: Vec<SearchResultRowOutput>,
    #[serde(default)]
    pub dynamic_predicate: Option<String>,
}

pub trait SearchHostData: Send + Sync {
    fn fzf_score(&self, query: &str, text: &str) -> Option<FzfMatchOutput>;
    fn normalize_phrase(&self, value: &str) -> String;
    fn searchable_token(&self, value: &str) -> String;
    fn relative_time(&self, unix_ts: i64, now_unix: u64) -> String;
    fn frecency_boost(&self, app_id: &str, now_unix: u64) -> f64;
    fn last_launched(&self, app_id: &str) -> Option<u64>;
    fn apps(&self) -> Vec<SearchMenuItemInput>;
    fn menu_items(&self, scope: &str) -> Vec<SearchMenuItemInput>;
    fn windows(&self) -> Vec<SearchWindowInput>;
    fn recent_files(&self) -> Vec<SearchRecentFileInput>;
    fn search_files(&self, query: &str, limit: usize) -> Vec<SearchIndexedFileInput>;
    fn is_calc_expression(&self, query: &str) -> bool;
    fn eval_calc(&self, query: &str) -> Option<SearchCalcEvalOutput>;
    fn parse_command(&self, query: &str) -> Option<String>;
    fn command_history(&self) -> Vec<SearchCommandHistoryInput>;
    fn path_executables(&self, prefix: &str, limit: usize) -> Vec<String>;
}

pub(crate) fn validate_and_bound_rows(
    plugin_id: &str,
    mut rows: Vec<SearchResultRowOutput>,
    limit: usize,
) -> Result<Vec<SearchResultRowOutput>, String> {
    let cap = limit.min(MAX_SEARCH_ROWS);
    rows.truncate(cap);
    for (idx, row) in rows.iter_mut().enumerate() {
        validate_row(plugin_id, idx, row)?;
    }
    Ok(rows)
}

struct RowValidator<'a> {
    plugin_id: &'a str,
    idx: usize,
}

impl RowValidator<'_> {
    fn check_max_len(&self, field: &str, value: &str, max: usize) -> Result<(), String> {
        if value.len() > max {
            return Err(format!(
                "provider '{}' row {} '{field}' exceeds {max} bytes",
                self.plugin_id, self.idx
            ));
        }
        Ok(())
    }

    fn validate_text_fields(&self, row: &SearchResultRowOutput) -> Result<(), String> {
        if row.id.trim().is_empty() {
            return Err(format!(
                "provider '{}' row {} has empty 'id'",
                self.plugin_id, self.idx
            ));
        }
        self.check_max_len("id", &row.id, MAX_SEARCH_TEXT_BYTES)?;
        self.check_max_len("label", &row.label, MAX_SEARCH_TEXT_BYTES)?;
        if let Some(detail) = row.detail.as_deref() {
            self.check_max_len("detail", detail, MAX_SEARCH_TEXT_BYTES)?;
        }
        if let Some(path) = row.path.as_deref() {
            self.check_max_len("path", path, MAX_SEARCH_TEXT_BYTES * 4)?;
        }
        Ok(())
    }

    fn validate_action(&self, action: &SearchActionOutput) -> Result<(), String> {
        action.validation_error().map_or(Ok(()), |msg| {
            Err(format!(
                "provider '{}' row {} action: {msg}",
                self.plugin_id, self.idx
            ))
        })
    }
}

fn validate_row(
    plugin_id: &str,
    idx: usize,
    row: &mut SearchResultRowOutput,
) -> Result<(), String> {
    let validator = RowValidator { plugin_id, idx };
    validator.validate_text_fields(row)?;
    row.match_ranges = sanitize_spans(&row.label, &row.match_ranges);
    row.detail_match_ranges = match row.detail.as_deref() {
        Some(detail) => sanitize_spans(detail, &row.detail_match_ranges),
        None => Vec::new(),
    };
    validator.validate_action(&row.action)
}

fn sanitize_spans(text: &str, spans: &[SearchMatchSpan]) -> Vec<SearchMatchSpan> {
    spans
        .iter()
        .take(MAX_SEARCH_SPANS)
        .filter(|span| {
            span.start < span.end
                && span.end <= text.len()
                && text.is_char_boundary(span.start)
                && text.is_char_boundary(span.end)
        })
        .cloned()
        .collect()
}

impl SearchActionOutput {
    fn validation_error(&self) -> Option<&'static str> {
        match self {
            Self::LaunchApp { app_id, exec, .. } => (app_id.trim().is_empty()
                || exec.trim().is_empty())
            .then_some("launch-app requires non-empty app_id and exec"),
            Self::OpenFile { path } => {
                is_invalid_path(path).then_some("open-file requires valid path")
            }
            Self::SwitchTheme { preset } => preset
                .trim()
                .is_empty()
                .then_some("switch-theme requires non-empty preset"),
            Self::OpenModal { modal_id } => modal_id
                .trim()
                .is_empty()
                .then_some("open-modal requires non-empty modal_id"),
            Self::PowerAction { action } => (!matches!(
                action.as_str(),
                "lock" | "suspend" | "logout" | "reboot" | "shutdown"
            ))
            .then_some("unknown power-action"),
            Self::BuiltInRoute { route } => (!matches!(
                route.as_str(),
                "root" | "apps" | "windows" | "recent" | "themes" | "power"
            ))
            .then_some("unknown built-in-route"),
            Self::RunCommand { command, .. } => {
                is_invalid_path(command).then_some("run-command requires non-empty command")
            }
            Self::FocusWindow { .. }
            | Self::OpenSettings { .. }
            | Self::Submenu { .. }
            | Self::CopyText { .. }
            | Self::None => None,
        }
    }
}

fn is_invalid_path(value: &str) -> bool {
    value.trim().is_empty() || value.contains('\0')
}
