//! Pure Elm-style `(State, Action) -> (DesiredState, Effects[])` compositor core, three-geometry
//! window model (configured, committed, visual [`WindowPose`]), inverse hit-testing, and built-in
//! Rust fallback tiling layout.

use std::collections::BTreeMap;

/// Unique compositor-assigned identifier for a managed toplevel window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WindowId(pub u64);

/// Logical rectangle in compositor output coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    /// Left X coordinate in logical pixels.
    pub x: f32,
    /// Top Y coordinate in logical pixels.
    pub y: f32,
    /// Width in logical pixels.
    pub width: f32,
    /// Height in logical pixels.
    pub height: f32,
}

impl Rect {
    /// Creates a new logical rectangle.
    #[must_use]
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Returns `true` if logical point `(px, py)` lies within this rectangle.
    #[must_use]
    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.x + self.width && py >= self.y && py < self.y + self.height
    }
}

/// Integer logical size (used for Wayland `xdg_toplevel::configure` and committed buffers).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Size {
    /// Width in logical pixels.
    pub width: i32,
    /// Height in logical pixels.
    pub height: i32,
}

impl Size {
    /// Creates a new integer logical size.
    #[must_use]
    pub const fn new(width: i32, height: i32) -> Self {
        Self { width, height }
    }
}

/// Normalized `[0.0, 1.0]` transform anchor inside a window's rect.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Anchor {
    /// Horizontal anchor (`0.0` = left edge, `0.5` = center, `1.0` = right edge).
    pub x: f32,
    /// Vertical anchor (`0.0` = top edge, `0.5` = center, `1.0` = bottom edge).
    pub y: f32,
}

impl Default for Anchor {
    fn default() -> Self {
        Self { x: 0.5, y: 0.5 }
    }
}

/// Layout-aware server-side decoration style emitted alongside a [`WindowPose`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DecorationStyle {
    /// No server-side chrome (e.g. fullscreen or CSD override).
    None,
    /// Minimal 1px border for tiled containers.
    #[default]
    TilingBorder,
    /// Tab strip for stacked/tabbed containers.
    TabStrip,
    /// Full titlebar chrome for floating windows.
    FloatingTitlebar,
}

/// Transform-rich visual pose emitted by layout engines and reconciled by springs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowPose {
    /// Target logical bounds.
    pub rect: Rect,
    /// Uniform visual scale applied in the GPU transform pass without client reflow.
    pub scale: f32,
    /// Normalized anchor point for scaling/expansion.
    pub anchor: Anchor,
    /// Clockwise rotation in radians.
    pub rotation: f32,
    /// Stacking order (higher renders on top).
    pub z_index: i32,
    /// Visual opacity in `[0.0, 1.0]`.
    pub opacity: f32,
    /// Layout-aware decoration hint.
    pub decorations: DecorationStyle,
}

impl Default for WindowPose {
    fn default() -> Self {
        Self {
            rect: Rect::default(),
            scale: 1.0,
            anchor: Anchor::default(),
            rotation: 0.0,
            z_index: 0,
            opacity: 1.0,
            decorations: DecorationStyle::TilingBorder,
        }
    }
}

impl WindowPose {
    /// Maps a compositor-space point into window-local coordinates using the inverse pose
    /// transform. Returns `None` if the point falls outside the window's logical rect.
    #[must_use]
    pub fn hit_test_local(&self, px: f32, py: f32) -> Option<(f32, f32)> {
        if self.scale <= f32::EPSILON || self.opacity <= 0.0 {
            return None;
        }
        let origin_x = self.rect.x + self.rect.width * self.anchor.x;
        let origin_y = self.rect.y + self.rect.height * self.anchor.y;

        let dx = px - origin_x;
        let dy = py - origin_y;

        let (sin_r, cos_r) = (-self.rotation).sin_cos();
        let unrotated_x = dx * cos_r - dy * sin_r;
        let unrotated_y = dx * sin_r + dy * cos_r;

        let local_x = unrotated_x / self.scale + self.rect.width * self.anchor.x;
        let local_y = unrotated_y / self.scale + self.rect.height * self.anchor.y;

        if local_x >= 0.0
            && local_x < self.rect.width
            && local_y >= 0.0
            && local_y < self.rect.height
        {
            Some((local_x, local_y))
        } else {
            None
        }
    }
}

/// Three-geometry state tracked per managed toplevel window.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowState {
    /// Unique identifier.
    pub id: WindowId,
    /// Last logical size requested via `xdg_toplevel::configure`.
    pub configured_size: Size,
    /// Last buffer size actually committed by the Wayland client.
    pub committed_size: Size,
    /// Target visual pose computed by the active layout engine.
    pub desired_pose: WindowPose,
    /// Whether the window is currently activated/focused.
    pub activated: bool,
}

/// Pure compositor model driven by [`reduce`].
#[derive(Debug, Clone)]
pub struct CompositorState {
    output_size: Size,
    outer_gap: i32,
    inner_gap: i32,
    next_id: u64,
    order: Vec<WindowId>,
    windows: BTreeMap<WindowId, WindowState>,
    focused: Option<WindowId>,
}

impl CompositorState {
    /// Creates a new compositor state for an output of `output_size`.
    #[must_use]
    pub const fn new(output_size: Size) -> Self {
        Self {
            output_size,
            outer_gap: 12,
            inner_gap: 10,
            next_id: 1,
            order: Vec::new(),
            windows: BTreeMap::new(),
            focused: None,
        }
    }

    /// Allocates the next monotonic [`WindowId`].
    pub fn allocate_window_id(&mut self) -> WindowId {
        let id = WindowId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    /// Returns the current logical output dimensions.
    #[must_use]
    pub const fn output_size(&self) -> Size {
        self.output_size
    }

    /// Returns the currently focused window, if any.
    #[must_use]
    pub const fn focused_window(&self) -> Option<WindowId> {
        self.focused
    }

    /// Returns the state of a specific window.
    #[must_use]
    pub fn window(&self, id: WindowId) -> Option<&WindowState> {
        self.windows.get(&id)
    }

    /// Returns all windows ordered by ascending `z_index` (back-to-front for rendering).
    #[must_use]
    pub fn windows_back_to_front(&self) -> Vec<&WindowState> {
        let mut list: Vec<&WindowState> = self.windows.values().collect();
        list.sort_by_key(|w| (w.desired_pose.z_index, w.id));
        list
    }

    /// Hit-tests all windows front-to-back against a logical pointer position.
    #[must_use]
    pub fn window_at(&self, px: f32, py: f32) -> Option<(WindowId, f32, f32)> {
        let mut list: Vec<&WindowState> = self.windows.values().collect();
        list.sort_by_key(|w| (w.desired_pose.z_index, w.id));
        for win in list.into_iter().rev() {
            if let Some((lx, ly)) = win.desired_pose.hit_test_local(px, py) {
                return Some((win.id, lx, ly));
            }
        }
        None
    }
}

/// Input actions processed by the pure compositor reducer.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Output dimensions changed (e.g. nested window resize or DRM mode change).
    OutputResized(Size),
    /// A new toplevel window was created and needs initial placement & configure.
    WindowAdded {
        /// Newly allocated window ID.
        id: WindowId,
    },
    /// A toplevel window was destroyed or unmapped.
    WindowRemoved {
        /// Removed window ID.
        id: WindowId,
    },
    /// A client committed a buffer of the given logical size.
    WindowCommittedSize {
        /// Committing window ID.
        id: WindowId,
        /// Committed logical size.
        size: Size,
    },
    /// Focus a specific window.
    FocusWindow {
        /// Target window ID.
        id: WindowId,
    },
    /// Cycle focus to the next managed window.
    FocusNext,
    /// Request graceful close of the currently focused window.
    CloseFocused,
}

/// Side effects emitted by [`reduce`] for the host compositor to execute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Send `xdg_toplevel::configure` with the requested logical size and activation state.
    ConfigureWindow {
        /// Target window ID.
        id: WindowId,
        /// Target logical size.
        size: Size,
        /// Whether the window should be marked `Activated`.
        activated: bool,
    },
    /// Update Wayland seat keyboard focus.
    SetKeyboardFocus {
        /// Window receiving keyboard focus, or `None` to clear focus.
        id: Option<WindowId>,
    },
    /// Send `xdg_toplevel::close` to a client.
    CloseWindow {
        /// Target window ID.
        id: WindowId,
    },
}

/// Pure Elm-style compositor reducer: applies `action` to `state` and returns side [`Effect`]s.
#[must_use]
pub fn reduce(state: &mut CompositorState, action: Action) -> Vec<Effect> {
    let mut effects = Vec::new();
    let mut layout_dirty = false;
    let prev_focus = state.focused;

    match action {
        Action::OutputResized(size) => {
            if state.output_size != size {
                state.output_size = size;
                layout_dirty = true;
            }
        }
        Action::WindowAdded { id } => {
            if !state.windows.contains_key(&id) {
                state.order.push(id);
                state.windows.insert(
                    id,
                    WindowState {
                        id,
                        configured_size: Size::default(),
                        committed_size: Size::default(),
                        desired_pose: WindowPose::default(),
                        activated: false,
                    },
                );
                state.focused = Some(id);
                layout_dirty = true;
            }
        }
        Action::WindowRemoved { id } => {
            if state.windows.remove(&id).is_some() {
                state.order.retain(|w| *w != id);
                if state.focused == Some(id) {
                    state.focused = state.order.last().copied();
                }
                layout_dirty = true;
            }
        }
        Action::WindowCommittedSize { id, size } => {
            if let Some(win) = state.windows.get_mut(&id) {
                win.committed_size = size;
            }
        }
        Action::FocusWindow { id } => {
            if state.windows.contains_key(&id) {
                state.focused = Some(id);
            }
        }
        Action::FocusNext => {
            if !state.order.is_empty() {
                let next_idx = state
                    .focused
                    .and_then(|cur| state.order.iter().position(|id| *id == cur))
                    .map_or(0, |idx| (idx + 1) % state.order.len());
                state.focused = Some(state.order[next_idx]);
            }
        }
        Action::CloseFocused => {
            if let Some(id) = state.focused {
                effects.push(Effect::CloseWindow { id });
            }
        }
    }

    if layout_dirty {
        recompute_master_stack_layout(state);
    }

    let focus_changed = state.focused != prev_focus;
    if focus_changed {
        effects.push(Effect::SetKeyboardFocus { id: state.focused });
    }

    if layout_dirty || focus_changed {
        for &id in &state.order {
            if let Some(win) = state.windows.get_mut(&id) {
                let should_activate = state.focused == Some(id);
                let target_size = Size::new(
                    (win.desired_pose.rect.width.round() as i32).max(1),
                    (win.desired_pose.rect.height.round() as i32).max(1),
                );
                if win.configured_size != target_size || win.activated != should_activate {
                    win.configured_size = target_size;
                    win.activated = should_activate;
                    effects.push(Effect::ConfigureWindow {
                        id,
                        size: target_size,
                        activated: should_activate,
                    });
                }
            }
        }
    }

    effects
}

/// Built-in Rust fallback master-stack tiling layout.
fn recompute_master_stack_layout(state: &mut CompositorState) {
    let count = state.order.len();
    if count == 0 {
        return;
    }

    let outer = state.outer_gap.max(0);
    let inner = state.inner_gap.max(0);
    let usable_w = (state.output_size.width - outer * 2).max(1);
    let usable_h = (state.output_size.height - outer * 2).max(1);

    if count == 1 {
        let id = state.order[0];
        if let Some(win) = state.windows.get_mut(&id) {
            win.desired_pose = WindowPose {
                rect: Rect::new(outer as f32, outer as f32, usable_w as f32, usable_h as f32),
                z_index: 0,
                ..WindowPose::default()
            };
        }
        return;
    }

    // Master window occupies left half; remaining windows stack vertically on the right half.
    let master_w = ((usable_w - inner) / 2).max(1);
    let stack_w = (usable_w - inner - master_w).max(1);
    let stack_x = outer + master_w + inner;

    let master_id = state.order[0];
    if let Some(win) = state.windows.get_mut(&master_id) {
        win.desired_pose = WindowPose {
            rect: Rect::new(outer as f32, outer as f32, master_w as f32, usable_h as f32),
            z_index: 0,
            ..WindowPose::default()
        };
    }

    let stack_count = count - 1;
    let stack_count_i32 = i32::try_from(stack_count).unwrap_or(i32::MAX);
    let total_inner = inner.saturating_mul(stack_count_i32.saturating_sub(1));
    let base_h = ((usable_h - total_inner) / stack_count_i32).max(1);

    for (idx, &id) in state.order[1..].iter().enumerate() {
        let idx_i32 = i32::try_from(idx).unwrap_or(0);
        let y = outer + idx_i32.saturating_mul(base_h + inner);
        let h = if idx + 1 == stack_count {
            (outer + usable_h - y).max(1)
        } else {
            base_h
        };
        if let Some(win) = state.windows.get_mut(&id) {
            win.desired_pose = WindowPose {
                rect: Rect::new(stack_x as f32, y as f32, stack_w as f32, h as f32),
                z_index: idx_i32.saturating_add(1),
                ..WindowPose::default()
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_window_tiles_full_usable_area() {
        let mut state = CompositorState::new(Size::new(1000, 600));
        let id = state.allocate_window_id();

        let effects = reduce(&mut state, Action::WindowAdded { id });

        assert_eq!(state.focused_window(), Some(id));
        assert!(effects.contains(&Effect::SetKeyboardFocus { id: Some(id) }));
        assert!(effects.contains(&Effect::ConfigureWindow {
            id,
            size: Size::new(976, 576),
            activated: true,
        }));
    }

    #[test]
    fn two_windows_split_master_stack_and_reexpand_on_close() {
        let mut state = CompositorState::new(Size::new(1000, 600));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();

        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let effects = reduce(&mut state, Action::WindowAdded { id: w2 });

        assert_eq!(state.focused_window(), Some(w2));
        assert!(effects.contains(&Effect::ConfigureWindow {
            id: w1,
            size: Size::new(483, 576),
            activated: false,
        }));
        assert!(effects.contains(&Effect::ConfigureWindow {
            id: w2,
            size: Size::new(483, 576),
            activated: true,
        }));

        let close_effects = reduce(&mut state, Action::WindowRemoved { id: w2 });
        assert_eq!(state.focused_window(), Some(w1));
        assert!(close_effects.contains(&Effect::ConfigureWindow {
            id: w1,
            size: Size::new(976, 576),
            activated: true,
        }));
    }

    #[test]
    fn focus_next_cycles_through_windows() {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();

        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        assert_eq!(state.focused_window(), Some(w2));

        let effects = reduce(&mut state, Action::FocusNext);
        assert_eq!(state.focused_window(), Some(w1));
        assert!(effects.contains(&Effect::SetKeyboardFocus { id: Some(w1) }));
    }

    #[test]
    fn window_pose_hit_test_inverts_scale_around_anchor() {
        let pose = WindowPose {
            rect: Rect::new(100.0, 100.0, 200.0, 100.0),
            scale: 0.5,
            anchor: Anchor { x: 0.5, y: 0.5 },
            ..WindowPose::default()
        };
        // Center of rect is (200, 150). Scaled by 0.5, visible span is x=[150, 250), y=[125, 175).
        assert_eq!(pose.hit_test_local(200.0, 150.0), Some((100.0, 50.0)));
        assert_eq!(pose.hit_test_local(150.0, 125.0), Some((0.0, 0.0)));
        assert_eq!(pose.hit_test_local(149.0, 150.0), None);
    }
}
