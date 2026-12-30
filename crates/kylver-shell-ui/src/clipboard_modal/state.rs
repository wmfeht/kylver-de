// SPDX-License-Identifier: MIT

use kylver_services::{ClipboardEntry, ClipboardEntryType, ClipboardModalConfig};

use crate::picker_common::{is_printable_text, pop_utf8_char, sanitize_local_image_path};

pub(super) const PAGE_STEP: usize = 6;
pub(super) const MAX_PREVIEW_CHARS: usize = 110;
pub(super) const MAX_PREVIEW_SCAN_BYTES: usize = 1024;
pub(super) const MAX_SEARCH_BLOB_BYTES: usize = 4096;
pub(super) const MAX_FUZZY_SCAN_BYTES: usize = 1024;
pub(super) const PINNED_SEARCH_BONUS: i32 = 25;
pub(super) const MAX_DETAIL_CHARS: usize = 1200;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClipboardItemKind {
    Text,
    Image,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClipboardItem {
    pub id: String,
    pub kind: ClipboardItemKind,
    pub text: String,
    pub path: String,
    pub mime: String,
    pub captured_at: String,
    pub pinned: bool,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub size_bytes: Option<u64>,
    pub char_count: usize,
    pub preview: String,
    pub meta_label: String,
    pub search_blob: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardModalAction {
    Open { query: String },
    Close { reason: &'static str },
    SyncEntries(Vec<ClipboardEntry>),
    SyncConfig(ClipboardModalConfig),
    MoveUp,
    MoveDown,
    PageUp,
    PageDown,
    Home,
    End,
    Wheel(isize),
    TypeText(String),
    Backspace,
    ClearQuery,
    FocusIndex(usize),
    SelectEntry { id: String },
    ActivateSelected,
    CopySelected,
    TogglePin { id: Option<String> },
    DeleteEntry { id: Option<String> },
    TriggerClear { include_pinned: bool },
    CancelClear,
    ClearTimerFired { generation: u64 },
    Escape,
    Confirm,
    PasteSucceeded,
    PinUpdated { id: String, pinned: bool },
    EntryDeleted { id: String },
    HistoryCleared { include_pinned: bool },
    ActionFailed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipboardModalEffect {
    PasteEntry { id: String },
    CopyEntry { id: String },
    TogglePin { id: String },
    DeleteEntry { id: String },
    ClearHistory { include_pinned: bool },
    ArmClearTimer { generation: u64 },
    CloseModal { reason: &'static str },
}

#[derive(Clone, Debug, Default)]
pub struct ClipboardModalState {
    pub config: ClipboardModalConfig,
    pub entries: Vec<ClipboardItem>,
    pub filtered: Vec<ClipboardItem>,
    pub query: String,
    pub selected: usize,
    pub clear_confirm: bool,
    pub clear_include_pinned: bool,
    pub clear_timer_gen: u64,
    pub opened: bool,
    pub last_error: Option<String>,
    pub pending_paste_id: Option<String>,
}

impl ClipboardModalState {
    #[must_use]
    pub fn reduce(&mut self, action: ClipboardModalAction) -> Vec<ClipboardModalEffect> {
        match action {
            ClipboardModalAction::Open { query } => self.on_open(query),
            ClipboardModalAction::Close { reason } => self.on_close(reason),
            ClipboardModalAction::SyncEntries(entries) => self.on_sync_entries(entries),
            ClipboardModalAction::SyncConfig(cfg) => {
                self.config = cfg.normalized();
                Vec::new()
            }
            ClipboardModalAction::MoveUp => self.move_selected(-1),
            ClipboardModalAction::MoveDown => self.move_selected(1),
            ClipboardModalAction::PageUp => self.move_selected(-(PAGE_STEP as isize)),
            ClipboardModalAction::PageDown => self.move_selected(PAGE_STEP as isize),
            ClipboardModalAction::Home => self.jump_to(0),
            ClipboardModalAction::End => self.jump_to(self.filtered.len().saturating_sub(1)),
            ClipboardModalAction::Wheel(dir) => self.on_wheel(dir),
            ClipboardModalAction::TypeText(text) => self.on_type_text(&text),
            ClipboardModalAction::Backspace => self.on_backspace(),
            ClipboardModalAction::ClearQuery => self.on_clear_query(),
            ClipboardModalAction::FocusIndex(idx) => self.on_focus_index(idx),
            ClipboardModalAction::SelectEntry { id } => self.on_select_entry(&id),
            ClipboardModalAction::ActivateSelected => self.on_activate_selected(),
            ClipboardModalAction::CopySelected => self.on_copy_selected(),
            ClipboardModalAction::TogglePin { id } => self.on_toggle_pin(id),
            ClipboardModalAction::DeleteEntry { id } => self.on_delete_entry(id),
            ClipboardModalAction::TriggerClear { include_pinned } => {
                self.on_trigger_clear(include_pinned)
            }
            ClipboardModalAction::CancelClear => {
                self.disarm_clear();
                Vec::new()
            }
            ClipboardModalAction::ClearTimerFired { generation } => {
                self.on_clear_timer_fired(generation);
                Vec::new()
            }
            ClipboardModalAction::Escape => self.on_escape(),
            ClipboardModalAction::Confirm => self.on_confirm(),
            ClipboardModalAction::PasteSucceeded => self.on_paste_succeeded(),
            ClipboardModalAction::PinUpdated { id, pinned } => {
                self.on_pin_updated(&id, pinned);
                Vec::new()
            }
            ClipboardModalAction::EntryDeleted { id } => {
                self.on_entry_deleted(&id);
                Vec::new()
            }
            ClipboardModalAction::HistoryCleared { include_pinned } => {
                self.on_history_cleared(include_pinned);
                Vec::new()
            }
            ClipboardModalAction::ActionFailed(msg) => {
                self.pending_paste_id = None;
                self.last_error = Some(msg);
                Vec::new()
            }
        }
    }

    #[must_use]
    pub fn pinned_count(&self) -> usize {
        self.entries.iter().filter(|e| e.pinned).count()
    }

    #[must_use]
    pub fn selected_item(&self) -> Option<&ClipboardItem> {
        self.filtered.get(self.selected)
    }

    #[must_use]
    pub fn selected_id(&self) -> Option<String> {
        self.selected_item().map(|item| item.id.clone())
    }

    #[must_use]
    pub fn visible_window(&self) -> (usize, usize) {
        let total = self.filtered.len();
        if total == 0 {
            return (0, 0);
        }
        let max_vis = self.config.max_visible.clamp(10, 200) as usize;
        if total <= max_vis {
            return (0, total);
        }
        let sel = self.selected.min(total - 1);
        let start = sel.saturating_sub(max_vis / 2).min(total - max_vis);
        (start, start + max_vis)
    }

    fn on_open(&mut self, query: String) -> Vec<ClipboardModalEffect> {
        self.disarm_clear();
        self.query = query;
        self.selected = 0;
        self.last_error = None;
        self.pending_paste_id = None;
        self.opened = true;
        self.rebuild_filtered(None);
        Vec::new()
    }

    fn on_close(&mut self, reason: &'static str) -> Vec<ClipboardModalEffect> {
        self.release();
        vec![ClipboardModalEffect::CloseModal { reason }]
    }

    fn on_sync_entries(&mut self, entries: Vec<ClipboardEntry>) -> Vec<ClipboardModalEffect> {
        if !self.opened {
            return Vec::new();
        }
        let prev_id = self.selected_id();
        self.entries = normalize_entries(entries);
        if self.entries.is_empty() {
            self.disarm_clear();
        }
        self.rebuild_filtered(prev_id.as_deref());
        Vec::new()
    }

    fn move_selected(&mut self, delta: isize) -> Vec<ClipboardModalEffect> {
        self.disarm_clear();
        self.last_error = None;
        if self.filtered.is_empty() {
            return Vec::new();
        }
        let max_idx = self.filtered.len().saturating_sub(1) as isize;
        let next = (self.selected as isize + delta).clamp(0, max_idx) as usize;
        self.selected = next;
        Vec::new()
    }

    fn jump_to(&mut self, idx: usize) -> Vec<ClipboardModalEffect> {
        self.disarm_clear();
        self.last_error = None;
        if !self.filtered.is_empty() {
            self.selected = idx.min(self.filtered.len() - 1);
        }
        Vec::new()
    }

    fn on_wheel(&mut self, dir: isize) -> Vec<ClipboardModalEffect> {
        if dir > 0 {
            self.move_selected(-1)
        } else if dir < 0 {
            self.move_selected(1)
        } else {
            Vec::new()
        }
    }

    fn on_type_text(&mut self, text: &str) -> Vec<ClipboardModalEffect> {
        if !is_printable_text(text) {
            return Vec::new();
        }
        self.disarm_clear();
        self.last_error = None;
        self.query.push_str(text);
        self.selected = 0;
        self.rebuild_filtered(None);
        Vec::new()
    }

    fn on_backspace(&mut self) -> Vec<ClipboardModalEffect> {
        self.disarm_clear();
        self.last_error = None;
        if pop_utf8_char(&mut self.query) {
            self.selected = 0;
            self.rebuild_filtered(None);
        }
        Vec::new()
    }

    fn on_clear_query(&mut self) -> Vec<ClipboardModalEffect> {
        self.disarm_clear();
        self.last_error = None;
        self.query.clear();
        self.selected = 0;
        self.rebuild_filtered(None);
        Vec::new()
    }

    fn on_focus_index(&mut self, idx: usize) -> Vec<ClipboardModalEffect> {
        self.disarm_clear();
        if idx < self.filtered.len() {
            self.selected = idx;
        }
        Vec::new()
    }

    fn on_select_entry(&mut self, id: &str) -> Vec<ClipboardModalEffect> {
        let Some(pos) = self.filtered.iter().position(|e| e.id == id) else {
            return Vec::new();
        };
        self.selected = pos;
        self.request_paste(id.to_owned())
    }

    fn on_activate_selected(&mut self) -> Vec<ClipboardModalEffect> {
        let Some(id) = self.selected_id() else {
            return Vec::new();
        };
        self.request_paste(id)
    }

    fn request_paste(&mut self, id: String) -> Vec<ClipboardModalEffect> {
        self.disarm_clear();
        self.last_error = None;
        self.pending_paste_id = Some(id.clone());
        vec![ClipboardModalEffect::PasteEntry { id }]
    }

    fn on_paste_succeeded(&mut self) -> Vec<ClipboardModalEffect> {
        self.pending_paste_id = None;
        self.release();
        vec![ClipboardModalEffect::CloseModal { reason: "apply" }]
    }

    fn on_copy_selected(&mut self) -> Vec<ClipboardModalEffect> {
        self.disarm_clear();
        self.last_error = None;
        let Some(id) = self.selected_id() else {
            return Vec::new();
        };
        vec![ClipboardModalEffect::CopyEntry { id }]
    }

    fn on_toggle_pin(&mut self, id: Option<String>) -> Vec<ClipboardModalEffect> {
        self.disarm_clear();
        self.last_error = None;
        let target = id.or_else(|| self.selected_id());
        let Some(target_id) = target.filter(|s| !s.is_empty()) else {
            return Vec::new();
        };
        vec![ClipboardModalEffect::TogglePin { id: target_id }]
    }

    fn on_delete_entry(&mut self, id: Option<String>) -> Vec<ClipboardModalEffect> {
        self.disarm_clear();
        self.last_error = None;
        let target = id.or_else(|| self.selected_id());
        let Some(target_id) = target.filter(|s| !s.is_empty()) else {
            return Vec::new();
        };
        vec![ClipboardModalEffect::DeleteEntry { id: target_id }]
    }

    fn on_trigger_clear(&mut self, include_pinned: bool) -> Vec<ClipboardModalEffect> {
        self.last_error = None;
        if self.entries.is_empty() {
            self.disarm_clear();
            return Vec::new();
        }
        if self.clear_confirm {
            let wipe_pinned = include_pinned || self.clear_include_pinned;
            self.disarm_clear();
            if !wipe_pinned && self.pinned_count() >= self.entries.len() {
                return Vec::new();
            }
            return vec![ClipboardModalEffect::ClearHistory {
                include_pinned: wipe_pinned,
            }];
        }
        self.clear_timer_gen = self.clear_timer_gen.wrapping_add(1);
        let generation = self.clear_timer_gen;
        self.clear_confirm = true;
        self.clear_include_pinned = include_pinned;
        vec![ClipboardModalEffect::ArmClearTimer { generation }]
    }

    fn on_clear_timer_fired(&mut self, generation: u64) {
        if self.clear_timer_matches(generation) {
            self.clear_confirm = false;
            self.clear_include_pinned = false;
            self.clear_timer_gen = self.clear_timer_gen.wrapping_add(1);
        }
    }

    const fn clear_timer_matches(&self, generation: u64) -> bool {
        self.opened && self.clear_confirm && self.clear_timer_gen == generation
    }

    fn on_escape(&mut self) -> Vec<ClipboardModalEffect> {
        if self.clear_confirm {
            self.disarm_clear();
            return Vec::new();
        }
        if !self.query.is_empty() {
            return self.on_clear_query();
        }
        self.on_close("escape")
    }

    fn on_confirm(&mut self) -> Vec<ClipboardModalEffect> {
        if self.clear_confirm {
            let include_pinned = self.clear_include_pinned;
            self.disarm_clear();
            if !include_pinned && self.pinned_count() >= self.entries.len() {
                return Vec::new();
            }
            return vec![ClipboardModalEffect::ClearHistory { include_pinned }];
        }
        self.on_activate_selected()
    }

    fn on_pin_updated(&mut self, id: &str, pinned: bool) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) {
            entry.pinned = pinned;
        }
        self.rebuild_filtered(Some(id));
    }

    fn on_entry_deleted(&mut self, id: &str) {
        self.entries.retain(|e| e.id != id);
        if self.entries.is_empty() {
            self.disarm_clear();
        }
        self.rebuild_filtered(None);
    }

    fn on_history_cleared(&mut self, include_pinned: bool) {
        self.disarm_clear();
        if include_pinned {
            self.entries.clear();
            self.filtered.clear();
            self.selected = 0;
        } else {
            self.entries.retain(|e| e.pinned);
            self.rebuild_filtered(None);
        }
    }

    fn disarm_clear(&mut self) {
        self.clear_timer_gen = self.clear_timer_gen.wrapping_add(1);
        self.clear_confirm = false;
        self.clear_include_pinned = false;
    }

    fn release(&mut self) {
        self.disarm_clear();
        self.opened = false;
        self.query.clear();
        self.selected = 0;
        self.entries.clear();
        self.filtered.clear();
        self.last_error = None;
        self.pending_paste_id = None;
    }

    fn rebuild_filtered(&mut self, keep_id: Option<&str>) {
        let q = self.query.trim().to_lowercase();
        let tokens: Vec<&str> = q.split_whitespace().collect();
        let out = filter_and_rank(&self.entries, &tokens);
        self.filtered = out;
        if self.filtered.is_empty() {
            self.selected = 0;
            return;
        }
        if let Some(id) = keep_id.filter(|s| !s.is_empty())
            && let Some(pos) = self.filtered.iter().position(|e| e.id == id)
        {
            self.selected = pos;
            return;
        }
        if self.selected >= self.filtered.len() {
            self.selected = self.filtered.len() - 1;
        }
    }
}

pub(super) fn normalize_entries(raw: Vec<ClipboardEntry>) -> Vec<ClipboardItem> {
    raw.into_iter()
        .enumerate()
        .filter_map(|(idx, entry)| normalize_entry(entry, idx + 1))
        .collect()
}

fn normalize_entry(entry: ClipboardEntry, fallback_idx: usize) -> Option<ClipboardItem> {
    let kind = match entry.entry_type {
        ClipboardEntryType::Image => ClipboardItemKind::Image,
        ClipboardEntryType::Text => ClipboardItemKind::Text,
    };
    let id = if entry.id.is_empty() {
        format!(
            "{}-{fallback_idx}",
            if kind == ClipboardItemKind::Image {
                "image"
            } else {
                "text"
            }
        )
    } else {
        entry.id.clone()
    };
    let captured_at = entry
        .captured_at
        .as_deref()
        .map(str::trim)
        .unwrap_or("")
        .to_owned();

    match kind {
        ClipboardItemKind::Image => normalize_image_entry(id, entry, captured_at),
        ClipboardItemKind::Text => normalize_text_entry(id, entry, captured_at),
    }
}

fn normalize_image_entry(
    id: String,
    entry: ClipboardEntry,
    captured_at: String,
) -> Option<ClipboardItem> {
    let raw_path = entry.path.as_deref()?;
    let safe_path = sanitize_local_image_path(Some(raw_path.trim()))?.to_owned();
    let mime = entry
        .mime
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("image/png")
        .to_owned();
    let width = entry.width.filter(|&w| w > 0);
    let height = entry.height.filter(|&h| h > 0);
    let size_bytes = entry.size_bytes.filter(|&b| b > 0);
    let fmt = mime_short_label(&mime);
    let fname = file_basename(&safe_path).to_owned();
    let mut meta_parts = Vec::with_capacity(4);
    if let (Some(w), Some(h)) = (width, height) {
        meta_parts.push(format!("{w}\u{00d7}{h}"));
    } else {
        meta_parts.push(fmt.clone());
    }
    if let Some(sz) = size_bytes {
        meta_parts.push(format_bytes(sz));
    }
    meta_parts.push(mime.clone());
    if !captured_at.is_empty() {
        meta_parts.push(captured_at.clone());
    }
    let search_raw = format!("image {fmt} {mime} {fname}");
    let search_blob = truncate_bytes(&search_raw, MAX_SEARCH_BLOB_BYTES).to_lowercase();
    Some(ClipboardItem {
        id,
        kind: ClipboardItemKind::Image,
        text: String::new(),
        path: safe_path,
        mime,
        captured_at,
        pinned: entry.pinned,
        width,
        height,
        size_bytes,
        char_count: 0,
        preview: format!("{fmt} image \u{00b7} {fname}"),
        meta_label: meta_parts.join(" \u{00b7} "),
        search_blob,
    })
}

fn normalize_text_entry(
    id: String,
    entry: ClipboardEntry,
    captured_at: String,
) -> Option<ClipboardItem> {
    let raw_text = entry.text?;
    if !raw_text.chars().any(|c| !c.is_whitespace()) {
        return None;
    }
    let mime = entry
        .mime
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("text/plain")
        .to_owned();
    let char_count = raw_text.chars().count();
    let count_lbl = if char_count == 1 {
        "1 char".to_owned()
    } else {
        format!("{char_count} chars")
    };
    let mut meta_parts = vec![count_lbl, mime.clone()];
    if !captured_at.is_empty() {
        meta_parts.push(captured_at.clone());
    }
    let preview = build_text_preview(&raw_text);
    let search_blob = truncate_bytes(&raw_text, MAX_SEARCH_BLOB_BYTES).to_lowercase();
    Some(ClipboardItem {
        id,
        kind: ClipboardItemKind::Text,
        text: raw_text,
        path: String::new(),
        mime,
        captured_at,
        pinned: entry.pinned,
        width: None,
        height: None,
        size_bytes: None,
        char_count,
        preview,
        meta_label: meta_parts.join(" \u{00b7} "),
        search_blob,
    })
}

fn filter_and_rank(entries: &[ClipboardItem], tokens: &[&str]) -> Vec<ClipboardItem> {
    if tokens.is_empty() {
        let mut out = Vec::with_capacity(entries.len());
        out.extend(entries.iter().filter(|e| e.pinned).cloned());
        out.extend(entries.iter().filter(|e| !e.pinned).cloned());
        return out;
    }
    let mut scored: Vec<(usize, i32)> = Vec::new();
    for (idx, entry) in entries.iter().enumerate() {
        if let Some(score) = fuzzy_score(&entry.search_blob, tokens) {
            let bonus = if entry.pinned { PINNED_SEARCH_BONUS } else { 0 };
            scored.push((idx, score + bonus));
        }
    }
    scored.sort_by(|&(ia, sa), &(ib, sb)| {
        sb.cmp(&sa)
            .then_with(|| entries[ib].pinned.cmp(&entries[ia].pinned))
            .then_with(|| ia.cmp(&ib))
    });
    scored
        .into_iter()
        .map(|(idx, _)| entries[idx].clone())
        .collect()
}

fn fuzzy_score(haystack: &str, tokens: &[&str]) -> Option<i32> {
    let mut total = 0_i32;
    for tok in tokens {
        total += fuzzy_token_score(haystack, tok)?;
    }
    Some(total)
}

fn fuzzy_token_score(haystack: &str, token: &str) -> Option<i32> {
    if token.is_empty() {
        return None;
    }
    if haystack == token {
        return Some(220);
    }
    if let Some(pos) = haystack.find(token) {
        return Some(substring_score(haystack.as_bytes(), pos));
    }
    subsequence_score(haystack.as_bytes(), token.as_bytes())
}

fn substring_score(haystack: &[u8], pos: usize) -> i32 {
    if pos == 0 {
        return 160;
    }
    let prev = haystack[pos - 1];
    let base = if matches!(prev, b' ' | b'\n' | b'\t' | b'/' | b'-' | b'_' | b'.') {
        140
    } else {
        100
    };
    base - pos.min(40) as i32
}

fn subsequence_score(haystack: &[u8], token: &[u8]) -> Option<i32> {
    let bounded = &haystack[..haystack.len().min(MAX_FUZZY_SCAN_BYTES)];
    if token.len() > bounded.len() {
        return None;
    }
    let mut h_idx = 0_usize;
    let mut first_pos = None;
    let mut last_pos = 0_usize;
    for &tb in token {
        let offset = bounded[h_idx..].iter().position(|&b| b == tb)?;
        let match_pos = h_idx + offset;
        first_pos.get_or_insert(match_pos);
        last_pos = match_pos;
        h_idx = match_pos + 1;
    }
    let span = (last_pos + 1)
        .saturating_sub(first_pos.unwrap_or(0))
        .max(token.len());
    let gaps = span.saturating_sub(token.len());
    Some((40 - gaps.min(39) as i32).max(1))
}

pub(super) fn truncate_bytes(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

pub(super) fn utf8_truncate(s: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut iter = s.char_indices();
    if let Some((byte_idx, _)) = iter.nth(max_chars) {
        let mut out = s[..byte_idx].to_owned();
        out.push('\u{2026}');
        out
    } else {
        s.to_owned()
    }
}

pub(super) fn build_text_preview(raw_text: &str) -> String {
    let head = truncate_bytes(raw_text, MAX_PREVIEW_SCAN_BYTES);
    let mut lines = Vec::with_capacity(2);
    for line in head.lines() {
        let cleaned = collapse_whitespace(line);
        if !cleaned.is_empty() {
            lines.push(cleaned);
            if lines.len() >= 2 {
                break;
            }
        }
    }
    if lines.is_empty() {
        return utf8_truncate(&collapse_whitespace(head), MAX_PREVIEW_CHARS);
    }
    utf8_truncate(&lines.join(" \u{21b5} "), MAX_PREVIEW_CHARS)
}

pub(super) fn sanitize_detail_text(raw_text: &str) -> String {
    let truncated = utf8_truncate(raw_text, MAX_DETAIL_CHARS);
    let mut out = String::with_capacity(truncated.len());
    let mut chars = truncated.chars().peekable();
    while let Some(ch) = chars.next() {
        match ch {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    let _ = chars.next();
                }
                out.push('\n');
            }
            '\n' | '\t' => out.push(ch),
            c if (c as u32) < 0x20 || c == '\x7f' => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

fn is_ws_or_ctrl(ch: char) -> bool {
    (ch as u32) < 0x20 || ch == '\x7f' || ch.is_whitespace()
}

fn collapse_whitespace(line: &str) -> String {
    line.split(is_ws_or_ctrl)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

fn file_basename(path: &str) -> &str {
    path.rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(path)
}

fn mime_short_label(mime: &str) -> String {
    let lower = mime.trim().to_ascii_lowercase();
    match lower.as_str() {
        "image/png" => "PNG".to_owned(),
        "image/jpeg" | "image/jpg" => "JPEG".to_owned(),
        "image/webp" => "WEBP".to_owned(),
        "image/gif" => "GIF".to_owned(),
        "image/bmp" => "BMP".to_owned(),
        "image/tiff" => "TIFF".to_owned(),
        other => other
            .strip_prefix("image/")
            .filter(|s| !s.is_empty())
            .map_or_else(|| "Image".to_owned(), str::to_ascii_uppercase),
    }
}

pub(super) fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}
