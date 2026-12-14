//! Interactive fullscreen Rune screen & video capture overlay (`panel_id = "capture-overlay"`).
//!
//! Renders over the active output (`SurfaceLayer::Overlay`, `KeyboardMode::Exclusive` while
//! visible) and supports:
//! - **Region** click-and-drag selection with 4 dark surround scrim rects framing a crystal-clear
//!   cutout, corner drag handles, live monospace `W × H` badge, drag-to-reposition inside an
//!   existing selection, and arrow / `Shift+Arrow` keyboard nudging.
//! - **Window** hover-picking driven by live compositor [`WindowSummary::geometry`] rectangles on
//!   the active workspace, displaying an app/title badge and capturing on click.
//! - **Full Screen** capture mode with perimeter highlight and one-click / `Enter` confirmation.
//! - Floating bottom-center frosted toolbar switching Screenshot / Video, target mode, cursor
//!   inclusion, audio source (`Off` / `System` / `Mic` / `Both`), and recording FPS (`60` / `30`).

use std::os::fd::BorrowedFd;
use std::sync::{Arc, Mutex};

use kylver_kit::icons::{IconName, icon_el};
use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::{PanelStyle, resolve_pill_radius};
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
use rune::{
    Color, Cursor, Cx, El, Family, Key, KeyEvent, KeyModifierState, Mods, PointerButton, TextStyle,
    Tx, col, el, row, text,
};

/// Slices subscribed to by [`CaptureOverlay`].
pub const CAPTURE_OVERLAY_SLICES: &[ServiceSlice] = &[
    ServiceSlice::Compositor,
    ServiceSlice::Capture,
    ServiceSlice::Theme,
];

/// Minimum selection edge length (logical pixels) treated as an intentional region drag.
const MIN_REGION_EXTENT_PX: f32 = 8.0;
/// Bottom margin above the screen edge for the floating capture toolbar.
const TOOLBAR_BOTTOM_MARGIN: f32 = 28.0;
/// Toolbar height in logical pixels (used as fallback hit-box before first layout pass).
const TOOLBAR_HEIGHT: f32 = 48.0;
/// Fallback hit-box width before the first Rune layout pass records `toolbar_rect`.
const TOOLBAR_FALLBACK_HIT_WIDTH: f32 = 960.0;

/// Interactive capture target selection mode in [`CaptureOverlay`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CaptureTargetKind {
    /// Drag a rectangular region on screen.
    #[default]
    Region,
    /// Hover and click a managed window on the active workspace.
    Window,
    /// Capture the full active output.
    FullScreen,
}

/// Interactive state backing [`CaptureOverlay`].
#[derive(Clone, Debug)]
pub struct CaptureOverlayState {
    /// Screenshot vs Video recording mode.
    pub mode: CaptureOverlayMode,
    /// Region vs Window vs FullScreen target selection mode.
    pub target_kind: CaptureTargetKind,
    /// Whether to include the compositor cursor in the capture.
    pub include_cursor: bool,
    /// Whether screenshots should be copied to the Wayland clipboard.
    pub copy_to_clipboard: bool,
    /// Audio capture source for Video recordings.
    pub audio: CaptureAudioMode,
    /// Target FPS for Video recordings (`30` or `60`).
    pub fps: u32,
    /// Active dragged region `[x, y, width, height]` in logical pixels.
    pub selection: Option<[f32; 4]>,
    /// Pointer start coordinate while actively dragging a new selection box.
    drag_start: Option<(f32, f32)>,
    /// Pointer offset from selection top-left while dragging an existing selection box.
    move_offset: Option<(f32, f32)>,
    /// Current logical pointer coordinates on the overlay surface.
    pub pointer_pos: (f32, f32),
    /// Logical viewport dimensions `(width, height)`.
    pub viewport: (f32, f32),
    /// Exact layout rectangle `[x, y, width, height]` of the floating toolbar pill recorded by Rune.
    pub toolbar_rect: Option<[f32; 4]>,
    /// Currently active workspace ID from the latest compositor snapshot.
    pub active_workspace: u32,
    /// Whether global compositor overview is currently active behind the overlay.
    pub overview_active: bool,
    /// Open windows on the active workspace (with live compositor geometries).
    pub active_windows: Vec<WindowSummary>,
    /// Currently hovered window ID when in [`CaptureTargetKind::Window`] mode.
    pub hovered_window_id: Option<u64>,
    /// Resolved semantic theme look.
    pub look: KylverLook,
    /// Pending [`ShellAction`] queue drained into [`ShellDispatcher`].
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
            drag_start: None,
            move_offset: None,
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

impl CaptureOverlayState {
    /// Applies a reactive [`SurfaceContext`] snapshot to this overlay state.
    pub fn apply_context(&mut self, ctx: &SurfaceContext) -> bool {
        self.apply_context_with_tx(ctx, None)
    }

    /// Applies a reactive [`SurfaceContext`] snapshot and live-syncs Rune font families via `tx`
    /// whenever theme typography families change.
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
        if w.is_finite() && w >= 1.0 && h.is_finite() && h >= 1.0 {
            self.viewport = (w, h);
        }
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
        true
    }

    /// Resets transient selection drag state when the overlay opens with `mode`.
    pub fn open_with_mode(&mut self, mode: CaptureOverlayMode) {
        self.mode = mode;
        self.include_cursor = matches!(mode, CaptureOverlayMode::Video);
        if self.overview_active && self.target_kind == CaptureTargetKind::Window {
            self.target_kind = CaptureTargetKind::Region;
        }
        self.selection = None;
        self.drag_start = None;
        self.move_offset = None;
        self.refresh_hovered_window();
        self.push_overlay_mode(mode);
    }

    /// Switches between Screenshot and Video capture modes.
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

    /// Switches target selection mode (`Region`, `Window`, `FullScreen`).
    pub fn set_target_kind(&mut self, kind: CaptureTargetKind) {
        let kind = if self.overview_active && kind == CaptureTargetKind::Window {
            CaptureTargetKind::Region
        } else {
            kind
        };
        self.target_kind = kind;
        self.drag_start = None;
        self.move_offset = None;
        if kind != CaptureTargetKind::Region {
            self.selection = None;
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

    /// Cycles audio mode (`None` -> `System` -> `Mic` -> `Both` -> `None`).
    pub fn cycle_audio(&mut self) {
        self.audio = match self.audio {
            CaptureAudioMode::None => CaptureAudioMode::System,
            CaptureAudioMode::System => CaptureAudioMode::Mic,
            CaptureAudioMode::Mic => CaptureAudioMode::Both,
            CaptureAudioMode::Both => CaptureAudioMode::None,
        };
    }

    /// Returns `true` if system/desktop audio is enabled for recordings.
    #[must_use]
    pub const fn system_audio_enabled(&self) -> bool {
        matches!(
            self.audio,
            CaptureAudioMode::System | CaptureAudioMode::Both
        )
    }

    /// Returns `true` if microphone audio is enabled for recordings.
    #[must_use]
    pub const fn mic_audio_enabled(&self) -> bool {
        matches!(self.audio, CaptureAudioMode::Mic | CaptureAudioMode::Both)
    }

    /// Independently toggles system/desktop audio while preserving microphone toggle state.
    pub fn toggle_system_audio(&mut self) {
        self.audio = match self.audio {
            CaptureAudioMode::None => CaptureAudioMode::System,
            CaptureAudioMode::System => CaptureAudioMode::None,
            CaptureAudioMode::Mic => CaptureAudioMode::Both,
            CaptureAudioMode::Both => CaptureAudioMode::Mic,
        };
    }

    /// Independently toggles microphone audio while preserving system audio toggle state.
    pub fn toggle_mic_audio(&mut self) {
        self.audio = match self.audio {
            CaptureAudioMode::None => CaptureAudioMode::Mic,
            CaptureAudioMode::Mic => CaptureAudioMode::None,
            CaptureAudioMode::System => CaptureAudioMode::Both,
            CaptureAudioMode::Both => CaptureAudioMode::System,
        };
    }

    /// Toggles copying captured screenshots to the Wayland clipboard.
    pub fn toggle_clipboard(&mut self) {
        self.copy_to_clipboard = !self.copy_to_clipboard;
    }

    /// Toggles recording frame rate between 60 FPS and 30 FPS.
    pub fn toggle_fps(&mut self) {
        self.fps = if self.fps >= 60 { 30 } else { 60 };
    }

    /// Returns `true` if logical point `(x, y)` lies over the floating bottom toolbar.
    #[must_use]
    pub fn is_over_toolbar(&self, x: f32, y: f32) -> bool {
        if let Some([tx, ty, tw, th]) = self.toolbar_rect
            && tw > 1.0
            && th > 1.0
        {
            const PAD: f32 = 4.0;
            return x >= tx - PAD && x <= tx + tw + PAD && y >= ty - PAD && y <= ty + th + PAD;
        }
        let (vw, vh) = self.viewport;
        let bar_w = TOOLBAR_FALLBACK_HIT_WIDTH.min((vw - 24.0).max(200.0));
        let left = (vw - bar_w) * 0.5;
        let top = vh - TOOLBAR_BOTTOM_MARGIN - TOOLBAR_HEIGHT - 8.0;
        let bottom = vh - TOOLBAR_BOTTOM_MARGIN + 8.0;
        x >= left && x <= left + bar_w && y >= top && y <= bottom
    }

    /// Handles raw pointer movement across the fullscreen overlay canvas. Returns `true` if state
    /// changed and requires redraw.
    pub fn on_canvas_pointer_move(&mut self, x: f32, y: f32) -> bool {
        let (vw, vh) = self.viewport;
        let cx = x.clamp(0.0, vw);
        let cy = y.clamp(0.0, vh);
        self.pointer_pos = (cx, cy);

        if let Some((sx, sy)) = self.drag_start {
            let x0 = sx.min(cx);
            let y0 = sy.min(cy);
            let w = (cx - sx).abs();
            let h = (cy - sy).abs();
            self.selection = Some([x0, y0, w, h]);
            return true;
        }

        if let Some((ox, oy)) = self.move_offset
            && let Some([_, _, w, h]) = self.selection
        {
            let nx = (cx - ox).clamp(0.0, (vw - w).max(0.0));
            let ny = (cy - oy).clamp(0.0, (vh - h).max(0.0));
            self.selection = Some([nx, ny, w, h]);
            return true;
        }

        if self.target_kind == CaptureTargetKind::Window {
            return self.refresh_hovered_window();
        }
        false
    }

    /// Handles raw pointer button press/release on the overlay canvas (outside the toolbar).
    /// Returns `true` if visual state changed.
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
            CaptureTargetKind::Region => {
                if pressed {
                    if let Some([rx, ry, rw, rh]) = self.selection
                        && rw >= MIN_REGION_EXTENT_PX
                        && rh >= MIN_REGION_EXTENT_PX
                        && cx >= rx
                        && cx <= rx + rw
                        && cy >= ry
                        && cy <= ry + rh
                    {
                        self.move_offset = Some((cx - rx, cy - ry));
                        self.drag_start = None;
                        return true;
                    }
                    self.move_offset = None;
                    self.drag_start = Some((cx, cy));
                    self.selection = Some([cx, cy, 0.0, 0.0]);
                    true
                } else {
                    let was_dragging = self.drag_start.take().is_some();
                    let was_moving = self.move_offset.take().is_some();
                    if was_dragging
                        && let Some([_, _, w, h]) = self.selection
                        && (w < MIN_REGION_EXTENT_PX || h < MIN_REGION_EXTENT_PX)
                    {
                        self.selection = None;
                    }
                    was_dragging || was_moving
                }
            }
            CaptureTargetKind::Window => {
                if pressed {
                    self.refresh_hovered_window();
                    if self.hovered_window_id.is_some() {
                        self.commit_capture();
                        return true;
                    }
                }
                false
            }
            CaptureTargetKind::FullScreen => {
                if pressed {
                    self.commit_capture();
                    return true;
                }
                false
            }
        }
    }

    /// Handles overlay keyboard shortcuts (`Escape`, `Enter`, `1`/`2`/`3`, `s`/`v`, `c`, `a`, arrow
    /// nudging).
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
            Key::Left | Key::Right | Key::Up | Key::Down => {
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

    /// Resolves the active [`CaptureTarget`], closes the overlay, and queues the compositor
    /// [`ShellAction::CaptureRequest`].
    pub fn commit_capture(&mut self) {
        let target = self.resolved_target();
        let (action_tag, capture_action) = match self.mode {
            CaptureOverlayMode::Screenshot => (
                "screenshot",
                CaptureAction::Screenshot {
                    target,
                    include_cursor: self.include_cursor,
                    copy_to_clipboard: self.copy_to_clipboard,
                    save_path: None,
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

    /// Resolves the concrete [`CaptureTarget`] for the current selection or hover state.
    #[must_use]
    pub fn resolved_target(&self) -> CaptureTarget {
        match self.target_kind {
            CaptureTargetKind::Region => {
                if let Some([x, y, w, h]) = self.selection
                    && w >= MIN_REGION_EXTENT_PX
                    && h >= MIN_REGION_EXTENT_PX
                {
                    CaptureTarget::Region {
                        x: x.round() as i32,
                        y: y.round() as i32,
                        width: (w.round() as u32).max(1),
                        height: (h.round() as u32).max(1),
                    }
                } else {
                    CaptureTarget::FullScreen
                }
            }
            CaptureTargetKind::Window => {
                if let Some(id) = self.hovered_window_id {
                    CaptureTarget::Window { id }
                } else if let Some(focused) = self.active_windows.iter().find(|w| w.focused) {
                    CaptureTarget::Window { id: focused.id }
                } else {
                    CaptureTarget::FullScreen
                }
            }
            CaptureTargetKind::FullScreen => CaptureTarget::FullScreen,
        }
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
        let id = self.hovered_window_id?;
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

/// Interactive capture overlay panel driver wrapping [`RunePanelComponent<CaptureOverlayState>`]
/// with direct canvas pointer drag & window-hover routing.
pub struct CaptureOverlay {
    inner: RunePanelComponent<CaptureOverlayState>,
    dispatcher: ShellDispatcher,
    canvas_drag_active: bool,
}

impl CaptureOverlay {
    /// Creates a new hidden [`CaptureOverlay`] panel driver ready to mount on `ShellHost`.
    ///
    /// # Errors
    /// Returns [`PanelRuntimeError`] if creating the backing `memfd` ring fails.
    pub fn new(dispatcher: ShellDispatcher) -> Result<Self, PanelRuntimeError> {
        let spec = SurfaceSpec::capture_overlay();
        let mut inner =
            RunePanelComponent::new(spec, CaptureOverlayState::default(), render_overlay)?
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
                        state.drag_start = None;
                        state.move_offset = None;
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

    /// Returns the canonical panel identifier (`"capture-overlay"`).
    #[must_use]
    pub const fn panel_id() -> &'static str {
        CAPTURE_OVERLAY_SURFACE_ID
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
        let mut over_toolbar = false;
        let _ = self.inner.cpu_runtime_mut().update_state(|state, _tx| {
            over_toolbar = !self.canvas_drag_active && state.is_over_toolbar(x, y);
            if over_toolbar {
                state.pointer_pos = (x, y);
                false
            } else {
                state.on_canvas_pointer_move(x, y)
            }
        });
        if over_toolbar {
            self.inner.on_pointer_move(x, y);
        }
    }

    fn on_pointer_button(&mut self, x: f32, y: f32, button: PointerButton, pressed: bool) {
        let mut route_to_toolbar = false;
        let _ = self.inner.cpu_runtime_mut().update_state(|state, _tx| {
            if !self.canvas_drag_active && state.is_over_toolbar(x, y) {
                route_to_toolbar = true;
                false
            } else {
                if button == PointerButton::Primary
                    && state.target_kind == CaptureTargetKind::Region
                {
                    self.canvas_drag_active = pressed;
                }
                state.on_canvas_pointer_button(x, y, button, pressed)
            }
        });

        if route_to_toolbar {
            self.inner.on_pointer_button(x, y, button, pressed);
        } else {
            let disp = self.dispatcher.clone();
            self.inner
                .cpu_runtime_mut()
                .inspect_state(|state| state.drain_actions(&disp));
        }
    }

    fn on_pointer_scroll(&mut self, x: f32, y: f32, dx: f32, dy: f32) {
        self.inner.on_pointer_scroll(x, y, dx, dy);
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

fn render_overlay(state: &CaptureOverlayState, _cx: &mut Cx<CaptureOverlayState>) -> El {
    let look = &state.look;
    let (vw, vh) = state.viewport;
    let scrim = look.kit.alpha(look.bg_scrim, 0.52);
    let accent = if state.mode == CaptureOverlayMode::Video {
        look.border_danger
    } else {
        look.accent
    };

    let mut root = el()
        .key("capture-overlay-root")
        .w(vw)
        .h(vh)
        .cursor(match state.target_kind {
            CaptureTargetKind::Region => Cursor::Crosshair,
            CaptureTargetKind::Window | CaptureTargetKind::FullScreen => Cursor::Pointer,
        })
        .instant_changes();

    // 1. Cutout scrim & selection highlight according to target mode.
    match state.target_kind {
        CaptureTargetKind::Region => {
            if let Some([rx, ry, rw, rh]) = state.selection
                && rw >= 2.0
                && rh >= 2.0
            {
                root = push_cutout_scrim(root, vw, vh, rx, ry, rw, rh, scrim);
                root = push_selection_frame(
                    root,
                    rx,
                    ry,
                    rw,
                    rh,
                    accent,
                    &format!("{} × {}", rw.round() as u32, rh.round() as u32),
                    look,
                );
            } else {
                root = root
                    .child(
                        el().key("capture-scrim-full")
                            .absolute(0.0, 0.0)
                            .w(vw)
                            .h(vh)
                            .fill(scrim)
                            .instant_changes(),
                    )
                    .child(render_hint_pill(
                        vw,
                        vh,
                        "Drag to select region  •  Enter for full screen  •  Esc to cancel",
                        look,
                    ));
            }
        }
        CaptureTargetKind::Window => {
            if let Some(win) = state.hovered_window() {
                let [wx, wy, ww, wh] = win.geometry;
                let rx = wx as f32;
                let ry = wy as f32;
                let rw = ww as f32;
                let rh = wh as f32;
                let label = if win.title.is_empty() {
                    format!("{}  ({ww} × {wh})", win.app_id)
                } else {
                    format!("{}  •  {}  ({ww} × {wh})", win.app_id, win.title)
                };
                root = push_cutout_scrim(root, vw, vh, rx, ry, rw, rh, scrim);
                root = push_selection_frame(root, rx, ry, rw, rh, accent, &label, look);
            } else {
                root = root
                    .child(
                        el().key("capture-scrim-window-empty")
                            .absolute(0.0, 0.0)
                            .w(vw)
                            .h(vh)
                            .fill(scrim)
                            .instant_changes(),
                    )
                    .child(render_hint_pill(
                        vw,
                        vh,
                        "No windows on active workspace  •  Click or press Enter for full screen",
                        look,
                    ));
            }
        }
        CaptureTargetKind::FullScreen => {
            root = root
                .child(
                    el().key("capture-fullscreen-frame")
                        .absolute(0.0, 0.0)
                        .w(vw)
                        .h(vh)
                        .border(3.0, accent)
                        .instant_changes(),
                )
                .child(render_hint_pill(
                    vw,
                    vh,
                    &format!(
                        "Full Screen ({} × {})  •  Click anywhere or press Enter",
                        vw.round() as u32,
                        vh.round() as u32
                    ),
                    look,
                ));
        }
    }

    // 2. Floating bottom-center frosted toolbar.
    root = root.child(render_toolbar(state, vw, vh, accent, look));
    root
}

#[expect(
    clippy::too_many_arguments,
    reason = "cutout scrim viewport bounds, inner selection rect, and scrim color"
)]
fn push_cutout_scrim(
    root: El,
    vw: f32,
    vh: f32,
    rx: f32,
    ry: f32,
    rw: f32,
    rh: f32,
    scrim: Color,
) -> El {
    let x0 = rx.clamp(0.0, vw);
    let y0 = ry.clamp(0.0, vh);
    let x1 = (rx + rw).clamp(x0, vw);
    let y1 = (ry + rh).clamp(y0, vh);
    let mid_h = (y1 - y0).max(0.0);

    let mut out = root;
    if y0 > 0.0 {
        out = out.child(
            el().key("capture-scrim-top")
                .absolute(0.0, 0.0)
                .w(vw)
                .h(y0)
                .fill(scrim)
                .instant_changes(),
        );
    }
    if y1 < vh {
        out = out.child(
            el().key("capture-scrim-bottom")
                .absolute(0.0, y1)
                .w(vw)
                .h((vh - y1).max(0.0))
                .fill(scrim)
                .instant_changes(),
        );
    }
    if x0 > 0.0 && mid_h > 0.0 {
        out = out.child(
            el().key("capture-scrim-left")
                .absolute(0.0, y0)
                .w(x0)
                .h(mid_h)
                .fill(scrim)
                .instant_changes(),
        );
    }
    if x1 < vw && mid_h > 0.0 {
        out = out.child(
            el().key("capture-scrim-right")
                .absolute(x1, y0)
                .w((vw - x1).max(0.0))
                .h(mid_h)
                .fill(scrim)
                .instant_changes(),
        );
    }
    out
}

#[expect(
    clippy::too_many_arguments,
    reason = "selection frame coordinates, accent color, badge label, and theme look"
)]
fn push_selection_frame(
    root: El,
    rx: f32,
    ry: f32,
    rw: f32,
    rh: f32,
    accent: Color,
    badge_text: &str,
    look: &KylverLook,
) -> El {
    let handle_sz = 8.0;
    let half = handle_sz * 0.5;
    let badge_y = if ry >= 32.0 { ry - 28.0 } else { ry + 8.0 };
    let badge_x = (rx + 2.0).max(8.0);

    let badge = el()
        .key("capture-dim-badge")
        .absolute(badge_x, badge_y)
        .px(8.0)
        .py(3.0)
        .radius(6.0)
        .fill(look.bg_overlay)
        .border(1.0, accent)
        .instant_changes()
        .child(
            text(badge_text)
                .font(TextStyle::new(11.5, 600.0).family(Family::Mono))
                .color(look.text_strong),
        );

    let corners = [
        ("tl", rx - half, ry - half),
        ("tr", rx + rw - half, ry - half),
        ("bl", rx - half, ry + rh - half),
        ("br", rx + rw - half, ry + rh - half),
    ];

    let mut out = root
        .child(
            el().key("capture-selection-border")
                .absolute(rx, ry)
                .w(rw)
                .h(rh)
                .border(2.0, accent)
                .instant_changes(),
        )
        .child(badge);

    for (tag, cx, cy) in corners {
        out = out.child(
            el().key(format!("capture-handle-{tag}"))
                .absolute(cx, cy)
                .size(handle_sz, handle_sz)
                .radius(2.0)
                .fill(accent)
                .border(1.0, look.bg_base)
                .instant_changes(),
        );
    }
    out
}

fn render_hint_pill(vw: f32, vh: f32, message: &str, look: &KylverLook) -> El {
    el().key("capture-hint-container")
        .absolute(0.0, (vh * 0.44).max(48.0))
        .w(vw)
        .items_center()
        .justify_center()
        .instant_changes()
        .child(
            el().px(14.0)
                .py(7.0)
                .radius(999.0)
                .fill(look.bg_overlay)
                .border(1.0, look.border_base)
                .child(
                    text(message)
                        .font(TextStyle::new(12.5, 500.0))
                        .color(look.text_base),
                ),
        )
}

fn render_toolbar(
    state: &CaptureOverlayState,
    vw: f32,
    vh: f32,
    accent: Color,
    look: &KylverLook,
) -> El {
    let corner_radius = PanelStyle::default().corner_radius;
    let pill_r = resolve_pill_radius(10.0, corner_radius);
    let btn_r = resolve_pill_radius(7.0, corner_radius);
    let is_video = state.mode == CaptureOverlayMode::Video;

    let mut bar = row()
        .key("capture-toolbar-pill")
        .h(TOOLBAR_HEIGHT)
        .px(10.0)
        .gap(6.0)
        .items_center()
        .radius(pill_r)
        .fill(look.bg_overlay)
        .border(1.0, look.border_base)
        .cursor(Cursor::Default)
        .on_layout(|s: &mut CaptureOverlayState, rect: [f32; 4]| {
            s.toolbar_rect = Some(rect);
        })
        .instant_changes();

    // Mode group: Screenshot | Video
    bar = bar
        .child(toolbar_pill_button(
            "cap-mode-shot",
            IconName::Camera,
            "Photo",
            !is_video,
            accent,
            btn_r,
            look,
            |s| s.set_mode(CaptureOverlayMode::Screenshot),
        ))
        .child(toolbar_pill_button(
            "cap-mode-video",
            IconName::Video,
            "Video",
            is_video,
            look.border_danger,
            btn_r,
            look,
            |s| s.set_mode(CaptureOverlayMode::Video),
        ))
        .child(toolbar_divider(look));

    // Target group: Region | Window (hidden in overview) | Screen
    bar = bar.child(toolbar_pill_button(
        "cap-target-region",
        IconName::Crop,
        "Region",
        state.target_kind == CaptureTargetKind::Region,
        accent,
        btn_r,
        look,
        |s| s.set_target_kind(CaptureTargetKind::Region),
    ));
    if !state.overview_active {
        bar = bar.child(toolbar_pill_button(
            "cap-target-window",
            IconName::AppWindow,
            "Window",
            state.target_kind == CaptureTargetKind::Window,
            accent,
            btn_r,
            look,
            |s| s.set_target_kind(CaptureTargetKind::Window),
        ));
    }
    bar = bar
        .child(toolbar_pill_button(
            "cap-target-screen",
            IconName::Monitor,
            "Screen",
            state.target_kind == CaptureTargetKind::FullScreen,
            accent,
            btn_r,
            look,
            |s| s.set_target_kind(CaptureTargetKind::FullScreen),
        ))
        .child(toolbar_divider(look));

    // Cursor toggle (available in both Photo and Video modes)
    bar = bar.child(toolbar_pill_button(
        "cap-toggle-cursor",
        IconName::Check,
        "Cursor",
        state.include_cursor,
        accent,
        btn_r,
        look,
        |s| s.include_cursor = !s.include_cursor,
    ));

    // Mode-specific toggles: Clipboard copy in Photo mode; System Audio, Mic & FPS in Video mode.
    if is_video {
        let sys_on = state.system_audio_enabled();
        let mic_on = state.mic_audio_enabled();
        bar = bar
            .child(toolbar_pill_button(
                "cap-toggle-sys-audio",
                if sys_on {
                    IconName::Volume
                } else {
                    IconName::VolumeMute
                },
                "System",
                sys_on,
                accent,
                btn_r,
                look,
                CaptureOverlayState::toggle_system_audio,
            ))
            .child(toolbar_pill_button(
                "cap-toggle-mic",
                if mic_on {
                    IconName::Mic
                } else {
                    IconName::MicOff
                },
                "Mic",
                mic_on,
                accent,
                btn_r,
                look,
                CaptureOverlayState::toggle_mic_audio,
            ))
            .child(toolbar_pill_button(
                "cap-toggle-fps",
                IconName::Activity,
                if state.fps >= 60 { "60 FPS" } else { "30 FPS" },
                state.fps >= 60,
                accent,
                btn_r,
                look,
                CaptureOverlayState::toggle_fps,
            ));
    } else {
        bar = bar.child(toolbar_pill_button(
            "cap-toggle-clipboard",
            IconName::Copy,
            "Clipboard",
            state.copy_to_clipboard,
            accent,
            btn_r,
            look,
            CaptureOverlayState::toggle_clipboard,
        ));
    }

    bar = bar.child(toolbar_divider(look));

    // Primary CTA (Capture / Record)
    let cta_label = if is_video { "Record" } else { "Capture" };
    let cta_icon = if is_video {
        IconName::Video
    } else {
        IconName::Camera
    };
    let cta_fg = look.text_strong;
    bar = bar.child(
        row()
            .key("cap-cta-go")
            .role("button")
            .label(cta_label)
            .h(32.0)
            .px(12.0)
            .gap(6.0)
            .items_center()
            .radius(btn_r)
            .fill(accent)
            .cursor(Cursor::Pointer)
            .on_press(|s: &mut CaptureOverlayState| {
                s.commit_capture();
            })
            .child(icon_el(cta_icon, 14.0, cta_fg))
            .child(
                text(cta_label)
                    .font(TextStyle::new(12.5, 600.0))
                    .color(cta_fg),
            ),
    );

    // Cancel / Esc button
    bar = bar.child(
        el().key("cap-cancel")
            .role("button")
            .label("Cancel capture")
            .size(30.0, 30.0)
            .items_center()
            .justify_center()
            .radius(btn_r)
            .hover_fill(look.kit.c.hover)
            .press_fill(look.kit.c.pressed)
            .cursor(Cursor::Pointer)
            .on_press(|s: &mut CaptureOverlayState| {
                s.push_action(ShellAction::CloseCaptureOverlay);
            })
            .child(icon_el(IconName::Close, 14.0, look.text_muted)),
    );

    // Full-width flex wrapper centering the floating toolbar near the bottom edge.
    col()
        .key("capture-toolbar-anchor")
        .absolute(0.0, (vh - TOOLBAR_BOTTOM_MARGIN - TOOLBAR_HEIGHT).max(0.0))
        .w(vw)
        .items_center()
        .instant_changes()
        .child(bar)
}

#[expect(
    clippy::too_many_arguments,
    reason = "toolbar pill button spec parameters"
)]
fn toolbar_pill_button(
    key: &'static str,
    icon: IconName,
    label: &str,
    active: bool,
    active_accent: Color,
    radius: f32,
    look: &KylverLook,
    on_click: impl Fn(&mut CaptureOverlayState) + 'static,
) -> El {
    let fg = if active {
        look.text_strong
    } else {
        look.text_muted
    };
    let fill = if active {
        look.kit.alpha(active_accent, 0.22)
    } else {
        Color::TRANSPARENT
    };
    let border = if active {
        look.kit.alpha(active_accent, 0.72)
    } else {
        Color::TRANSPARENT
    };

    row()
        .key(key)
        .role("button")
        .label(label)
        .h(30.0)
        .px(9.0)
        .gap(5.0)
        .items_center()
        .radius(radius)
        .fill(fill)
        .border(1.0, border)
        .hover_fill(look.kit.c.hover)
        .press_fill(look.kit.c.pressed)
        .cursor(Cursor::Pointer)
        .on_press(on_click)
        .child(icon_el(icon, 13.0, if active { active_accent } else { fg }))
        .child(text(label).font(TextStyle::new(12.0, 500.0)).color(fg))
}

fn toolbar_divider(look: &KylverLook) -> El {
    el().w(1.0)
        .h(20.0)
        .fill(look.kit.alpha(look.border_base, 0.75))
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
            CaptureTarget::Region {
                x: 100,
                y: 120,
                width: 320,
                height: 240,
            }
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
            CaptureTarget::Region {
                x: 110,
                y: 120,
                width: 320,
                height: 240,
            }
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
        assert_eq!(st.resolved_target(), CaptureTarget::Window { id: 10 });

        st.on_canvas_pointer_move(1100.0, 200.0);
        assert_eq!(st.resolved_target(), CaptureTarget::Window { id: 20 });
    }

    #[test]
    fn capture_overlay_sync_context_excludes_stashed_windows() {
        let hub = kylver_services::ServiceHub::offline();
        hub.update_compositor_snapshot(kylver_protocol::ipc::CompositorSnapshot {
            wayland_display: "wayland-capture-stash-test".to_owned(),
            active_workspace: 1,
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
            active_workspace: 1,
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
}
