// SPDX-License-Identifier: MIT

mod canvas;
mod guidance;
mod palette;
mod toolbar;

use std::os::fd::BorrowedFd;
use std::sync::{Arc, Mutex};

use kylver_kit::look::KylverLook;
use kylver_protocol::ipc::{
    CaptureAction, CaptureAudioMode, CaptureOverlayMode, CaptureTarget, WindowSummary,
};
use kylver_protocol::shm_ring::{FrameCommitMeta, PanelGlassSpec};
use kylver_services::ServiceSlice;
use kylver_shell_core::{
    CAPTURE_OVERLAY_SURFACE_ID, DEFAULT_OUTPUT_HEIGHT, DEFAULT_OUTPUT_WIDTH, KeyboardMode,
    PanelDriver, PanelRuntimeError, RunePanelComponent, ShellAction, ShellDispatcher,
    SurfaceContext, SurfaceSpec,
};
use rune::{Key, KeyEvent, KeyModifierState, Mods, PointerButton, Tx};

pub const CAPTURE_OVERLAY_SLICES: &[ServiceSlice] = &[
    ServiceSlice::Compositor,
    ServiceSlice::Capture,
    ServiceSlice::Theme,
];

const MIN_REGION_EXTENT_PX: f32 = 8.0;
pub(super) const HANDLE_SIZE: f32 = 8.0;
const HANDLE_HIT_HALF: f32 = 6.0;
const TOOLBAR_BOTTOM_MARGIN: f32 = 28.0;
const TOOLBAR_FALLBACK_HIT_WIDTH: f32 = 720.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CaptureTargetKind {
    #[default]
    Region,
    Window,
    FullScreen,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CornerHandle {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl CornerHandle {
    pub(super) const ALL: [Self; 4] = [
        Self::TopLeft,
        Self::TopRight,
        Self::BottomLeft,
        Self::BottomRight,
    ];

    pub(super) const fn tag(self) -> &'static str {
        match self {
            Self::TopLeft => "tl",
            Self::TopRight => "tr",
            Self::BottomLeft => "bl",
            Self::BottomRight => "br",
        }
    }

    pub(super) const fn cursor(self) -> rune::Cursor {
        match self {
            Self::TopLeft | Self::BottomRight => rune::Cursor::ResizeNwse,
            Self::TopRight | Self::BottomLeft => rune::Cursor::ResizeNesw,
        }
    }

    pub(super) const fn point(self, [rx, ry, rw, rh]: [f32; 4]) -> (f32, f32) {
        match self {
            Self::TopLeft => (rx, ry),
            Self::TopRight => (rx + rw, ry),
            Self::BottomLeft => (rx, ry + rh),
            Self::BottomRight => (rx + rw, ry + rh),
        }
    }

    const fn opposite(self, [rx, ry, rw, rh]: [f32; 4]) -> (f32, f32) {
        match self {
            Self::TopLeft => (rx + rw, ry + rh),
            Self::TopRight => (rx, ry + rh),
            Self::BottomLeft => (rx + rw, ry),
            Self::BottomRight => (rx, ry),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum RegionDrag {
    Create {
        anchor: (f32, f32),
    },
    Resize {
        corner: CornerHandle,
        anchor: (f32, f32),
        offset: (f32, f32),
    },
    Move {
        offset: (f32, f32),
    },
}

#[derive(Clone, Debug)]
pub struct CaptureOverlayState {
    pub mode: CaptureOverlayMode,
    pub target_kind: CaptureTargetKind,
    pub include_cursor: bool,
    pub copy_to_clipboard: bool,
    pub audio: CaptureAudioMode,
    pub fps: u32,
    pub selection: Option<[f32; 4]>,
    region_too_small: bool,
    drag: Option<RegionDrag>,
    badge_height: Option<f32>,
    pub pointer_pos: (f32, f32),
    pub viewport: (f32, f32),
    pub toolbar_rect: Option<[f32; 4]>,
    pub active_workspace: u32,
    pub overview_active: bool,
    pub active_windows: Vec<WindowSummary>,
    pub hovered_window_id: Option<u64>,
    pub look: KylverLook,
    pending_actions: Arc<Mutex<Vec<ShellAction>>>,
}

impl Default for CaptureOverlayState {
    fn default() -> Self {
        Self {
            mode: CaptureOverlayMode::Screenshot,
            target_kind: CaptureTargetKind::Region,
            include_cursor: false,
            copy_to_clipboard: true,
            audio: CaptureAudioMode::None,
            fps: 60,
            selection: None,
            region_too_small: false,
            drag: None,
            badge_height: None,
            pointer_pos: (0.0, 0.0),
            viewport: (DEFAULT_OUTPUT_WIDTH, DEFAULT_OUTPUT_HEIGHT),
            toolbar_rect: None,
            active_workspace: 1,
            overview_active: false,
            active_windows: Vec::new(),
            hovered_window_id: None,
            look: KylverLook::default(),
            pending_actions: Arc::new(Mutex::new(Vec::new())),
        }
    }
}

fn valid_dimension(value: f32) -> bool {
    value.is_finite() && value >= 1.0
}

fn contains_point([x, y, w, h]: [f32; 4], (px, py): (f32, f32)) -> bool {
    px >= x && px <= x + w && py >= y && py <= y + h
}

fn rect_from_corners((ax, ay): (f32, f32), (bx, by): (f32, f32)) -> [f32; 4] {
    [ax.min(bx), ay.min(by), (bx - ax).abs(), (by - ay).abs()]
}

pub(super) fn handle_hit_half([_, _, rw, rh]: [f32; 4]) -> (f32, f32) {
    let min_half = HANDLE_SIZE * 0.5;
    (
        HANDLE_HIT_HALF.min(rw * 0.5).max(min_half),
        HANDLE_HIT_HALF.min(rh * 0.5).max(min_half),
    )
}

fn hit_corner_handle(rect: [f32; 4], (px, py): (f32, f32)) -> Option<CornerHandle> {
    let (hw, hh) = handle_hit_half(rect);
    CornerHandle::ALL
        .into_iter()
        .filter_map(|corner| {
            let (cx, cy) = corner.point(rect);
            let dx = px - cx;
            let dy = py - cy;
            (dx.abs() <= hw && dy.abs() <= hh).then_some((corner, dx * dx + dy * dy))
        })
        .min_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(corner, _)| corner)
}

impl CaptureOverlayState {
    pub fn apply_context(&mut self, ctx: &SurfaceContext) -> bool {
        self.apply_context_with_tx(ctx, None)
    }

    pub fn apply_context_with_tx(&mut self, ctx: &SurfaceContext, tx: Option<&mut Tx>) -> bool {
        let prev_families = self.look.families.clone();
        self.look = crate::look_from_snapshot(&ctx.snapshot);
        if let Some(tx) = tx
            && self.look.families != prev_families
        {
            let (sans, mono) = crate::shell_font_families_for_look(&self.look, None);
            tx.set_font_families(sans, mono);
        }
        let (w, h) = ctx.logical_size;
        if valid_dimension(w) && valid_dimension(h) {
            self.viewport = (w, h);
        }
        self.sync_workspace(ctx);
        true
    }

    fn sync_workspace(&mut self, ctx: &SurfaceContext) {
        let active_ws = ctx.snapshot.compositor.active_workspace_id();
        self.active_workspace = active_ws;
        self.overview_active = ctx.snapshot.compositor.raw().overview.is_some();
        if self.overview_active && self.target_kind == CaptureTargetKind::Window {
            self.target_kind = CaptureTargetKind::Region;
        }
        self.active_windows = ctx
            .snapshot
            .compositor
            .visible_windows()
            .into_iter()
            .filter(|win| {
                win.workspace_id == active_ws && win.geometry[2] > 0 && win.geometry[3] > 0
            })
            .cloned()
            .collect();
        self.refresh_hovered_window();
    }

    pub fn open_with_mode(&mut self, mode: CaptureOverlayMode) {
        self.mode = mode;
        self.include_cursor = matches!(mode, CaptureOverlayMode::Video);
        if self.overview_active && self.target_kind == CaptureTargetKind::Window {
            self.target_kind = CaptureTargetKind::Region;
        }
        self.selection = None;
        self.region_too_small = false;
        self.drag = None;
        self.refresh_hovered_window();
        self.push_overlay_mode(mode);
    }

    pub fn set_mode(&mut self, mode: CaptureOverlayMode) {
        let changed = self.mode != mode;
        self.mode = mode;
        if matches!(mode, CaptureOverlayMode::Video) {
            self.include_cursor = true;
        }
        if changed {
            self.push_overlay_mode(mode);
        }
    }

    pub fn set_target_kind(&mut self, kind: CaptureTargetKind) {
        let kind = if self.overview_active && kind == CaptureTargetKind::Window {
            CaptureTargetKind::Region
        } else {
            kind
        };
        self.target_kind = kind;
        self.drag = None;
        if kind != CaptureTargetKind::Region {
            self.selection = None;
            self.region_too_small = false;
        }
        self.refresh_hovered_window();
    }

    fn push_overlay_mode(&self, mode: CaptureOverlayMode) {
        let args_json = serde_json::json!({ "mode": mode.as_str() }).to_string();
        self.push_action(ShellAction::CaptureRequest {
            action: "overlay-mode".to_owned(),
            args_json,
        });
    }

    pub fn cycle_audio(&mut self) {
        self.audio = match self.audio {
            CaptureAudioMode::None => CaptureAudioMode::System,
            CaptureAudioMode::System => CaptureAudioMode::Mic,
            CaptureAudioMode::Mic => CaptureAudioMode::Both,
            CaptureAudioMode::Both => CaptureAudioMode::None,
        };
    }

    #[must_use]
    pub const fn system_audio_enabled(&self) -> bool {
        matches!(
            self.audio,
            CaptureAudioMode::System | CaptureAudioMode::Both
        )
    }

    #[must_use]
    pub const fn mic_audio_enabled(&self) -> bool {
        matches!(self.audio, CaptureAudioMode::Mic | CaptureAudioMode::Both)
    }

    pub fn toggle_system_audio(&mut self) {
        self.audio = match self.audio {
            CaptureAudioMode::None => CaptureAudioMode::System,
            CaptureAudioMode::System => CaptureAudioMode::None,
            CaptureAudioMode::Mic => CaptureAudioMode::Both,
            CaptureAudioMode::Both => CaptureAudioMode::Mic,
        };
    }

    pub fn toggle_mic_audio(&mut self) {
        self.audio = match self.audio {
            CaptureAudioMode::None => CaptureAudioMode::Mic,
            CaptureAudioMode::Mic => CaptureAudioMode::None,
            CaptureAudioMode::System => CaptureAudioMode::Both,
            CaptureAudioMode::Both => CaptureAudioMode::System,
        };
    }

    pub fn toggle_clipboard(&mut self) {
        self.copy_to_clipboard = !self.copy_to_clipboard;
    }

    pub fn toggle_fps(&mut self) {
        self.fps = if self.fps >= 60 { 30 } else { 60 };
    }

    #[must_use]
    pub fn is_over_toolbar(&self, x: f32, y: f32) -> bool {
        if let Some([tx, ty, tw, th]) = self.toolbar_rect.filter(|&[_, _, w, h]| w > 1.0 && h > 1.0)
        {
            const PAD: f32 = 4.0;
            return x >= tx - PAD && x <= tx + tw + PAD && y >= ty - PAD && y <= ty + th + PAD;
        }
        self.over_fallback_toolbar((x, y))
    }

    fn over_fallback_toolbar(&self, (x, y): (f32, f32)) -> bool {
        let (vw, vh) = self.viewport;
        let bar_w = TOOLBAR_FALLBACK_HIT_WIDTH.min((vw - 32.0).max(260.0));
        let bar_h = if self.shows_guidance_card() {
            310.0
        } else if self.target_kind == CaptureTargetKind::FullScreen {
            220.0
        } else {
            175.0
        };
        let left = (vw - bar_w) * 0.5;
        let top = if self.shows_guidance_card() {
            ((vh - bar_h) * 0.5).max(16.0)
        } else {
            (vh - TOOLBAR_BOTTOM_MARGIN - bar_h).max(16.0)
        };
        let bottom = top + bar_h;
        x >= left - 4.0 && x <= left + bar_w + 4.0 && y >= top - 4.0 && y <= bottom + 4.0
    }

    pub fn on_canvas_pointer_move(&mut self, x: f32, y: f32) -> bool {
        let (vw, vh) = self.viewport;
        let cx = x.clamp(0.0, vw);
        let cy = y.clamp(0.0, vh);
        self.pointer_pos = (cx, cy);

        if let Some(drag) = self.drag {
            return self.update_region_drag(drag, (cx, cy));
        }

        if self.target_kind == CaptureTargetKind::Window {
            return self.refresh_hovered_window();
        }
        false
    }

    fn update_region_drag(&mut self, drag: RegionDrag, (cx, cy): (f32, f32)) -> bool {
        let (vw, vh) = self.viewport;
        match drag {
            RegionDrag::Create { anchor } => {
                self.selection = Some(rect_from_corners(anchor, (cx, cy)));
                true
            }
            RegionDrag::Resize {
                anchor,
                offset: (ox, oy),
                ..
            } => {
                let corner = ((cx - ox).clamp(0.0, vw), (cy - oy).clamp(0.0, vh));
                self.selection = Some(rect_from_corners(anchor, corner));
                true
            }
            RegionDrag::Move { offset: (ox, oy) } => {
                let Some([_, _, w, h]) = self.selection else {
                    return false;
                };
                let nx = (cx - ox).clamp(0.0, (vw - w).max(0.0));
                let ny = (cy - oy).clamp(0.0, (vh - h).max(0.0));
                self.selection = Some([nx, ny, w, h]);
                true
            }
        }
    }

    pub fn on_canvas_pointer_button(
        &mut self,
        x: f32,
        y: f32,
        button: PointerButton,
        pressed: bool,
    ) -> bool {
        if button == PointerButton::Secondary && pressed {
            self.push_action(ShellAction::CloseCaptureOverlay);
            return true;
        }
        if button != PointerButton::Primary {
            return false;
        }

        let (vw, vh) = self.viewport;
        let cx = x.clamp(0.0, vw);
        let cy = y.clamp(0.0, vh);
        self.pointer_pos = (cx, cy);

        match self.target_kind {
            CaptureTargetKind::Region if pressed => {
                self.begin_region_drag();
                true
            }
            CaptureTargetKind::Region => self.finish_region_drag(),
            CaptureTargetKind::Window if pressed => self.capture_hovered_window(),
            CaptureTargetKind::FullScreen if pressed => {
                self.commit_capture();
                true
            }
            CaptureTargetKind::Window | CaptureTargetKind::FullScreen => false,
        }
    }

    fn capture_hovered_window(&mut self) -> bool {
        self.refresh_hovered_window();
        if self.resolved_window_target().is_none() {
            return false;
        }
        self.commit_capture();
        true
    }

    pub(super) fn shows_guidance_card(&self) -> bool {
        match self.target_kind {
            CaptureTargetKind::Region => {
                let dragging_visible = self.is_dragging()
                    && self
                        .selection
                        .is_some_and(|[_, _, w, h]| w >= 2.0 && h >= 2.0);
                !dragging_visible && self.capture_region().is_none()
            }
            CaptureTargetKind::Window => self.resolved_window_target().is_none(),
            CaptureTargetKind::FullScreen => false,
        }
    }

    fn capture_region(&self) -> Option<[f32; 4]> {
        self.selection
            .filter(|&[_, _, w, h]| w >= MIN_REGION_EXTENT_PX && h >= MIN_REGION_EXTENT_PX)
    }

    pub(super) const fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    pub(super) const fn root_cursor(&self) -> rune::Cursor {
        match self.target_kind {
            CaptureTargetKind::Region => match self.drag {
                Some(RegionDrag::Resize { corner, .. }) => corner.cursor(),
                Some(RegionDrag::Move { .. }) => rune::Cursor::Grabbing,
                Some(RegionDrag::Create { .. }) | None => rune::Cursor::Crosshair,
            },
            CaptureTargetKind::Window | CaptureTargetKind::FullScreen => rune::Cursor::Pointer,
        }
    }

    fn begin_region_drag(&mut self) {
        let (cx, cy) = self.pointer_pos;
        if let Some(rect) = self.capture_region() {
            if let Some(corner) = hit_corner_handle(rect, (cx, cy)) {
                let (hx, hy) = corner.point(rect);
                self.drag = Some(RegionDrag::Resize {
                    corner,
                    anchor: corner.opposite(rect),
                    offset: (cx - hx, cy - hy),
                });
                return;
            }
            if contains_point(rect, (cx, cy)) {
                self.drag = Some(RegionDrag::Move {
                    offset: (cx - rect[0], cy - rect[1]),
                });
                return;
            }
        }
        self.drag = Some(RegionDrag::Create { anchor: (cx, cy) });
        self.selection = Some([cx, cy, 0.0, 0.0]);
    }

    fn finish_region_drag(&mut self) -> bool {
        let Some(drag) = self.drag.take() else {
            return false;
        };
        if matches!(drag, RegionDrag::Create { .. } | RegionDrag::Resize { .. }) {
            let too_small = self.selection_is_too_small();
            if too_small {
                self.selection = None;
            }
            self.region_too_small = too_small;
        }
        true
    }

    fn selection_is_too_small(&self) -> bool {
        self.selection
            .is_some_and(|[_, _, w, h]| w < MIN_REGION_EXTENT_PX || h < MIN_REGION_EXTENT_PX)
    }

    pub fn handle_key(&mut self, event: &KeyEvent) -> bool {
        match event.key {
            Key::Escape => {
                self.push_action(ShellAction::CloseCaptureOverlay);
                true
            }
            Key::Enter => {
                self.commit_capture();
                true
            }
            Key::Left | Key::Right | Key::Up | Key::Down => self.nudge_selection(event),
            Key::Text(ref ch) => match ch.to_ascii_lowercase().as_str() {
                " " => {
                    self.commit_capture();
                    true
                }
                "1" => {
                    self.set_target_kind(CaptureTargetKind::Region);
                    true
                }
                "2" => {
                    self.set_target_kind(CaptureTargetKind::Window);
                    true
                }
                "3" => {
                    self.set_target_kind(CaptureTargetKind::FullScreen);
                    true
                }
                "s" => {
                    self.set_mode(CaptureOverlayMode::Screenshot);
                    true
                }
                "v" => {
                    self.set_mode(CaptureOverlayMode::Video);
                    true
                }
                "c" => {
                    self.include_cursor = !self.include_cursor;
                    true
                }
                "b" => {
                    self.toggle_clipboard();
                    true
                }
                "a" => {
                    self.toggle_system_audio();
                    true
                }
                "m" => {
                    self.toggle_mic_audio();
                    true
                }
                "f" => {
                    self.toggle_fps();
                    true
                }
                _ => false,
            },
            _ => false,
        }
    }

    fn nudge_selection(&mut self, event: &KeyEvent) -> bool {
        let step = if event.mods.shift { 10.0 } else { 1.0 };
        let (dx, dy) = match event.key {
            Key::Left => (-step, 0.0),
            Key::Right => (step, 0.0),
            Key::Up => (0.0, -step),
            Key::Down => (0.0, step),
            _ => (0.0, 0.0),
        };
        if let Some([x, y, w, h]) = self.selection {
            let (vw, vh) = self.viewport;
            let nx = (x + dx).clamp(0.0, (vw - w).max(0.0));
            let ny = (y + dy).clamp(0.0, (vh - h).max(0.0));
            self.selection = Some([nx, ny, w, h]);
            return true;
        }
        false
    }

    pub fn commit_capture(&mut self) {
        let Some(target) = self.resolved_target() else {
            return;
        };
        let (action_tag, capture_action) = match self.mode {
            CaptureOverlayMode::Screenshot => (
                "screenshot",
                CaptureAction::Screenshot {
                    target,
                    include_cursor: self.include_cursor,
                    copy_to_clipboard: self.copy_to_clipboard,
                    save_path: None,
                    annotate: false,
                },
            ),
            CaptureOverlayMode::Video => (
                "record-start",
                CaptureAction::RecordStart {
                    target,
                    include_cursor: self.include_cursor,
                    audio: self.audio,
                    fps: self.fps,
                    save_path: None,
                },
            ),
        };
        if let Ok(args_json) = serde_json::to_string(&capture_action) {
            self.push_action(ShellAction::CloseCaptureOverlay);
            self.push_action(ShellAction::CaptureRequest {
                action: action_tag.to_owned(),
                args_json,
            });
        }
    }

    #[must_use]
    pub const fn region_too_small(&self) -> bool {
        self.region_too_small
    }

    #[must_use]
    pub fn can_commit(&self) -> bool {
        self.resolved_target().is_some()
    }

    #[must_use]
    pub fn resolved_target(&self) -> Option<CaptureTarget> {
        match self.target_kind {
            CaptureTargetKind::Region => self.resolved_region_target(),
            CaptureTargetKind::Window => self.resolved_window_target(),
            CaptureTargetKind::FullScreen => Some(CaptureTarget::FullScreen),
        }
    }

    fn resolved_region_target(&self) -> Option<CaptureTarget> {
        self.capture_region()
            .map(|[x, y, w, h]| CaptureTarget::Region {
                x: x.round() as i32,
                y: y.round() as i32,
                width: (w.round() as u32).max(1),
                height: (h.round() as u32).max(1),
            })
    }

    fn resolved_window_target(&self) -> Option<CaptureTarget> {
        self.hovered_window_id
            .filter(|id| self.active_windows.iter().any(|w| w.id == *id))
            .or_else(|| self.active_windows.iter().find(|w| w.focused).map(|w| w.id))
            .map(|id| CaptureTarget::Window { id })
    }

    fn refresh_hovered_window(&mut self) -> bool {
        let (px, py) = self.pointer_pos;
        // Prefer floating windows on top of tiled windows (reverse order approximates z-order).
        let hit = self
            .active_windows
            .iter()
            .rev()
            .find(|win| {
                let [wx, wy, ww, wh] = win.geometry;
                px >= wx as f32 && px < (wx + ww) as f32 && py >= wy as f32 && py < (wy + wh) as f32
            })
            .or_else(|| self.active_windows.iter().find(|win| win.focused))
            .map(|win| win.id);
        if hit != self.hovered_window_id {
            self.hovered_window_id = hit;
            true
        } else {
            false
        }
    }

    fn hovered_window(&self) -> Option<&WindowSummary> {
        let Some(CaptureTarget::Window { id }) = self.resolved_window_target() else {
            return None;
        };
        self.active_windows.iter().find(|w| w.id == id)
    }

    fn push_action(&self, action: ShellAction) {
        self.pending_actions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(action);
    }

    fn drain_actions(&self, dispatcher: &ShellDispatcher) {
        let drained: Vec<ShellAction> = {
            let mut guard = self
                .pending_actions
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };
        for action in drained {
            dispatcher.dispatch(action);
        }
    }
}

pub struct CaptureOverlay {
    inner: RunePanelComponent<CaptureOverlayState>,
    dispatcher: ShellDispatcher,
    canvas_drag_active: bool,
}

impl CaptureOverlay {
    pub fn new(dispatcher: ShellDispatcher) -> Result<Self, PanelRuntimeError> {
        let spec = SurfaceSpec::capture_overlay();
        let mut inner =
            RunePanelComponent::new(spec, CaptureOverlayState::default(), canvas::render_overlay)?
                .with_interested_slices(CAPTURE_OVERLAY_SLICES)
                .with_on_snapshot_tx(|state, ctx, tx| state.apply_context_with_tx(ctx, Some(tx)))
                .with_on_key(|state, event, _tx| state.handle_key(event))
                .with_on_action_drain(|state, disp| state.drain_actions(disp))
                .with_on_command(|state, action, args, disp| match action {
                    "show" | "open" | "overlay" => {
                        let mode = match args.first().map(String::as_str) {
                            Some("video") => CaptureOverlayMode::Video,
                            _ => CaptureOverlayMode::Screenshot,
                        };
                        state.open_with_mode(mode);
                        state.drain_actions(disp);
                        Ok(serde_json::json!({ "ok": true, "mode": mode.as_str() }))
                    }
                    "close" | "hide" => {
                        state.drag = None;
                        state.drain_actions(disp);
                        Ok(serde_json::json!({ "ok": true }))
                    }
                    other => Err(format!("unknown capture-overlay command `{other}`")),
                })
                .with_keyboard_mode_fn(|_, _| KeyboardMode::Exclusive);

        let rt = inner.cpu_runtime_mut().runtime_mut();
        let _ = kylver_kit::fonts::register_shell_fonts_on_runtime(rt, None);

        Ok(Self {
            inner,
            dispatcher,
            canvas_drag_active: false,
        })
    }

    #[must_use]
    pub const fn panel_id() -> &'static str {
        CAPTURE_OVERLAY_SURFACE_ID
    }

    fn sync_toolbar_rect(&mut self) {
        let rect = self
            .inner
            .cpu_runtime()
            .runtime()
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("capture-toolbar-pill"))
            .map(|e| e.rect);
        if let Some(rect) = rect {
            let _ = self.inner.cpu_runtime_mut().update_state(|state, _tx| {
                state.toolbar_rect = Some(rect);
                false
            });
        }
    }

    fn finish_canvas_pointer_button(&mut self, x: f32, y: f32, was_canvas_drag: bool) {
        let disp = self.dispatcher.clone();
        self.inner
            .cpu_runtime_mut()
            .inspect_state(|state| state.drain_actions(&disp));
        if was_canvas_drag && !self.canvas_drag_active {
            self.inner.on_pointer_move(x, y);
        }
    }
}

impl PanelDriver for CaptureOverlay {
    fn spec(&self) -> &SurfaceSpec {
        self.inner.spec()
    }

    fn interested_slices(&self) -> &'static [ServiceSlice] {
        self.inner.interested_slices()
    }

    fn ring_fd(&self) -> BorrowedFd<'_> {
        self.inner.ring_fd()
    }

    fn ring_byte_size(&self) -> u32 {
        self.inner.ring_byte_size()
    }

    fn take_ring_reattach(&mut self) -> bool {
        self.inner.take_ring_reattach()
    }

    fn set_viewport(&mut self, logical_size: (f32, f32), scale: f32) {
        self.inner.set_viewport(logical_size, scale);
        let _ = self.inner.cpu_runtime_mut().update_state(|state, _tx| {
            state.viewport = logical_size;
            false
        });
    }

    fn compact_when_hidden(&mut self) -> bool {
        self.inner.compact_when_hidden()
    }

    fn set_visible(&mut self, visible: bool) {
        if !visible {
            self.canvas_drag_active = false;
        }
        self.inner.set_visible(visible);
    }

    fn is_visible(&self) -> bool {
        self.inner.is_visible()
    }

    fn on_context(&mut self, ctx: &SurfaceContext) {
        self.inner.on_context(ctx);
    }

    fn on_pointer_move(&mut self, x: f32, y: f32) {
        if !self.canvas_drag_active {
            self.sync_toolbar_rect();
        }
        let mut sync_rune_pointer = false;
        let _ = self.inner.cpu_runtime_mut().update_state(|state, _tx| {
            sync_rune_pointer = !self.canvas_drag_active;
            if !self.canvas_drag_active && state.is_over_toolbar(x, y) {
                state.pointer_pos = (x, y);
                false
            } else {
                state.on_canvas_pointer_move(x, y)
            }
        });
        if sync_rune_pointer {
            self.inner.on_pointer_move(x, y);
        }
    }

    fn on_pointer_button(&mut self, x: f32, y: f32, button: PointerButton, pressed: bool) {
        if !self.canvas_drag_active {
            self.sync_toolbar_rect();
        }
        let was_canvas_drag = self.canvas_drag_active;
        let mut route_to_toolbar = false;
        let _ = self.inner.cpu_runtime_mut().update_state(|state, _tx| {
            if !self.canvas_drag_active && state.is_over_toolbar(x, y) {
                route_to_toolbar = true;
                return false;
            }
            if button == PointerButton::Primary && state.target_kind == CaptureTargetKind::Region {
                self.canvas_drag_active = pressed;
            }
            state.on_canvas_pointer_button(x, y, button, pressed)
        });

        if route_to_toolbar {
            self.inner.on_pointer_button(x, y, button, pressed);
        } else {
            self.finish_canvas_pointer_button(x, y, was_canvas_drag);
        }
    }

    fn on_pointer_scroll(&mut self, x: f32, y: f32, dx: f32, dy: f32) {
        self.inner.on_pointer_scroll(x, y, dx, dy);
    }

    fn on_pointer_wheel(&mut self, event: rune::WheelEvent) {
        self.inner.on_pointer_wheel(event);
    }

    fn on_pointer_leave(&mut self) {
        self.canvas_drag_active = false;
        self.inner.on_pointer_leave();
    }

    fn on_keyboard_enter(&mut self) {
        self.inner.on_keyboard_enter();
    }

    fn on_keyboard_leave(&mut self) {
        self.inner.on_keyboard_leave();
    }

    fn on_key(
        &mut self,
        event: KeyEvent,
        pressed: bool,
        repeat: bool,
        dispatcher: &ShellDispatcher,
    ) -> bool {
        self.inner.on_key(event, pressed, repeat, dispatcher)
    }

    fn on_modifiers(&mut self, mods: Mods, mod_state: KeyModifierState) {
        self.inner.on_modifiers(mods, mod_state);
    }

    fn on_command(
        &mut self,
        action: &str,
        args: &[String],
        dispatcher: &ShellDispatcher,
    ) -> Result<serde_json::Value, String> {
        self.inner.on_command(action, args, dispatcher)
    }

    fn on_gpu_reset(&mut self) {
        self.inner.on_gpu_reset();
    }

    fn on_frame_done(&mut self, slot_idx: u32, frame_seq: u32) {
        self.inner.on_frame_done(slot_idx, frame_seq);
    }

    fn needs_frame(&self) -> bool {
        self.inner.needs_frame()
    }

    fn require_next_commit(&mut self) {
        self.inner.require_next_commit();
    }

    fn step_frame(
        &mut self,
        dt: f64,
        dispatcher: &ShellDispatcher,
    ) -> Result<Option<FrameCommitMeta>, PanelRuntimeError> {
        self.inner.step_frame(dt, dispatcher)
    }

    fn keyboard_mode(&self) -> KeyboardMode {
        self.inner.keyboard_mode()
    }

    fn glass_spec(&self) -> PanelGlassSpec {
        self.inner.glass_spec()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_drag_and_nudge_resolves_region_target() {
        let mut st = CaptureOverlayState {
            viewport: (1920.0, 1080.0),
            ..CaptureOverlayState::default()
        };
        assert!(st.on_canvas_pointer_button(100.0, 120.0, PointerButton::Primary, true));
        assert!(st.on_canvas_pointer_move(420.0, 360.0));
        assert!(st.on_canvas_pointer_button(420.0, 360.0, PointerButton::Primary, false));

        assert_eq!(
            st.resolved_target(),
            Some(CaptureTarget::Region {
                x: 100,
                y: 120,
                width: 320,
                height: 240,
            })
        );

        // Shift+ArrowRight nudges selection by +10px horizontally.
        let ev = KeyEvent {
            key: Key::Right,
            mods: Mods {
                shift: true,
                ..Mods::default()
            },
        };
        assert!(st.handle_key(&ev));
        assert_eq!(
            st.resolved_target(),
            Some(CaptureTarget::Region {
                x: 110,
                y: 120,
                width: 320,
                height: 240,
            })
        );
    }

    #[test]
    fn window_hover_pick_selects_window_under_pointer() {
        let mut st = CaptureOverlayState {
            viewport: (1920.0, 1080.0),
            active_windows: vec![
                WindowSummary {
                    id: 10,
                    app_id: "foot".to_owned(),
                    title: "Term".to_owned(),
                    workspace_id: 1,
                    focused: false,
                    floating: false,
                    fullscreen: false,
                    maximized: false,
                    urgent: false,
                    geometry: [12, 42, 900, 1000],
                    ..WindowSummary::default()
                },
                WindowSummary {
                    id: 20,
                    app_id: "firefox".to_owned(),
                    title: "Docs".to_owned(),
                    workspace_id: 1,
                    focused: true,
                    floating: false,
                    fullscreen: false,
                    maximized: false,
                    urgent: false,
                    geometry: [930, 42, 978, 1000],
                    ..WindowSummary::default()
                },
            ],
            ..CaptureOverlayState::default()
        };
        st.set_target_kind(CaptureTargetKind::Window);
        st.on_canvas_pointer_move(200.0, 200.0);
        assert_eq!(st.resolved_target(), Some(CaptureTarget::Window { id: 10 }));

        st.on_canvas_pointer_move(1100.0, 200.0);
        assert_eq!(st.resolved_target(), Some(CaptureTarget::Window { id: 20 }));
    }

    #[test]
    fn capture_overlay_sync_context_excludes_stashed_windows() {
        let hub = kylver_services::ServiceHub::offline();
        hub.update_compositor_snapshot(kylver_protocol::ipc::CompositorSnapshot {
            wayland_display: "wayland-capture-stash-test".to_owned(),
            outputs: vec![kylver_protocol::ipc::OutputSummary {
                name: "DP-1".to_owned(),
                focused: true,
                active_workspace: 1,
                ..kylver_protocol::ipc::OutputSummary::default()
            }],
            windows: vec![
                WindowSummary {
                    id: 10,
                    app_id: "foot".to_owned(),
                    title: "Visible".to_owned(),
                    workspace_id: 1,
                    focused: true,
                    geometry: [12, 42, 900, 1000],
                    ..WindowSummary::default()
                },
                WindowSummary {
                    id: 20,
                    app_id: "firefox".to_owned(),
                    title: "Stashed".to_owned(),
                    workspace_id: 1,
                    stashed: true,
                    suspend_state: "process_frozen".to_owned(),
                    geometry: [930, 42, 978, 1000],
                    ..WindowSummary::default()
                },
            ],
            ..kylver_protocol::ipc::CompositorSnapshot::default()
        });
        let ctx = SurfaceContext::new(
            CAPTURE_OVERLAY_SURFACE_ID,
            Arc::new(hub.snapshot()),
            None,
            (1920.0, 1080.0),
            1.0,
            true,
        );
        let mut st = CaptureOverlayState::default();
        st.apply_context(&ctx);
        assert_eq!(
            st.active_windows.iter().map(|w| w.id).collect::<Vec<_>>(),
            vec![10],
            "CaptureOverlayState::apply_context must exclude stashed windows"
        );
    }

    #[test]
    fn capture_overlay_overview_disables_window_target_and_mode_switch_emits_overlay_mode() {
        let hub = kylver_services::ServiceHub::offline();
        hub.update_compositor_snapshot(kylver_protocol::ipc::CompositorSnapshot {
            wayland_display: "wayland-capture-overview-test".to_owned(),
            outputs: vec![kylver_protocol::ipc::OutputSummary {
                name: "DP-1".to_owned(),
                focused: true,
                active_workspace: 1,
                ..kylver_protocol::ipc::OutputSummary::default()
            }],
            overview: Some(kylver_protocol::ipc::OverviewSnapshot::default()),
            ..kylver_protocol::ipc::CompositorSnapshot::default()
        });
        let ctx = SurfaceContext::new(
            CAPTURE_OVERLAY_SURFACE_ID,
            Arc::new(hub.snapshot()),
            None,
            (1920.0, 1080.0),
            1.0,
            true,
        );

        let mut st = CaptureOverlayState::default();
        st.set_target_kind(CaptureTargetKind::Window);
        assert_eq!(st.target_kind, CaptureTargetKind::Window);

        st.apply_context(&ctx);
        assert!(st.overview_active);
        assert_eq!(
            st.target_kind,
            CaptureTargetKind::Region,
            "overview snapshot must fall back from Window target mode to Region"
        );
        st.set_target_kind(CaptureTargetKind::Window);
        assert_eq!(
            st.target_kind,
            CaptureTargetKind::Region,
            "selecting Window target mode while overview is active must clamp to Region"
        );

        let (tx, rx) = std::sync::mpsc::channel();
        let disp = ShellDispatcher::from_mpsc(tx);
        st.open_with_mode(CaptureOverlayMode::Screenshot);
        st.set_mode(CaptureOverlayMode::Video);
        st.set_mode(CaptureOverlayMode::Screenshot);
        st.drain_actions(&disp);

        let actions: Vec<ShellAction> = rx.try_iter().collect();
        assert_eq!(
            actions,
            vec![
                ShellAction::CaptureRequest {
                    action: "overlay-mode".to_owned(),
                    args_json: r#"{"mode":"screenshot"}"#.to_owned(),
                },
                ShellAction::CaptureRequest {
                    action: "overlay-mode".to_owned(),
                    args_json: r#"{"mode":"video"}"#.to_owned(),
                },
                ShellAction::CaptureRequest {
                    action: "overlay-mode".to_owned(),
                    args_json: r#"{"mode":"screenshot"}"#.to_owned(),
                },
            ]
        );
    }

    #[test]
    fn capture_overlay_forwards_compact_when_hidden() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let disp = ShellDispatcher::from_mpsc(tx);
        let mut overlay = CaptureOverlay::new(disp).expect("create CaptureOverlay");
        overlay.set_visible(true);
        overlay.set_viewport((1920.0, 1080.0), 3.0);
        let _ = overlay.inner.cpu_runtime_mut().update_state(|st, _tx| {
            st.open_with_mode(CaptureOverlayMode::Video);
            st.set_target_kind(CaptureTargetKind::Window);
            st.active_windows = vec![WindowSummary {
                id: 1,
                app_id: "test-app".to_owned(),
                title: "W".repeat(280),
                workspace_id: 1,
                focused: true,
                geometry: [100, 100, 800, 600],
                ..WindowSummary::default()
            }];
            st.hovered_window_id = Some(1);
            true
        });
        let disp2 = overlay.dispatcher.clone();
        let _ = overlay
            .step_frame(0.0, &disp2)
            .expect("step capture overlay");
        let _ = overlay.take_ring_reattach();
        assert!(!overlay.compact_when_hidden());

        let before = overlay.ring_byte_size();
        overlay.set_visible(false);
        assert!(overlay.compact_when_hidden());
        assert!(overlay.take_ring_reattach());
        assert!(overlay.ring_byte_size() < before);
    }

    fn drag_region(overlay: &mut CaptureOverlay, (x0, y0): (f32, f32), (x1, y1): (f32, f32)) {
        overlay.on_pointer_button(x0, y0, PointerButton::Primary, true);
        overlay.on_pointer_move(x1, y1);
        overlay.on_pointer_button(x1, y1, PointerButton::Primary, false);
        step_overlay(overlay);
    }

    fn step_overlay(overlay: &mut CaptureOverlay) {
        let disp = overlay.dispatcher.clone();
        if let Some(meta) = overlay.step_frame(0.016, &disp).expect("step overlay") {
            overlay.on_frame_done(meta.slot_idx, meta.frame_seq);
        }
    }

    fn overlay_texts(overlay: &CaptureOverlay) -> Vec<String> {
        overlay
            .inner
            .cpu_runtime()
            .runtime()
            .elements()
            .into_iter()
            .filter_map(|e| e.text)
            .collect()
    }

    fn cta_disabled(overlay: &CaptureOverlay) -> bool {
        overlay
            .inner
            .cpu_runtime()
            .runtime()
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("cap-cta-go"))
            .expect("cap-cta-go present")
            .disabled
    }

    fn click_overlay_key(overlay: &mut CaptureOverlay, key: &str) {
        let rect = overlay
            .inner
            .cpu_runtime()
            .runtime()
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("element `{key}` not found"))
            .rect;
        let (x, y) = (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
        overlay.on_pointer_move(x, y);
        overlay.on_pointer_button(x, y, PointerButton::Primary, true);
        overlay.on_pointer_button(x, y, PointerButton::Primary, false);
        step_overlay(overlay);
    }

    fn press_overlay_key(overlay: &mut CaptureOverlay, key: Key) {
        let disp = overlay.dispatcher.clone();
        let ev = KeyEvent {
            key,
            mods: Mods::default(),
        };
        let _ = overlay.on_key(ev.clone(), true, false, &disp);
        let _ = overlay.on_key(ev, false, false, &disp);
        step_overlay(overlay);
    }

    fn region_snapshot(
        overlay: &mut CaptureOverlay,
    ) -> (CaptureTargetKind, bool, bool, Option<CaptureTarget>, bool) {
        let mut snap = (CaptureTargetKind::Region, false, false, None, false);
        overlay.inner.cpu_runtime_mut().inspect_state(|st| {
            snap = (
                st.target_kind,
                st.selection.is_none(),
                st.region_too_small(),
                st.resolved_target(),
                st.can_commit(),
            );
        });
        snap
    }

    fn assert_undersized_region_blocked(
        overlay: &mut CaptureOverlay,
        rx: &std::sync::mpsc::Receiver<ShellAction>,
    ) {
        assert_eq!(
            region_snapshot(overlay),
            (CaptureTargetKind::Region, true, true, None, false)
        );
        let texts = overlay_texts(overlay);
        let has_min_hint = texts.iter().any(|t| t.contains("Select at least 8 × 8"));
        let has_fs_hint = texts.iter().any(|t| t.contains("Enter for full screen"));
        assert_eq!(
            (has_min_hint, has_fs_hint, cta_disabled(overlay)),
            (true, false, true)
        );

        click_overlay_key(overlay, "cap-cta-go");
        press_overlay_key(overlay, Key::Enter);
        press_overlay_key(overlay, Key::Text(" ".to_owned()));
        assert!(rx.try_iter().next().is_none());
    }

    fn decode_record_target(rx: &std::sync::mpsc::Receiver<ShellAction>) -> CaptureTarget {
        let actions: Vec<ShellAction> = rx.try_iter().collect();
        assert_eq!(actions.len(), 2);
        let ShellAction::CaptureRequest { action, args_json } = &actions[1] else {
            panic!("expected CaptureRequest, got {:?}", actions[1]);
        };
        assert_eq!(action, "record-start");
        let parsed: CaptureAction = serde_json::from_str(args_json).expect("decode CaptureAction");
        let CaptureAction::RecordStart { target, .. } = parsed else {
            panic!("expected RecordStart, got {parsed:?}");
        };
        target
    }

    fn new_video_overlay() -> (CaptureOverlay, std::sync::mpsc::Receiver<ShellAction>) {
        let (tx, rx) = std::sync::mpsc::channel();
        let disp = ShellDispatcher::from_mpsc(tx);
        let mut overlay = CaptureOverlay::new(disp).expect("create CaptureOverlay");
        overlay.set_visible(true);
        overlay.set_viewport((1920.0, 1080.0), 1.0);
        let _ = overlay.inner.cpu_runtime_mut().update_state(|st, _tx| {
            st.open_with_mode(CaptureOverlayMode::Video);
            true
        });
        step_overlay(&mut overlay);
        let disp2 = overlay.dispatcher.clone();
        overlay
            .inner
            .cpu_runtime_mut()
            .inspect_state(|st| st.drain_actions(&disp2));
        let _ = rx.try_iter().count();
        (overlay, rx)
    }

    #[test]
    fn initial_region_mode_requires_explicit_screen_choice() {
        let (mut overlay, rx) = new_video_overlay();
        assert_eq!(
            region_snapshot(&mut overlay),
            (CaptureTargetKind::Region, true, false, None, false)
        );
        assert!(cta_disabled(&overlay));
        let texts = overlay_texts(&overlay);
        assert!(texts.iter().any(|t| t == "Drag to select a region"));
        assert!(
            texts
                .iter()
                .any(|t| t == "To record the full screen, press")
        );
        assert!(texts.iter().any(|t| t == "3"));
        assert!(texts.iter().any(|t| t == "Enter"));
        assert!(texts.iter().any(|t| t == "Record region"));

        click_overlay_key(&mut overlay, "cap-cta-go");
        press_overlay_key(&mut overlay, Key::Enter);
        press_overlay_key(&mut overlay, Key::Text(" ".to_owned()));
        assert!(rx.try_iter().next().is_none());

        press_overlay_key(&mut overlay, Key::Text("3".to_owned()));
        assert_eq!(
            region_snapshot(&mut overlay),
            (
                CaptureTargetKind::FullScreen,
                true,
                false,
                Some(CaptureTarget::FullScreen),
                true,
            )
        );
        assert!(!cta_disabled(&overlay));
        assert!(overlay_texts(&overlay).iter().any(|t| t == "Record screen"));

        press_overlay_key(&mut overlay, Key::Enter);
        assert_eq!(decode_record_target(&rx), CaptureTarget::FullScreen);
    }

    #[test]
    fn photo_region_mode_blocks_silent_full_screen_and_updates_copy() {
        let (mut overlay, rx) = new_video_overlay();
        press_overlay_key(&mut overlay, Key::Text("s".to_owned()));
        let disp = overlay.dispatcher.clone();
        overlay
            .inner
            .cpu_runtime_mut()
            .inspect_state(|st| st.drain_actions(&disp));
        let _ = rx.try_iter().count();

        let texts = overlay_texts(&overlay);
        assert!(
            texts
                .iter()
                .any(|t| t == "To capture the full screen, press")
        );
        assert!(texts.iter().any(|t| t == "Capture region"));
        assert!(cta_disabled(&overlay));

        press_overlay_key(&mut overlay, Key::Enter);
        assert!(rx.try_iter().next().is_none());

        press_overlay_key(&mut overlay, Key::Text("3".to_owned()));
        assert!(!cta_disabled(&overlay));
        assert!(
            overlay_texts(&overlay)
                .iter()
                .any(|t| t == "Capture screen")
        );
        press_overlay_key(&mut overlay, Key::Enter);
        let actions: Vec<ShellAction> = rx.try_iter().collect();
        assert_eq!(actions.len(), 2);
        let ShellAction::CaptureRequest { action, args_json } = &actions[1] else {
            panic!("expected CaptureRequest, got {:?}", actions[1]);
        };
        assert_eq!(action, "screenshot");
        let parsed: CaptureAction = serde_json::from_str(args_json).expect("decode CaptureAction");
        assert!(matches!(
            parsed,
            CaptureAction::Screenshot {
                target: CaptureTarget::FullScreen,
                ..
            }
        ));
    }

    #[test]
    fn window_mode_refuses_silent_full_screen_without_valid_target() {
        let (mut overlay, rx) = new_video_overlay();
        press_overlay_key(&mut overlay, Key::Text("2".to_owned()));
        assert_eq!(
            region_snapshot(&mut overlay),
            (CaptureTargetKind::Window, true, false, None, false)
        );
        assert!(cta_disabled(&overlay));
        let texts = overlay_texts(&overlay);
        assert!(texts.iter().any(|t| t == "No windows on this workspace"));
        assert!(texts.iter().any(|t| t == "Record window"));

        click_overlay_key(&mut overlay, "cap-cta-go");
        press_overlay_key(&mut overlay, Key::Enter);
        overlay.on_pointer_button(100.0, 100.0, PointerButton::Primary, true);
        overlay.on_pointer_button(100.0, 100.0, PointerButton::Primary, false);
        assert!(rx.try_iter().next().is_none());

        let _ = overlay.inner.cpu_runtime_mut().update_state(|st, _tx| {
            st.hovered_window_id = Some(999);
            st.active_windows = vec![WindowSummary {
                id: 10,
                app_id: "foot".to_owned(),
                title: "Term".to_owned(),
                workspace_id: 1,
                focused: false,
                geometry: [20, 40, 600, 500],
                ..WindowSummary::default()
            }];
            true
        });
        step_overlay(&mut overlay);
        assert_eq!(
            region_snapshot(&mut overlay),
            (CaptureTargetKind::Window, true, false, None, false)
        );
        assert!(cta_disabled(&overlay));

        overlay.on_pointer_move(100.0, 100.0);
        step_overlay(&mut overlay);
        assert_eq!(
            region_snapshot(&mut overlay),
            (
                CaptureTargetKind::Window,
                true,
                false,
                Some(CaptureTarget::Window { id: 10 }),
                true,
            )
        );
        assert!(!cta_disabled(&overlay));
        press_overlay_key(&mut overlay, Key::Enter);
        assert_eq!(decode_record_target(&rx), CaptureTarget::Window { id: 10 });
    }

    #[test]
    fn undersized_region_drag_blocks_video_and_screenshot_commit() {
        let (mut overlay, rx) = new_video_overlay();
        drag_region(&mut overlay, (100.0, 100.0), (107.0, 200.0));
        assert_undersized_region_blocked(&mut overlay, &rx);

        press_overlay_key(&mut overlay, Key::Text("1".to_owned()));
        assert_undersized_region_blocked(&mut overlay, &rx);

        let _ = overlay.inner.cpu_runtime_mut().update_state(|st, _tx| {
            st.set_mode(CaptureOverlayMode::Screenshot);
            assert_eq!((st.resolved_target(), st.can_commit()), (None, false));
            st.set_mode(CaptureOverlayMode::Video);
            true
        });
        step_overlay(&mut overlay);
        let _ = rx.try_iter().count();

        drag_region(&mut overlay, (200.0, 200.0), (300.0, 207.0));
        assert_undersized_region_blocked(&mut overlay, &rx);
    }

    #[test]
    fn valid_8x8_region_and_screen_choice_recover_after_undersized_drag() {
        let (mut overlay, rx) = new_video_overlay();
        drag_region(&mut overlay, (100.0, 100.0), (107.0, 200.0));
        assert_undersized_region_blocked(&mut overlay, &rx);

        drag_region(&mut overlay, (300.0, 300.0), (308.0, 308.0));
        let expected_8x8 = CaptureTarget::Region {
            x: 300,
            y: 300,
            width: 8,
            height: 8,
        };
        assert_eq!(
            region_snapshot(&mut overlay),
            (
                CaptureTargetKind::Region,
                false,
                false,
                Some(expected_8x8),
                true,
            )
        );
        press_overlay_key(&mut overlay, Key::Enter);
        assert_eq!(decode_record_target(&rx), expected_8x8);
    }

    #[test]
    fn undersized_drag_after_valid_region_disables_record_until_screen_selected() {
        let (mut overlay, rx) = new_video_overlay();
        drag_region(&mut overlay, (400.0, 400.0), (408.0, 408.0));
        drag_region(&mut overlay, (500.0, 500.0), (507.0, 600.0));
        assert_undersized_region_blocked(&mut overlay, &rx);

        drag_region(&mut overlay, (400.0, 400.0), (408.0, 408.0));
        click_overlay_key(&mut overlay, "cap-cta-go");
        assert_eq!(
            decode_record_target(&rx),
            CaptureTarget::Region {
                x: 400,
                y: 400,
                width: 8,
                height: 8,
            }
        );

        drag_region(&mut overlay, (100.0, 100.0), (107.0, 200.0));
        assert_undersized_region_blocked(&mut overlay, &rx);
        click_overlay_key(&mut overlay, "cap-target-screen");
        assert_eq!(
            region_snapshot(&mut overlay),
            (
                CaptureTargetKind::FullScreen,
                true,
                false,
                Some(CaptureTarget::FullScreen),
                true,
            )
        );
    }

    #[test]
    fn active_undersized_drag_and_reopen_state_transitions() {
        let mut st = CaptureOverlayState {
            viewport: (1920.0, 1080.0),
            ..CaptureOverlayState::default()
        };
        st.on_canvas_pointer_button(100.0, 100.0, PointerButton::Primary, true);
        st.on_canvas_pointer_move(107.0, 200.0);
        let handled = st.handle_key(&KeyEvent {
            key: Key::Enter,
            mods: Mods::default(),
        });
        assert_eq!(
            (handled, st.resolved_target(), st.can_commit()),
            (true, None, false)
        );
        assert!(st.pending_actions.lock().expect("actions").is_empty());

        st.on_canvas_pointer_button(107.0, 200.0, PointerButton::Primary, false);
        assert_eq!((st.region_too_small(), st.resolved_target()), (true, None));
        st.open_with_mode(CaptureOverlayMode::Screenshot);
        assert_eq!(
            (st.region_too_small(), st.resolved_target(), st.can_commit()),
            (false, None, false)
        );
    }

    fn element_rect(overlay: &CaptureOverlay, key: &str) -> [f32; 4] {
        overlay
            .inner
            .cpu_runtime()
            .runtime()
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("element `{key}` not found"))
            .rect
    }

    fn runtime_cursor(overlay: &CaptureOverlay) -> rune::Cursor {
        overlay.inner.cpu_runtime().runtime().cursor()
    }

    fn assert_badge_in_viewport(overlay: &CaptureOverlay, (vw, vh): (f32, f32), label: &str) {
        let rect @ [bx, by, bw, bh] = element_rect(overlay, "capture-dim-badge");
        assert!(
            bw > 1.0 && bh > 1.0,
            "{label}: badge has empty rect {rect:?}"
        );
        assert!(
            bx >= 0.0 && by >= 0.0 && bx + bw <= vw + 0.5 && by + bh <= vh + 0.5,
            "{label}: badge {rect:?} leaves viewport ({vw}, {vh})"
        );
    }

    fn drag_pointer(
        overlay: &mut CaptureOverlay,
        (x0, y0): (f32, f32),
        (x1, y1): (f32, f32),
    ) -> Option<CaptureTarget> {
        overlay.on_pointer_move(x0, y0);
        overlay.on_pointer_button(x0, y0, PointerButton::Primary, true);
        overlay.on_pointer_move(x1, y1);
        overlay.on_pointer_button(x1, y1, PointerButton::Primary, false);
        step_overlay(overlay);
        region_snapshot(overlay).3
    }

    #[test]
    fn corner_handles_resize_with_stationary_opposite_corner_and_interior_moves() {
        let (mut overlay, _rx) = new_video_overlay();
        drag_region(&mut overlay, (100.0, 100.0), (310.0, 230.0));

        // Issue #396 repro: 1px inside upper-left handle dragged by (20, 20).
        let target = drag_pointer(&mut overlay, (101.0, 101.0), (121.0, 121.0));
        assert_eq!(
            target,
            Some(CaptureTarget::Region {
                x: 120,
                y: 120,
                width: 190,
                height: 110,
            })
        );

        // Top-right corner keeps bottom-left (120, 230) stationary.
        let target = drag_pointer(&mut overlay, (310.0, 120.0), (340.0, 100.0));
        assert_eq!(
            target,
            Some(CaptureTarget::Region {
                x: 120,
                y: 100,
                width: 220,
                height: 130,
            })
        );

        // Bottom-left corner keeps top-right (340, 100) stationary.
        let target = drag_pointer(&mut overlay, (120.0, 230.0), (100.0, 260.0));
        assert_eq!(
            target,
            Some(CaptureTarget::Region {
                x: 100,
                y: 100,
                width: 240,
                height: 160,
            })
        );

        // Bottom-right corner keeps top-left (100, 100) stationary.
        let target = drag_pointer(&mut overlay, (340.0, 260.0), (320.0, 240.0));
        assert_eq!(
            target,
            Some(CaptureTarget::Region {
                x: 100,
                y: 100,
                width: 220,
                height: 140,
            })
        );

        // Interior drag moves the region while preserving size.
        let target = drag_pointer(&mut overlay, (210.0, 170.0), (240.0, 190.0));
        assert_eq!(
            target,
            Some(CaptureTarget::Region {
                x: 130,
                y: 120,
                width: 220,
                height: 140,
            })
        );

        // Handle grab slightly outside the rect edge resizes instead of creating a new selection.
        let target = drag_pointer(&mut overlay, (128.0, 118.0), (108.0, 98.0));
        assert_eq!(
            target,
            Some(CaptureTarget::Region {
                x: 110,
                y: 100,
                width: 240,
                height: 160,
            })
        );
    }

    #[test]
    fn corner_resize_handles_expose_directional_cursors() {
        let (mut overlay, _rx) = new_video_overlay();
        drag_region(&mut overlay, (100.0, 100.0), (310.0, 230.0));

        for (x, y, expected) in [
            (100.0, 100.0, rune::Cursor::ResizeNwse),
            (310.0, 100.0, rune::Cursor::ResizeNesw),
            (100.0, 230.0, rune::Cursor::ResizeNesw),
            (310.0, 230.0, rune::Cursor::ResizeNwse),
            (200.0, 165.0, rune::Cursor::Move),
            (40.0, 40.0, rune::Cursor::Crosshair),
        ] {
            overlay.on_pointer_move(x, y);
            assert_eq!(runtime_cursor(&overlay), expected, "cursor at ({x}, {y})");
        }

        // Active resize holds the diagonal cursor across the interior.
        overlay.on_pointer_move(101.0, 101.0);
        overlay.on_pointer_button(101.0, 101.0, PointerButton::Primary, true);
        overlay.on_pointer_move(180.0, 160.0);
        step_overlay(&mut overlay);
        assert_eq!(runtime_cursor(&overlay), rune::Cursor::ResizeNwse);
        overlay.on_pointer_button(180.0, 160.0, PointerButton::Primary, false);
        step_overlay(&mut overlay);
        assert_eq!(runtime_cursor(&overlay), rune::Cursor::ResizeNwse);

        // Active interior move holds the grabbing cursor and keeps Move after release
        // even when the pre-drag coordinate is outside the moved selection.
        overlay.on_pointer_move(240.0, 195.0);
        overlay.on_pointer_button(240.0, 195.0, PointerButton::Primary, true);
        overlay.on_pointer_move(400.0, 355.0);
        step_overlay(&mut overlay);
        assert_eq!(runtime_cursor(&overlay), rune::Cursor::Grabbing);
        overlay.on_pointer_button(400.0, 355.0, PointerButton::Primary, false);
        step_overlay(&mut overlay);
        assert_eq!(runtime_cursor(&overlay), rune::Cursor::Move);
    }

    #[test]
    fn corner_resize_flip_and_undersized_reject() {
        let mut st = CaptureOverlayState {
            viewport: (1920.0, 1080.0),
            ..CaptureOverlayState::default()
        };
        st.on_canvas_pointer_button(100.0, 100.0, PointerButton::Primary, true);
        st.on_canvas_pointer_move(200.0, 200.0);
        st.on_canvas_pointer_button(200.0, 200.0, PointerButton::Primary, false);

        // Dragging TL past BR keeps (200, 200) stationary and flips cleanly.
        st.on_canvas_pointer_button(100.0, 100.0, PointerButton::Primary, true);
        st.on_canvas_pointer_move(250.0, 260.0);
        st.on_canvas_pointer_button(250.0, 260.0, PointerButton::Primary, false);
        assert_eq!(
            st.resolved_target(),
            Some(CaptureTarget::Region {
                x: 200,
                y: 200,
                width: 50,
                height: 60,
            })
        );

        // Shrinking below 8x8 marks region_too_small and blocks commit.
        st.on_canvas_pointer_button(250.0, 260.0, PointerButton::Primary, true);
        st.on_canvas_pointer_move(204.0, 204.0);
        st.on_canvas_pointer_button(204.0, 204.0, PointerButton::Primary, false);
        assert_eq!((st.region_too_small(), st.resolved_target()), (true, None));
    }

    #[test]
    fn minimum_8x8_selection_in_every_corner_keeps_badge_onscreen_and_handles_resizable() {
        let (mut overlay, _rx) = new_video_overlay();
        let vp @ (vw, vh) = (1920.0, 1080.0);

        for (label, x, y) in [
            ("right-edge", vw - 10.0, 100.0),
            ("top-left", 2.0, 2.0),
            ("top-right", vw - 10.0, 2.0),
            ("bottom-left", 2.0, vh - 10.0),
            ("bottom-right", vw - 10.0, vh - 10.0),
        ] {
            drag_region(&mut overlay, (x, y), (x + 8.0, y + 8.0));
            step_overlay(&mut overlay);
            assert_badge_in_viewport(&overlay, vp, label);
        }

        // Verify all four corner handles on a centered 8x8 region resize independently.
        for (corner, end, expected) in [
            ((500.0, 500.0), (490.0, 490.0), (490, 490, 18, 18)),
            ((508.0, 500.0), (518.0, 490.0), (500, 490, 18, 18)),
            ((500.0, 508.0), (490.0, 518.0), (490, 500, 18, 18)),
            ((508.0, 508.0), (518.0, 518.0), (500, 500, 18, 18)),
        ] {
            let _ = overlay.inner.cpu_runtime_mut().update_state(|st, _tx| {
                st.selection = None;
                st.region_too_small = false;
                true
            });
            drag_region(&mut overlay, (500.0, 500.0), (508.0, 508.0));
            assert_eq!(
                drag_pointer(&mut overlay, corner, end),
                Some(CaptureTarget::Region {
                    x: expected.0,
                    y: expected.1,
                    width: expected.2,
                    height: expected.3,
                })
            );
        }
    }

    #[test]
    fn long_window_title_on_right_stays_inside_viewport() {
        let (mut overlay, _rx) = new_video_overlay();
        for (label, vp, geom) in [
            ("right-window", (1920.0, 1080.0), [1400, 40, 520, 1000]),
            ("full-height-right", (1920.0, 1080.0), [1600, 0, 320, 1080]),
            ("narrow-viewport", (480.0, 320.0), [240, 20, 240, 280]),
        ] {
            overlay.set_viewport(vp, 1.0);
            let _ = overlay.inner.cpu_runtime_mut().update_state(|st, _tx| {
                st.set_target_kind(CaptureTargetKind::Window);
                st.active_windows = vec![WindowSummary {
                    id: 7,
                    app_id: "firefox".to_owned(),
                    title: "LongTitle ".repeat(28),
                    workspace_id: 1,
                    focused: true,
                    geometry: geom,
                    ..WindowSummary::default()
                }];
                st.hovered_window_id = Some(7);
                true
            });
            step_overlay(&mut overlay);
            step_overlay(&mut overlay);
            assert_badge_in_viewport(&overlay, vp, label);
        }
    }
}
