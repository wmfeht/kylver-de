//! Pure Elm-style `(State, Action) -> (DesiredState, Effects[])` compositor core, three-geometry
//! window model (configured, committed, visual [`WindowPose`]), critically damped spring
//! reconciliation ([`SpringReconciler`]), inverse hit-testing, interactive move/resize grab state
//! machines, and pluggable [`LayoutEngine`] support.

pub mod decoration;
pub mod spring;

use std::collections::BTreeMap;

pub use decoration::{
    BorderDashSpec, BorderGradientSpec, BorderLayerSpec, BorderPaint, BorderPlacement,
    BorderWidths, ColorRef, CompiledDecorationSet, CornerRadiusSpec, DecorationPatch,
    DecorationProvider, DecorationRule, DecorationSpec, DecorationTransitionSpec, GlowLayerSpec,
    GlowPlacement, GlowPulseSpec, GradientKind, GradientStopSpec, MAX_BLEED_PX, MAX_BLUR_PX,
    MAX_BORDER_WIDTH_PX, MAX_DECORATION_BORDERS, MAX_DECORATION_GLOWS,
    MAX_DECORATION_GRADIENT_STOPS, MAX_DECORATION_RULES, MAX_DECORATION_SHADOWS, MAX_OFFSET_PX,
    MAX_RADIUS_PX, MAX_SPREAD_PX, MIN_SPREAD_PX, RadiusKind, RulePredicate, ShadowLayerSpec,
    StringMatcher, WindowDecorationContext,
};
pub use spring::{SpringConfig, SpringReconciler, SpringScalar};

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

/// Snapshot of a single tiled window passed into a [`LayoutEngine`].
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutWindow {
    /// Window identifier.
    pub id: WindowId,
    /// Zero-based slot index in the tiled order (`0` is master in master-stack layouts).
    pub order: usize,
    /// Whether this window currently has focus.
    pub focused: bool,
    /// Relative size weight within its group (e.g. stack height weight, default `1.0`).
    pub weight: f32,
    /// Last buffer size actually committed by the Wayland client.
    pub committed_size: Size,
}

/// Summary of a single workspace shown in the top-bar workspace switcher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkspaceSummary {
    /// 1-based workspace number.
    pub id: u32,
    /// Number of windows currently placed on this workspace.
    pub window_count: usize,
    /// Whether this workspace is currently active.
    pub active: bool,
}

/// Pure input snapshot provided to a [`LayoutEngine`] (Rust fallback or Luau plugin).
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutInput {
    /// Active workspace's requested layout plugin ID (e.g. `"kylver.master"`, `"kylver.dwindle"`,
    /// `"kylver.scroll"`).
    pub layout_id: String,
    /// Output logical dimensions.
    pub output_size: Size,
    /// Reserved top inset (e.g. top status bar height in logical pixels).
    pub top_inset: i32,
    /// Outer margin around the usable workspace area.
    pub outer_gap: i32,
    /// Gap between adjacent tiled windows.
    pub inner_gap: i32,
    /// Primary split fraction in `[0.2, 0.8]` (e.g. master column width ratio).
    pub master_ratio: f32,
    /// Currently focused window, if any.
    pub focused: Option<WindowId>,
    /// Ordered list of tiled windows to arrange.
    pub windows: Vec<LayoutWindow>,
}

/// Output poses produced by a [`LayoutEngine`].
pub type LayoutOutput = BTreeMap<WindowId, WindowPose>;

/// Pluggable layout engine contract shared by built-in Rust layouts and sandboxed Luau plugins.
pub trait LayoutEngine {
    /// Computes target [`WindowPose`]s for the given [`LayoutInput`].
    ///
    /// # Errors
    /// Returns a human-readable error description if layout evaluation fails.
    fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String>;
}

/// Built-in Rust fallback master-stack tiling layout used when no plugin is active or on error.
#[derive(Debug, Default, Clone, Copy)]
pub struct MasterFallbackLayout;

impl LayoutEngine for MasterFallbackLayout {
    fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
        let mut poses = LayoutOutput::new();
        let count = input.windows.len();
        if count == 0 {
            return Ok(poses);
        }

        let top_inset = input.top_inset.max(0);
        let outer = input.outer_gap.max(0);
        let inner = input.inner_gap.max(0);
        let origin_y = top_inset + outer;
        let usable_w = (input.output_size.width - outer * 2).max(1);
        let usable_h = (input.output_size.height - top_inset - outer * 2).max(1);

        if count == 1 {
            poses.insert(
                input.windows[0].id,
                WindowPose {
                    rect: Rect::new(
                        outer as f32,
                        origin_y as f32,
                        usable_w as f32,
                        usable_h as f32,
                    ),
                    z_index: 0,
                    decorations: DecorationStyle::TilingBorder,
                    ..WindowPose::default()
                },
            );
            return Ok(poses);
        }

        let ratio = input.master_ratio.clamp(MIN_MASTER_RATIO, MAX_MASTER_RATIO);
        let avail_w = (usable_w - inner).max(2);
        let master_w = ((avail_w as f32 * ratio).round() as i32).clamp(1, avail_w - 1);
        let stack_w = (avail_w - master_w).max(1);
        let stack_x = outer + master_w + inner;

        poses.insert(
            input.windows[0].id,
            WindowPose {
                rect: Rect::new(
                    outer as f32,
                    origin_y as f32,
                    master_w as f32,
                    usable_h as f32,
                ),
                z_index: 0,
                decorations: DecorationStyle::TilingBorder,
                ..WindowPose::default()
            },
        );

        let stack = &input.windows[1..];
        let stack_count = stack.len();
        let stack_count_i32 = i32::try_from(stack_count).unwrap_or(i32::MAX);
        let total_inner = inner.saturating_mul(stack_count_i32.saturating_sub(1));
        let avail_h = (usable_h - total_inner).max(stack_count_i32);
        let total_weight: f32 = stack
            .iter()
            .map(|w| w.weight.max(0.1))
            .sum::<f32>()
            .max(0.1);

        let mut cur_y = origin_y;
        for (idx, win) in stack.iter().enumerate() {
            let idx_i32 = i32::try_from(idx).unwrap_or(0);
            let h = if idx + 1 == stack_count {
                (origin_y + usable_h - cur_y).max(1)
            } else {
                let frac = win.weight.max(0.1) / total_weight;
                ((avail_h as f32 * frac).round() as i32).max(1)
            };
            poses.insert(
                win.id,
                WindowPose {
                    rect: Rect::new(stack_x as f32, cur_y as f32, stack_w as f32, h as f32),
                    z_index: idx_i32.saturating_add(1),
                    decorations: DecorationStyle::TilingBorder,
                    ..WindowPose::default()
                },
            );
            cur_y = cur_y.saturating_add(h).saturating_add(inner);
        }

        Ok(poses)
    }
}

/// Minimum allowed master split ratio.
pub const MIN_MASTER_RATIO: f32 = 0.20;
/// Maximum allowed master split ratio.
pub const MAX_MASTER_RATIO: f32 = 0.80;
/// Default master layout plugin identifier.
pub const DEFAULT_LAYOUT_ID: &str = "kylver.master";
/// Bundled free-floating layout plugin identifier.
pub const FLOATING_LAYOUT_ID: &str = "kylver.floating";
/// Default master split ratio.
pub const DEFAULT_MASTER_RATIO: f32 = 0.55;
/// Minimum floating window width in logical pixels.
pub const MIN_WINDOW_WIDTH: f32 = 160.0;
/// Minimum floating window height in logical pixels.
pub const MIN_WINDOW_HEIGHT: f32 = 100.0;
/// Drag distance threshold (in logical pixels) before a lone tiled window detaches into floating.
const DETACH_DRAG_THRESHOLD_PX: f32 = 8.0;
/// Elevated `z_index` for floating windows.
const FLOATING_BASE_Z: i32 = 100;
/// Elevated `z_index` for fullscreen windows covering the entire output.
const FULLSCREEN_Z: i32 = 500;
/// Elevated `z_index` for the actively dragged window.
const DRAG_ACTIVE_Z: i32 = 1000;

/// Adjacent pair of stack windows sharing a horizontal divider during a tiled resize grab.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StackDividerGrab {
    /// Stack window above the moved horizontal divider.
    pub upper: WindowId,
    /// Stack window below the moved horizontal divider.
    pub lower: WindowId,
    /// `upper`'s relative weight at grab start.
    pub start_upper_weight: f32,
    /// `lower`'s relative weight at grab start.
    pub start_lower_weight: f32,
    /// Sum of all stack weights at grab start (preserved constant for exact 1:1 tracking).
    pub total_stack_weight: f32,
    /// Number of windows in the stack column.
    pub stack_count: usize,
}

/// Edges actively pulled during an interactive window resize grab.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct ResizeEdges {
    /// Pulling the left edge (adjusts `x` and `width`, keeping right edge anchored).
    pub left: bool,
    /// Pulling the right edge (adjusts `width`, keeping left edge anchored).
    pub right: bool,
    /// Pulling the top edge (adjusts `y` and `height`, keeping bottom edge anchored).
    pub top: bool,
    /// Pulling the bottom edge (adjusts `height`, keeping top edge anchored).
    pub bottom: bool,
}

impl ResizeEdges {
    /// Top edge only.
    pub const TOP: Self = Self {
        left: false,
        right: false,
        top: true,
        bottom: false,
    };
    /// Bottom edge only.
    pub const BOTTOM: Self = Self {
        left: false,
        right: false,
        top: false,
        bottom: true,
    };
    /// Left edge only.
    pub const LEFT: Self = Self {
        left: true,
        right: false,
        top: false,
        bottom: false,
    };
    /// Right edge only.
    pub const RIGHT: Self = Self {
        left: false,
        right: true,
        top: false,
        bottom: false,
    };
    /// Top-left corner.
    pub const TOP_LEFT: Self = Self {
        left: true,
        right: false,
        top: true,
        bottom: false,
    };
    /// Top-right corner.
    pub const TOP_RIGHT: Self = Self {
        left: false,
        right: true,
        top: true,
        bottom: false,
    };
    /// Bottom-left corner.
    pub const BOTTOM_LEFT: Self = Self {
        left: true,
        right: false,
        top: false,
        bottom: true,
    };
    /// Bottom-right corner.
    pub const BOTTOM_RIGHT: Self = Self {
        left: false,
        right: true,
        top: false,
        bottom: true,
    };

    /// Returns `true` when no edges are selected.
    #[must_use]
    pub const fn is_empty(self) -> bool {
        !self.left && !self.right && !self.top && !self.bottom
    }

    /// Resolves which edges/corners to pull from a pointer position inside `rect` using a 3×3
    /// edge/corner grid (falling back to the nearest corner quadrant in the center cell).
    #[must_use]
    pub fn from_pointer(rect: Rect, pointer: (f32, f32)) -> Self {
        let rx = ((pointer.0 - rect.x) / rect.width.max(1.0)).clamp(0.0, 1.0);
        let ry = ((pointer.1 - rect.y) / rect.height.max(1.0)).clamp(0.0, 1.0);

        let left = rx < (1.0 / 3.0);
        let right = rx > (2.0 / 3.0);
        let top = ry < (1.0 / 3.0);
        let bottom = ry > (2.0 / 3.0);

        if left || right || top || bottom {
            Self {
                left,
                right,
                top,
                bottom,
            }
        } else {
            Self {
                left: rx < 0.5,
                right: rx >= 0.5,
                top: ry < 0.5,
                bottom: ry >= 0.5,
            }
        }
    }
}

/// Active interactive pointer grab state (`Mod+LeftClick-drag` or `Mod+RightClick-drag`).
#[derive(Debug, Clone, PartialEq)]
pub enum ActiveGrab {
    /// Interactive window reposition (`Mod+LeftClick-drag`).
    Move {
        /// Grabbed window ID.
        window: WindowId,
        /// Pointer coordinates when the drag began.
        start_pointer: (f32, f32),
        /// Window rect when the drag began.
        start_rect: Rect,
        /// Latest pointer coordinates.
        current_pointer: (f32, f32),
        /// Tiled window currently hovered as a swap target, if any.
        hovered_target: Option<WindowId>,
        /// Whether the window was already floating when the drag started.
        was_floating: bool,
    },
    /// Interactive window resize (`Mod+RightClick-drag`).
    Resize {
        /// Grabbed window ID.
        window: WindowId,
        /// Pointer coordinates when the resize began.
        start_pointer: (f32, f32),
        /// Window rect when the resize began.
        start_rect: Rect,
        /// `master_ratio` when the resize began.
        start_master_ratio: f32,
        /// Adjacent stack divider pair when resizing a stack window vertically, if any.
        stack_divider: Option<StackDividerGrab>,
        /// Edges actively pulled during this resize grab.
        edges: ResizeEdges,
        /// Whether the resize operates in free-floating mode vs tiled layout parameters.
        floating_mode: bool,
    },
}

/// Three-geometry state tracked per managed toplevel window.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowState {
    /// Unique identifier.
    pub id: WindowId,
    /// 1-based workspace ID owning this window.
    pub workspace: u32,
    /// Last logical size requested via `xdg_toplevel::configure`.
    pub configured_size: Size,
    /// Last buffer size actually committed by the Wayland client.
    pub committed_size: Size,
    /// Target visual pose computed by the active layout engine or interactive grab.
    pub desired_pose: WindowPose,
    /// Last layout-computed tiled rect (used for drop-target hit testing during drags).
    pub tiled_rect: Rect,
    /// Whether the window is currently floating rather than tiled.
    pub floating: bool,
    /// Whether the window is currently fullscreen (covers the entire output including top bar).
    pub fullscreen: bool,
    /// Explicit floating bounds when `floating == true`.
    pub floating_rect: Option<Rect>,
    /// Relative layout weight (e.g. stack height weight, default `1.0`).
    pub weight: f32,
    /// Whether the window is currently activated/focused.
    pub activated: bool,
    /// Whether the last configure marked this window as tiled (`TiledLeft|Right|Top|Bottom`).
    pub configured_tiled: bool,
    /// Whether the last configure marked this window as `Fullscreen`.
    pub configured_fullscreen: bool,
}

/// Pure compositor model driven by [`reduce`] / [`reduce_with_layout`].
#[derive(Debug, Clone)]
pub struct CompositorState {
    output_size: Size,
    top_inset: i32,
    outer_gap: i32,
    inner_gap: i32,
    master_ratio: f32,
    active_workspace: u32,
    default_layout_id: String,
    available_layouts: Vec<String>,
    workspace_layouts: BTreeMap<u32, String>,
    next_id: u64,
    order: Vec<WindowId>,
    windows: BTreeMap<WindowId, WindowState>,
    focused: Option<WindowId>,
    active_grab: Option<ActiveGrab>,
}

impl CompositorState {
    /// Creates a new compositor state for an output of `output_size`.
    #[must_use]
    pub fn new(output_size: Size) -> Self {
        Self {
            output_size,
            top_inset: 0,
            outer_gap: 12,
            inner_gap: 10,
            master_ratio: DEFAULT_MASTER_RATIO,
            active_workspace: 1,
            default_layout_id: DEFAULT_LAYOUT_ID.to_owned(),
            available_layouts: vec![DEFAULT_LAYOUT_ID.to_owned()],
            workspace_layouts: BTreeMap::new(),
            next_id: 1,
            order: Vec::new(),
            windows: BTreeMap::new(),
            focused: None,
            active_grab: None,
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

    /// Returns the reserved top strut height (e.g. top status bar) in logical pixels.
    #[must_use]
    pub const fn top_inset(&self) -> i32 {
        self.top_inset
    }

    /// Returns the currently active 1-based workspace ID.
    #[must_use]
    pub const fn active_workspace(&self) -> u32 {
        self.active_workspace
    }

    /// Returns the active layout plugin ID for workspace `ws`.
    #[must_use]
    pub fn workspace_layout_id(&self, ws: u32) -> &str {
        self.workspace_layouts
            .get(&ws)
            .map(String::as_str)
            .unwrap_or(self.default_layout_id.as_str())
    }

    /// Returns the active layout plugin ID for the currently visible workspace.
    #[must_use]
    pub fn active_layout_id(&self) -> &str {
        self.workspace_layout_id(self.active_workspace)
    }

    /// Returns `true` when the active workspace is using the free-floating layout plugin.
    #[must_use]
    pub fn is_floating_layout(&self) -> bool {
        self.active_layout_id() == FLOATING_LAYOUT_ID
    }

    /// Returns the ordered list of layout plugin IDs available for per-workspace cycling.
    #[must_use]
    pub fn available_layouts(&self) -> &[String] {
        &self.available_layouts
    }

    /// Returns `true` if any window on the active workspace is currently fullscreen.
    #[must_use]
    pub fn has_active_fullscreen(&self) -> bool {
        self.windows
            .values()
            .any(|w| w.workspace == self.active_workspace && w.fullscreen)
    }

    /// Returns ordered summaries of workspaces `1..=min_slots` plus any higher occupied/active
    /// workspaces.
    #[must_use]
    pub fn workspace_summaries(&self, min_slots: u32) -> Vec<WorkspaceSummary> {
        let mut counts: BTreeMap<u32, usize> = BTreeMap::new();
        for id in 1..=min_slots.max(1) {
            counts.insert(id, 0);
        }
        counts.entry(self.active_workspace).or_insert(0);
        for win in self.windows.values() {
            *counts.entry(win.workspace).or_insert(0) += 1;
        }
        counts
            .into_iter()
            .map(|(id, window_count)| WorkspaceSummary {
                id,
                window_count,
                active: id == self.active_workspace,
            })
            .collect()
    }

    /// Returns the current master split ratio.
    #[must_use]
    pub const fn master_ratio(&self) -> f32 {
        self.master_ratio
    }

    /// Returns the currently focused window, if any.
    #[must_use]
    pub const fn focused_window(&self) -> Option<WindowId> {
        self.focused
    }

    /// Returns the active interactive pointer grab, if any.
    #[must_use]
    pub const fn active_grab(&self) -> Option<&ActiveGrab> {
        self.active_grab.as_ref()
    }

    /// Returns the currently grabbed window ID, if an interactive drag or resize is in progress.
    #[must_use]
    pub const fn grabbed_window(&self) -> Option<WindowId> {
        match &self.active_grab {
            Some(ActiveGrab::Move { window, .. } | ActiveGrab::Resize { window, .. }) => {
                Some(*window)
            }
            None => None,
        }
    }

    /// Returns the hovered drop-target tiled window during a live tiled move drag, if any.
    #[must_use]
    pub const fn active_drop_target(&self) -> Option<WindowId> {
        match &self.active_grab {
            Some(ActiveGrab::Move { hovered_target, .. }) => *hovered_target,
            _ => None,
        }
    }

    /// Returns the ordered list of managed window IDs.
    #[must_use]
    pub fn window_order(&self) -> &[WindowId] {
        &self.order
    }

    /// Returns the state of a specific window.
    #[must_use]
    pub fn window(&self, id: WindowId) -> Option<&WindowState> {
        self.windows.get(&id)
    }

    /// Returns all windows on the active workspace ordered by ascending `z_index`
    /// (back-to-front for rendering).
    #[must_use]
    pub fn windows_back_to_front(&self) -> Vec<&WindowState> {
        let mut list: Vec<&WindowState> = self
            .windows
            .values()
            .filter(|w| w.workspace == self.active_workspace)
            .collect();
        list.sort_by_key(|w| (w.desired_pose.z_index, w.id));
        list
    }

    /// Returns ordered window IDs belonging to the currently active workspace.
    #[must_use]
    pub fn active_workspace_window_order(&self) -> Vec<WindowId> {
        self.order
            .iter()
            .copied()
            .filter(|id| {
                self.windows
                    .get(id)
                    .is_some_and(|w| w.workspace == self.active_workspace)
            })
            .collect()
    }

    /// Hit-tests active-workspace windows front-to-back against a logical pointer position.
    #[must_use]
    pub fn window_at(&self, px: f32, py: f32) -> Option<(WindowId, f32, f32)> {
        let mut list = self.windows_back_to_front();
        for win in list.drain(..).rev() {
            if let Some((lx, ly)) = win.desired_pose.hit_test_local(px, py) {
                return Some((win.id, lx, ly));
            }
        }
        None
    }

    /// Builds a [`LayoutInput`] snapshot for all currently tiled windows on the active workspace.
    #[must_use]
    pub fn layout_input(&self) -> LayoutInput {
        let mut windows = Vec::new();
        for &id in &self.order {
            if let Some(win) = self.windows.get(&id)
                && win.workspace == self.active_workspace
                && !win.floating
            {
                let order = windows.len();
                windows.push(LayoutWindow {
                    id,
                    order,
                    focused: self.focused == Some(id),
                    weight: win.weight,
                    committed_size: win.committed_size,
                });
            }
        }
        LayoutInput {
            layout_id: self.active_layout_id().to_owned(),
            output_size: self.output_size,
            top_inset: self.top_inset,
            outer_gap: self.outer_gap,
            inner_gap: self.inner_gap,
            master_ratio: self.master_ratio,
            focused: self.focused,
            windows,
        }
    }

    fn tiled_window_count(&self) -> usize {
        self.windows
            .values()
            .filter(|w| w.workspace == self.active_workspace && !w.floating)
            .count()
    }

    fn tiled_slot_at(&self, px: f32, py: f32, exclude: WindowId) -> Option<WindowId> {
        for &id in &self.order {
            if id == exclude {
                continue;
            }
            if let Some(win) = self.windows.get(&id)
                && win.workspace == self.active_workspace
                && !win.floating
                && win.tiled_rect.contains(px, py)
            {
                return Some(id);
            }
        }
        None
    }
}

/// Logical modifier set for compositor keybind chords.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct KeyModifiers {
    /// Primary compositor modifier (`Alt` in nested dev mode, or `Super`/`Logo`).
    pub mod_key: bool,
    /// Shift modifier.
    pub shift: bool,
    /// Control modifier.
    pub ctrl: bool,
}

/// Normalized keyboard shortcut chord (e.g. `Mod+W`, `Mod+Return`, `Mod+Shift+H`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct KeyChord {
    /// Required modifiers.
    pub modifiers: KeyModifiers,
    /// Canonical lowercase key name (e.g. `"w"`, `"return"`, `"left"`, `"tab"`).
    pub key: String,
}

impl KeyChord {
    /// Creates a new normalized key chord.
    #[must_use]
    pub fn new(modifiers: KeyModifiers, key: impl Into<String>) -> Self {
        Self {
            modifiers,
            key: canonicalize_key_name(&key.into()),
        }
    }

    /// Parses a human-readable chord string such as `"Mod+W"`, `"Mod+Enter"`, or `"Mod+Shift+Left"`.
    ///
    /// # Errors
    /// Returns a human-readable error if the chord string is empty, has an unknown modifier, or
    /// omits a key name.
    pub fn parse(spec: &str) -> Result<Self, String> {
        let mut modifiers = KeyModifiers::default();
        let mut key: Option<String> = None;

        for raw_part in spec.split('+') {
            let part = raw_part.trim();
            if part.is_empty() {
                return Err(format!("empty token in key chord `{spec}`"));
            }
            match part.to_ascii_lowercase().as_str() {
                "mod" | "super" | "alt" | "meta" => modifiers.mod_key = true,
                "shift" => modifiers.shift = true,
                "ctrl" | "control" => modifiers.ctrl = true,
                other => {
                    if key.is_some() {
                        return Err(format!("multiple keys specified in chord `{spec}`"));
                    }
                    key = Some(canonicalize_key_name(other));
                }
            }
        }

        let Some(key) = key else {
            return Err(format!("missing key name in chord `{spec}`"));
        };
        Ok(Self { modifiers, key })
    }
}

fn canonicalize_key_name(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "enter" | "return" => "return".to_owned(),
        "esc" | "escape" => "escape".to_owned(),
        "space" | "spacebar" => "space".to_owned(),
        "iso_left_tab" | "tab" => "tab".to_owned(),
        "print" | "printscreen" | "prtsc" | "sys_req" => "print".to_owned(),
        other => other.to_owned(),
    }
}

/// Input actions processed by the pure compositor reducer.
#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// Output dimensions changed (e.g. nested window resize or DRM mode change).
    OutputResized(Size),
    /// Reserved top bar height changed (logical pixels).
    SetTopInset(i32),
    /// Switch to the given 1-based workspace ID.
    SwitchWorkspace(u32),
    /// Move the currently focused window to the given 1-based workspace ID.
    MoveFocusedToWorkspace(u32),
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
    /// Cycle focus to the previous managed window.
    FocusPrev,
    /// Promote the focused tiled window into the master slot (or swap with the first stack window).
    SwapMaster,
    /// Request graceful close of the currently focused window.
    CloseFocused,
    /// Toggle a window between tiled and floating placement.
    ToggleFloating {
        /// Target window ID.
        id: WindowId,
    },
    /// Toggle floating/tiled placement on whichever window is currently focused.
    ToggleFocusedFloating,
    /// Incrementally resize the focused window (or its tiled master/stack dividers) by logical pixels.
    ResizeFocused {
        /// Horizontal delta in logical pixels (positive widens master/floating width).
        dx: f32,
        /// Vertical delta in logical pixels (positive moves stack divider down / grows floating height).
        dy: f32,
    },
    /// Adjust the master column ratio directly by `delta` (e.g. `0.05` or `-0.05`).
    ResizeMaster {
        /// Signed ratio delta added to `master_ratio`.
        delta: f32,
    },
    /// Spawn a process inside the compositor's Wayland session.
    Spawn {
        /// Program executable name or path.
        program: String,
        /// Command-line arguments.
        args: Vec<String>,
    },
    /// Request clean compositor shutdown.
    Quit,
    /// Begin an interactive reposition grab (`Mod+LeftClick-drag`).
    BeginMove {
        /// Grabbed window ID.
        window: WindowId,
        /// Pointer coordinates at grab start.
        pointer: (f32, f32),
    },
    /// Begin an interactive resize grab (`Mod+RightClick-drag`, `xdg_toplevel::resize`, or X11
    /// `_NET_WM_MOVERESIZE`). When `edges` is `None`, edges are inferred from `pointer` within
    /// the window's 3×3 edge/corner grid.
    BeginResize {
        /// Grabbed window ID.
        window: WindowId,
        /// Pointer coordinates at grab start.
        pointer: (f32, f32),
        /// Optional explicit edges requested by the client; inferred from `pointer` when `None`.
        edges: Option<ResizeEdges>,
    },
    /// Update an active move or resize grab with new pointer coordinates.
    UpdateGrab {
        /// Current pointer coordinates in logical output space.
        pointer: (f32, f32),
    },
    /// Complete and release the active move or resize grab.
    EndGrab,
    /// Force layout recomputation (e.g. after switching or hot-reloading a `.luau` layout plugin).
    Relayout,
    /// Toggle the Rune Start Menu application launcher overlay (`Mod+Space`).
    ToggleLauncher,
    /// Toggle the interactive desktop wallpaper switcher modal (`Mod+Shift+W`).
    OpenWallpaperPicker,
    /// Cycle to the next discovered desktop wallpaper for the active theme (`Mod+Ctrl+Space`).
    NextWallpaper,
    /// Open the interactive Rune screen/video capture overlay (`Print` / `Mod+Shift+S`).
    OpenCaptureOverlay {
        /// Optional initial mode (`"screenshot"` or `"video"`).
        mode: Option<String>,
    },
    /// Start or stop native compositor screen recording (`Mod+Shift+R`).
    ToggleScreenRecording,
    /// Enter or leave fullscreen mode for a managed window (`xdg_toplevel::set_fullscreen`).
    SetFullscreen {
        /// Target window ID.
        id: WindowId,
        /// Whether fullscreen should be active.
        fullscreen: bool,
    },
    /// Register the ordered list of discovered layout plugin IDs (and preferred default) used for
    /// per-workspace layout cycling on repeated `Mod+<number>` presses.
    SetAvailableLayouts {
        /// Ordered layout plugin IDs (e.g. `["kylver.master", "kylver.dwindle", "kylver.scroll"]`).
        layouts: Vec<String>,
        /// Default layout ID assigned to workspaces that haven't selected one yet.
        default_layout: String,
    },
    /// Explicitly cycle the active workspace's layout to the next registered layout plugin.
    CycleWorkspaceLayout,
    /// Float a window at an explicit logical rectangle (e.g. X11 dialogs/splashes or Steam popups).
    SetFloatingRect {
        /// Target window ID.
        id: WindowId,
        /// Target floating bounds.
        rect: Rect,
    },
}

/// Side effects emitted by [`reduce`] / [`reduce_with_layout`] for the host compositor to execute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Send `xdg_toplevel::configure` with the requested logical size, activation, and tiled state.
    ConfigureWindow {
        /// Target window ID.
        id: WindowId,
        /// Target logical size.
        size: Size,
        /// Whether the window should be marked `Activated`.
        activated: bool,
        /// Whether the window should advertise tiled edges (`TiledLeft|Right|Top|Bottom`).
        tiled: bool,
        /// Whether the window should advertise `Fullscreen`.
        fullscreen: bool,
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
    /// Spawn a child process inside the compositor's Wayland session.
    SpawnProcess {
        /// Program executable name or path.
        program: String,
        /// Command-line arguments.
        args: Vec<String>,
    },
    /// Terminate the compositor event loop cleanly.
    QuitCompositor,
    /// Toggle the Rune Start Menu application launcher overlay (`Mod+Space`).
    ToggleLauncher,
    /// Toggle the interactive desktop wallpaper switcher modal (`Mod+Shift+W`).
    OpenWallpaperPicker,
    /// Cycle to the next discovered desktop wallpaper for the active theme (`Mod+Ctrl+Space`).
    NextWallpaper,
    /// Open the interactive Rune screen/video capture overlay (`Print` / `Mod+Shift+S`).
    OpenCaptureOverlay {
        /// Optional initial mode (`"screenshot"` or `"video"`).
        mode: Option<String>,
    },
    /// Start or stop native compositor screen recording (`Mod+Shift+R`).
    ToggleScreenRecording,
}

/// Pure Elm-style reducer using the built-in [`MasterFallbackLayout`].
#[must_use]
pub fn reduce(state: &mut CompositorState, action: Action) -> Vec<Effect> {
    reduce_with_layout(state, action, None)
}

/// Pure Elm-style reducer using an optional pluggable [`LayoutEngine`] (falling back to
/// [`MasterFallbackLayout`] if `layout` is `None` or returns an error).
#[must_use]
pub fn reduce_with_layout(
    state: &mut CompositorState,
    action: Action,
    layout: Option<&mut dyn LayoutEngine>,
) -> Vec<Effect> {
    let mut effects = Vec::new();
    let mut layout_dirty = false;
    let mut configure_dirty = false;
    let prev_focus = state.focused;

    match action {
        Action::OutputResized(size) => {
            if state.output_size != size {
                state.output_size = size;
                layout_dirty = true;
            }
        }
        Action::SetTopInset(inset) => {
            let clamped = inset.max(0);
            if state.top_inset != clamped {
                state.top_inset = clamped;
                layout_dirty = true;
            }
        }
        Action::SwitchWorkspace(ws) => {
            let target_ws = ws.max(1);
            if state.active_workspace != target_ws {
                state.active_grab = None;
                state.active_workspace = target_ws;
                state.focused = state.active_workspace_window_order().last().copied();
                layout_dirty = true;
            } else if state.available_layouts.len() > 1 {
                // Pressing Mod+<number> for the already-active workspace cycles its layout!
                cycle_active_workspace_layout(state);
                layout_dirty = true;
            }
        }
        Action::SetAvailableLayouts {
            layouts,
            default_layout,
        } => {
            let clean: Vec<String> = layouts.into_iter().filter(|id| !id.is_empty()).collect();
            if !clean.is_empty() {
                state.default_layout_id = if clean.contains(&default_layout) {
                    default_layout
                } else {
                    clean[0].clone()
                };
                state.available_layouts = clean;
                // Keep per-workspace assignments valid if a plugin was removed on reload.
                let available = &state.available_layouts;
                state
                    .workspace_layouts
                    .retain(|_, id| available.iter().any(|cand| cand == id));
                layout_dirty = true;
            }
        }
        Action::CycleWorkspaceLayout => {
            if state.available_layouts.len() > 1 {
                cycle_active_workspace_layout(state);
                layout_dirty = true;
            }
        }
        Action::SetFloatingRect { id, rect } => {
            if let Some(win) = state.windows.get_mut(&id) {
                win.floating = true;
                win.floating_rect = Some(rect);
                win.desired_pose.rect = rect;
                layout_dirty = true;
            }
        }
        Action::MoveFocusedToWorkspace(ws) => {
            let target_ws = ws.max(1);
            if let Some(focused_id) = state.focused
                && let Some(win) = state.windows.get_mut(&focused_id)
                && win.workspace != target_ws
            {
                win.workspace = target_ws;
                if state.grabbed_window() == Some(focused_id) {
                    state.active_grab = None;
                }
                state.focused = state.active_workspace_window_order().last().copied();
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
                        workspace: state.active_workspace,
                        configured_size: Size::default(),
                        committed_size: Size::default(),
                        desired_pose: WindowPose::default(),
                        tiled_rect: Rect::default(),
                        floating: false,
                        fullscreen: false,
                        floating_rect: None,
                        weight: 1.0,
                        activated: false,
                        configured_tiled: false,
                        configured_fullscreen: false,
                    },
                );
                state.focused = Some(id);
                layout_dirty = true;
            }
        }
        Action::WindowRemoved { id } => {
            if state.windows.remove(&id).is_some() {
                state.order.retain(|w| *w != id);
                if state.grabbed_window() == Some(id) {
                    state.active_grab = None;
                }
                if state.focused == Some(id) {
                    state.focused = state.active_workspace_window_order().last().copied();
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
            let visible = state.active_workspace_window_order();
            if !visible.is_empty() {
                let next_idx = state
                    .focused
                    .and_then(|cur| visible.iter().position(|id| *id == cur))
                    .map_or(0, |idx| (idx + 1) % visible.len());
                state.focused = Some(visible[next_idx]);
            }
        }
        Action::FocusPrev => {
            let visible = state.active_workspace_window_order();
            if !visible.is_empty() {
                let len = visible.len();
                let prev_idx = state
                    .focused
                    .and_then(|cur| visible.iter().position(|id| *id == cur))
                    .map_or(0, |idx| (idx + len - 1) % len);
                state.focused = Some(visible[prev_idx]);
            }
        }
        Action::SwapMaster => {
            let tiled: Vec<WindowId> = state
                .layout_input()
                .windows
                .into_iter()
                .map(|w| w.id)
                .collect();
            if tiled.len() >= 2
                && let Some(focused) = state.focused
            {
                if focused == tiled[0] {
                    swap_window_order(&mut state.order, tiled[0], tiled[1]);
                } else if tiled.contains(&focused) {
                    swap_window_order(&mut state.order, tiled[0], focused);
                }
                layout_dirty = true;
            }
        }
        Action::CloseFocused => {
            if let Some(id) = state.focused {
                effects.push(Effect::CloseWindow { id });
            }
        }
        Action::ToggleFloating { id } => {
            toggle_window_floating(state, id);
            layout_dirty = true;
        }
        Action::ToggleFocusedFloating => {
            if let Some(id) = state.focused {
                toggle_window_floating(state, id);
                layout_dirty = true;
            }
        }
        Action::ResizeFocused { dx, dy } => {
            if let Some(id) = state.focused {
                let applied = apply_keyboard_resize(state, id, dx, dy);
                if applied {
                    layout_dirty = true;
                    configure_dirty = true;
                }
            }
        }
        Action::ResizeMaster { delta } => {
            let next = (state.master_ratio + delta).clamp(MIN_MASTER_RATIO, MAX_MASTER_RATIO);
            if (next - state.master_ratio).abs() > f32::EPSILON {
                state.master_ratio = next;
                layout_dirty = true;
            }
        }
        Action::Spawn { program, args } => {
            if !program.trim().is_empty() {
                effects.push(Effect::SpawnProcess { program, args });
            }
        }
        Action::Quit => {
            effects.push(Effect::QuitCompositor);
        }
        Action::BeginMove { window, pointer } => {
            if let Some(win) = state.windows.get(&window) {
                let start_rect = win.desired_pose.rect;
                let was_floating = win.floating || state.is_floating_layout();
                state.focused = Some(window);
                state.active_grab = Some(ActiveGrab::Move {
                    window,
                    start_pointer: pointer,
                    start_rect,
                    current_pointer: pointer,
                    hovered_target: None,
                    was_floating,
                });
                apply_active_move_pose(state);
            }
        }
        Action::BeginResize {
            window,
            pointer,
            edges,
        } => {
            if let Some(win) = state.windows.get(&window) {
                let start_rect = win.desired_pose.rect;
                let floating_layout = state.is_floating_layout();
                let floating_mode =
                    win.floating || floating_layout || state.tiled_window_count() <= 1;
                let resolved_edges = edges
                    .filter(|e| !e.is_empty())
                    .unwrap_or_else(|| ResizeEdges::from_pointer(start_rect, pointer));
                let stack_divider =
                    if floating_mode || !(resolved_edges.top || resolved_edges.bottom) {
                        None
                    } else {
                        let probe_y = if resolved_edges.top && !resolved_edges.bottom {
                            start_rect.y
                        } else if resolved_edges.bottom && !resolved_edges.top {
                            start_rect.y + start_rect.height
                        } else {
                            pointer.1
                        };
                        compute_stack_divider_grab(state, window, start_rect, probe_y)
                    };
                state.focused = Some(window);
                if floating_mode && let Some(win_mut) = state.windows.get_mut(&window) {
                    if !floating_layout {
                        win_mut.floating = true;
                    }
                    win_mut.floating_rect = Some(start_rect);
                }
                state.active_grab = Some(ActiveGrab::Resize {
                    window,
                    start_pointer: pointer,
                    start_rect,
                    start_master_ratio: state.master_ratio,
                    stack_divider,
                    edges: resolved_edges,
                    floating_mode,
                });
            }
        }
        Action::UpdateGrab { pointer } => {
            match state.active_grab.clone() {
                Some(ActiveGrab::Move {
                    window,
                    start_pointer,
                    start_rect,
                    was_floating,
                    ..
                }) => {
                    let hovered_target = if was_floating {
                        None
                    } else {
                        state.tiled_slot_at(pointer.0, pointer.1, window)
                    };
                    state.active_grab = Some(ActiveGrab::Move {
                        window,
                        start_pointer,
                        start_rect,
                        current_pointer: pointer,
                        hovered_target,
                        was_floating,
                    });
                    apply_active_move_pose(state);
                }
                Some(ActiveGrab::Resize {
                    window,
                    start_pointer,
                    start_rect,
                    start_master_ratio,
                    stack_divider,
                    edges,
                    floating_mode,
                }) => {
                    let dx = pointer.0 - start_pointer.0;
                    let dy = pointer.1 - start_pointer.1;
                    if floating_mode {
                        let (new_x, new_w) = if edges.left && !edges.right {
                            let w = (start_rect.width - dx).max(MIN_WINDOW_WIDTH);
                            (start_rect.x + start_rect.width - w, w)
                        } else if edges.right && !edges.left {
                            (start_rect.x, (start_rect.width + dx).max(MIN_WINDOW_WIDTH))
                        } else {
                            (start_rect.x, start_rect.width)
                        };
                        let (new_y, new_h) = if edges.top && !edges.bottom {
                            let h = (start_rect.height - dy).max(MIN_WINDOW_HEIGHT);
                            (start_rect.y + start_rect.height - h, h)
                        } else if edges.bottom && !edges.top {
                            (
                                start_rect.y,
                                (start_rect.height + dy).max(MIN_WINDOW_HEIGHT),
                            )
                        } else {
                            (start_rect.y, start_rect.height)
                        };
                        let new_rect = Rect::new(new_x, new_y, new_w, new_h);
                        let keep_tiled_membership = state.is_floating_layout();
                        if let Some(win) = state.windows.get_mut(&window) {
                            if !keep_tiled_membership {
                                win.floating = true;
                            }
                            win.floating_rect = Some(new_rect);
                            win.desired_pose.rect = new_rect;
                            win.desired_pose.decorations = DecorationStyle::FloatingTitlebar;
                        }
                        configure_dirty = true;
                    } else {
                        // Tiled horizontal resize: exact 1:1 tracking when pulling left/right edges.
                        if edges.left || edges.right {
                            let usable_w = (state.output_size.width - state.outer_gap * 2).max(1);
                            let avail_w = (usable_w - state.inner_gap).max(2) as f32;
                            state.master_ratio = (start_master_ratio + dx / avail_w)
                                .clamp(MIN_MASTER_RATIO, MAX_MASTER_RATIO);
                        }

                        // Tiled vertical resize: transfer weight conservatively between the two
                        // stack windows sharing the moved horizontal divider so `total_weight`
                        // stays constant and the divider tracks `dy` 1:1 in both directions.
                        if let Some(div) = stack_divider {
                            let usable_h =
                                (state.output_size.height - state.top_inset - state.outer_gap * 2)
                                    .max(1);
                            let stack_count_i32 = i32::try_from(div.stack_count).unwrap_or(2);
                            let inner_total = state
                                .inner_gap
                                .saturating_mul(stack_count_i32.saturating_sub(1));
                            let avail_h = (usable_h - inner_total).max(stack_count_i32) as f32;

                            let pair_sum = div.start_upper_weight + div.start_lower_weight;
                            let min_weight = ((MIN_WINDOW_HEIGHT / avail_h)
                                * div.total_stack_weight)
                                .clamp(0.05, pair_sum * 0.45);
                            let delta_weight = (dy / avail_h) * div.total_stack_weight;
                            let new_upper = (div.start_upper_weight + delta_weight)
                                .clamp(min_weight, pair_sum - min_weight);
                            let new_lower = pair_sum - new_upper;

                            if let Some(upper_win) = state.windows.get_mut(&div.upper) {
                                upper_win.weight = new_upper;
                            }
                            if let Some(lower_win) = state.windows.get_mut(&div.lower) {
                                lower_win.weight = new_lower;
                            }
                        }
                        layout_dirty = true;
                    }
                }
                None => {}
            }
        }
        Action::EndGrab => {
            if let Some(grab) = state.active_grab.take() {
                match grab {
                    ActiveGrab::Move {
                        window,
                        start_pointer,
                        start_rect,
                        current_pointer,
                        hovered_target,
                        was_floating,
                    } => {
                        let dx = current_pointer.0 - start_pointer.0;
                        let dy = current_pointer.1 - start_pointer.1;
                        let moved_rect = Rect::new(
                            start_rect.x + dx,
                            start_rect.y + dy,
                            start_rect.width,
                            start_rect.height,
                        );

                        if was_floating {
                            if let Some(win) = state.windows.get_mut(&window) {
                                win.floating_rect = Some(moved_rect);
                            }
                        } else if let Some(target) = hovered_target {
                            swap_window_order(&mut state.order, window, target);
                        } else if state.tiled_window_count() <= 1
                            && dx.hypot(dy) >= DETACH_DRAG_THRESHOLD_PX
                            && let Some(win) = state.windows.get_mut(&window)
                        {
                            win.floating = true;
                            win.floating_rect = Some(moved_rect);
                        }
                        layout_dirty = true;
                    }
                    ActiveGrab::Resize { .. } => {
                        layout_dirty = true;
                    }
                }
            }
        }
        Action::Relayout => {
            layout_dirty = true;
        }
        Action::ToggleLauncher => {
            effects.push(Effect::ToggleLauncher);
        }
        Action::OpenWallpaperPicker => {
            effects.push(Effect::OpenWallpaperPicker);
        }
        Action::NextWallpaper => {
            effects.push(Effect::NextWallpaper);
        }
        Action::OpenCaptureOverlay { mode } => {
            effects.push(Effect::OpenCaptureOverlay { mode });
        }
        Action::ToggleScreenRecording => {
            effects.push(Effect::ToggleScreenRecording);
        }
        Action::SetFullscreen { id, fullscreen } => {
            if let Some(win) = state.windows.get_mut(&id)
                && win.fullscreen != fullscreen
            {
                win.fullscreen = fullscreen;
                if fullscreen {
                    state.focused = Some(id);
                }
                layout_dirty = true;
            }
        }
    }

    let focus_changed = state.focused != prev_focus;
    if focus_changed {
        // Focus-driven layouts (e.g. `kylver.scroll`) shift window poses when focus changes.
        layout_dirty = true;
    }

    if layout_dirty {
        apply_layout(state, layout);
        // If a move grab is still active while a relayout occurred, keep the grabbed window 1:1.
        apply_active_move_pose(state);
        configure_dirty = true;
    }

    if focus_changed {
        effects.push(Effect::SetKeyboardFocus { id: state.focused });
        configure_dirty = true;
    }

    if configure_dirty {
        let is_floating_layout = state.is_floating_layout();
        for &id in &state.order {
            if let Some(win) = state.windows.get_mut(&id)
                && win.workspace == state.active_workspace
            {
                let should_activate = state.focused == Some(id);
                let should_tile = !win.floating && !win.fullscreen && !is_floating_layout;
                let should_fullscreen = win.fullscreen;
                let target_size = Size::new(
                    (win.desired_pose.rect.width.round() as i32).max(1),
                    (win.desired_pose.rect.height.round() as i32).max(1),
                );
                if win.configured_size != target_size
                    || win.activated != should_activate
                    || win.configured_tiled != should_tile
                    || win.configured_fullscreen != should_fullscreen
                {
                    win.configured_size = target_size;
                    win.activated = should_activate;
                    win.configured_tiled = should_tile;
                    win.configured_fullscreen = should_fullscreen;
                    effects.push(Effect::ConfigureWindow {
                        id,
                        size: target_size,
                        activated: should_activate,
                        tiled: should_tile,
                        fullscreen: should_fullscreen,
                    });
                }
            }
        }
    }

    effects
}

fn cycle_active_workspace_layout(state: &mut CompositorState) {
    if state.available_layouts.len() <= 1 {
        return;
    }
    let current = state.active_layout_id().to_owned();
    let next_idx = state
        .available_layouts
        .iter()
        .position(|id| id == &current)
        .map_or(0, |idx| (idx + 1) % state.available_layouts.len());
    let next_id = state.available_layouts[next_idx].clone();
    state
        .workspace_layouts
        .insert(state.active_workspace, next_id);
}

fn apply_layout(state: &mut CompositorState, engine: Option<&mut dyn LayoutEngine>) {
    let input = state.layout_input();
    let tiled_poses = if let Some(engine) = engine {
        match engine.compute(&input) {
            Ok(poses) => poses,
            Err(_) => MasterFallbackLayout.compute(&input).unwrap_or_default(),
        }
    } else {
        MasterFallbackLayout.compute(&input).unwrap_or_default()
    };

    let is_floating_ws = state.is_floating_layout();
    for (id, mut pose) in tiled_poses {
        if let Some(win) = state.windows.get_mut(&id)
            && !win.floating
        {
            if is_floating_ws {
                // Preserve user-dragged/resized floating bounds while honoring floating z-order.
                if let Some(saved) = win.floating_rect {
                    pose.rect = saved;
                }
                win.desired_pose = pose;
            } else {
                win.tiled_rect = pose.rect;
                win.desired_pose = pose;
            }
        }
    }

    // Position floating windows on the active workspace above tiled windows.
    let mut floating_z = FLOATING_BASE_Z;
    for &id in &state.order {
        if let Some(win) = state.windows.get_mut(&id)
            && win.workspace == state.active_workspace
            && win.floating
            && !win.fullscreen
        {
            let rect = win.floating_rect.unwrap_or(win.desired_pose.rect);
            let z = if state.focused == Some(id) {
                floating_z + 50
            } else {
                floating_z
            };
            win.desired_pose = WindowPose {
                rect,
                z_index: z,
                decorations: DecorationStyle::FloatingTitlebar,
                ..WindowPose::default()
            };
            floating_z += 1;
        }
    }

    // Fullscreen windows cover the entire output (including the top status bar).
    let out_rect = Rect::new(
        0.0,
        0.0,
        state.output_size.width.max(1) as f32,
        state.output_size.height.max(1) as f32,
    );
    for &id in &state.order {
        if let Some(win) = state.windows.get_mut(&id)
            && win.workspace == state.active_workspace
            && win.fullscreen
        {
            win.desired_pose = WindowPose {
                rect: out_rect,
                z_index: FULLSCREEN_Z,
                decorations: DecorationStyle::None,
                ..WindowPose::default()
            };
        }
    }
}

fn apply_active_move_pose(state: &mut CompositorState) {
    let Some(ActiveGrab::Move {
        window,
        start_pointer,
        start_rect,
        current_pointer,
        ..
    }) = state.active_grab
    else {
        return;
    };

    if let Some(win) = state.windows.get_mut(&window) {
        let dx = current_pointer.0 - start_pointer.0;
        let dy = current_pointer.1 - start_pointer.1;
        win.desired_pose.rect = Rect::new(
            start_rect.x + dx,
            start_rect.y + dy,
            start_rect.width,
            start_rect.height,
        );
        win.desired_pose.z_index = DRAG_ACTIVE_Z;
        win.desired_pose.opacity = 0.94;
    }
}

fn toggle_window_floating(state: &mut CompositorState, id: WindowId) {
    if let Some(win) = state.windows.get_mut(&id) {
        win.floating = !win.floating;
        if win.floating {
            let cur = win.desired_pose.rect;
            let rect = win.floating_rect.unwrap_or_else(|| {
                let w = (cur.width * 0.75).max(MIN_WINDOW_WIDTH);
                let h = (cur.height * 0.75).max(MIN_WINDOW_HEIGHT);
                let x = cur.x + (cur.width - w) * 0.5;
                let y = cur.y + (cur.height - h) * 0.5;
                Rect::new(x, y, w, h)
            });
            win.floating_rect = Some(rect);
        }
    }
}

fn apply_keyboard_resize(state: &mut CompositorState, id: WindowId, dx: f32, dy: f32) -> bool {
    let Some(win) = state.windows.get(&id) else {
        return false;
    };
    let start_rect = win.desired_pose.rect;

    if win.floating || state.is_floating_layout() {
        let new_rect = Rect::new(
            start_rect.x,
            start_rect.y,
            (start_rect.width + dx).max(MIN_WINDOW_WIDTH),
            (start_rect.height + dy).max(MIN_WINDOW_HEIGHT),
        );
        if let Some(win_mut) = state.windows.get_mut(&id) {
            win_mut.floating_rect = Some(new_rect);
            win_mut.desired_pose.rect = new_rect;
        }
        return true;
    }

    if state.tiled_window_count() <= 1 {
        return false;
    }

    if dx.abs() > f32::EPSILON {
        let usable_w = (state.output_size.width - state.outer_gap * 2).max(1);
        let avail_w = (usable_w - state.inner_gap).max(2) as f32;
        state.master_ratio =
            (state.master_ratio + dx / avail_w).clamp(MIN_MASTER_RATIO, MAX_MASTER_RATIO);
    }

    if dy.abs() > f32::EPSILON
        && let Some(div) = compute_stack_divider_grab(
            state,
            id,
            start_rect,
            start_rect.y + start_rect.height * 0.75,
        )
    {
        let usable_h = (state.output_size.height - state.top_inset - state.outer_gap * 2).max(1);
        let stack_count_i32 = i32::try_from(div.stack_count).unwrap_or(2);
        let inner_total = state
            .inner_gap
            .saturating_mul(stack_count_i32.saturating_sub(1));
        let avail_h = (usable_h - inner_total).max(stack_count_i32) as f32;

        let pair_sum = div.start_upper_weight + div.start_lower_weight;
        let min_weight =
            ((MIN_WINDOW_HEIGHT / avail_h) * div.total_stack_weight).clamp(0.05, pair_sum * 0.45);
        let delta_weight = (dy / avail_h) * div.total_stack_weight;
        let new_upper =
            (div.start_upper_weight + delta_weight).clamp(min_weight, pair_sum - min_weight);
        let new_lower = pair_sum - new_upper;

        if let Some(upper_win) = state.windows.get_mut(&div.upper) {
            upper_win.weight = new_upper;
        }
        if let Some(lower_win) = state.windows.get_mut(&div.lower) {
            lower_win.weight = new_lower;
        }
    }

    true
}

fn compute_stack_divider_grab(
    state: &CompositorState,
    window: WindowId,
    start_rect: Rect,
    pointer_y: f32,
) -> Option<StackDividerGrab> {
    let tiled = state.layout_input().windows;
    if tiled.len() < 3 {
        // Need master + at least 2 stack windows to have a horizontal stack divider.
        return None;
    }
    let stack = &tiled[1..];
    let stack_idx = stack.iter().position(|w| w.id == window)?;
    let (upper_idx, lower_idx) = if stack_idx == 0 {
        (0, 1)
    } else if stack_idx + 1 == stack.len() || pointer_y < start_rect.y + start_rect.height * 0.5 {
        (stack_idx - 1, stack_idx)
    } else {
        (stack_idx, stack_idx + 1)
    };

    let upper = &stack[upper_idx];
    let lower = &stack[lower_idx];
    let start_upper_weight = upper.weight.max(0.1);
    let start_lower_weight = lower.weight.max(0.1);
    let total_stack_weight: f32 = stack
        .iter()
        .map(|w| w.weight.max(0.1))
        .sum::<f32>()
        .max(0.1);

    Some(StackDividerGrab {
        upper: upper.id,
        lower: lower.id,
        start_upper_weight,
        start_lower_weight,
        total_stack_weight,
        stack_count: stack.len(),
    })
}

fn swap_window_order(order: &mut [WindowId], a: WindowId, b: WindowId) {
    let pos_a = order.iter().position(|id| *id == a);
    let pos_b = order.iter().position(|id| *id == b);
    if let (Some(ia), Some(ib)) = (pos_a, pos_b) {
        order.swap(ia, ib);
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
            tiled: true,
            fullscreen: false,
        }));
    }

    #[test]
    fn two_windows_split_master_stack_and_reexpand_on_close() {
        let mut state = CompositorState::new(Size::new(1000, 600));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();

        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let effects = reduce(&mut state, Action::WindowAdded { id: w2 });

        // usable_w = 976, inner = 10 -> avail_w = 966. At default 0.55: master = 531, stack = 435.
        assert_eq!(state.focused_window(), Some(w2));
        assert!(effects.contains(&Effect::ConfigureWindow {
            id: w1,
            size: Size::new(531, 576),
            activated: false,
            tiled: true,
            fullscreen: false,
        }));
        assert!(effects.contains(&Effect::ConfigureWindow {
            id: w2,
            size: Size::new(435, 576),
            activated: true,
            tiled: true,
            fullscreen: false,
        }));

        let close_effects = reduce(&mut state, Action::WindowRemoved { id: w2 });
        assert_eq!(state.focused_window(), Some(w1));
        assert!(close_effects.contains(&Effect::ConfigureWindow {
            id: w1,
            size: Size::new(976, 576),
            activated: true,
            tiled: true,
            fullscreen: false,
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
    fn tiled_move_drag_swaps_stack_window_into_master_slot() {
        let mut state = CompositorState::new(Size::new(1000, 600));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });

        // Grab w2 (stack on right) and drag over w1 (master on left).
        let _ = reduce(
            &mut state,
            Action::BeginMove {
                window: w2,
                pointer: (700.0, 300.0),
            },
        );
        let _ = reduce(
            &mut state,
            Action::UpdateGrab {
                pointer: (200.0, 300.0),
            },
        );
        assert_eq!(state.active_drop_target(), Some(w1));
        assert_eq!(
            state.window(w2).expect("w2").desired_pose.z_index,
            DRAG_ACTIVE_Z
        );

        let effects = reduce(&mut state, Action::EndGrab);
        assert_eq!(state.window_order(), &[w2, w1]);
        assert_eq!(state.active_drop_target(), None);
        assert!(effects.contains(&Effect::ConfigureWindow {
            id: w2,
            size: Size::new(531, 576),
            activated: true,
            tiled: true,
            fullscreen: false,
        }));
    }

    #[test]
    fn tiled_resize_drag_adjusts_master_ratio_one_to_one() {
        let mut state = CompositorState::new(Size::new(1000, 600));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        let start_w = state.window(w1).expect("w1").desired_pose.rect.width;

        let _ = reduce(
            &mut state,
            Action::BeginResize {
                window: w1,
                pointer: (400.0, 300.0),
                edges: None,
            },
        );
        let effects = reduce(
            &mut state,
            Action::UpdateGrab {
                pointer: (500.0, 300.0),
            },
        );
        let end_w = state.window(w1).expect("w1").desired_pose.rect.width;
        assert!((end_w - (start_w + 100.0)).abs() <= 1.0);
        assert!(
            effects
                .iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { id, .. } if *id == w1))
        );
        let _ = reduce(&mut state, Action::EndGrab);
    }

    #[test]
    fn stack_vertical_resize_tracks_one_to_one_from_both_top_and_bottom_windows() {
        let mut state = CompositorState::new(Size::new(1000, 600));
        let master = state.allocate_window_id();
        let top = state.allocate_window_id();
        let bottom = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: master });
        let _ = reduce(&mut state, Action::WindowAdded { id: top });
        let _ = reduce(&mut state, Action::WindowAdded { id: bottom });

        let top_h0 = state.window(top).expect("top").desired_pose.rect.height;
        let bot_h0 = state
            .window(bottom)
            .expect("bottom")
            .desired_pose
            .rect
            .height;

        // Dragging top stack window DOWN by +80 px grows top by +80 and shrinks bottom by -80.
        let _ = reduce(
            &mut state,
            Action::BeginResize {
                window: top,
                pointer: (750.0, 150.0),
                edges: None,
            },
        );
        let _ = reduce(
            &mut state,
            Action::UpdateGrab {
                pointer: (750.0, 230.0),
            },
        );
        let _ = reduce(&mut state, Action::EndGrab);
        let top_h1 = state.window(top).expect("top").desired_pose.rect.height;
        let bot_h1 = state
            .window(bottom)
            .expect("bottom")
            .desired_pose
            .rect
            .height;
        assert!(
            (top_h1 - (top_h0 + 80.0)).abs() <= 1.0,
            "top expected +80, got {}",
            top_h1 - top_h0
        );
        assert!(
            (bot_h1 - (bot_h0 - 80.0)).abs() <= 1.0,
            "bottom expected -80, got {}",
            bot_h1 - bot_h0
        );

        // Dragging bottom stack window UP by -120 px grows bottom by +120 and shrinks top by -120.
        let _ = reduce(
            &mut state,
            Action::BeginResize {
                window: bottom,
                pointer: (750.0, 480.0),
                edges: None,
            },
        );
        let _ = reduce(
            &mut state,
            Action::UpdateGrab {
                pointer: (750.0, 360.0),
            },
        );
        let _ = reduce(&mut state, Action::EndGrab);
        let top_h2 = state.window(top).expect("top").desired_pose.rect.height;
        let bot_h2 = state
            .window(bottom)
            .expect("bottom")
            .desired_pose
            .rect
            .height;
        assert!(
            (top_h2 - (top_h1 - 120.0)).abs() <= 1.0,
            "top expected -120, got {}",
            top_h2 - top_h1
        );
        assert!(
            (bot_h2 - (bot_h1 + 120.0)).abs() <= 1.0,
            "bottom expected +120, got {}",
            bot_h2 - bot_h1
        );
    }

    #[test]
    fn floating_move_and_resize_update_bounds_one_to_one() {
        let mut state = CompositorState::new(Size::new(1000, 600));
        let w1 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::ToggleFloating { id: w1 });
        let start = state.window(w1).expect("w1").desired_pose.rect;

        let _ = reduce(
            &mut state,
            Action::BeginMove {
                window: w1,
                pointer: (200.0, 200.0),
            },
        );
        let _ = reduce(
            &mut state,
            Action::UpdateGrab {
                pointer: (260.0, 240.0),
            },
        );
        let _ = reduce(&mut state, Action::EndGrab);
        let moved = state.window(w1).expect("w1").desired_pose.rect;
        assert!((moved.x - (start.x + 60.0)).abs() < 0.01);
        assert!((moved.y - (start.y + 40.0)).abs() < 0.01);

        // Grabbing bottom-right corner grows width & height while keeping top-left anchored.
        let br_x = moved.x + moved.width - 20.0;
        let br_y = moved.y + moved.height - 20.0;
        let _ = reduce(
            &mut state,
            Action::BeginResize {
                window: w1,
                pointer: (br_x, br_y),
                edges: None,
            },
        );
        let _ = reduce(
            &mut state,
            Action::UpdateGrab {
                pointer: (br_x + 80.0, br_y + 50.0),
            },
        );
        let _ = reduce(&mut state, Action::EndGrab);
        let resized = state.window(w1).expect("w1").desired_pose.rect;
        assert!((resized.x - moved.x).abs() < 0.01);
        assert!((resized.y - moved.y).abs() < 0.01);
        assert!((resized.width - (moved.width + 80.0)).abs() < 0.01);
        assert!((resized.height - (moved.height + 50.0)).abs() < 0.01);

        // Grabbing top-left corner moves x/y while anchoring bottom-right corner.
        let tl_x = resized.x + 20.0;
        let tl_y = resized.y + 20.0;
        let anchor_r = resized.x + resized.width;
        let anchor_b = resized.y + resized.height;
        let _ = reduce(
            &mut state,
            Action::BeginResize {
                window: w1,
                pointer: (tl_x, tl_y),
                edges: None,
            },
        );
        let _ = reduce(
            &mut state,
            Action::UpdateGrab {
                pointer: (tl_x - 40.0, tl_y - 30.0),
            },
        );
        let _ = reduce(&mut state, Action::EndGrab);
        let after_tl = state.window(w1).expect("w1").desired_pose.rect;
        assert!((after_tl.x - (resized.x - 40.0)).abs() < 0.01);
        assert!((after_tl.y - (resized.y - 30.0)).abs() < 0.01);
        assert!(((after_tl.x + after_tl.width) - anchor_r).abs() < 0.01);
        assert!(((after_tl.y + after_tl.height) - anchor_b).abs() < 0.01);

        // Grabbing top-center edge adjusts ONLY y/height (leaves x/width untouched) and clamps
        // safely at MIN_WINDOW_HEIGHT without sliding the anchored bottom edge.
        let tc_x = after_tl.x + after_tl.width * 0.5;
        let tc_y = after_tl.y + 15.0;
        let _ = reduce(
            &mut state,
            Action::BeginResize {
                window: w1,
                pointer: (tc_x, tc_y),
                edges: None,
            },
        );
        let _ = reduce(
            &mut state,
            Action::UpdateGrab {
                pointer: (tc_x + 90.0, tc_y + 1000.0),
            },
        );
        let _ = reduce(&mut state, Action::EndGrab);
        let after_top = state.window(w1).expect("w1").desired_pose.rect;
        assert!((after_top.x - after_tl.x).abs() < 0.01);
        assert!((after_top.width - after_tl.width).abs() < 0.01);
        assert!((after_top.height - MIN_WINDOW_HEIGHT).abs() < 0.01);
        assert!(((after_top.y + after_top.height) - anchor_b).abs() < 0.01);
    }

    #[test]
    fn key_chord_parses_mod_aliases_and_normalizes_keys() {
        let enter = KeyChord::parse("Mod+Enter").expect("parse Mod+Enter");
        assert!(enter.modifiers.mod_key);
        assert!(!enter.modifiers.shift);
        assert_eq!(enter.key, "return");

        let close = KeyChord::parse("Mod+W").expect("parse Mod+W");
        assert!(close.modifiers.mod_key);
        assert_eq!(close.key, "w");

        let resize = KeyChord::parse("Mod+Shift+Left").expect("parse Mod+Shift+Left");
        assert!(resize.modifiers.mod_key && resize.modifiers.shift);
        assert_eq!(resize.key, "left");
    }

    #[test]
    fn keyboard_resize_and_spawn_and_quit_emit_expected_effects() {
        let mut state = CompositorState::new(Size::new(1000, 600));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        let start_w1 = state.window(w1).expect("w1").desired_pose.rect.width;

        let resize_effects = reduce(&mut state, Action::ResizeFocused { dx: 64.0, dy: 0.0 });
        let end_w1 = state.window(w1).expect("w1").desired_pose.rect.width;
        assert!((end_w1 - (start_w1 + 64.0)).abs() <= 1.0);
        assert!(
            resize_effects
                .iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { id, .. } if *id == w1))
        );

        let spawn_effects = reduce(
            &mut state,
            Action::Spawn {
                program: "foot".to_owned(),
                args: Vec::new(),
            },
        );
        assert_eq!(
            spawn_effects,
            vec![Effect::SpawnProcess {
                program: "foot".to_owned(),
                args: Vec::new(),
            }]
        );

        let quit_effects = reduce(&mut state, Action::Quit);
        assert_eq!(quit_effects, vec![Effect::QuitCompositor]);
    }

    #[test]
    fn window_pose_hit_test_inverts_scale_around_anchor() {
        let pose = WindowPose {
            rect: Rect::new(100.0, 100.0, 200.0, 100.0),
            scale: 0.5,
            anchor: Anchor { x: 0.5, y: 0.5 },
            ..WindowPose::default()
        };
        assert_eq!(pose.hit_test_local(200.0, 150.0), Some((100.0, 50.0)));
        assert_eq!(pose.hit_test_local(150.0, 125.0), Some((0.0, 0.0)));
        assert_eq!(pose.hit_test_local(149.0, 150.0), None);
    }

    #[test]
    fn repeated_switch_workspace_cycles_per_workspace_layout_independently() {
        let mut state = CompositorState::new(Size::new(1000, 600));
        let _ = reduce(
            &mut state,
            Action::SetAvailableLayouts {
                layouts: vec![
                    "kylver.master".to_owned(),
                    "kylver.dwindle".to_owned(),
                    "kylver.scroll".to_owned(),
                ],
                default_layout: "kylver.master".to_owned(),
            },
        );
        assert_eq!(state.active_workspace(), 1);
        assert_eq!(state.active_layout_id(), "kylver.master");

        // Repeated Mod+1 cycles workspace 1: master -> dwindle -> scroll -> master.
        let _ = reduce(&mut state, Action::SwitchWorkspace(1));
        assert_eq!(state.active_layout_id(), "kylver.dwindle");

        // Switching to workspace 2 starts on default master without altering workspace 1.
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        assert_eq!(state.active_workspace(), 2);
        assert_eq!(state.active_layout_id(), "kylver.master");
        assert_eq!(state.workspace_layout_id(1), "kylver.dwindle");

        // Returning to workspace 1 restores dwindle; repeating Mod+1 advances to scroll -> master.
        let _ = reduce(&mut state, Action::SwitchWorkspace(1));
        assert_eq!(state.active_layout_id(), "kylver.dwindle");
        let _ = reduce(&mut state, Action::SwitchWorkspace(1));
        assert_eq!(state.active_layout_id(), "kylver.scroll");
        let _ = reduce(&mut state, Action::SwitchWorkspace(1));
        assert_eq!(state.active_layout_id(), "kylver.master");
    }

    #[test]
    fn set_floating_rect_floats_and_positions_window() {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let w1 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let dialog = Rect::new(340.0, 180.0, 600.0, 360.0);
        let _ = reduce(
            &mut state,
            Action::SetFloatingRect {
                id: w1,
                rect: dialog,
            },
        );
        let win = state.window(w1).expect("window exists");
        assert!(win.floating);
        assert_eq!(win.floating_rect, Some(dialog));
        assert_eq!(win.desired_pose.rect, dialog);
    }
}
