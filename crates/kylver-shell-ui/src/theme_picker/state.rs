// SPDX-License-Identifier: MIT

use std::collections::HashSet;
use std::path::PathBuf;

use kylver_services::ThemeCatalogEntry;

use crate::picker_common::{
    CarouselDrag, LARGE_IMAGE_BYTES, PREFETCH_MAX_PX, PREFETCH_RADIUS, carousel_drag_target,
    is_printable_text, pop_utf8_char, sanitize_local_image_path,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ConfirmChoice {
    #[default]
    Cancel,
    Delete,
}

#[derive(Clone, Debug, PartialEq)]
pub enum ThemePickerAction {
    Open {
        filter: String,
    },
    Close {
        reason: &'static str,
    },
    Step(isize),
    SelectIndex(usize),
    Home,
    End,
    ApplySelected {
        keep_open: bool,
    },
    TogglePreview,
    TypeText(String),
    Backspace,
    ClearFilter,
    RequestDelete,
    ConfirmDeleteCancel,
    ConfirmDeleteApply,
    ConfirmToggleChoice,
    ConfirmAccept,
    Escape,
    ClickCard(usize),
    SelectDot(usize),
    Wheel(isize),
    DragDown,
    DragMove(f32),
    DragUp {
        cancelled: bool,
    },
    SyncThemes(Vec<ThemeCatalogEntry>),
    ApplySucceeded {
        slug: String,
        keep_open: bool,
    },
    ApplyFailed {
        error: String,
    },
    PreviewSucceeded(Option<String>),
    RemoveSucceeded(String),
    RemoveFailed(String),
    ThumbnailReady {
        source_path: String,
        thumbnail_path: String,
    },
    AllowDirectFallback,
    ConfigChanged {
        diffuse_backdrop: bool,
        live_preview_on_navigate: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThemePickerEffect {
    PreviewColors(Option<String>),
    ApplyTheme { slug: String, keep_open: bool },
    RemoveTheme(String),
    PrefetchThumbnails { paths: Vec<PathBuf>, max_px: u32 },
    CloseModal { reason: &'static str },
    AllowFallbackLater,
}

#[derive(Clone, Debug)]
pub struct ThemePickerState {
    pub themes: Vec<ThemeCatalogEntry>,
    pub filtered: Vec<ThemeCatalogEntry>,
    pub selected: usize,
    pub filter: String,
    pub preview_active: bool,
    pub preview_slug: Option<String>,
    pub deletable_slugs: HashSet<String>,
    pub confirm_delete: Option<ThemeCatalogEntry>,
    pub confirm_choice: ConfirmChoice,
    pub drag_start_index: Option<usize>,
    pub last_hero_w: f32,
    pub diffuse_backdrop: bool,
    pub live_preview_on_navigate: bool,
    pub allow_direct_fallback: HashSet<String>,
    pub last_error: Option<String>,
    pub opened: bool,
    pub open_generation: u64,
}

impl Default for ThemePickerState {
    fn default() -> Self {
        Self {
            themes: Vec::new(),
            filtered: Vec::new(),
            selected: 0,
            filter: String::new(),
            preview_active: false,
            preview_slug: None,
            deletable_slugs: HashSet::new(),
            confirm_delete: None,
            confirm_choice: ConfirmChoice::Cancel,
            drag_start_index: None,
            last_hero_w: 520.0,
            diffuse_backdrop: true,
            live_preview_on_navigate: true,
            allow_direct_fallback: HashSet::new(),
            last_error: None,
            opened: false,
            open_generation: 0,
        }
    }
}

fn entry_needs_fallback(entry: &ThemeCatalogEntry, allowed: &HashSet<String>) -> bool {
    let Some(preview) = sanitize_local_image_path(entry.preview_path.as_deref()) else {
        return false;
    };
    if sanitize_local_image_path(entry.thumbnail_path.as_deref()).is_some() {
        return false;
    }
    let oversized = entry
        .preview_file_size
        .is_some_and(|s| s > LARGE_IMAGE_BYTES);
    oversized && !allowed.contains(preview)
}

fn update_entry_thumb(entries: &mut [ThemeCatalogEntry], source: &str, thumb: &str) {
    for entry in entries {
        if entry.preview_path.as_deref() == Some(source) {
            entry.thumbnail_path = Some(thumb.to_owned());
        }
    }
}

fn set_active_slug(entries: &mut [ThemeCatalogEntry], slug: &str) {
    for item in entries {
        item.is_active = item.slug == slug;
    }
}

impl ThemePickerState {
    #[must_use]
    pub fn current_entry(&self) -> Option<&ThemeCatalogEntry> {
        self.filtered.get(self.selected)
    }

    #[must_use]
    pub fn active_bar_theme(&self) -> Option<&ThemeCatalogEntry> {
        let preview_hit = self
            .preview_slug
            .as_deref()
            .filter(|_| self.preview_active)
            .and_then(|slug| self.themes.iter().find(|t| t.slug == slug));
        preview_hit
            .or_else(|| self.themes.iter().find(|t| t.is_active))
            .or_else(|| self.themes.first())
    }

    pub fn is_deletable_user_theme(&self, entry: &ThemeCatalogEntry) -> bool {
        let user_owned = entry.is_user && !entry.is_stock;
        if !user_owned || entry.is_active {
            return false;
        }
        if entry.deletable {
            return true;
        }
        self.is_previewing_slug(&entry.slug) && self.deletable_slugs.contains(&entry.slug)
    }

    fn is_previewing_slug(&self, slug: &str) -> bool {
        self.preview_active && self.preview_slug.as_deref() == Some(slug)
    }

    pub fn reduce(&mut self, action: ThemePickerAction) -> Vec<ThemePickerEffect> {
        let mut effects = Vec::new();
        match action {
            ThemePickerAction::Open { filter } => self.on_open(filter, &mut effects),
            ThemePickerAction::Close { reason } => self.on_close(reason, &mut effects),
            ThemePickerAction::ConfigChanged {
                diffuse_backdrop,
                live_preview_on_navigate,
            } => {
                self.diffuse_backdrop = diffuse_backdrop;
                self.live_preview_on_navigate = live_preview_on_navigate;
            }
            ThemePickerAction::SyncThemes(themes) => self.on_sync_themes(themes, &mut effects),
            ThemePickerAction::ThumbnailReady {
                source_path,
                thumbnail_path,
            } => self.on_thumbnail_ready(&source_path, &thumbnail_path),
            ThemePickerAction::AllowDirectFallback => self.mark_visible_direct_fallback(),
            ThemePickerAction::ApplySucceeded { slug, keep_open } => {
                self.on_apply_succeeded(&slug, keep_open, &mut effects);
            }
            ThemePickerAction::ApplyFailed { error } => self.last_error = Some(error),
            ThemePickerAction::PreviewSucceeded(slug) => {
                if self.opened || slug.is_none() {
                    self.preview_active = slug.is_some();
                    self.preview_slug = slug;
                }
            }
            ThemePickerAction::RemoveSucceeded(slug) => {
                self.on_remove_succeeded(&slug, &mut effects)
            }
            ThemePickerAction::RemoveFailed(slug) => {
                self.rebuild_filtered(Some(&slug), false);
                self.push_prefetch(&mut effects);
            }
            other => self.reduce_interactive(other, &mut effects),
        }
        effects
    }

    fn reduce_interactive(
        &mut self,
        action: ThemePickerAction,
        effects: &mut Vec<ThemePickerEffect>,
    ) {
        if !self.opened {
            return;
        }
        if self.reduce_confirm_or_escape(&action, effects) {
            return;
        }
        if self.confirm_delete.is_some() {
            return;
        }
        if self.reduce_nav(&action, effects) || self.reduce_pointer(&action, effects) {
            return;
        }
        self.reduce_filter_or_apply(action, effects);
    }

    fn reduce_confirm_or_escape(
        &mut self,
        action: &ThemePickerAction,
        effects: &mut Vec<ThemePickerEffect>,
    ) -> bool {
        match action {
            ThemePickerAction::ConfirmDeleteCancel => {
                self.clear_confirm();
                true
            }
            ThemePickerAction::ConfirmDeleteApply => {
                self.confirm_delete_now(effects);
                true
            }
            ThemePickerAction::ConfirmToggleChoice => {
                self.confirm_choice = match self.confirm_choice {
                    ConfirmChoice::Cancel => ConfirmChoice::Delete,
                    ConfirmChoice::Delete => ConfirmChoice::Cancel,
                };
                true
            }
            ThemePickerAction::ConfirmAccept => {
                if self.confirm_choice == ConfirmChoice::Delete {
                    self.confirm_delete_now(effects);
                } else {
                    self.clear_confirm();
                }
                true
            }
            ThemePickerAction::Escape => {
                self.on_escape(effects);
                true
            }
            _ => false,
        }
    }

    fn reduce_nav(
        &mut self,
        action: &ThemePickerAction,
        effects: &mut Vec<ThemePickerEffect>,
    ) -> bool {
        match *action {
            ThemePickerAction::Step(delta) => self.step_selection(delta, effects),
            ThemePickerAction::SelectIndex(idx) | ThemePickerAction::SelectDot(idx) => {
                self.select_index(idx, effects);
            }
            ThemePickerAction::Home if !self.filtered.is_empty() => {
                self.select_index(0, effects);
            }
            ThemePickerAction::End if !self.filtered.is_empty() => {
                self.select_index(self.filtered.len() - 1, effects);
            }
            ThemePickerAction::Home | ThemePickerAction::End => {}
            _ => return false,
        }
        true
    }

    fn reduce_pointer(
        &mut self,
        action: &ThemePickerAction,
        effects: &mut Vec<ThemePickerEffect>,
    ) -> bool {
        match *action {
            ThemePickerAction::ClickCard(idx) => self.on_click_card(idx, effects),
            ThemePickerAction::Wheel(delta) if delta != 0 => {
                self.step_selection(delta.signum(), effects);
            }
            ThemePickerAction::Wheel(_) => {}
            ThemePickerAction::DragDown => self.drag_start_index = Some(self.selected),
            ThemePickerAction::DragMove(dx) => self.on_drag_move(dx, effects),
            ThemePickerAction::DragUp { cancelled } => self.on_drag_up(cancelled, effects),
            _ => return false,
        }
        true
    }

    fn reduce_filter_or_apply(
        &mut self,
        action: ThemePickerAction,
        effects: &mut Vec<ThemePickerEffect>,
    ) {
        match action {
            ThemePickerAction::ApplySelected { keep_open } => {
                self.apply_selected(keep_open, effects);
            }
            ThemePickerAction::TogglePreview => self.toggle_preview(effects),
            ThemePickerAction::TypeText(text) => self.append_filter(&text, effects),
            ThemePickerAction::Backspace => self.backspace_filter(effects),
            ThemePickerAction::ClearFilter => self.clear_filter(effects),
            ThemePickerAction::RequestDelete => self.request_delete(),
            _ => {}
        }
    }

    fn clear_confirm(&mut self) {
        self.confirm_delete = None;
        self.confirm_choice = ConfirmChoice::Cancel;
    }

    fn request_delete(&mut self) {
        if let Some(cur) = self.current_entry().cloned()
            && self.is_deletable_user_theme(&cur)
        {
            self.confirm_delete = Some(cur);
            self.confirm_choice = ConfirmChoice::Cancel;
        }
    }

    fn on_drag_move(&mut self, dx: f32, effects: &mut Vec<ThemePickerEffect>) {
        let Some(start) = self.drag_start_index else {
            return;
        };
        if self.filtered.is_empty() {
            return;
        }
        let target = carousel_drag_target(CarouselDrag {
            start_idx: start,
            dx,
            hero_w: self.last_hero_w,
            count: self.filtered.len(),
        });
        self.select_index(target, effects);
    }

    fn on_drag_up(&mut self, cancelled: bool, effects: &mut Vec<ThemePickerEffect>) {
        let Some(start_idx) = self.drag_start_index.take() else {
            return;
        };
        if cancelled && !self.filtered.is_empty() {
            self.select_index(start_idx.min(self.filtered.len() - 1), effects);
        }
    }

    fn on_open(&mut self, filter: String, effects: &mut Vec<ThemePickerEffect>) {
        self.revert_preview(effects);
        self.opened = true;
        self.open_generation = self.open_generation.saturating_add(1);
        self.allow_direct_fallback.clear();
        self.filter = filter;
        self.clear_confirm();
        self.preview_active = false;
        self.preview_slug = None;
        self.last_error = None;
        self.drag_start_index = None;
        self.update_deletable_slugs(true);
        self.rebuild_filtered(None, true);
        self.push_prefetch(effects);
    }

    fn on_close(&mut self, reason: &str, effects: &mut Vec<ThemePickerEffect>) {
        self.opened = false;
        self.allow_direct_fallback.clear();
        if reason != "apply" && self.preview_active {
            self.revert_preview(effects);
        } else {
            self.preview_active = false;
            self.preview_slug = None;
        }
        self.clear_confirm();
        self.drag_start_index = None;
    }

    fn on_escape(&mut self, effects: &mut Vec<ThemePickerEffect>) {
        if self.confirm_delete.is_some() {
            self.clear_confirm();
            return;
        }
        if !self.filter.is_empty() {
            self.clear_filter(effects);
            return;
        }
        self.revert_preview(effects);
        self.clear_confirm();
        self.drag_start_index = None;
        self.opened = false;
        effects.push(ThemePickerEffect::CloseModal { reason: "escape" });
    }

    fn on_sync_themes(
        &mut self,
        themes: Vec<ThemeCatalogEntry>,
        effects: &mut Vec<ThemePickerEffect>,
    ) {
        let prev_slug = self.current_entry().map(|e| e.slug.clone());
        self.themes = themes;
        self.update_deletable_slugs(false);
        self.reconcile_confirm_delete();
        self.rebuild_filtered(prev_slug.as_deref(), prev_slug.is_none());
        if self.opened {
            self.push_prefetch(effects);
        }
    }

    fn on_thumbnail_ready(&mut self, source_path: &str, thumbnail_path: &str) {
        let Some(safe_source) = sanitize_local_image_path(Some(source_path)) else {
            return;
        };
        let Some(safe_thumb) = sanitize_local_image_path(Some(thumbnail_path)) else {
            return;
        };
        update_entry_thumb(&mut self.themes, safe_source, safe_thumb);
        update_entry_thumb(&mut self.filtered, safe_source, safe_thumb);
    }

    fn on_apply_succeeded(
        &mut self,
        slug: &str,
        keep_open: bool,
        effects: &mut Vec<ThemePickerEffect>,
    ) {
        self.preview_active = false;
        self.preview_slug = None;
        self.last_error = None;
        set_active_slug(&mut self.themes, slug);
        set_active_slug(&mut self.filtered, slug);
        if !keep_open {
            self.clear_confirm();
            self.drag_start_index = None;
            self.opened = false;
            effects.push(ThemePickerEffect::CloseModal { reason: "apply" });
        }
    }

    fn on_remove_succeeded(&mut self, slug: &str, effects: &mut Vec<ThemePickerEffect>) {
        let prev_idx = self.selected;
        self.themes.retain(|e| e.slug != slug);
        self.update_deletable_slugs(false);
        self.rebuild_filtered(None, false);
        if !self.filtered.is_empty() {
            self.selected = prev_idx.min(self.filtered.len() - 1);
            self.push_prefetch(effects);
        }
    }

    fn on_click_card(&mut self, idx: usize, effects: &mut Vec<ThemePickerEffect>) {
        if idx >= self.filtered.len() {
            return;
        }
        if idx == self.selected {
            self.apply_selected(false, effects);
        } else {
            self.select_index(idx, effects);
        }
    }

    fn confirm_delete_now(&mut self, effects: &mut Vec<ThemePickerEffect>) {
        let target = self.confirm_delete.take();
        self.confirm_choice = ConfirmChoice::Cancel;
        let Some(target) = target else {
            return;
        };
        if !self.is_deletable_user_theme(&target) {
            return;
        }
        if self.preview_active && self.preview_slug.as_deref() == Some(target.slug.as_str()) {
            self.revert_preview(effects);
        }
        effects.push(ThemePickerEffect::RemoveTheme(target.slug));
    }

    fn apply_selected(&mut self, keep_open: bool, effects: &mut Vec<ThemePickerEffect>) {
        let Some(slug) = self.current_entry().map(|e| e.slug.clone()) else {
            return;
        };
        self.last_error = None;
        effects.push(ThemePickerEffect::ApplyTheme { slug, keep_open });
    }

    fn toggle_preview(&mut self, effects: &mut Vec<ThemePickerEffect>) {
        let Some(slug) = self.current_entry().map(|e| e.slug.clone()) else {
            return;
        };
        if self.preview_active && self.preview_slug.as_deref() == Some(slug.as_str()) {
            self.revert_preview(effects);
        } else {
            self.preview_active = true;
            self.preview_slug = Some(slug.clone());
            effects.push(ThemePickerEffect::PreviewColors(Some(slug)));
        }
    }

    fn revert_preview(&mut self, effects: &mut Vec<ThemePickerEffect>) {
        if self.preview_active {
            self.preview_active = false;
            self.preview_slug = None;
            effects.push(ThemePickerEffect::PreviewColors(None));
        }
    }

    fn sync_live_preview(&mut self, effects: &mut Vec<ThemePickerEffect>) {
        if !self.live_preview_on_navigate {
            return;
        }
        let Some(slug) = self.current_entry().map(|e| e.slug.clone()) else {
            return;
        };
        if self.preview_slug.as_deref() != Some(slug.as_str()) {
            self.preview_active = true;
            self.preview_slug = Some(slug.clone());
            effects.push(ThemePickerEffect::PreviewColors(Some(slug)));
        }
    }

    fn step_selection(&mut self, delta: isize, effects: &mut Vec<ThemePickerEffect>) {
        if self.filtered.is_empty() {
            self.selected = 0;
            return;
        }
        let max_idx = self.filtered.len() - 1;
        let next = (self.selected as isize + delta).clamp(0, max_idx as isize) as usize;
        self.select_index(next, effects);
    }

    fn select_index(&mut self, idx: usize, effects: &mut Vec<ThemePickerEffect>) {
        if self.filtered.is_empty() {
            self.selected = 0;
            return;
        }
        let clamped = idx.min(self.filtered.len() - 1);
        if clamped != self.selected {
            self.selected = clamped;
            self.push_prefetch(effects);
            self.sync_live_preview(effects);
        }
    }

    fn mutate_filter(
        &mut self,
        prefer_active: bool,
        effects: &mut Vec<ThemePickerEffect>,
        edit: impl FnOnce(&mut String) -> bool,
    ) {
        if !edit(&mut self.filter) {
            return;
        }
        let prev_slug = self.current_entry().map(|e| e.slug.clone());
        self.rebuild_filtered(prev_slug.as_deref(), prefer_active && prev_slug.is_none());
        self.push_prefetch(effects);
        if self.current_entry().map(|e| e.slug.as_str()) != prev_slug.as_deref() {
            self.sync_live_preview(effects);
        }
    }

    fn append_filter(&mut self, text: &str, effects: &mut Vec<ThemePickerEffect>) {
        if !is_printable_text(text) {
            return;
        }
        self.mutate_filter(false, effects, |filter| {
            filter.push_str(text);
            true
        });
    }

    fn backspace_filter(&mut self, effects: &mut Vec<ThemePickerEffect>) {
        self.mutate_filter(false, effects, pop_utf8_char);
    }

    fn clear_filter(&mut self, effects: &mut Vec<ThemePickerEffect>) {
        self.mutate_filter(true, effects, |filter| {
            if filter.is_empty() {
                return false;
            }
            filter.clear();
            true
        });
    }

    fn keep_deletable_slug(&self, entry: &ThemeCatalogEntry, prev: &HashSet<String>) -> bool {
        if entry.deletable {
            return true;
        }
        let matches_preview =
            self.preview_active && self.preview_slug.as_deref() == Some(entry.slug.as_str());
        matches_preview && prev.contains(&entry.slug)
    }

    fn update_deletable_slugs(&mut self, reset: bool) {
        let prev = if reset {
            HashSet::new()
        } else {
            std::mem::take(&mut self.deletable_slugs)
        };
        let next = self
            .themes
            .iter()
            .filter(|entry| self.keep_deletable_slug(entry, &prev))
            .map(|entry| entry.slug.clone())
            .collect();
        self.deletable_slugs = next;
    }

    fn reconcile_confirm_delete(&mut self) {
        let Some(target_slug) = self.confirm_delete.as_ref().map(|t| t.slug.clone()) else {
            return;
        };
        let refreshed = self.themes.iter().find(|e| e.slug == target_slug).cloned();
        match refreshed {
            Some(entry) if self.is_deletable_user_theme(&entry) => {
                self.confirm_delete = Some(entry);
            }
            _ => self.clear_confirm(),
        }
    }

    pub(crate) fn rebuild_filtered(&mut self, preferred_slug: Option<&str>, prefer_active: bool) {
        let query = self.filter.to_ascii_lowercase();
        self.filtered = if query.is_empty() {
            self.themes.clone()
        } else {
            self.themes
                .iter()
                .filter(|entry| {
                    entry.name.to_ascii_lowercase().contains(&query)
                        || entry.slug.to_ascii_lowercase().contains(&query)
                })
                .cloned()
                .collect()
        };
        self.selected = self.resolve_filtered_selection(preferred_slug, prefer_active);
    }

    fn resolve_filtered_selection(&self, preferred: Option<&str>, prefer_active: bool) -> usize {
        if self.filtered.is_empty() {
            return 0;
        }
        if let Some(slug) = preferred
            && let Some(pos) = self.filtered.iter().position(|e| e.slug == slug)
        {
            return pos;
        }
        if prefer_active {
            return self.filtered.iter().position(|e| e.is_active).unwrap_or(0);
        }
        self.selected.min(self.filtered.len() - 1)
    }

    fn prefetch_indices(&self) -> Vec<usize> {
        let mut out = vec![self.selected];
        for offset in 1..=PREFETCH_RADIUS {
            out.push(self.selected.saturating_add(offset));
            if let Some(prev) = self.selected.checked_sub(offset) {
                out.push(prev);
            }
        }
        out
    }

    fn collect_prefetch_paths(&self) -> (Vec<PathBuf>, bool) {
        let mut paths = Vec::new();
        let mut seen = HashSet::new();
        let mut needs_fallback = false;
        for idx in self.prefetch_indices() {
            let Some(entry) = self.filtered.get(idx) else {
                continue;
            };
            let Some(path) = sanitize_local_image_path(entry.preview_path.as_deref()) else {
                continue;
            };
            if seen.insert(path) {
                paths.push(PathBuf::from(path));
                needs_fallback |= entry_needs_fallback(entry, &self.allow_direct_fallback);
            }
        }
        (paths, needs_fallback)
    }

    fn push_prefetch(&self, effects: &mut Vec<ThemePickerEffect>) {
        if !self.opened || self.filtered.is_empty() {
            return;
        }
        let (paths, needs_fallback) = self.collect_prefetch_paths();
        if !paths.is_empty() {
            effects.push(ThemePickerEffect::PrefetchThumbnails {
                paths,
                max_px: PREFETCH_MAX_PX,
            });
        }
        if needs_fallback {
            effects.push(ThemePickerEffect::AllowFallbackLater);
        }
    }

    fn mark_visible_direct_fallback(&mut self) {
        if self.filtered.is_empty() {
            return;
        }
        let start = self.selected.saturating_sub(PREFETCH_RADIUS);
        let end = (self.selected + PREFETCH_RADIUS).min(self.filtered.len() - 1);
        for entry in &self.filtered[start..=end] {
            if entry_needs_fallback(entry, &HashSet::new())
                && let Some(p) = sanitize_local_image_path(entry.preview_path.as_deref())
            {
                self.allow_direct_fallback.insert(p.to_owned());
            }
        }
    }
}
