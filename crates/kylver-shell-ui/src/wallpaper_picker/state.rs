// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;

use kylver_services::WallpaperCatalogEntry;
use kylver_services::theme::WallpaperOutputTarget;
use kylver_tokens::WallpaperMode;

use crate::picker_common::{
    CarouselDrag, LARGE_IMAGE_BYTES, PREFETCH_MAX_PX, PREFETCH_RADIUS, carousel_drag_target,
    sanitize_local_image_path,
};

fn mode_sort_key(mode: WallpaperMode) -> u8 {
    match mode {
        WallpaperMode::Same => 0,
        WallpaperMode::PerMonitor => 1,
        WallpaperMode::Span => 2,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WallpaperRevertSnapshot {
    pub path: Option<String>,
    pub output: Option<String>,
    pub mode: WallpaperMode,
}

#[derive(Clone, Debug, PartialEq)]
pub enum WallpaperPickerAction {
    Open {
        opened_monitor: Option<String>,
    },
    Close {
        reason: &'static str,
    },
    Escape,
    Step(isize),
    SelectIndex(usize),
    SelectDot(usize),
    Home,
    End,
    ApplySelected {
        keep_open: bool,
    },
    ApplySucceeded {
        keep_open: bool,
    },
    ApplyFailed {
        error: String,
    },
    ClickCard(usize),
    Wheel(isize),
    DragDown,
    DragMove(f32),
    DragUp {
        cancelled: bool,
    },
    SetMode(WallpaperMode),
    SetTargetOutput(String),
    ChooseImage,
    OpenFolder,
    SyncWallpapers(Vec<WallpaperCatalogEntry>),
    SyncOutputs {
        available: bool,
        mode: Option<WallpaperMode>,
        outputs: Vec<WallpaperOutputTarget>,
        mirrored: BTreeMap<String, String>,
        default_wallpaper: Option<String>,
        span_wallpaper: Option<String>,
    },
    SyncDirs {
        dirs: Vec<String>,
        user_dirs: Vec<String>,
        primary_dir: Option<String>,
        can_choose_image: bool,
        can_open_folder: bool,
    },
    WallpaperImported {
        wallpapers: Vec<WallpaperCatalogEntry>,
        path: Option<String>,
    },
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
pub enum WallpaperPickerEffect {
    SetWallpaper {
        path: String,
        output: Option<String>,
        mode: Option<WallpaperMode>,
    },
    ApplyWallpaper {
        path: String,
        output: Option<String>,
        mode: Option<WallpaperMode>,
        keep_open: bool,
    },
    ClearWallpaper {
        output: Option<String>,
    },
    SetMode(WallpaperMode),
    RefreshOutputs,
    PrefetchThumbnails {
        paths: Vec<PathBuf>,
        max_px: u32,
    },
    ChooseImage,
    OpenFolder,
    CloseModal {
        reason: &'static str,
    },
    AllowFallbackLater,
}

#[derive(Clone, Debug)]
pub struct WallpaperPickerState {
    pub wallpapers: Vec<WallpaperCatalogEntry>,
    pub selected: usize,
    pub drag_start_index: Option<usize>,
    pub last_hero_w: f32,
    pub diffuse_backdrop: bool,
    pub live_preview_on_navigate: bool,
    pub preview_reverts: BTreeMap<(u8, Option<String>), WallpaperRevertSnapshot>,
    pub original_mode: Option<WallpaperMode>,
    pub last_error: Option<String>,
    pub allow_direct_fallback: HashSet<String>,
    pub opened: bool,
    pub mode: WallpaperMode,
    pub outputs: Vec<WallpaperOutputTarget>,
    pub outputs_available: bool,
    pub mirrored_outputs: BTreeMap<String, String>,
    pub default_wallpaper: Option<String>,
    pub span_wallpaper: Option<String>,
    pub fallback_output: Option<String>,
    pub target_output: Option<String>,
    pub wallpaper_dirs: Vec<String>,
    pub user_wallpaper_dirs: Vec<String>,
    pub primary_wallpaper_dir: Option<String>,
    pub can_choose_image: bool,
    pub can_open_folder: bool,
}

impl Default for WallpaperPickerState {
    fn default() -> Self {
        Self {
            wallpapers: Vec::new(),
            selected: 0,
            drag_start_index: None,
            last_hero_w: 640.0,
            diffuse_backdrop: true,
            live_preview_on_navigate: true,
            preview_reverts: BTreeMap::new(),
            original_mode: None,
            last_error: None,
            allow_direct_fallback: HashSet::new(),
            opened: false,
            mode: WallpaperMode::Same,
            outputs: Vec::new(),
            outputs_available: false,
            mirrored_outputs: BTreeMap::new(),
            default_wallpaper: None,
            span_wallpaper: None,
            fallback_output: None,
            target_output: None,
            wallpaper_dirs: Vec::new(),
            user_wallpaper_dirs: Vec::new(),
            primary_wallpaper_dir: None,
            can_choose_image: false,
            can_open_folder: false,
        }
    }
}

fn entry_needs_fallback(entry: &WallpaperCatalogEntry, allowed: &HashSet<String>) -> bool {
    if entry.is_video {
        return false;
    }
    let has_thumb = entry
        .thumbnail_path
        .as_deref()
        .is_some_and(|t| !t.is_empty());
    if has_thumb {
        return false;
    }
    let oversized = entry.file_size.is_some_and(|s| s > LARGE_IMAGE_BYTES);
    oversized && !allowed.contains(&entry.path)
}

fn concrete_target(target: Option<&str>) -> Option<&str> {
    target.filter(|t| !t.is_empty() && *t != "all")
}

impl WallpaperPickerState {
    #[must_use]
    pub fn current_entry(&self) -> Option<&WallpaperCatalogEntry> {
        self.wallpapers.get(self.selected)
    }

    fn has_known_default(&self) -> bool {
        self.outputs_available || self.default_wallpaper.is_some()
    }

    #[must_use]
    pub fn target_wallpaper(&self) -> (bool, Option<&str>) {
        match self.mode {
            WallpaperMode::Span => self.span_target_wallpaper(),
            WallpaperMode::PerMonitor => self.per_monitor_target_wallpaper(),
            WallpaperMode::Same => (
                self.has_known_default(),
                self.has_known_default()
                    .then_some(self.default_wallpaper.as_deref())
                    .flatten(),
            ),
        }
    }

    fn span_target_wallpaper(&self) -> (bool, Option<&str>) {
        let known = self.has_known_default() || self.span_wallpaper.is_some();
        let path = self
            .span_wallpaper
            .as_deref()
            .or(self.default_wallpaper.as_deref());
        (known, known.then_some(path).flatten())
    }

    fn per_monitor_target_wallpaper(&self) -> (bool, Option<&str>) {
        if let Some(target) = concrete_target(self.target_output.as_deref()) {
            let wp = self
                .outputs
                .iter()
                .find(|o| o.name == target)
                .and_then(|o| o.wallpaper.as_deref());
            return (true, wp);
        }
        let known = self.has_known_default();
        (
            known,
            known.then_some(self.default_wallpaper.as_deref()).flatten(),
        )
    }

    #[must_use]
    pub fn is_applied(&self, entry: &WallpaperCatalogEntry) -> bool {
        let (known, target) = self.target_wallpaper();
        if known {
            target.is_some_and(|p| !p.is_empty() && p == entry.path)
        } else {
            entry.is_active
        }
    }

    pub fn reduce(&mut self, action: WallpaperPickerAction) -> Vec<WallpaperPickerEffect> {
        let mut effects = Vec::new();
        if !self.reduce_lifecycle(&action, &mut effects)
            && !self.reduce_sync(action.clone(), &mut effects)
        {
            self.reduce_interactive(action, &mut effects);
        }
        effects
    }

    fn reduce_lifecycle(
        &mut self,
        action: &WallpaperPickerAction,
        effects: &mut Vec<WallpaperPickerEffect>,
    ) -> bool {
        match action {
            WallpaperPickerAction::Open { opened_monitor } => {
                self.on_open(opened_monitor.as_deref(), effects);
            }
            WallpaperPickerAction::Close { reason } => self.on_close(reason, effects),
            WallpaperPickerAction::Escape => {
                self.revert_preview(effects);
                self.opened = false;
                effects.push(WallpaperPickerEffect::CloseModal { reason: "escape" });
            }
            WallpaperPickerAction::ConfigChanged {
                diffuse_backdrop,
                live_preview_on_navigate,
            } => {
                self.diffuse_backdrop = *diffuse_backdrop;
                self.live_preview_on_navigate = *live_preview_on_navigate;
            }
            WallpaperPickerAction::AllowDirectFallback => self.mark_visible_direct_fallback(),
            _ => return false,
        }
        true
    }

    fn reduce_sync(
        &mut self,
        action: WallpaperPickerAction,
        effects: &mut Vec<WallpaperPickerEffect>,
    ) -> bool {
        match action {
            WallpaperPickerAction::SyncWallpapers(wallpapers) => {
                self.on_sync_wallpapers(wallpapers, effects);
            }
            WallpaperPickerAction::SyncOutputs {
                available,
                mode,
                outputs,
                mirrored,
                default_wallpaper,
                span_wallpaper,
            } => {
                self.outputs_available = available;
                if let Some(next_mode) = mode {
                    self.mode = next_mode;
                }
                self.outputs = outputs;
                self.mirrored_outputs = mirrored;
                self.default_wallpaper = default_wallpaper;
                self.span_wallpaper = span_wallpaper;
                self.reconcile_target_output();
            }
            WallpaperPickerAction::SyncDirs {
                dirs,
                user_dirs,
                primary_dir,
                can_choose_image,
                can_open_folder,
            } => {
                self.wallpaper_dirs = dirs;
                self.user_wallpaper_dirs = user_dirs;
                self.primary_wallpaper_dir = primary_dir;
                self.can_choose_image = can_choose_image;
                self.can_open_folder = can_open_folder;
            }
            WallpaperPickerAction::WallpaperImported { wallpapers, path } => {
                self.on_wallpaper_imported(wallpapers, path.as_deref(), effects);
            }
            WallpaperPickerAction::ThumbnailReady {
                source_path,
                thumbnail_path,
            } => self.on_thumbnail_ready(&source_path, &thumbnail_path),
            _ => return false,
        }
        true
    }

    fn reduce_interactive(
        &mut self,
        action: WallpaperPickerAction,
        effects: &mut Vec<WallpaperPickerEffect>,
    ) {
        if self.reduce_nav(&action, effects) || self.reduce_pointer(&action, effects) {
            return;
        }
        self.reduce_mode_or_library(action, effects);
    }

    fn reduce_nav(
        &mut self,
        action: &WallpaperPickerAction,
        effects: &mut Vec<WallpaperPickerEffect>,
    ) -> bool {
        match *action {
            WallpaperPickerAction::Step(delta) => self.step_selection(delta, effects),
            WallpaperPickerAction::SelectIndex(idx) | WallpaperPickerAction::SelectDot(idx) => {
                self.select_index(idx, effects);
            }
            WallpaperPickerAction::Home if !self.wallpapers.is_empty() => {
                self.select_index(0, effects);
            }
            WallpaperPickerAction::End if !self.wallpapers.is_empty() => {
                self.select_index(self.wallpapers.len() - 1, effects);
            }
            WallpaperPickerAction::ApplySelected { keep_open } => {
                self.apply_selected(keep_open, effects);
            }
            WallpaperPickerAction::ApplySucceeded { keep_open } => {
                self.on_apply_succeeded(keep_open, effects);
            }
            WallpaperPickerAction::ApplyFailed { ref error } => {
                self.last_error = Some(error.clone());
            }
            WallpaperPickerAction::Home | WallpaperPickerAction::End => {}
            _ => return false,
        }
        true
    }

    fn reduce_pointer(
        &mut self,
        action: &WallpaperPickerAction,
        effects: &mut Vec<WallpaperPickerEffect>,
    ) -> bool {
        match *action {
            WallpaperPickerAction::ClickCard(idx) => self.on_click_card(idx, effects),
            WallpaperPickerAction::Wheel(delta) if delta != 0 => {
                self.step_selection(delta.signum(), effects);
            }
            WallpaperPickerAction::Wheel(_) => {}
            WallpaperPickerAction::DragDown => self.drag_start_index = Some(self.selected),
            WallpaperPickerAction::DragMove(dx) => self.on_drag_move(dx, effects),
            WallpaperPickerAction::DragUp { cancelled } => self.on_drag_up(cancelled, effects),
            _ => return false,
        }
        true
    }

    fn reduce_mode_or_library(
        &mut self,
        action: WallpaperPickerAction,
        effects: &mut Vec<WallpaperPickerEffect>,
    ) {
        match action {
            WallpaperPickerAction::SetMode(mode) => {
                if self.original_mode.is_none() && self.mode != mode {
                    self.original_mode = Some(self.mode);
                }
                self.mode = mode;
                effects.push(WallpaperPickerEffect::SetMode(mode));
                effects.push(WallpaperPickerEffect::RefreshOutputs);
            }
            WallpaperPickerAction::SetTargetOutput(target) => {
                self.target_output = Some(if target == "all" {
                    target
                } else {
                    self.resolve_mirror_source(&target)
                });
            }
            WallpaperPickerAction::ChooseImage => effects.push(WallpaperPickerEffect::ChooseImage),
            WallpaperPickerAction::OpenFolder => effects.push(WallpaperPickerEffect::OpenFolder),
            _ => {}
        }
    }

    fn on_sync_wallpapers(
        &mut self,
        wallpapers: Vec<WallpaperCatalogEntry>,
        effects: &mut Vec<WallpaperPickerEffect>,
    ) {
        let prev_path = self.current_entry().map(|e| e.path.clone());
        self.wallpapers = wallpapers;
        self.selected = self.reconcile_selected(prev_path.as_deref());
        if self.opened {
            self.push_prefetch(effects);
        }
    }

    fn on_wallpaper_imported(
        &mut self,
        wallpapers: Vec<WallpaperCatalogEntry>,
        path: Option<&str>,
        effects: &mut Vec<WallpaperPickerEffect>,
    ) {
        self.wallpapers = wallpapers;
        self.selected = path
            .and_then(|p| self.wallpapers.iter().position(|e| e.path == p))
            .unwrap_or_else(|| self.find_active_index());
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
        for entry in &mut self.wallpapers {
            if entry.path == safe_source {
                entry.thumbnail_path = Some(safe_thumb.to_owned());
            }
        }
    }

    fn on_click_card(&mut self, idx: usize, effects: &mut Vec<WallpaperPickerEffect>) {
        if idx >= self.wallpapers.len() {
            return;
        }
        if idx == self.selected {
            self.apply_selected(false, effects);
        } else {
            self.select_index(idx, effects);
        }
    }

    fn on_drag_move(&mut self, dx: f32, effects: &mut Vec<WallpaperPickerEffect>) {
        let Some(start) = self.drag_start_index else {
            return;
        };
        if self.wallpapers.is_empty() {
            return;
        }
        let target = carousel_drag_target(CarouselDrag {
            start_idx: start,
            dx,
            hero_w: self.last_hero_w,
            count: self.wallpapers.len(),
        });
        self.select_index(target, effects);
    }

    fn on_drag_up(&mut self, cancelled: bool, effects: &mut Vec<WallpaperPickerEffect>) {
        let Some(start_idx) = self.drag_start_index.take() else {
            return;
        };
        if cancelled && !self.wallpapers.is_empty() {
            self.select_index(start_idx.min(self.wallpapers.len() - 1), effects);
        }
    }

    fn on_open(&mut self, opened_monitor: Option<&str>, effects: &mut Vec<WallpaperPickerEffect>) {
        self.revert_preview(effects);
        self.opened = true;
        self.allow_direct_fallback.clear();
        self.drag_start_index = None;
        self.preview_reverts.clear();
        self.original_mode = None;
        self.last_error = None;
        let (target, fallback) = self.resolve_initial_target(opened_monitor);
        self.target_output = target;
        self.fallback_output = fallback;
        self.selected = self.find_applied_index();
        self.push_prefetch(effects);
    }

    fn on_close(&mut self, reason: &str, effects: &mut Vec<WallpaperPickerEffect>) {
        self.opened = false;
        self.allow_direct_fallback.clear();
        self.drag_start_index = None;
        if reason != "apply" {
            self.revert_preview(effects);
        } else {
            self.preview_reverts.clear();
            self.original_mode = None;
        }
    }

    fn capture_revert_if_needed(&mut self) {
        let output = (self.mode == WallpaperMode::PerMonitor)
            .then(|| concrete_target(self.target_output.as_deref()).map(str::to_owned))
            .flatten();
        let key = (mode_sort_key(self.mode), output.clone());
        if self.preview_reverts.contains_key(&key) {
            return;
        }
        let (_, current_path) = self.target_wallpaper();
        self.preview_reverts.insert(
            key,
            WallpaperRevertSnapshot {
                path: current_path.map(str::to_owned),
                output,
                mode: self.mode,
            },
        );
    }

    fn revert_preview(&mut self, effects: &mut Vec<WallpaperPickerEffect>) {
        let snapshots: Vec<WallpaperRevertSnapshot> =
            self.preview_reverts.values().cloned().collect();
        self.preview_reverts.clear();
        for snapshot in snapshots {
            let effect = match snapshot.path {
                Some(path) => WallpaperPickerEffect::SetWallpaper {
                    path,
                    output: snapshot.output,
                    mode: (snapshot.mode != WallpaperMode::Same).then_some(snapshot.mode),
                },
                None => WallpaperPickerEffect::ClearWallpaper {
                    output: snapshot.output,
                },
            };
            effects.push(effect);
        }
        if let Some(orig_mode) = self.original_mode.take()
            && orig_mode != self.mode
        {
            self.mode = orig_mode;
            effects.push(WallpaperPickerEffect::SetMode(orig_mode));
            effects.push(WallpaperPickerEffect::RefreshOutputs);
        }
    }

    fn current_apply_target(&self) -> (Option<String>, Option<WallpaperMode>) {
        match self.mode {
            WallpaperMode::PerMonitor => (
                concrete_target(self.target_output.as_deref()).map(str::to_owned),
                Some(WallpaperMode::PerMonitor),
            ),
            WallpaperMode::Span => (None, Some(WallpaperMode::Span)),
            WallpaperMode::Same => (None, None),
        }
    }

    fn emit_apply_current(&self, effects: &mut Vec<WallpaperPickerEffect>) {
        let Some(path) = self.current_entry().map(|e| e.path.clone()) else {
            return;
        };
        let (output, mode) = self.current_apply_target();
        effects.push(WallpaperPickerEffect::SetWallpaper { path, output, mode });
    }

    fn apply_selected(&mut self, keep_open: bool, effects: &mut Vec<WallpaperPickerEffect>) {
        let Some(path) = self.current_entry().map(|e| e.path.clone()) else {
            return;
        };
        self.last_error = None;
        let (output, mode) = self.current_apply_target();
        effects.push(WallpaperPickerEffect::ApplyWallpaper {
            path,
            output,
            mode,
            keep_open,
        });
    }

    fn on_apply_succeeded(&mut self, keep_open: bool, effects: &mut Vec<WallpaperPickerEffect>) {
        self.preview_reverts.clear();
        self.original_mode = None;
        self.last_error = None;
        if keep_open {
            effects.push(WallpaperPickerEffect::RefreshOutputs);
        } else {
            self.opened = false;
            effects.push(WallpaperPickerEffect::CloseModal { reason: "apply" });
        }
    }

    fn step_selection(&mut self, delta: isize, effects: &mut Vec<WallpaperPickerEffect>) {
        if self.wallpapers.is_empty() {
            self.selected = 0;
            return;
        }
        let max_idx = self.wallpapers.len() - 1;
        let next = (self.selected as isize + delta).clamp(0, max_idx as isize) as usize;
        self.select_index(next, effects);
    }

    fn select_index(&mut self, idx: usize, effects: &mut Vec<WallpaperPickerEffect>) {
        if self.wallpapers.is_empty() {
            self.selected = 0;
            return;
        }
        let clamped = idx.min(self.wallpapers.len() - 1);
        if clamped == self.selected {
            return;
        }
        self.selected = clamped;
        self.push_prefetch(effects);
        if self.live_preview_on_navigate {
            self.capture_revert_if_needed();
            self.emit_apply_current(effects);
        }
    }

    fn reconcile_selected(&self, prev_path: Option<&str>) -> usize {
        if let Some(path) = prev_path
            && let Some(pos) = self.wallpapers.iter().position(|e| e.path == path)
        {
            return pos;
        }
        self.find_applied_index()
    }

    fn find_active_index(&self) -> usize {
        self.wallpapers
            .iter()
            .position(|e| e.is_active)
            .unwrap_or(0)
    }

    fn find_applied_index(&self) -> usize {
        let (known, target) = self.target_wallpaper();
        if known {
            return target
                .and_then(|p| self.wallpapers.iter().position(|e| e.path == p))
                .unwrap_or(0);
        }
        self.find_active_index()
    }

    fn resolve_mirror_source(&self, name: &str) -> String {
        let mut current = name.to_owned();
        let mut seen = HashSet::new();
        while seen.insert(current.clone()) {
            match self.mirrored_outputs.get(&current) {
                Some(parent) if !parent.is_empty() => current = parent.clone(),
                _ => break,
            }
        }
        current
    }

    fn has_output(&self, name: &str) -> bool {
        self.outputs.iter().any(|o| o.name == name)
    }

    fn reconcile_target_output(&mut self) {
        if !self.outputs_available {
            self.fallback_output =
                concrete_target(self.target_output.as_deref()).map(str::to_owned);
            return;
        }
        self.fallback_output = None;
        if self.target_output.as_deref() == Some("all") {
            return;
        }
        let resolved = self
            .target_output
            .as_deref()
            .filter(|t| !t.is_empty())
            .map(|t| self.resolve_mirror_source(t))
            .filter(|name| self.has_output(name));
        self.target_output = resolved.or_else(|| self.outputs.first().map(|o| o.name.clone()));
    }

    fn resolve_initial_target(
        &self,
        opened_monitor: Option<&str>,
    ) -> (Option<String>, Option<String>) {
        let Some(mon) = opened_monitor.filter(|m| !m.is_empty()) else {
            return (self.outputs.first().map(|o| o.name.clone()), None);
        };
        let resolved = self.resolve_mirror_source(mon);
        if self.has_output(&resolved) {
            return (Some(resolved), None);
        }
        if self.outputs_available {
            return (self.outputs.first().map(|o| o.name.clone()), None);
        }
        (Some(resolved.clone()), Some(resolved))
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
            let Some(entry) = self.wallpapers.get(idx) else {
                continue;
            };
            let Some(safe_path) = sanitize_local_image_path(Some(&entry.path)) else {
                continue;
            };
            if seen.insert(safe_path) {
                paths.push(PathBuf::from(safe_path));
                needs_fallback |= entry_needs_fallback(entry, &self.allow_direct_fallback);
            }
        }
        (paths, needs_fallback)
    }

    fn push_prefetch(&self, effects: &mut Vec<WallpaperPickerEffect>) {
        if !self.opened || self.wallpapers.is_empty() {
            return;
        }
        let (paths, needs_fallback) = self.collect_prefetch_paths();
        if !paths.is_empty() {
            effects.push(WallpaperPickerEffect::PrefetchThumbnails {
                paths,
                max_px: PREFETCH_MAX_PX,
            });
        }
        if needs_fallback {
            effects.push(WallpaperPickerEffect::AllowFallbackLater);
        }
    }

    fn mark_visible_direct_fallback(&mut self) {
        if self.wallpapers.is_empty() {
            return;
        }
        let start = self.selected.saturating_sub(PREFETCH_RADIUS);
        let end = (self.selected + PREFETCH_RADIUS).min(self.wallpapers.len() - 1);
        for entry in &self.wallpapers[start..=end] {
            if entry_needs_fallback(entry, &HashSet::new()) {
                self.allow_direct_fallback.insert(entry.path.clone());
            }
        }
    }
}
