// SPDX-License-Identifier: MIT

use std::collections::{HashMap, HashSet};

use kylver_services::EmojiPickerConfig;

use super::catalog::{CANONICAL_CATEGORIES, EmojiEntry, LoadedCatalog};
use crate::picker_common::{is_printable_text, pop_utf8_char};

pub(super) const MAX_VISIBLE_ROWS: usize = 5;
pub(super) const GRID_GAP: f32 = 4.0;
pub(super) const CARD_PADDING: f32 = 14.0;
pub(super) const SECTION_GAP: f32 = 12.0;
pub(super) const COMPACT_GAP: f32 = 4.0;

#[derive(Clone, Copy, Debug)]
pub(super) struct EmojiLayout {
    pub(super) compact: bool,
    pub(super) width: f32,
    pub(super) cell: f32,
    pub(super) glyph_size: f32,
    pub(super) rows: usize,
    pub(super) empty_height: f32,
    pub(super) tab_count: usize,
    pub(super) stack_footer: bool,
    pub(super) short_hint: bool,
    pub(super) compact_count: bool,
    pub(super) copy_height: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MoveDir {
    Left,
    Right,
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EmojiPickerAction {
    Open {
        query: String,
        category: String,
        recents_override: String,
        page_rows: usize,
    },
    Close {
        reason: &'static str,
    },
    SyncConfig(EmojiPickerConfig),
    SetPageRows(usize),
    Move(MoveDir),
    Wheel(isize),
    CycleCategory(isize),
    SelectCategory(String),
    TypeText(String),
    Backspace,
    ClearQuery,
    Escape,
    SelectEmoji {
        index: usize,
    },
    Confirm,
    CopySucceeded {
        glyph: String,
    },
    CopyFailed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EmojiPickerEffect {
    CopyAndRecord {
        glyph: String,
    },
    SaveRecents {
        path_override: String,
        recents: Vec<String>,
    },
    CloseModal {
        reason: &'static str,
    },
}

#[derive(Clone, Debug)]
pub struct EmojiPickerState {
    pub config: EmojiPickerConfig,
    pub emojis: Vec<EmojiEntry>,
    pub by_glyph: HashMap<String, usize>,
    pub filtered: Vec<EmojiEntry>,
    pub categories: Vec<String>,
    pub active_category: String,
    pub recents: Vec<String>,
    pub query: String,
    pub selected: usize,
    pub page_rows: usize,
    pub loaded_source: String,
    pub active_recents_path: String,
    pub opened: bool,
    pub last_error: Option<String>,
}

impl Default for EmojiPickerState {
    fn default() -> Self {
        Self {
            config: EmojiPickerConfig::default(),
            emojis: Vec::new(),
            by_glyph: HashMap::new(),
            filtered: Vec::new(),
            categories: vec!["Recent".to_owned(), "All".to_owned()],
            active_category: "All".to_owned(),
            recents: Vec::new(),
            query: String::new(),
            selected: 0,
            page_rows: 1,
            loaded_source: String::new(),
            active_recents_path: String::new(),
            opened: false,
            last_error: None,
        }
    }
}

impl EmojiPickerState {
    #[must_use]
    pub fn reduce(&mut self, action: EmojiPickerAction) -> Vec<EmojiPickerEffect> {
        match action {
            EmojiPickerAction::Open {
                query,
                category,
                recents_override,
                page_rows,
            } => self.on_open(OpenParams {
                query,
                category,
                recents_override,
                page_rows,
            }),
            EmojiPickerAction::Close { reason } => self.on_close(reason),
            EmojiPickerAction::SyncConfig(cfg) => self.on_sync_config(cfg),
            EmojiPickerAction::SetPageRows(rows) => {
                self.page_rows = rows.max(1);
                Vec::new()
            }
            EmojiPickerAction::Move(dir) => {
                self.move_grid(dir);
                Vec::new()
            }
            EmojiPickerAction::Wheel(dir) => self.on_wheel(dir),
            EmojiPickerAction::CycleCategory(delta) => {
                self.cycle_category(delta);
                Vec::new()
            }
            EmojiPickerAction::SelectCategory(cat) => {
                self.select_category(cat);
                Vec::new()
            }
            EmojiPickerAction::TypeText(text) => {
                self.on_type_text(&text);
                Vec::new()
            }
            EmojiPickerAction::Backspace => {
                self.on_backspace();
                Vec::new()
            }
            EmojiPickerAction::ClearQuery => {
                self.on_clear_query();
                Vec::new()
            }
            EmojiPickerAction::Escape => self.on_escape(),
            EmojiPickerAction::SelectEmoji { index } => self.request_copy(index),
            EmojiPickerAction::Confirm => {
                if self.filtered.is_empty() {
                    Vec::new()
                } else {
                    self.request_copy(self.selected)
                }
            }
            EmojiPickerAction::CopySucceeded { glyph } => self.on_copy_succeeded(glyph),
            EmojiPickerAction::CopyFailed(msg) => {
                self.last_error = Some(msg);
                Vec::new()
            }
        }
    }

    pub(super) fn apply_catalog(&mut self, catalog: LoadedCatalog) {
        self.emojis = catalog.entries;
        self.by_glyph = catalog.by_glyph;
        self.loaded_source = catalog.source;
        self.rebuild_categories();
        self.rebuild_filtered();
    }

    pub(super) fn set_recents(&mut self, recents: Vec<String>) {
        let limit = self.config.max_recents.clamp(8, 64) as usize;
        self.recents = recents.into_iter().take(limit).collect();
        self.rebuild_filtered();
    }

    #[must_use]
    pub fn selected_entry(&self) -> Option<&EmojiEntry> {
        self.filtered.get(self.selected)
    }

    #[must_use]
    pub(super) fn compute_layout(&self, output_size: (f32, f32), font_scale: f32) -> EmojiLayout {
        let scale = font_scale.max(1.0);
        let mon_w = output_size.0.max(320.0);
        let mon_h = output_size.1.max(240.0);
        let width = (mon_w * 0.90).min(480.0) - 2.0 * CARD_PADDING;
        let height = mon_h * 0.85 - 2.0 * CARD_PADDING;
        let cols = self.config.columns.clamp(4, 12) as f32;
        let mut cell = ((width - (cols - 1.0) * GRID_GAP) / cols).floor().min(54.0);
        let copy_height = (26.0 * scale).ceil().max(30.0);
        let stack_footer = width < 350.0 * scale;
        let search = 12.0 + (18.0 * scale).ceil().max(26.0);
        let tabs = 6.0 + (20.0 * scale).ceil().max(30.0);
        let hint_extra = if stack_footer { 6.0 + copy_height } else { 0.0 };
        let body = height - search - tabs - 1.0 - copy_height - hint_extra;
        let mut available = body - (40.0 * scale).ceil().max(38.0) - 5.0 * SECTION_GAP;
        let compact = available < cell.max((56.0 * scale).ceil());
        if compact {
            available = body - (21.0 * scale).ceil() - 5.0 * COMPACT_GAP;
            cell = cell.min(available.floor().max(16.0));
        }
        let rows = (((available + GRID_GAP) / (cell + GRID_GAP)).floor() as usize)
            .clamp(1, MAX_VISIBLE_ROWS);
        EmojiLayout {
            compact,
            width,
            cell,
            glyph_size: ((cell * 0.72).floor() / scale).min(24.0),
            rows,
            empty_height: available.clamp((17.0 * scale).ceil(), 220.0),
            tab_count: if width >= 350.0 * scale { 3 } else { 1 },
            stack_footer,
            short_hint: width < 260.0 * scale,
            compact_count: width < 280.0 * scale,
            copy_height,
        }
    }

    fn on_open(&mut self, params: OpenParams) -> Vec<EmojiPickerEffect> {
        self.active_recents_path = params.recents_override;
        self.query = params.query;
        self.active_category = if params.category.trim().is_empty() {
            "All".to_owned()
        } else {
            params.category.trim().to_owned()
        };
        self.selected = 0;
        self.page_rows = params.page_rows.max(1);
        self.last_error = None;
        self.opened = true;
        self.rebuild_categories();
        self.rebuild_filtered();
        Vec::new()
    }

    fn on_close(&mut self, reason: &'static str) -> Vec<EmojiPickerEffect> {
        self.opened = false;
        self.last_error = None;
        vec![EmojiPickerEffect::CloseModal { reason }]
    }

    fn on_sync_config(&mut self, cfg: EmojiPickerConfig) -> Vec<EmojiPickerEffect> {
        let normalized = cfg.normalized();
        let max_recents = normalized.max_recents as usize;
        let recents_trimmed = self.recents.len() > max_recents;
        if recents_trimmed {
            self.recents.truncate(max_recents);
        }
        self.config = normalized;
        if self.opened && recents_trimmed {
            self.rebuild_filtered();
        }
        Vec::new()
    }

    fn on_wheel(&mut self, dir: isize) -> Vec<EmojiPickerEffect> {
        if dir > 0 {
            self.move_grid(MoveDir::Up);
        } else if dir < 0 {
            self.move_grid(MoveDir::Down);
        }
        Vec::new()
    }

    fn request_copy(&mut self, index: usize) -> Vec<EmojiPickerEffect> {
        let Some(entry) = self.filtered.get(index) else {
            return Vec::new();
        };
        self.selected = index;
        self.last_error = None;
        vec![EmojiPickerEffect::CopyAndRecord {
            glyph: entry.glyph.clone(),
        }]
    }

    fn on_copy_succeeded(&mut self, glyph: String) -> Vec<EmojiPickerEffect> {
        let limit = self.config.max_recents.clamp(8, 64) as usize;
        let mut next = Vec::with_capacity((self.recents.len() + 1).min(limit));
        next.push(glyph.clone());
        for existing in &self.recents {
            if *existing != glyph {
                if next.len() >= limit {
                    break;
                }
                next.push(existing.clone());
            }
        }
        self.recents = next.clone();
        self.rebuild_categories();
        self.opened = false;
        self.last_error = None;
        vec![
            EmojiPickerEffect::SaveRecents {
                path_override: self.active_recents_path.clone(),
                recents: next,
            },
            EmojiPickerEffect::CloseModal { reason: "apply" },
        ]
    }

    fn cycle_category(&mut self, delta: isize) {
        let count = self.categories.len();
        if count <= 1 {
            return;
        }
        let base_cat = if self.query.is_empty() {
            self.active_category.as_str()
        } else {
            "All"
        };
        let cur = self
            .categories
            .iter()
            .position(|c| c == base_cat)
            .unwrap_or(0) as isize;
        let next = (cur + delta).rem_euclid(count as isize) as usize;
        self.active_category = self.categories[next].clone();
        self.query.clear();
        self.selected = 0;
        self.last_error = None;
        self.rebuild_filtered();
    }

    fn select_category(&mut self, category: String) {
        self.active_category = category;
        self.query.clear();
        self.selected = 0;
        self.last_error = None;
        self.rebuild_filtered();
    }

    fn on_type_text(&mut self, text: &str) {
        if !is_printable_text(text) {
            return;
        }
        self.query.push_str(text);
        self.selected = 0;
        self.last_error = None;
        self.rebuild_filtered();
    }

    fn on_backspace(&mut self) {
        if pop_utf8_char(&mut self.query) {
            self.selected = 0;
            self.last_error = None;
            self.rebuild_filtered();
        }
    }

    fn on_clear_query(&mut self) {
        self.query.clear();
        self.selected = 0;
        self.last_error = None;
        self.rebuild_filtered();
    }

    fn on_escape(&mut self) -> Vec<EmojiPickerEffect> {
        if !self.query.is_empty() {
            self.on_clear_query();
            return Vec::new();
        }
        self.on_close("escape")
    }

    fn move_grid(&mut self, dir: MoveDir) {
        let count = self.filtered.len();
        if count == 0 {
            self.selected = 0;
            return;
        }
        let cols = self.config.columns.clamp(4, 12) as usize;
        let sel = self.selected.min(count - 1);
        let row = sel / cols;
        let last_row = (count - 1) / cols;
        self.selected = match dir {
            MoveDir::Left => sel.saturating_sub(1),
            MoveDir::Right => (sel + 1).min(count - 1),
            MoveDir::Up if row > 0 => sel - cols,
            MoveDir::Up => sel,
            MoveDir::Down if row < last_row => (sel + cols).min(count - 1),
            MoveDir::Down => sel,
            MoveDir::PageUp => sel.saturating_sub(cols * self.page_rows.max(1)),
            MoveDir::PageDown => (sel + cols * self.page_rows.max(1)).min(count - 1),
            MoveDir::Home => 0,
            MoveDir::End => count - 1,
        };
    }

    fn rebuild_categories(&mut self) {
        let mut cats = vec!["Recent".to_owned(), "All".to_owned()];
        let mut seen: HashSet<String> = cats.iter().cloned().collect();
        let present: HashSet<&str> = self
            .emojis
            .iter()
            .filter(|e| !e.category.is_empty())
            .map(|e| e.category.as_str())
            .collect();
        for canon in CANONICAL_CATEGORIES
            .iter()
            .copied()
            .filter(|c| present.contains(c))
        {
            push_unique(&mut cats, &mut seen, canon);
        }
        for category in self
            .emojis
            .iter()
            .map(|e| e.category.as_str())
            .filter(|c| !c.is_empty())
        {
            push_unique(&mut cats, &mut seen, category);
        }
        self.categories = cats;
        if !self.categories.iter().any(|c| c == &self.active_category) {
            self.active_category = "All".to_owned();
        }
    }

    fn rebuild_filtered(&mut self) {
        let q = self.query.trim().to_lowercase();
        let tokens: Vec<&str> = q.split_whitespace().collect();
        self.filtered = if !tokens.is_empty() {
            search_emojis(&self.emojis, &q, &tokens)
        } else if self.active_category == "Recent" {
            self.recents_entries()
        } else {
            let show_all = self.active_category == "All";
            self.emojis
                .iter()
                .filter(|e| show_all || e.category == self.active_category)
                .cloned()
                .collect()
        };
        if self.filtered.is_empty() {
            self.selected = 0;
        } else if self.selected >= self.filtered.len() {
            self.selected = self.filtered.len() - 1;
        }
    }

    fn recents_entries(&self) -> Vec<EmojiEntry> {
        self.recents
            .iter()
            .map(|glyph| {
                if let Some(&idx) = self.by_glyph.get(glyph) {
                    self.emojis[idx].clone()
                } else {
                    EmojiEntry {
                        glyph: glyph.clone(),
                        name: glyph.clone(),
                        name_lower: glyph.to_lowercase(),
                        keywords_display: String::new(),
                        search_blob: glyph.to_lowercase(),
                        category: "Recent".to_owned(),
                    }
                }
            })
            .collect()
    }
}

struct OpenParams {
    query: String,
    category: String,
    recents_override: String,
    page_rows: usize,
}

fn push_unique(cats: &mut Vec<String>, seen: &mut HashSet<String>, value: &str) {
    if seen.insert(value.to_owned()) {
        cats.push(value.to_owned());
    }
}

fn search_emojis(emojis: &[EmojiEntry], q: &str, tokens: &[&str]) -> Vec<EmojiEntry> {
    let mut exact = Vec::new();
    let mut name_hit = Vec::new();
    let mut other = Vec::new();
    for entry in emojis {
        if !tokens.iter().all(|tok| entry.search_blob.contains(tok)) {
            continue;
        }
        if entry.name_lower == q {
            exact.push(entry.clone());
        } else if entry.name_lower.contains(q) {
            name_hit.push(entry.clone());
        } else {
            other.push(entry.clone());
        }
    }
    exact.extend(name_hit);
    exact.extend(other);
    exact
}
