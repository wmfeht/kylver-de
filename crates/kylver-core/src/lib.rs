//! Pure Elm-style `(State, Action) -> (DesiredState, Effects[])` compositor core, three-geometry
//! window model (configured, committed, visual [`WindowPose`]), critically damped spring
//! reconciliation ([`SpringReconciler`]), inverse hit-testing, interactive move/resize grab state
//! machines, and pluggable [`LayoutEngine`] support.

pub mod astronomy;
pub mod decoration;
pub mod layout_contract;
pub mod night_light;
pub mod output;
pub mod overview;
pub mod session_lock;
pub mod spring;

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

pub use astronomy::{
    DaylightKind, DaylightTimes, SolarPosition, daylight_times, solar_position, subsolar_point,
};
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
pub use layout_contract::{
    Direction, DragKind, GesturePhase, LayoutEffects, LayoutEvent, LayoutValue, TabEntrySpec,
    TabPosition, TabStripSpec, WorkspaceTarget,
};
pub use night_light::{
    DEFAULT_DAY_TEMP_K, DEFAULT_NIGHT_TEMP_K, DEFAULT_TRANSITION_MINS, MAX_NIGHT_LIGHT_TEMP_K,
    MIN_NIGHT_LIGHT_TEMP_K, NightLightConfig, NightLightEvaluation, NightLightMode, clamp_kelvin,
    evaluate_night_light_kelvin,
};
pub use output::{OutputCoreState, OutputId, OutputInsets};
pub use overview::{
    AppCatalogEntry, CELL_INNER_PAD, DEFAULT_MAX_GHOST_CARDS, DEFAULT_OVERVIEW_CARD_GAP,
    DEFAULT_OVERVIEW_CELL_SIZE, DEFAULT_OVERVIEW_LABEL_GAP, DEFAULT_OVERVIEW_LABEL_HEIGHT,
    DEFAULT_OVERVIEW_ZOOM, EMPTY_SECTION_PLACEHOLDER_HEIGHT, GOOD_APP_MATCH_THRESHOLD,
    GOOD_WINDOW_MATCH_THRESHOLD, GlobalOverviewLayout, GlobalOverviewLayoutInput,
    GlobalOverviewSectionInput, GlobalOverviewWindow, MAX_GHOST_CARDS_HARD_CAP,
    MAX_OVERVIEW_CELL_SIZE, MAX_OVERVIEW_FILTER_CHARS, MIN_OVERVIEW_CELL_SIZE,
    OVERVIEW_BOTTOM_MARGIN, OVERVIEW_FILTER_HUD_INSET, OVERVIEW_MAX_CONTAINER_WIDTH,
    OVERVIEW_SIDE_MARGIN, OVERVIEW_TOP_MARGIN, OverviewCardGeometry, OverviewDirection,
    OverviewFilterResult, OverviewItemId, OverviewLayout, OverviewLayoutInput,
    OverviewSectionHeaderGeometry, OverviewSectionKind, OverviewState, OverviewWindow, ROW_GAP,
    SECTION_GAP, SECTION_HEADER_GAP, SECTION_HEADER_HEIGHT, compute_global_overview_layout,
    compute_overview_poses, derive_overview_cards, filter_overview_items, fuzzy_subsequence_score,
    hit_test_card_or_label, hit_test_card_or_label_scrolled, match_overview_window,
    rank_global_overview_items, score_app_catalog_entry, score_fuzzy_candidate,
    score_overview_window_fuzzy,
};
pub use session_lock::{DpmsMode, LidCloseAction, PowerButtonAction, SessionLockPhase};
pub use spring::{ReconciledWindow, SpringConfig, SpringReconciler, SpringScalar};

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
#[derive(Debug, Clone, PartialEq)]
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
    /// When `true`, skips rendering and hit-testing without resizing the client (e.g. inactive tab).
    pub hidden: bool,
    /// When `false`, suppresses pointer hover-to-focus on this window (e.g. partially visible
    /// edge columns in scrollable layouts).
    pub hover_focusable: bool,
    /// Optional tab indicator strip metadata rendered by server-side decorations.
    pub tab_strip: Option<TabStripSpec>,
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
            hidden: false,
            hover_focusable: true,
            tab_strip: None,
        }
    }
}

impl WindowPose {
    /// Maps a compositor-space point into window-local coordinates using the inverse pose
    /// transform. Returns `None` if the window is hidden or the point falls outside its logical rect.
    #[must_use]
    pub fn hit_test_local(&self, px: f32, py: f32) -> Option<(f32, f32)> {
        if self.hidden || self.scale <= f32::EPSILON || self.opacity <= 0.0 {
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

/// Snapshot of a single workspace window passed into a [`LayoutEngine`].
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutWindow {
    /// Window identifier.
    pub id: WindowId,
    /// Zero-based slot index in workspace order (`0` is master in master-stack layouts).
    pub order: usize,
    /// Whether this window currently has focus.
    pub focused: bool,
    /// Relative size weight within its group (e.g. stack height weight, default `1.0`).
    pub weight: f32,
    /// Last buffer size actually committed by the Wayland client.
    pub committed_size: Size,
    /// Wayland `app_id` or X11 `WM_CLASS` (empty when unset).
    pub app_id: String,
    /// Window title (empty when unset).
    pub title: String,
    /// Whether this window is currently pinned floating.
    pub floating: bool,
    /// Whether this window is currently fullscreen.
    pub fullscreen: bool,
    /// Saved floating bounds when present (for pinned floating windows or moved/resized windows
    /// in floating layouts).
    pub floating_rect: Option<Rect>,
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
    /// 1-based workspace ID being laid out.
    pub workspace: u32,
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

    /// Handles a compositor lifecycle, directional, drag, scroll, or gesture [`LayoutEvent`] on
    /// `workspace` and optionally returns declarative [`LayoutEffects`].
    ///
    /// Stateless layouts inherit the default no-op implementation.
    ///
    /// # Errors
    /// Returns a human-readable error description if event handling fails.
    fn on_event(
        &mut self,
        _workspace: u32,
        _event: &LayoutEvent,
        _input: &LayoutInput,
    ) -> Result<LayoutEffects, String> {
        Ok(LayoutEffects::default())
    }

    /// Handles a named layout command dispatched by keybinds or `kylverctl` on `workspace` and
    /// optionally returns declarative [`LayoutEffects`].
    ///
    /// Stateless layouts inherit the default no-op implementation.
    ///
    /// # Errors
    /// Returns a human-readable error description if command execution fails.
    fn on_command(
        &mut self,
        _workspace: u32,
        _command: &str,
        _args: &BTreeMap<String, LayoutValue>,
        _input: &LayoutInput,
    ) -> Result<LayoutEffects, String> {
        Ok(LayoutEffects::default())
    }

    /// Returns the layout's canonical horizontal window ordering (including hidden background
    /// tabs) for `Mod+O` overview mode on `workspace`, or `None` to fall back to compositor order.
    fn overview_order(&mut self, _workspace: u32, _input: &LayoutInput) -> Option<Vec<WindowId>> {
        None
    }

    /// Optionally computes custom zero-reflow overview poses for the already-filtered
    /// `input.items`. Returning `Ok(None)` uses the built-in horizontal strip
    /// ([`compute_overview_poses`]).
    ///
    /// # Errors
    /// Returns a human-readable error description if custom overview layout evaluation fails.
    fn compute_overview(
        &mut self,
        _workspace: u32,
        _input: &OverviewLayoutInput,
    ) -> Result<Option<OverviewLayout>, String> {
        Ok(None)
    }

    /// Releases any plugin-owned state associated with `workspace`.
    fn drop_workspace_state(&mut self, _workspace: u32) {}
}

/// Built-in Rust fallback master-stack tiling layout used when no plugin is active or on error.
#[derive(Debug, Default, Clone, Copy)]
pub struct MasterFallbackLayout;

impl LayoutEngine for MasterFallbackLayout {
    fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
        let mut poses = LayoutOutput::new();
        if input.windows.is_empty() {
            return Ok(poses);
        }

        let top_inset = input.top_inset.max(0);
        let outer = input.outer_gap.max(0);
        let inner = input.inner_gap.max(0);
        let origin_y = top_inset + outer;
        let usable_w = (input.output_size.width - outer * 2).max(1);
        let usable_h = (input.output_size.height - top_inset - outer * 2).max(1);

        if input.layout_id == FLOATING_LAYOUT_ID {
            let count = input.windows.len();
            let count_i32 = i32::try_from(count).unwrap_or(i32::MAX - 64);
            let win_w =
                ((usable_w as f32 * 0.68).round() as i32).clamp(160.min(usable_w), usable_w);
            let win_h =
                ((usable_h as f32 * 0.72).round() as i32).clamp(120.min(usable_h), usable_h);
            let slack_x = (usable_w - win_w).max(0);
            let slack_y = (usable_h - win_h).max(0);
            let step = 36_i32;
            let total_cx = slack_x.min(step.saturating_mul((count_i32 - 1).max(0)));
            let total_cy = slack_y.min(step.saturating_mul((count_i32 - 1).max(0)));
            let base_x = outer + (slack_x - total_cx) / 2;
            let base_y = origin_y + (slack_y - total_cy) / 2;

            for (idx, win) in input.windows.iter().enumerate() {
                let idx_i32 = i32::try_from(idx).unwrap_or(0);
                let offset_idx = idx_i32 % 6;
                let rect = win.floating_rect.unwrap_or_else(|| {
                    let x = (base_x + offset_idx * step).clamp(outer, outer + slack_x);
                    let y = (base_y + offset_idx * step).clamp(origin_y, origin_y + slack_y);
                    Rect::new(x as f32, y as f32, win_w as f32, win_h as f32)
                });
                let is_focused = win.focused || input.focused == Some(win.id);
                let z_index = if is_focused {
                    count_i32.saturating_add(10)
                } else {
                    idx_i32.saturating_add(1)
                };
                poses.insert(
                    win.id,
                    WindowPose {
                        rect,
                        z_index,
                        decorations: DecorationStyle::FloatingTitlebar,
                        hover_focusable: false,
                        ..WindowPose::default()
                    },
                );
            }
            return Ok(poses);
        }

        let tiled: Vec<&LayoutWindow> = input.windows.iter().filter(|w| !w.floating).collect();
        let floating: Vec<&LayoutWindow> = input.windows.iter().filter(|w| w.floating).collect();

        let count = tiled.len();
        if count == 1 {
            poses.insert(
                tiled[0].id,
                WindowPose {
                    rect: Rect::new(
                        outer as f32,
                        origin_y as f32,
                        usable_w as f32,
                        usable_h as f32,
                    ),
                    z_index: 0,
                    decorations: DecorationStyle::TilingBorder,
                    hover_focusable: true,
                    ..WindowPose::default()
                },
            );
        } else if count >= 2 {
            let ratio = input.master_ratio.clamp(MIN_MASTER_RATIO, MAX_MASTER_RATIO);
            let avail_w = (usable_w - inner).max(2);
            let master_w = ((avail_w as f32 * ratio).round() as i32).clamp(1, avail_w - 1);
            let stack_w = (avail_w - master_w).max(1);
            let stack_x = outer + master_w + inner;

            poses.insert(
                tiled[0].id,
                WindowPose {
                    rect: Rect::new(
                        outer as f32,
                        origin_y as f32,
                        master_w as f32,
                        usable_h as f32,
                    ),
                    z_index: 0,
                    decorations: DecorationStyle::TilingBorder,
                    hover_focusable: true,
                    ..WindowPose::default()
                },
            );

            let stack = &tiled[1..];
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
                        hover_focusable: true,
                        ..WindowPose::default()
                    },
                );
                cur_y = cur_y.saturating_add(h).saturating_add(inner);
            }
        }

        // Pinned floating windows sit above tiled windows in tiling fallback mode.
        let tiled_count_i32 = i32::try_from(tiled.len()).unwrap_or(0);
        let float_count_i32 = i32::try_from(floating.len()).unwrap_or(0);
        let float_base_z = FLOATING_BASE_Z.max(tiled_count_i32.saturating_add(10));
        let default_fw =
            ((usable_w as f32 * 0.65).round() as i32).clamp(160.min(usable_w), usable_w);
        let default_fh =
            ((usable_h as f32 * 0.68).round() as i32).clamp(120.min(usable_h), usable_h);
        for (idx, win) in floating.iter().enumerate() {
            let idx_i32 = i32::try_from(idx).unwrap_or(0);
            let rect = win.floating_rect.unwrap_or_else(|| {
                Rect::new(
                    (outer + (usable_w - default_fw) / 2) as f32,
                    (origin_y + (usable_h - default_fh) / 2) as f32,
                    default_fw as f32,
                    default_fh as f32,
                )
            });
            let is_focused = win.focused || input.focused == Some(win.id);
            let z_index = if is_focused {
                float_base_z
                    .saturating_add(float_count_i32)
                    .saturating_add(10)
            } else {
                float_base_z.saturating_add(idx_i32)
            };
            poses.insert(
                win.id,
                WindowPose {
                    rect,
                    z_index,
                    decorations: DecorationStyle::FloatingTitlebar,
                    hover_focusable: true,
                    ..WindowPose::default()
                },
            );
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
/// Bundled horizontal scrolling layout plugin identifier.
pub const SCROLL_LAYOUT_ID: &str = "kylver.scroll";
/// Default master split ratio.
pub const DEFAULT_MASTER_RATIO: f32 = 0.55;
/// Minimum floating window width in logical pixels.
pub const MIN_WINDOW_WIDTH: f32 = 160.0;
/// Minimum floating window height in logical pixels.
pub const MIN_WINDOW_HEIGHT: f32 = 100.0;
/// Drag distance threshold (in logical pixels) before a lone tiled window detaches into floating.
const DETACH_DRAG_THRESHOLD_PX: f32 = 8.0;
/// Elevated `z_index` for maximized tiled windows (above regular tiled slots, below floating).
const MAXIMIZED_TILED_Z: i32 = 50;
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
        /// Output owning the window when the drag began.
        origin_output: OutputId,
        /// Output currently hovered by the pointer during the drag, if any.
        hovered_output: Option<OutputId>,
    },
    /// Interactive window resize (`Mod+RightClick-drag`).
    Resize {
        /// Grabbed window ID.
        window: WindowId,
        /// Pointer coordinates when the resize began.
        start_pointer: (f32, f32),
        /// Latest pointer coordinates.
        current_pointer: (f32, f32),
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

/// Effective suspension state tracked by the host compositor for a stashed window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StashSuspendState {
    /// Normal visible or off-workspace window (not stashed).
    #[default]
    Active,
    /// Stashed, kept active because an exemption matched (media, stream, inhibitor, allowlist).
    StashedExempt,
    /// Stashed with Wayland `xdg_toplevel::State::Suspended` only (e.g. multi-window scope or
    /// `stash.enable_freeze = false`).
    WaylandSuspended,
    /// Stashed with both Wayland `xdg_toplevel::State::Suspended` and OS process freezing via
    /// `systemd --user` `FreezeUnit` / `ThawUnit`.
    ProcessFrozen,
}

impl StashSuspendState {
    /// Returns the canonical wire string representation for IPC snapshots and CLI output.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::StashedExempt => "stashed_exempt",
            Self::WaylandSuspended => "wayland_suspended",
            Self::ProcessFrozen => "process_frozen",
        }
    }
}

/// Resolution mode when closing the `Mod+O` overview.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloseOverviewMode {
    /// Cancel overview and restore `origin_output`, `origin_workspace`, and `origin_window`
    /// without rearranging primary slot `0`.
    Cancel,
    /// Confirm the selected item: switch to a normal window's output & workspace and focus it in
    /// place (raising floating windows and scrolling into view on `scroll` without reordering
    /// `dwindle`/`master` slot `0`), or unstash and pull a stashed window into `origin_workspace`
    /// on `origin_output` promoted to primary slot `0`.
    Confirm,
    /// Pull the selected window (normal or stashed) into `origin_workspace` on `origin_output`,
    /// unstashing if needed, and promote/focus it.
    PullToCurrent,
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
    /// Whether the window is currently maximized (occupies the full usable workspace area).
    pub maximized: bool,
    /// Explicit floating bounds when `floating == true`.
    pub floating_rect: Option<Rect>,
    /// Saved floating bounds prior to maximizing, restored when unmaximizing a floating window.
    pub pre_maximize_floating_rect: Option<Rect>,
    /// Relative layout weight (e.g. stack height weight, default `1.0`).
    pub weight: f32,
    /// Whether the window is currently activated/focused.
    pub activated: bool,
    /// Whether the last configure marked this window as tiled (`TiledLeft|Right|Top|Bottom`).
    pub configured_tiled: bool,
    /// Whether the last configure marked this window as `Fullscreen`.
    pub configured_fullscreen: bool,
    /// Whether the last configure marked this window as `Maximized`.
    pub configured_maximized: bool,
    /// Whether the last configure marked this window as `Suspended` (`xdg-shell` v6+).
    pub configured_suspended: bool,
    /// Whether the window currently resides in the hidden Window Stash (`Mod+S`).
    pub stashed: bool,
    /// Workspace the window occupied immediately before entering the Window Stash.
    pub stash_origin_workspace: Option<u32>,
    /// Effective suspension state mirrored from host compositor feedback.
    pub stash_suspend_state: StashSuspendState,
    /// Whether the window currently demands attention (e.g. rejected activation or system bell).
    pub urgent: bool,
    /// Wayland `app_id` or X11 `WM_CLASS` (empty when unset).
    pub app_id: String,
    /// Window title (empty when unset).
    pub title: String,
}

/// Pure compositor model driven by [`reduce`] / [`reduce_with_layout`].
#[derive(Debug, Clone)]
pub struct CompositorState {
    outputs: BTreeMap<OutputId, OutputCoreState>,
    focused_output: OutputId,
    workspace_output: BTreeMap<u32, OutputId>,
    output_size: Size,
    top_inset: i32,
    outer_gap: i32,
    inner_gap: i32,
    master_ratio: f32,
    active_workspace: u32,
    prev_workspace: u32,
    default_layout_id: String,
    available_layouts: Vec<String>,
    workspace_layouts: BTreeMap<u32, String>,
    next_id: u64,
    order: Vec<WindowId>,
    stash_order: Vec<WindowId>,
    windows: BTreeMap<WindowId, WindowState>,
    focused: Option<WindowId>,
    last_tiled_focus: BTreeMap<u32, WindowId>,
    last_floating_focus: BTreeMap<u32, WindowId>,
    active_grab: Option<ActiveGrab>,
    drag_plugin_handled: bool,
    snap_tiled_springs: bool,
    drop_preview: Option<Rect>,
    overview: OverviewState,
    overview_saved_decorations: BTreeMap<WindowId, DecorationStyle>,
    overview_saved_poses: BTreeMap<WindowId, WindowPose>,
    app_catalog: Vec<AppCatalogEntry>,
    session_lock: SessionLockPhase,
    pre_lock_focus: Option<WindowId>,
    dpms_on: bool,
}

impl CompositorState {
    /// Creates a new compositor state for a single default output ([`OutputId::DEFAULT`]) of
    /// `output_size`.
    #[must_use]
    pub fn new(output_size: Size) -> Self {
        let primary = OutputCoreState::default_primary(output_size);
        let mut outputs = BTreeMap::new();
        outputs.insert(OutputId::DEFAULT, primary);
        let mut workspace_output = BTreeMap::new();
        workspace_output.insert(1, OutputId::DEFAULT);
        Self {
            outputs,
            focused_output: OutputId::DEFAULT,
            workspace_output,
            output_size,
            top_inset: 0,
            outer_gap: 12,
            inner_gap: 10,
            master_ratio: DEFAULT_MASTER_RATIO,
            active_workspace: 1,
            prev_workspace: 1,
            default_layout_id: DEFAULT_LAYOUT_ID.to_owned(),
            available_layouts: vec![DEFAULT_LAYOUT_ID.to_owned()],
            workspace_layouts: BTreeMap::new(),
            next_id: 1,
            order: Vec::new(),
            stash_order: Vec::new(),
            windows: BTreeMap::new(),
            focused: None,
            last_tiled_focus: BTreeMap::new(),
            last_floating_focus: BTreeMap::new(),
            active_grab: None,
            drag_plugin_handled: false,
            snap_tiled_springs: false,
            drop_preview: None,
            overview: OverviewState::default(),
            overview_saved_decorations: BTreeMap::new(),
            overview_saved_poses: BTreeMap::new(),
            app_catalog: Vec::new(),
            session_lock: SessionLockPhase::Unlocked,
            pre_lock_focus: None,
            dpms_on: true,
        }
    }

    /// Returns `true` when the session is in any locked phase (`Locking`, `Locked`, or
    /// `LockedCrashed`).
    #[must_use]
    pub const fn is_locked(&self) -> bool {
        self.session_lock.is_locked()
    }

    /// Returns the current [`SessionLockPhase`].
    #[must_use]
    pub const fn session_lock_phase(&self) -> SessionLockPhase {
        self.session_lock
    }

    /// Returns `true` when display outputs are powered on (DPMS active).
    #[must_use]
    pub const fn is_dpms_on(&self) -> bool {
        self.dpms_on
    }

    /// Synchronizes cached focused-output accessors (`output_size`, `top_inset`,
    /// `active_workspace`, `prev_workspace`) from `self.outputs[&self.focused_output]`.
    fn sync_focused_output_cache(&mut self) {
        if let Some(out) = self.outputs.get(&self.focused_output) {
            self.output_size = out.logical_size();
            self.top_inset = out.insets.top.max(0);
            self.active_workspace = out.active_workspace.max(1);
            self.prev_workspace = out.prev_workspace.max(1);
        }
    }

    /// Returns all known outputs indexed by [`OutputId`].
    #[must_use]
    pub const fn outputs(&self) -> &BTreeMap<OutputId, OutputCoreState> {
        &self.outputs
    }

    /// Returns the pure state of a specific output, if registered.
    #[must_use]
    pub fn output(&self, id: OutputId) -> Option<&OutputCoreState> {
        self.outputs.get(&id)
    }

    /// Returns the currently focused [`OutputId`].
    #[must_use]
    pub const fn focused_output(&self) -> OutputId {
        self.focused_output
    }

    /// Returns the [`OutputCoreState`] of the currently focused output, if present.
    #[must_use]
    pub fn focused_output_state(&self) -> Option<&OutputCoreState> {
        self.outputs.get(&self.focused_output)
    }

    /// Returns the independent enabled [`OutputId`] containing global logical point `(px, py)`.
    #[must_use]
    pub fn output_at(&self, px: f32, py: f32) -> Option<OutputId> {
        self.outputs
            .values()
            .find(|out| out.is_independent() && out.logical_rect.contains(px, py))
            .map(|out| out.id)
    }

    /// Returns the owning [`OutputId`] for `workspace`, falling back to [`Self::focused_output`]
    /// when the workspace has not yet been bound to a specific output.
    #[must_use]
    pub fn workspace_output(&self, workspace: u32) -> OutputId {
        if let Some(&id) = self.workspace_output.get(&workspace)
            && self
                .outputs
                .get(&id)
                .is_some_and(OutputCoreState::is_independent)
        {
            return id;
        }
        if let Some(out) = self
            .outputs
            .values()
            .find(|out| out.is_independent() && out.active_workspace == workspace)
        {
            return out.id;
        }
        self.focused_output
    }

    /// Returns the full workspace-to-output ownership map.
    #[must_use]
    pub const fn workspace_output_map(&self) -> &BTreeMap<u32, OutputId> {
        &self.workspace_output
    }

    /// Returns the [`OutputId`] currently displaying `workspace`, if any independent output has it
    /// active.
    #[must_use]
    pub fn output_displaying_workspace(&self, workspace: u32) -> Option<OutputId> {
        self.outputs
            .values()
            .find(|out| out.is_independent() && out.active_workspace == workspace)
            .map(|out| out.id)
    }

    /// Returns `true` if `workspace` is currently visible on at least one independent output.
    #[must_use]
    pub fn is_workspace_visible(&self, workspace: u32) -> bool {
        if self.outputs.is_empty() {
            return workspace == self.active_workspace;
        }
        self.output_displaying_workspace(workspace).is_some()
    }

    /// Returns the owning [`OutputId`] for window `id`, if the window exists.
    #[must_use]
    pub fn output_for_window(&self, id: WindowId) -> Option<OutputId> {
        let win = self.windows.get(&id)?;
        Some(self.workspace_output(win.workspace))
    }

    /// Returns the active workspace IDs across all independent enabled outputs, ordered by
    /// [`OutputId`].
    #[must_use]
    pub fn active_workspaces(&self) -> Vec<u32> {
        self.outputs
            .values()
            .filter(|out| out.is_independent())
            .map(|out| out.active_workspace)
            .collect()
    }

    /// Returns the global logical origin `(x, y)` of the output-local layout space for
    /// `workspace` (`(output.logical_rect.x + insets.left, output.logical_rect.y)`), defaulting
    /// to `(0.0, 0.0)` when no owning output is present.
    #[must_use]
    pub fn output_layout_origin(&self, workspace: u32) -> (f32, f32) {
        self.outputs
            .get(&self.workspace_output(workspace))
            .map_or((0.0, 0.0), |out| {
                let insets = out.insets.clamped();
                (out.logical_rect.x + insets.left as f32, out.logical_rect.y)
            })
    }

    /// Allocates the next monotonic [`WindowId`].
    pub fn allocate_window_id(&mut self) -> WindowId {
        let id = WindowId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    /// Returns the current logical output dimensions of the focused output.
    #[must_use]
    pub const fn output_size(&self) -> Size {
        self.output_size
    }

    /// Returns the reserved top strut height (e.g. top status bar) of the focused output in
    /// logical pixels.
    #[must_use]
    pub const fn top_inset(&self) -> i32 {
        self.top_inset
    }

    /// Returns the currently active 1-based workspace ID on the focused output.
    #[must_use]
    pub const fn active_workspace(&self) -> u32 {
        self.active_workspace
    }

    /// Returns the previously active 1-based workspace ID on the focused output (used by
    /// `FocusWorkspacePrevious`).
    #[must_use]
    pub const fn prev_workspace(&self) -> u32 {
        self.prev_workspace
    }

    /// Returns `true` when the active layout plugin requested 1:1 spring snapping for tiled
    /// windows (e.g. during a live touchpad swipe or live interactive resize).
    #[must_use]
    pub const fn snap_tiled_springs(&self) -> bool {
        self.snap_tiled_springs
    }

    /// Returns the optional drop-zone preview rectangle emitted by a stateful layout or
    /// cross-output move drag.
    #[must_use]
    pub const fn drop_preview(&self) -> Option<Rect> {
        self.drop_preview
    }

    /// Returns the current [`OverviewState`].
    #[must_use]
    pub const fn overview(&self) -> &OverviewState {
        &self.overview
    }

    /// Updates `[overview]` configuration (`cell_size` clamped to
    /// [`MIN_OVERVIEW_CELL_SIZE`]..=[`MAX_OVERVIEW_CELL_SIZE`], `max_ghost_cards` clamped to
    /// `0..=MAX_GHOST_CARDS_HARD_CAP`) and recomputes overview layout immediately if active.
    pub fn set_overview_config(&mut self, cell_size: f32, max_ghost_cards: usize) {
        let clamped_cell = if cell_size.is_finite() {
            cell_size.clamp(MIN_OVERVIEW_CELL_SIZE, MAX_OVERVIEW_CELL_SIZE)
        } else {
            DEFAULT_OVERVIEW_CELL_SIZE
        };
        let clamped_ghosts = max_ghost_cards.min(MAX_GHOST_CARDS_HARD_CAP);
        self.overview.cell_size = clamped_cell;
        self.overview.max_ghost_cards = clamped_ghosts;
        if self.overview.active {
            apply_overview_filter(self, &mut None, false);
            apply_layout(self, &mut None);
        }
    }

    /// Returns the synced Start Menu desktop application catalog used for ghost overview cards.
    #[must_use]
    pub fn app_catalog(&self) -> &[AppCatalogEntry] {
        &self.app_catalog
    }

    /// Returns `true` when the global `Mod+O` overview mode is active.
    #[must_use]
    pub const fn is_overview_active(&self) -> bool {
        self.overview.active
    }

    /// Returns the preserved pre-overview desktop [`WindowPose`] for `id` while overview mode is
    /// active (used by non-focused outputs and isolated window captures so they keep rendering at
    /// their normal desktop geometry instead of the focused output's overview grid coordinates).
    #[must_use]
    pub fn pre_overview_pose(&self, id: WindowId) -> Option<&WindowPose> {
        self.overview_saved_poses.get(&id)
    }

    /// Returns the active layout plugin ID for workspace `ws`.
    #[must_use]
    pub fn workspace_layout_id(&self, ws: u32) -> &str {
        self.workspace_layouts
            .get(&ws)
            .map(String::as_str)
            .unwrap_or(self.default_layout_id.as_str())
    }

    /// Returns the map of explicit per-workspace layout selections (`workspace_id -> layout_id`).
    #[must_use]
    pub const fn workspace_layouts(&self) -> &BTreeMap<u32, String> {
        &self.workspace_layouts
    }

    /// Returns the active layout plugin ID for the focused output's visible workspace.
    #[must_use]
    pub fn active_layout_id(&self) -> &str {
        self.workspace_layout_id(self.active_workspace)
    }

    /// Returns `true` when the focused output's active workspace is using the free-floating layout
    /// plugin.
    #[must_use]
    pub fn is_floating_layout(&self) -> bool {
        self.active_layout_id() == FLOATING_LAYOUT_ID
    }

    /// Returns `true` when `workspace` is using the free-floating layout plugin.
    #[must_use]
    pub fn is_workspace_floating_layout(&self, workspace: u32) -> bool {
        self.workspace_layout_id(workspace) == FLOATING_LAYOUT_ID
    }

    /// Returns the ordered list of layout plugin IDs available for per-workspace cycling.
    #[must_use]
    pub fn available_layouts(&self) -> &[String] {
        &self.available_layouts
    }

    /// Returns `true` if any window on the focused output's active workspace is currently
    /// fullscreen.
    #[must_use]
    pub fn has_active_fullscreen(&self) -> bool {
        self.windows
            .values()
            .any(|w| !w.stashed && w.workspace == self.active_workspace && w.fullscreen)
    }

    /// Returns `true` if any window on `output`'s active workspace is currently fullscreen.
    #[must_use]
    pub fn has_fullscreen_on_output(&self, output: OutputId) -> bool {
        let Some(out) = self.outputs.get(&output) else {
            return false;
        };
        if !out.is_independent() {
            return false;
        }
        self.windows
            .values()
            .any(|w| !w.stashed && w.workspace == out.active_workspace && w.fullscreen)
    }

    /// Returns `true` if any managed window on workspace `ws` is currently marked urgent.
    #[must_use]
    pub fn workspace_has_urgent(&self, ws: u32) -> bool {
        self.windows
            .values()
            .any(|w| !w.stashed && w.workspace == ws && w.urgent)
    }

    /// Returns the global logical usable workspace rectangle on the output owning `workspace`.
    #[must_use]
    fn usable_rect_for_workspace(&self, workspace: u32) -> Rect {
        self.outputs
            .get(&self.workspace_output(workspace))
            .map_or_else(
                || {
                    let top = self.top_inset.max(0);
                    Rect::new(
                        0.0,
                        top as f32,
                        self.output_size.width.max(1) as f32,
                        (self.output_size.height - top).max(1) as f32,
                    )
                },
                OutputCoreState::usable_global_rect,
            )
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
        for out in self.outputs.values().filter(|o| o.is_independent()) {
            counts.entry(out.active_workspace).or_insert(0);
        }
        for win in self.windows.values().filter(|w| !w.stashed) {
            *counts.entry(win.workspace).or_insert(0) += 1;
        }
        counts
            .into_iter()
            .map(|(id, window_count)| WorkspaceSummary {
                id,
                window_count,
                active: self.is_workspace_visible(id),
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

    /// Returns the ordered list of managed non-stashed window IDs.
    #[must_use]
    pub fn window_order(&self) -> &[WindowId] {
        &self.order
    }

    /// Returns live stashed window IDs in canonical insertion order.
    #[must_use]
    pub fn stashed_window_order(&self) -> Vec<WindowId> {
        self.stash_order
            .iter()
            .copied()
            .filter(|id| self.windows.get(id).is_some_and(|w| w.stashed))
            .collect()
    }

    /// Returns `true` if window `id` exists and is currently in the hidden Window Stash.
    #[must_use]
    pub fn is_window_stashed(&self, id: WindowId) -> bool {
        self.windows.get(&id).is_some_and(|w| w.stashed)
    }

    /// Returns the number of windows currently residing in the hidden Window Stash.
    #[must_use]
    pub fn stash_len(&self) -> usize {
        self.stash_order
            .iter()
            .filter(|id| self.windows.get(id).is_some_and(|w| w.stashed))
            .count()
    }

    /// Returns the state of a specific window.
    #[must_use]
    pub fn window(&self, id: WindowId) -> Option<&WindowState> {
        self.windows.get(&id)
    }

    /// Returns all currently visible windows across all independent outputs ordered by ascending
    /// `z_index` (back-to-front for rendering).
    #[must_use]
    pub fn windows_back_to_front(&self) -> Vec<&WindowState> {
        let mut list: Vec<&WindowState> = self
            .windows
            .values()
            .filter(|w| !w.stashed && self.is_workspace_visible(w.workspace))
            .collect();
        list.sort_by_key(|w| (w.desired_pose.z_index, w.id));
        list
    }

    /// Returns all visible windows on `output`'s active workspace ordered by ascending `z_index`
    /// (back-to-front for per-output rendering).
    #[must_use]
    pub fn windows_back_to_front_on_output(&self, output: OutputId) -> Vec<&WindowState> {
        let Some(out) = self.outputs.get(&output) else {
            return Vec::new();
        };
        if !out.is_independent() {
            return Vec::new();
        }
        let ws = out.active_workspace;
        let mut list: Vec<&WindowState> = self
            .windows
            .values()
            .filter(|w| !w.stashed && w.workspace == ws)
            .collect();
        list.sort_by_key(|w| (w.desired_pose.z_index, w.id));
        list
    }

    /// Returns ordered window IDs belonging to the currently active workspace.
    #[must_use]
    pub fn active_workspace_window_order(&self) -> Vec<WindowId> {
        self.workspace_window_order(self.active_workspace)
    }

    /// Returns ordered non-stashed window IDs belonging to `workspace`.
    #[must_use]
    pub fn workspace_window_order(&self, workspace: u32) -> Vec<WindowId> {
        self.order
            .iter()
            .copied()
            .filter(|id| {
                self.windows
                    .get(id)
                    .is_some_and(|w| !w.stashed && w.workspace == workspace)
            })
            .collect()
    }

    /// Hit-tests visible windows front-to-back against a global logical pointer position.
    ///
    /// When global overview mode is active, hit-tests all currently matched overview window cards
    /// (`overview.items`) front-to-back after applying `(overview.camera_x, overview.camera_y)`.
    #[must_use]
    pub fn window_at(&self, px: f32, py: f32) -> Option<(WindowId, f32, f32)> {
        if self.overview.active {
            let cx = px + self.overview.camera_x;
            let cy = py + self.overview.camera_y;
            let mut list: Vec<&WindowState> = self
                .overview
                .items
                .iter()
                .filter_map(|id| self.windows.get(id))
                .filter(|w| !w.desired_pose.hidden && w.desired_pose.opacity > 0.01)
                .collect();
            list.sort_by_key(|w| (w.desired_pose.z_index, w.id));
            for win in list.into_iter().rev() {
                if let Some((lx, ly)) = win.desired_pose.hit_test_local(cx, cy) {
                    return Some((win.id, lx, ly));
                }
            }
            return None;
        }
        let mut list = self.windows_back_to_front();
        for win in list.drain(..).rev() {
            if let Some((lx, ly)) = win.desired_pose.hit_test_local(px, py) {
                return Some((win.id, lx, ly));
            }
        }
        None
    }

    /// Builds an output-local [`LayoutInput`] snapshot for all windows on the focused output's
    /// active workspace (both tiled and pinned floating so `.luau` layouts own focus and z-index
    /// behavior).
    #[must_use]
    pub fn layout_input(&self) -> LayoutInput {
        self.layout_input_for_workspace(self.active_workspace)
    }

    /// Builds an output-local [`LayoutInput`] snapshot for all windows on `workspace` (both tiled
    /// and pinned floating so `.luau` layouts own focus and z-index behavior), sized to its owning
    /// output's logical dimensions and insets.
    #[must_use]
    pub fn layout_input_for_workspace(&self, workspace: u32) -> LayoutInput {
        let mut windows = Vec::new();
        for &id in &self.order {
            if let Some(win) = self.windows.get(&id)
                && !win.stashed
                && win.workspace == workspace
            {
                let order = windows.len();
                let floating_rect = win.floating_rect.or_else(|| {
                    (win.floating
                        && win.desired_pose.rect.width >= 1.0
                        && win.desired_pose.rect.height >= 1.0)
                        .then_some(win.desired_pose.rect)
                });
                windows.push(LayoutWindow {
                    id,
                    order,
                    focused: self.focused == Some(id),
                    weight: win.weight,
                    committed_size: win.committed_size,
                    app_id: win.app_id.clone(),
                    title: win.title.clone(),
                    floating: win.floating,
                    fullscreen: win.fullscreen,
                    floating_rect,
                });
            }
        }
        let focused = self.focused.filter(|id| {
            self.windows
                .get(id)
                .is_some_and(|w| !w.stashed && w.workspace == workspace)
        });
        let (output_size, top_inset) = self.outputs.get(&self.workspace_output(workspace)).map_or(
            (self.output_size, self.top_inset),
            |out| {
                let insets = out.insets.clamped();
                let logical = out.logical_size();
                (
                    Size::new(
                        (logical.width - insets.left - insets.right).max(1),
                        (logical.height - insets.bottom).max(1),
                    ),
                    insets.top,
                )
            },
        );
        LayoutInput {
            workspace,
            layout_id: self.workspace_layout_id(workspace).to_owned(),
            output_size,
            top_inset,
            outer_gap: self.outer_gap,
            inner_gap: self.inner_gap,
            master_ratio: self.master_ratio,
            focused,
            windows,
        }
    }

    fn tiled_window_count(&self) -> usize {
        self.tiled_window_count_on(self.active_workspace)
    }

    fn tiled_window_count_on(&self, workspace: u32) -> usize {
        self.windows
            .values()
            .filter(|w| !w.stashed && w.workspace == workspace && !w.floating)
            .count()
    }

    fn tiled_slot_at_on(
        &self,
        workspace: u32,
        px: f32,
        py: f32,
        exclude: WindowId,
    ) -> Option<WindowId> {
        for &id in &self.order {
            if id == exclude {
                continue;
            }
            if let Some(win) = self.windows.get(&id)
                && !win.stashed
                && win.workspace == workspace
                && !win.floating
                && win.tiled_rect.contains(px, py)
            {
                return Some(id);
            }
        }
        None
    }

    fn allocate_unused_workspace(&self, excluding_output: Option<OutputId>) -> u32 {
        let mut candidate = 1_u32;
        loop {
            let active_elsewhere = self.outputs.values().any(|out| {
                Some(out.id) != excluding_output
                    && out.is_independent()
                    && out.active_workspace == candidate
            });
            let owned_elsewhere = self
                .workspace_output
                .get(&candidate)
                .is_some_and(|&owner| Some(owner) != excluding_output);
            if !active_elsewhere && !owned_elsewhere {
                return candidate;
            }
            candidate = candidate.saturating_add(1);
            if candidate == u32::MAX {
                break;
            }
        }
        let mut fallback = 1_u32;
        while self.outputs.values().any(|out| {
            Some(out.id) != excluding_output
                && out.is_independent()
                && out.active_workspace == fallback
        }) {
            fallback = fallback.saturating_add(1);
        }
        fallback
    }

    fn fallback_independent_output(&self, excluding: OutputId) -> Option<OutputId> {
        self.outputs
            .values()
            .find(|out| out.id != excluding && out.is_independent())
            .map(|out| out.id)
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
        // XF86 Audio keysyms and ergonomic aliases
        "xf86audioraisevolume" | "volumeup" => "xf86audioraisevolume".to_owned(),
        "xf86audiolowervolume" | "volumedown" => "xf86audiolowervolume".to_owned(),
        "xf86audiomute" | "mute" => "xf86audiomute".to_owned(),
        "xf86audiomicmute" | "micmute" => "xf86audiomicmute".to_owned(),
        // XF86 Media transport keysyms
        "xf86audioplay" => "xf86audioplay".to_owned(),
        "xf86audiopause" => "xf86audiopause".to_owned(),
        "xf86audionext" => "xf86audionext".to_owned(),
        "xf86audioprev" => "xf86audioprev".to_owned(),
        "xf86audiostop" => "xf86audiostop".to_owned(),
        // XF86 Display & keyboard brightness keysyms
        "xf86monbrightnessup" => "xf86monbrightnessup".to_owned(),
        "xf86monbrightnessdown" => "xf86monbrightnessdown".to_owned(),
        "xf86kbdbrightnessup" => "xf86kbdbrightnessup".to_owned(),
        "xf86kbdbrightnessdown" => "xf86kbdbrightnessdown".to_owned(),
        // XF86 Session & power keysyms
        "xf86screensaver" => "xf86screensaver".to_owned(),
        "xf86sleep" => "xf86sleep".to_owned(),
        "xf86poweroff" => "xf86poweroff".to_owned(),
        other => other.to_owned(),
    }
}

/// Pure declarative audio control action dispatched from compositor keybinds to `kylver-shell`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum AudioAction {
    /// Adjust default output volume by a signed percentage step (e.g. `+5` or `-5`).
    VolumeStep {
        /// Signed percentage delta applied to the default sink volume.
        delta_pct: i8,
    },
    /// Toggle mute state on the default audio output sink.
    ToggleMute,
    /// Toggle mute state on the default microphone input source.
    ToggleMicMute,
}

/// Pure declarative MPRIS2 media transport action dispatched from compositor keybinds to
/// `kylver-shell`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MediaAction {
    /// Toggle play/pause on the active MPRIS2 player.
    PlayPause,
    /// Start or resume playback on the active MPRIS2 player.
    Play,
    /// Pause playback on the active MPRIS2 player.
    Pause,
    /// Skip to the next track on the active MPRIS2 player.
    Next,
    /// Return to the previous track on the active MPRIS2 player.
    Previous,
    /// Stop playback on the active MPRIS2 player.
    Stop,
}

/// Hardware backlight target for [`BrightnessAction`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BrightnessTarget {
    /// Primary display panel or external DDC/CI monitor backlight.
    Display,
    /// Integrated keyboard LED backlight.
    Keyboard,
}

/// Pure declarative backlight brightness adjustment action dispatched from compositor keybinds to
/// `kylver-shell`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum BrightnessAction {
    /// Adjust backlight brightness on `target` by a signed percentage step (e.g. `+5` or `-5`).
    Step {
        /// Backlight hardware target (display or keyboard).
        target: BrightnessTarget,
        /// Signed percentage delta applied to the target backlight.
        delta_pct: i8,
    },
}

/// Pure declarative desktop notification action dispatched from compositor keybinds to
/// `kylver-shell`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NotificationAction {
    /// Toggle Do Not Disturb mode in the notification daemon.
    ToggleDnd,
    /// Dismiss the most recent active notification toast.
    DismissLatest,
    /// Dismiss all active notification toasts.
    DismissAll,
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
    /// Open or focus the standalone Kylver Desktop Settings application (`Mod+Comma`).
    OpenSettings {
        /// Optional initial settings page slug (e.g. `"appearance"`, `"keybinds"`).
        page: Option<String>,
    },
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
    /// Register discovered layout plugins (in canonical cycle order) and the default layout ID.
    SetAvailableLayouts {
        /// Ordered layout plugin IDs (e.g. `["kylver.master", "kylver.dwindle", "kylver.scroll"]`).
        layouts: Vec<String>,
        /// Default layout ID assigned to workspaces that haven't selected one yet.
        default_layout: String,
    },
    /// Explicitly cycle the active workspace's layout to the next registered layout plugin.
    CycleWorkspaceLayout,
    /// Directly set the active workspace's layout to a registered layout plugin ID.
    SetWorkspaceLayout(String),
    /// Replace per-workspace layout assignments (e.g. restoring or reloading persisted user
    /// settings from `layouts.toml`). Entries for workspace `0` or unregistered layouts are ignored.
    SetWorkspaceLayouts(BTreeMap<u32, String>),
    /// Float a window at an explicit logical rectangle (e.g. X11 dialogs/splashes or Steam popups).
    SetFloatingRect {
        /// Target window ID.
        id: WindowId,
        /// Target floating bounds.
        rect: Rect,
    },
    /// Update tracked Wayland `app_id` / X11 class and window title metadata.
    WindowMetadataChanged {
        /// Target window ID.
        id: WindowId,
        /// Updated Wayland `app_id` or X11 `WM_CLASS`.
        app_id: String,
        /// Updated window title.
        title: String,
    },
    /// Dispatch a named layout plugin command with optional dynamic arguments.
    LayoutCommand {
        /// Command name understood by the active layout plugin's `on_command`.
        command: String,
        /// Optional key-value argument map.
        args: BTreeMap<String, LayoutValue>,
    },
    /// Move keyboard focus in a cardinal spatial direction (forwarded to the active layout plugin,
    /// falling back to `FocusPrev`/`FocusNext` for stateless layouts).
    FocusDirection(Direction),
    /// Move the focused window or container in a cardinal spatial direction (forwarded to the
    /// active layout plugin, falling back to swapping tiled neighbors for stateless layouts).
    MoveDirection(Direction),
    /// Forward a multi-finger touchpad swipe gesture to the active layout plugin.
    LayoutGesture {
        /// Current gesture phase.
        phase: GesturePhase,
        /// Number of fingers involved.
        fingers: u32,
        /// Horizontal delta in logical pixels.
        dx: f32,
        /// Vertical delta in logical pixels.
        dy: f32,
        /// Estimated horizontal velocity in logical pixels/sec.
        vx: f32,
        /// Estimated vertical velocity in logical pixels/sec.
        vy: f32,
    },
    /// Forward a modifier-qualified pointer scroll axis event to the active layout plugin.
    LayoutScrollAxis {
        /// Horizontal scroll delta.
        dx: f32,
        /// Vertical scroll delta.
        dy: f32,
        /// Active keyboard modifiers.
        modifiers: KeyModifiers,
    },
    /// Toggle fullscreen state on the currently focused window.
    ToggleFullscreen,
    /// Toggle keyboard focus between the floating and tiled window layers on the active workspace.
    SwitchFocusBetweenFloatingAndTiling,
    /// Switch to a workspace offset from the active workspace by `delta` (clamped to `>= 1`).
    FocusWorkspaceDelta(i32),
    /// Switch back to the previously active workspace.
    FocusWorkspacePrevious,
    /// Move a group of windows (e.g. an entire scrolling column) to `workspace`.
    MoveWindowsToWorkspace {
        /// Window IDs to move.
        windows: Vec<WindowId>,
        /// Target 1-based workspace ID.
        workspace: u32,
    },
    /// Toggle the global `Mod+O` window overview (cancels back to origin if active, opens if
    /// inactive).
    ToggleOverview,
    /// Enter the global `Mod+O` window overview.
    OpenOverview,
    /// Exit overview mode using the requested [`CloseOverviewMode`].
    CloseOverview {
        /// Exit resolution mode (`Cancel`, `Confirm`, or `PullToCurrent`).
        mode: CloseOverviewMode,
    },
    /// Stash the currently focused window into the hidden Window Stash (`Mod+S`).
    StashFocused,
    /// Stash a specific managed window into the hidden Window Stash.
    StashWindow(WindowId),
    /// Unstash window `id` into `target_workspace`, promoting and focusing it.
    UnstashWindow {
        /// Target stashed window ID.
        id: WindowId,
        /// Destination 1-based workspace ID.
        target_workspace: u32,
    },
    /// Toggle stash membership on the currently selected window card inside `Mod+O` overview.
    ToggleStashSelectedInOverview,
    /// Host feedback mirroring a stashed window's effective [`StashSuspendState`].
    WindowSuspendStateChanged {
        /// Target window ID.
        id: WindowId,
        /// Updated effective suspension state reported by the host compositor.
        state: StashSuspendState,
    },
    /// Replace the synced Start Menu application catalog used for ghost launcher cards in `Mod+O`.
    SyncAppCatalog(Vec<AppCatalogEntry>),
    /// Move overview selection horizontally by `delta` (wrapping around visible items).
    OverviewSelectDelta(i32),
    /// Move overview selection spatially in 2D grid mode (or horizontally in filtered row mode).
    OverviewMoveSelection(OverviewDirection),
    /// Jump overview selection to an adjacent workspace/Stash section (`delta` `-1` or `+1`),
    /// preserving `preferred_col` and clearing `manual_scroll`.
    OverviewJumpSection(i32),
    /// Directly select the overview card at zero-based index `usize`.
    OverviewSelectIndex(usize),
    /// Select a specific overview item (open window or ghost launcher app).
    OverviewSelectItem(OverviewItemId),
    /// Select a specific window card in overview mode.
    OverviewSelectWindow(WindowId),
    /// Update the pointer-hovered overview item (open window or ghost launcher app).
    OverviewHoverItem(Option<OverviewItemId>),
    /// Update the pointer-hovered window card in overview mode.
    OverviewHoverWindow(Option<WindowId>),
    /// Manually pan the horizontal overview camera by `dx` logical pixels (filtered row mode).
    OverviewPanCamera(f32),
    /// Manually scroll the vertical overview camera by `dy` logical pixels (unfiltered grid mode).
    OverviewScrollY(f32),
    /// Preview an adjacent workspace inside overview mode by `delta` (clamped to `>= 1`).
    OverviewSwitchWorkspaceDelta(i32),
    /// Append UTF-8 text snippet to the active overview filter query.
    OverviewFilterAppend(String),
    /// Remove the last Unicode scalar value from the active overview filter query.
    OverviewFilterPop,
    /// Remove the trailing word (and adjacent whitespace) from the active overview filter query.
    OverviewFilterPopWord,
    /// Clear the active overview filter query while remaining in overview mode.
    OverviewFilterClear,
    /// Replace the active overview filter query directly (used by IPC / `kylverctl`).
    OverviewSetFilter(String),
    /// Register a newly connected or virtual display output.
    OutputAdded(OutputCoreState),
    /// Update geometry, scaling, transform, insets, mirroring, or enabled state for an output.
    OutputUpdated(OutputCoreState),
    /// Remove a disconnected display output and migrate its workspaces/windows to the remaining
    /// primary output.
    OutputRemoved {
        /// Identifier of the removed output.
        id: OutputId,
    },
    /// Focus a specific independent enabled display output.
    FocusOutput {
        /// Target output identifier.
        id: OutputId,
    },
    /// Move focus to the nearest independent enabled display output in a spatial direction.
    FocusOutputDirection(Direction),
    /// Move a managed window onto the active workspace of `output`.
    MoveWindowToOutput {
        /// Target window identifier.
        window: WindowId,
        /// Destination output identifier.
        output: OutputId,
    },
    /// Update all four exclusive edge insets on a specific output.
    SetOutputInsets {
        /// Target output identifier.
        output: OutputId,
        /// Updated per-edge exclusive insets in logical pixels.
        insets: OutputInsets,
    },
    /// Switch `output` to `workspace` (or focus whichever other output already displays it).
    SwitchWorkspaceOnOutput {
        /// Target output identifier.
        output: OutputId,
        /// Target 1-based workspace identifier.
        workspace: u32,
    },
    /// Request a compositor-supervised session lock (`Unlocked -> Locking`).
    LockSession,
    /// Confirm that an `ext-session-lock-v1` locker now owns lock surfaces
    /// (`Locking | LockedCrashed -> Locked`).
    SessionLockConfirmed,
    /// Record that the active locker disconnected without `unlock_and_destroy`
    /// (`Locking | Locked -> LockedCrashed`, emitting [`Effect::RespawnBuiltInLocker`]).
    SessionLockCrashed,
    /// Complete an authorized session unlock (`Locking | Locked | LockedCrashed -> Unlocked`),
    /// restoring keyboard focus to the previously focused window on the active workspace.
    SessionUnlocked,
    /// Update Display Power Management Signaling (DPMS) power state (`On`, `Off`, or `Toggle`).
    SetDpms(DpmsMode),
    /// Enter or leave maximized mode for a managed window (`xdg_toplevel::set_maximized`).
    SetMaximized {
        /// Target window ID.
        id: WindowId,
        /// Whether maximized state should be active.
        maximized: bool,
    },
    /// Toggle maximized state on the currently focused window.
    ToggleMaximize,
    /// Mark or clear urgency (demands-attention) state on a managed window.
    SetUrgent {
        /// Target window ID.
        id: WindowId,
        /// Whether urgency should be active.
        urgent: bool,
    },
    /// Cycle the active XKB keyboard layout group by `delta` (`+1` next, `-1` previous).
    CycleKeyboardLayout {
        /// Signed XKB layout step delta (`+1` for next layout, `-1` for previous layout).
        delta: i32,
    },
    /// Activate a specific zero-based XKB keyboard layout group index.
    SetKeyboardLayoutIndex(u32),
    /// Dispatch a native audio volume or mute control action to `kylver-shell`.
    Audio(AudioAction),
    /// Dispatch a native MPRIS2 media transport control action to `kylver-shell`.
    Media(MediaAction),
    /// Dispatch a native display or keyboard backlight brightness step to `kylver-shell`.
    Brightness(BrightnessAction),
    /// Dispatch a desktop notification control action (DND toggle or toast dismissal) to
    /// `kylver-shell`.
    Notifications(NotificationAction),
    /// Toggle status bar visibility in `kylver-shell` (`Mod+Shift+B`).
    ToggleBar,
    /// Open the unified session power menu modal in `kylver-shell` (`Mod+Shift+P`).
    OpenPowerMenu,
    /// Toggle or open a named Luau modal surface in `kylver-shell` with optional JSON arguments.
    OpenShellModal {
        /// Target modal extension ID or command alias (e.g. `"kylver.clipboard"`, `"menu.keybindings"`).
        modal_id: String,
        /// Optional JSON-encoded structured argument object forwarded to the modal.
        args_json: Option<String>,
    },
}

/// Side effects emitted by [`reduce`] / [`reduce_with_layout`] for the host compositor to execute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Effect {
    /// Send `xdg_toplevel::configure` with the requested logical size, activation, tiled,
    /// fullscreen, maximized, and suspended state.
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
        /// Whether the window should advertise `Maximized`.
        maximized: bool,
        /// Whether the window should advertise `Suspended` (`xdg-shell` v6+).
        suspended: bool,
    },
    /// Request the host compositor to evaluate keep-active exemptions and apply Wayland
    /// `Suspended` / optional OS process freezing for a newly stashed window.
    EvaluateWindowStashSuspend {
        /// Stashed window ID to evaluate.
        id: WindowId,
    },
    /// Request the host compositor to immediately resume a stashed window (`systemd --user`
    /// `ThawUnit` if frozen and clear `xdg_toplevel::State::Suspended`).
    ResumeStashedWindow {
        /// Window ID to resume.
        id: WindowId,
    },
    /// Request launching a desktop application from an overview ghost launcher card into
    /// `target_workspace` on `target_output`.
    LaunchDesktopApp {
        /// Desktop entry ID from [`AppCatalogEntry::desktop_id`].
        desktop_id: String,
        /// 1-based workspace where the newly launched app should open.
        target_workspace: u32,
        /// Target display output for the launched app.
        target_output: OutputId,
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
    /// Open or focus the standalone Kylver Desktop Settings application (`Mod+Comma`).
    OpenSettings {
        /// Optional initial settings page slug (e.g. `"appearance"`, `"keybinds"`).
        page: Option<String>,
    },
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
    /// Notify the host compositor that active output focus changed.
    OutputFocusChanged {
        /// Newly focused output identifier.
        output: OutputId,
    },
    /// Notify the host compositor that workspaces migrated from a removed or disabled output onto
    /// a fallback primary output.
    WorkspacesMigrated {
        /// Source output identifier that was removed or disabled.
        from: OutputId,
        /// Destination output identifier receiving ownership of the workspaces.
        to: OutputId,
        /// Sorted list of migrated 1-based workspace IDs.
        workspaces: Vec<u32>,
    },
    /// Engage compositor session locking (censoring outputs and launching/binding the locker).
    LockSession,
    /// Respawn the built-in locker after the active locker crashed without unlocking.
    RespawnBuiltInLocker,
    /// Apply Display Power Management Signaling (DPMS) power state across outputs.
    ApplyDpms {
        /// `true` to power outputs on, `false` to power outputs off.
        powered: bool,
    },
    /// Cycle the active XKB keyboard layout group by `delta` (`+1` next, `-1` previous).
    CycleKeyboardLayout {
        /// Signed XKB layout step delta.
        delta: i32,
    },
    /// Activate a specific zero-based XKB keyboard layout group index.
    SetKeyboardLayoutIndex(u32),
    /// Relay a native audio control action to `kylver-shell` over `kylver_shell_v1`.
    Audio(AudioAction),
    /// Relay a native MPRIS2 media transport action to `kylver-shell` over `kylver_shell_v1`.
    Media(MediaAction),
    /// Relay a native display or keyboard brightness step to `kylver-shell` over
    /// `kylver_shell_v1`.
    Brightness(BrightnessAction),
    /// Relay a desktop notification control action to `kylver-shell` over `kylver_shell_v1`.
    Notifications(NotificationAction),
    /// Relay a status bar visibility toggle to `kylver-shell` over `kylver_shell_v1`.
    ToggleBar,
    /// Relay a request to open the unified session power menu modal to `kylver-shell`.
    OpenPowerMenu,
    /// Relay a request to toggle or open a named Luau modal surface in `kylver-shell`.
    OpenShellModal {
        /// Target modal extension ID or command alias.
        modal_id: String,
        /// Optional JSON-encoded structured argument object forwarded to the modal.
        args_json: Option<String>,
    },
}

/// Returns `true` when `action` must be suppressed as a strict no-op while
/// [`CompositorState::is_locked`] is `true`.
const fn is_blocked_while_locked(action: &Action) -> bool {
    match action {
        Action::SwitchWorkspace(_)
        | Action::SwitchWorkspaceOnOutput { .. }
        | Action::FocusWorkspaceDelta(_)
        | Action::FocusWorkspacePrevious
        | Action::MoveFocusedToWorkspace(_)
        | Action::MoveWindowsToWorkspace { .. }
        | Action::MoveWindowToOutput { .. }
        | Action::FocusOutput { .. }
        | Action::FocusOutputDirection(_)
        | Action::CycleWorkspaceLayout
        | Action::SetWorkspaceLayout(_)
        | Action::LayoutCommand { .. }
        | Action::LayoutGesture { .. }
        | Action::LayoutScrollAxis { .. }
        | Action::FocusWindow { .. }
        | Action::FocusNext
        | Action::FocusPrev
        | Action::FocusDirection(_)
        | Action::MoveDirection(_)
        | Action::SwapMaster
        | Action::CloseFocused
        | Action::ToggleFloating { .. }
        | Action::ToggleFocusedFloating
        | Action::ToggleFullscreen
        | Action::ToggleMaximize
        | Action::SwitchFocusBetweenFloatingAndTiling
        | Action::ResizeFocused { .. }
        | Action::ResizeMaster { .. }
        | Action::BeginMove { .. }
        | Action::BeginResize { .. }
        | Action::UpdateGrab { .. }
        | Action::EndGrab
        | Action::ToggleOverview
        | Action::OpenOverview
        | Action::CloseOverview { .. }
        | Action::StashFocused
        | Action::StashWindow(_)
        | Action::UnstashWindow { .. }
        | Action::ToggleStashSelectedInOverview
        | Action::OverviewSelectDelta(_)
        | Action::OverviewMoveSelection(_)
        | Action::OverviewJumpSection(_)
        | Action::OverviewSelectIndex(_)
        | Action::OverviewSelectItem(_)
        | Action::OverviewSelectWindow(_)
        | Action::OverviewHoverItem(_)
        | Action::OverviewHoverWindow(_)
        | Action::OverviewPanCamera(_)
        | Action::OverviewScrollY(_)
        | Action::OverviewSwitchWorkspaceDelta(_)
        | Action::OverviewFilterAppend(_)
        | Action::OverviewFilterPop
        | Action::OverviewFilterPopWord
        | Action::OverviewFilterClear
        | Action::OverviewSetFilter(_)
        | Action::Spawn { .. }
        | Action::ToggleLauncher
        | Action::OpenSettings { .. }
        | Action::OpenWallpaperPicker
        | Action::NextWallpaper
        | Action::OpenCaptureOverlay { .. }
        | Action::ToggleScreenRecording
        | Action::Notifications(_)
        | Action::ToggleBar
        | Action::OpenPowerMenu
        | Action::OpenShellModal { .. } => true,
        Action::OutputResized(_)
        | Action::SetTopInset(_)
        | Action::OutputAdded(_)
        | Action::OutputUpdated(_)
        | Action::OutputRemoved { .. }
        | Action::SetOutputInsets { .. }
        | Action::SetAvailableLayouts { .. }
        | Action::SetWorkspaceLayouts(_)
        | Action::Relayout
        | Action::WindowAdded { .. }
        | Action::WindowRemoved { .. }
        | Action::WindowCommittedSize { .. }
        | Action::WindowMetadataChanged { .. }
        | Action::WindowSuspendStateChanged { .. }
        | Action::SyncAppCatalog(_)
        | Action::SetFloatingRect { .. }
        | Action::SetFullscreen { .. }
        | Action::SetMaximized { .. }
        | Action::SetUrgent { .. }
        | Action::Quit
        | Action::LockSession
        | Action::SessionLockConfirmed
        | Action::SessionLockCrashed
        | Action::SessionUnlocked
        | Action::SetDpms(_)
        | Action::CycleKeyboardLayout { .. }
        | Action::SetKeyboardLayoutIndex(_)
        | Action::Audio(_)
        | Action::Media(_)
        | Action::Brightness(_) => false,
    }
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
    mut layout: Option<&mut dyn LayoutEngine>,
) -> Vec<Effect> {
    if state.is_locked() && is_blocked_while_locked(&action) {
        return Vec::new();
    }

    let mut effects = Vec::new();
    let mut layout_dirty = false;
    let mut configure_dirty = false;
    let mut force_focus_event = false;
    let prev_focus = state.focused;

    match action {
        Action::OutputResized(size) => {
            if state.output_size != size {
                state.output_size = size;
                if let Some(out) = state.outputs.get_mut(&state.focused_output) {
                    out.logical_rect.width = size.width.max(1) as f32;
                    out.logical_rect.height = size.height.max(1) as f32;
                }
                layout_dirty = true;
            }
        }
        Action::SetTopInset(inset) => {
            let clamped = inset.max(0);
            if state.top_inset != clamped {
                state.top_inset = clamped;
                if let Some(out) = state.outputs.get_mut(&state.focused_output) {
                    out.insets.top = clamped;
                }
                layout_dirty = true;
            }
        }
        Action::OutputAdded(spec) => {
            handle_output_added(state, spec, &mut effects, &mut layout_dirty);
        }
        Action::OutputUpdated(spec) => {
            handle_output_updated(state, spec, &mut effects, &mut layout_dirty);
        }
        Action::OutputRemoved { id } => {
            handle_output_removed(state, id, &mut effects, &mut layout_dirty);
        }
        Action::FocusOutput { id } => {
            focus_output_internal(state, id, &mut effects, &mut layout_dirty);
        }
        Action::FocusOutputDirection(dir) => {
            if let Some(target_id) = find_output_in_direction(state, dir) {
                focus_output_internal(state, target_id, &mut effects, &mut layout_dirty);
            }
        }
        Action::MoveWindowToOutput { window, output } => {
            handle_move_window_to_output(
                state,
                window,
                output,
                &mut layout,
                &mut effects,
                &mut layout_dirty,
            );
        }
        Action::SetOutputInsets { output, insets } => {
            let clamped = insets.clamped();
            if let Some(out) = state.outputs.get_mut(&output)
                && out.insets != clamped
            {
                out.insets = clamped;
                if output == state.focused_output {
                    state.sync_focused_output_cache();
                }
                layout_dirty = true;
            }
        }
        Action::SwitchWorkspaceOnOutput { output, workspace } => {
            switch_workspace_on_output_internal(
                state,
                output,
                workspace.max(1),
                &mut layout,
                &mut effects,
                &mut layout_dirty,
            );
        }
        Action::SwitchWorkspace(ws) => {
            let target_ws = ws.max(1);
            switch_workspace_internal(
                state,
                target_ws,
                &mut layout,
                &mut effects,
                &mut layout_dirty,
            );
        }
        Action::FocusWorkspaceDelta(delta) => {
            let target_ws =
                u32::try_from((i64::from(state.active_workspace) + i64::from(delta)).max(1))
                    .unwrap_or(1);
            switch_workspace_internal(
                state,
                target_ws,
                &mut layout,
                &mut effects,
                &mut layout_dirty,
            );
        }
        Action::FocusWorkspacePrevious => {
            let target_ws = state.prev_workspace.max(1);
            switch_workspace_internal(
                state,
                target_ws,
                &mut layout,
                &mut effects,
                &mut layout_dirty,
            );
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
        Action::SetWorkspaceLayout(layout_id) => {
            if !layout_id.is_empty()
                && state.available_layouts.iter().any(|id| id == &layout_id)
                && state.active_layout_id() != layout_id
            {
                state
                    .workspace_layouts
                    .insert(state.active_workspace, layout_id);
                layout_dirty = true;
            }
        }
        Action::SetWorkspaceLayouts(layouts) => {
            let prev_active_layout = state.active_layout_id().to_owned();
            let mut next = BTreeMap::new();
            for (ws, layout_id) in layouts {
                if ws >= 1 && state.available_layouts.iter().any(|id| id == &layout_id) {
                    next.insert(ws, layout_id);
                }
            }
            if state.workspace_layouts != next {
                state.workspace_layouts = next;
                if state.active_layout_id() != prev_active_layout {
                    layout_dirty = true;
                }
            }
        }
        Action::SetFloatingRect { id, rect } => {
            if let Some(win) = state.windows.get_mut(&id) {
                let on_active_ws = !win.stashed && win.workspace == state.active_workspace;
                win.floating = true;
                win.maximized = false;
                win.pre_maximize_floating_rect = None;
                win.floating_rect = Some(rect);
                if !state.overview.active && !win.stashed {
                    win.desired_pose.rect = rect;
                    if on_active_ws {
                        layout_dirty = true;
                    }
                }
            }
        }
        Action::WindowMetadataChanged { id, app_id, title } => {
            let mut changed = false;
            if let Some(win) = state.windows.get_mut(&id)
                && (win.app_id != app_id || win.title != title)
            {
                win.app_id = app_id;
                win.title = title;
                changed = true;
            }
            if changed && state.overview.active && state.overview.is_filtered() {
                let prev_items = state.overview.filtered_items.clone();
                let prev_selected = state.overview.selected_item.clone();
                let prev_hovered = state.overview.hovered_item.clone();
                apply_overview_filter(state, &mut layout, false);
                if state.overview.filtered_items != prev_items
                    || state.overview.selected_item != prev_selected
                    || state.overview.hovered_item != prev_hovered
                {
                    layout_dirty = true;
                }
            }
        }
        Action::MoveFocusedToWorkspace(ws) => {
            if let Some(focused_id) = state.focused {
                move_windows_to_workspace_internal(
                    state,
                    &[focused_id],
                    ws.max(1),
                    &mut layout,
                    &mut effects,
                    &mut layout_dirty,
                );
            }
        }
        Action::MoveWindowsToWorkspace { windows, workspace } => {
            move_windows_to_workspace_internal(
                state,
                &windows,
                workspace.max(1),
                &mut layout,
                &mut effects,
                &mut layout_dirty,
            );
        }
        Action::WindowAdded { id } => {
            if !state.windows.contains_key(&id) {
                let ws = state.active_workspace;
                state.order.push(id);
                state.windows.insert(
                    id,
                    WindowState {
                        id,
                        workspace: ws,
                        configured_size: Size::default(),
                        committed_size: Size::default(),
                        desired_pose: WindowPose::default(),
                        tiled_rect: Rect::default(),
                        floating: false,
                        fullscreen: false,
                        maximized: false,
                        floating_rect: None,
                        pre_maximize_floating_rect: None,
                        weight: 1.0,
                        activated: false,
                        configured_tiled: false,
                        configured_fullscreen: false,
                        configured_maximized: false,
                        configured_suspended: false,
                        stashed: false,
                        stash_origin_workspace: None,
                        stash_suspend_state: StashSuspendState::Active,
                        urgent: false,
                        app_id: String::new(),
                        title: String::new(),
                    },
                );
                if !state.is_locked() {
                    state.focused = Some(id);
                }
                let _ = dispatch_layout_event(
                    state,
                    &mut layout,
                    ws,
                    &LayoutEvent::WindowAdded {
                        id,
                        app_id: String::new(),
                        title: String::new(),
                    },
                    &mut effects,
                    &mut layout_dirty,
                );
                if state.overview.active {
                    refresh_overview_items(state, &mut layout);
                }
                layout_dirty = true;
            }
        }
        Action::WindowRemoved { id } => {
            if let Some(removed) = state.windows.remove(&id) {
                let removed_ws = removed.workspace;
                let was_stashed = removed.stashed;
                let was_focused = state.focused == Some(id);
                state.order.retain(|w| *w != id);
                state.stash_order.retain(|w| *w != id);
                state.last_tiled_focus.retain(|_, w| *w != id);
                state.last_floating_focus.retain(|_, w| *w != id);
                state.overview_saved_decorations.remove(&id);
                state.overview_saved_poses.remove(&id);
                if state.pre_lock_focus == Some(id) {
                    state.pre_lock_focus = None;
                }
                clear_grab_references_for_window(state, id);
                if was_focused {
                    state.focused = None;
                }
                if !was_stashed {
                    let _ = dispatch_layout_event(
                        state,
                        &mut layout,
                        removed_ws,
                        &LayoutEvent::WindowRemoved { id },
                        &mut effects,
                        &mut layout_dirty,
                    );
                }
                if was_focused && state.focused.is_none() && !state.is_locked() {
                    state.focused = state.active_workspace_window_order().last().copied();
                }
                if state.overview.active {
                    let removed_item = OverviewItemId::Window(id);
                    state.overview.all_items.retain(|w| *w != id);
                    if let Some(pos) = state
                        .overview
                        .filtered_items
                        .iter()
                        .position(|item| *item == removed_item)
                    {
                        state.overview.filtered_items.remove(pos);
                        if state.overview.selected_item.as_ref() == Some(&removed_item) {
                            state.overview.selected_item =
                                if state.overview.filtered_items.is_empty() {
                                    None
                                } else {
                                    let next_idx = pos.min(state.overview.filtered_items.len() - 1);
                                    Some(state.overview.filtered_items[next_idx].clone())
                                };
                        }
                    }
                    if state.overview.hovered_item.as_ref() == Some(&removed_item) {
                        state.overview.hovered_item = None;
                    }
                    if state.overview.is_filtered() {
                        apply_overview_filter(state, &mut layout, false);
                    } else {
                        state.overview.sync_window_mirrors();
                    }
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
            if let Some(ws) = state
                .windows
                .get(&id)
                .filter(|w| !w.stashed)
                .map(|w| w.workspace)
                && state.is_workspace_visible(ws)
            {
                if let Some(out_id) = state.output_displaying_workspace(ws)
                    && out_id != state.focused_output
                {
                    state.focused_output = out_id;
                    state.sync_focused_output_cache();
                    effects.push(Effect::OutputFocusChanged { output: out_id });
                }
                state.focused = Some(id);
            }
        }
        Action::FocusNext => {
            focus_cycle(state, true);
        }
        Action::FocusPrev => {
            focus_cycle(state, false);
        }
        Action::FocusDirection(dir) => {
            let ws = state.active_workspace;
            let handled = dispatch_layout_event(
                state,
                &mut layout,
                ws,
                &LayoutEvent::FocusDirection { dir },
                &mut effects,
                &mut layout_dirty,
            );
            if !handled {
                match dir {
                    Direction::Left | Direction::Up => focus_cycle(state, false),
                    Direction::Right | Direction::Down => focus_cycle(state, true),
                }
            }
        }
        Action::MoveDirection(dir) => {
            let ws = state.active_workspace;
            let handled = dispatch_layout_event(
                state,
                &mut layout,
                ws,
                &LayoutEvent::MoveDirection { dir },
                &mut effects,
                &mut layout_dirty,
            );
            if !handled && let Some(focused) = state.focused {
                let tiled: Vec<WindowId> = state
                    .layout_input()
                    .windows
                    .into_iter()
                    .filter(|w| !w.floating)
                    .map(|w| w.id)
                    .collect();
                if let Some(idx) = tiled.iter().position(|id| *id == focused) {
                    let target = match dir {
                        Direction::Left | Direction::Up => idx.checked_sub(1),
                        Direction::Right | Direction::Down => {
                            if idx + 1 < tiled.len() {
                                Some(idx + 1)
                            } else {
                                None
                            }
                        }
                    };
                    if let Some(target_idx) = target {
                        swap_window_order(&mut state.order, focused, tiled[target_idx]);
                        layout_dirty = true;
                    }
                }
            }
        }
        Action::LayoutCommand { command, args } => {
            let ws = state.active_workspace;
            let maybe_fx = if let Some(engine) = layout.as_deref_mut() {
                let input = state.layout_input_for_workspace(ws);
                engine.on_command(ws, &command, &args, &input).ok()
            } else {
                None
            };
            if let Some(fx) = maybe_fx {
                let should_relayout = fx.handled;
                apply_layout_effects(
                    state,
                    &mut layout,
                    ws,
                    fx,
                    false,
                    &mut effects,
                    &mut layout_dirty,
                );
                if should_relayout {
                    layout_dirty = true;
                }
            }
        }
        Action::LayoutGesture {
            phase,
            fingers,
            dx,
            dy,
            vx,
            vy,
        } => {
            let ws = state.active_workspace;
            let _ = dispatch_layout_event(
                state,
                &mut layout,
                ws,
                &LayoutEvent::GestureSwipe {
                    phase,
                    fingers,
                    dx,
                    dy,
                    vx,
                    vy,
                },
                &mut effects,
                &mut layout_dirty,
            );
            if matches!(phase, GesturePhase::End | GesturePhase::Cancel) {
                state.snap_tiled_springs = false;
            }
        }
        Action::LayoutScrollAxis { dx, dy, modifiers } => {
            let ws = state.active_workspace;
            let _ = dispatch_layout_event(
                state,
                &mut layout,
                ws,
                &LayoutEvent::ScrollAxis { dx, dy, modifiers },
                &mut effects,
                &mut layout_dirty,
            );
        }
        Action::SwapMaster => {
            let tiled: Vec<WindowId> = state
                .layout_input()
                .windows
                .into_iter()
                .filter(|w| !w.floating)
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
            if let Some((ws, floating)) = toggle_window_floating(state, id) {
                let _ = dispatch_layout_event(
                    state,
                    &mut layout,
                    ws,
                    &LayoutEvent::WindowFloatingChanged { id, floating },
                    &mut effects,
                    &mut layout_dirty,
                );
                if ws == state.active_workspace {
                    layout_dirty = true;
                }
            }
        }
        Action::ToggleFocusedFloating => {
            if let Some(id) = state.focused
                && let Some((ws, floating)) = toggle_window_floating(state, id)
            {
                let _ = dispatch_layout_event(
                    state,
                    &mut layout,
                    ws,
                    &LayoutEvent::WindowFloatingChanged { id, floating },
                    &mut effects,
                    &mut layout_dirty,
                );
                layout_dirty = true;
            }
        }
        Action::ToggleFullscreen => {
            if let Some(id) = state.focused
                && let Some(win) = state.windows.get_mut(&id)
                && !win.stashed
            {
                win.fullscreen = !win.fullscreen;
                layout_dirty = true;
            }
        }
        Action::SwitchFocusBetweenFloatingAndTiling => {
            let ws = state.active_workspace;
            let currently_floating = state
                .focused
                .and_then(|id| state.windows.get(&id))
                .is_some_and(|w| !w.stashed && w.floating);
            let target = if currently_floating {
                state
                    .last_tiled_focus
                    .get(&ws)
                    .copied()
                    .filter(|id| {
                        state
                            .windows
                            .get(id)
                            .is_some_and(|w| !w.stashed && w.workspace == ws && !w.floating)
                    })
                    .or_else(|| {
                        state.order.iter().copied().find(|id| {
                            state
                                .windows
                                .get(id)
                                .is_some_and(|w| !w.stashed && w.workspace == ws && !w.floating)
                        })
                    })
            } else {
                state
                    .last_floating_focus
                    .get(&ws)
                    .copied()
                    .filter(|id| {
                        state
                            .windows
                            .get(id)
                            .is_some_and(|w| !w.stashed && w.workspace == ws && w.floating)
                    })
                    .or_else(|| {
                        state.order.iter().copied().find(|id| {
                            state
                                .windows
                                .get(id)
                                .is_some_and(|w| !w.stashed && w.workspace == ws && w.floating)
                        })
                    })
            };
            if let Some(next) = target {
                state.focused = Some(next);
            }
        }
        Action::ResizeFocused { dx, dy } => {
            let ws = state.active_workspace;
            let handled = dispatch_layout_event(
                state,
                &mut layout,
                ws,
                &LayoutEvent::ResizeFocused { dx, dy },
                &mut effects,
                &mut layout_dirty,
            );
            if !handled
                && let Some(id) = state.focused
                && apply_keyboard_resize(state, id, dx, dy)
            {
                layout_dirty = true;
                configure_dirty = true;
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
            if !state.overview.active
                && let Some(win) = state.windows.get(&window)
                && !win.stashed
                && state.is_workspace_visible(win.workspace)
            {
                let ws = win.workspace;
                let start_rect = win.desired_pose.rect;
                let origin_output = state
                    .output_displaying_workspace(ws)
                    .unwrap_or_else(|| state.workspace_output(ws));
                let hovered_output = state
                    .output_at(pointer.0, pointer.1)
                    .or(Some(origin_output));
                let was_floating = win.floating || state.is_workspace_floating_layout(ws);
                if origin_output != state.focused_output
                    && state
                        .outputs
                        .get(&origin_output)
                        .is_some_and(OutputCoreState::is_independent)
                {
                    state.focused_output = origin_output;
                    state.sync_focused_output_cache();
                    effects.push(Effect::OutputFocusChanged {
                        output: origin_output,
                    });
                }
                state.focused = Some(window);
                let handled = if !was_floating {
                    let (ox, oy) = state.output_layout_origin(ws);
                    let local_pointer = (pointer.0 - ox, pointer.1 - oy);
                    dispatch_layout_event(
                        state,
                        &mut layout,
                        ws,
                        &LayoutEvent::DragBegin {
                            kind: DragKind::Move,
                            window,
                            pointer: local_pointer,
                            edges: None,
                        },
                        &mut effects,
                        &mut layout_dirty,
                    )
                } else {
                    false
                };
                state.drag_plugin_handled = handled;
                state.active_grab = Some(ActiveGrab::Move {
                    window,
                    start_pointer: pointer,
                    start_rect,
                    current_pointer: pointer,
                    hovered_target: None,
                    was_floating,
                    origin_output,
                    hovered_output,
                });
                if handled {
                    layout_dirty = true;
                } else {
                    apply_active_move_pose(state);
                }
            }
        }
        Action::BeginResize {
            window,
            pointer,
            edges,
        } => {
            if !state.overview.active
                && let Some(win) = state.windows.get(&window)
                && !win.stashed
                && state.is_workspace_visible(win.workspace)
            {
                let ws = win.workspace;
                let start_rect = win.desired_pose.rect;
                let win_floating = win.floating;
                let floating_layout = state.is_workspace_floating_layout(ws);
                let origin_output = state
                    .output_displaying_workspace(ws)
                    .unwrap_or_else(|| state.workspace_output(ws));
                if origin_output != state.focused_output
                    && state
                        .outputs
                        .get(&origin_output)
                        .is_some_and(OutputCoreState::is_independent)
                {
                    state.focused_output = origin_output;
                    state.sync_focused_output_cache();
                    effects.push(Effect::OutputFocusChanged {
                        output: origin_output,
                    });
                }
                let resolved_edges = edges
                    .filter(|e| !e.is_empty())
                    .unwrap_or_else(|| ResizeEdges::from_pointer(start_rect, pointer));
                let handled = if !win_floating && !floating_layout {
                    let (ox, oy) = state.output_layout_origin(ws);
                    let local_pointer = (pointer.0 - ox, pointer.1 - oy);
                    dispatch_layout_event(
                        state,
                        &mut layout,
                        ws,
                        &LayoutEvent::DragBegin {
                            kind: DragKind::Resize,
                            window,
                            pointer: local_pointer,
                            edges: Some(resolved_edges),
                        },
                        &mut effects,
                        &mut layout_dirty,
                    )
                } else {
                    false
                };
                state.focused = Some(window);
                state.drag_plugin_handled = handled;
                if handled {
                    state.active_grab = Some(ActiveGrab::Resize {
                        window,
                        start_pointer: pointer,
                        current_pointer: pointer,
                        start_rect,
                        start_master_ratio: state.master_ratio,
                        stack_divider: None,
                        edges: resolved_edges,
                        floating_mode: false,
                    });
                    layout_dirty = true;
                } else {
                    let floating_mode =
                        win_floating || floating_layout || state.tiled_window_count_on(ws) <= 1;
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
                    if floating_mode && let Some(win_mut) = state.windows.get_mut(&window) {
                        if !floating_layout {
                            win_mut.floating = true;
                        }
                        win_mut.floating_rect = Some(start_rect);
                    }
                    state.active_grab = Some(ActiveGrab::Resize {
                        window,
                        start_pointer: pointer,
                        current_pointer: pointer,
                        start_rect,
                        start_master_ratio: state.master_ratio,
                        stack_divider,
                        edges: resolved_edges,
                        floating_mode,
                    });
                }
            }
        }
        Action::UpdateGrab { pointer } => {
            if state.drag_plugin_handled {
                let hovered_out = state.output_at(pointer.0, pointer.1);
                let drag_info = match &mut state.active_grab {
                    Some(ActiveGrab::Move {
                        window,
                        current_pointer,
                        origin_output,
                        hovered_output,
                        ..
                    }) => {
                        *current_pointer = pointer;
                        *hovered_output = hovered_out;
                        Some((DragKind::Move, *window, Some((*origin_output, hovered_out))))
                    }
                    Some(ActiveGrab::Resize {
                        window,
                        current_pointer,
                        ..
                    }) => {
                        *current_pointer = pointer;
                        Some((DragKind::Resize, *window, None))
                    }
                    None => None,
                };
                if let Some((kind, window, cross_info)) = drag_info {
                    let ws = state
                        .windows
                        .get(&window)
                        .map_or(state.active_workspace, |w| w.workspace);
                    let (ox, oy) = state.output_layout_origin(ws);
                    let local_pointer = (pointer.0 - ox, pointer.1 - oy);
                    let _ = dispatch_layout_event(
                        state,
                        &mut layout,
                        ws,
                        &LayoutEvent::DragUpdate {
                            kind,
                            window,
                            pointer: local_pointer,
                        },
                        &mut effects,
                        &mut layout_dirty,
                    );
                    if let Some((origin_out, Some(target_out))) = cross_info
                        && target_out != origin_out
                    {
                        state.drop_preview = state
                            .outputs
                            .get(&target_out)
                            .map(OutputCoreState::usable_global_rect);
                    }
                }
            } else {
                match state.active_grab.clone() {
                    Some(ActiveGrab::Move {
                        window,
                        start_pointer,
                        start_rect,
                        was_floating,
                        origin_output,
                        ..
                    }) => {
                        let hovered_output = state.output_at(pointer.0, pointer.1);
                        let target_out = hovered_output.unwrap_or(origin_output);
                        let target_ws = state
                            .outputs
                            .get(&target_out)
                            .filter(|o| o.is_independent())
                            .map_or(state.active_workspace, |o| o.active_workspace);
                        let hovered_target = if was_floating {
                            None
                        } else {
                            state.tiled_slot_at_on(target_ws, pointer.0, pointer.1, window)
                        };
                        if !was_floating && target_out != origin_output {
                            state.drop_preview = hovered_target
                                .and_then(|tid| state.windows.get(&tid).map(|w| w.tiled_rect))
                                .or_else(|| {
                                    state
                                        .outputs
                                        .get(&target_out)
                                        .map(OutputCoreState::usable_global_rect)
                                });
                        } else {
                            state.drop_preview = None;
                        }
                        state.active_grab = Some(ActiveGrab::Move {
                            window,
                            start_pointer,
                            start_rect,
                            current_pointer: pointer,
                            hovered_target,
                            was_floating,
                            origin_output,
                            hovered_output,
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
                        ..
                    }) => {
                        if let Some(ActiveGrab::Resize {
                            current_pointer, ..
                        }) = &mut state.active_grab
                        {
                            *current_pointer = pointer;
                        }
                        let dx = pointer.0 - start_pointer.0;
                        let dy = pointer.1 - start_pointer.1;
                        let ws = state
                            .windows
                            .get(&window)
                            .map_or(state.active_workspace, |w| w.workspace);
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
                            let keep_tiled_membership = state.is_workspace_floating_layout(ws);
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
                            let (out_size, out_top_inset) = state
                                .outputs
                                .get(&state.workspace_output(ws))
                                .map_or((state.output_size, state.top_inset), |out| {
                                    let insets = out.insets.clamped();
                                    let logical = out.logical_size();
                                    (
                                        Size::new(
                                            (logical.width - insets.left - insets.right).max(1),
                                            (logical.height - insets.bottom).max(1),
                                        ),
                                        insets.top,
                                    )
                                });
                            // Tiled horizontal resize: exact 1:1 tracking when pulling left/right edges.
                            if edges.left || edges.right {
                                let usable_w = (out_size.width - state.outer_gap * 2).max(1);
                                let avail_w = (usable_w - state.inner_gap).max(2) as f32;
                                state.master_ratio = (start_master_ratio + dx / avail_w)
                                    .clamp(MIN_MASTER_RATIO, MAX_MASTER_RATIO);
                            }

                            // Tiled vertical resize: transfer weight conservatively between the two
                            // stack windows sharing the moved horizontal divider so `total_weight`
                            // stays constant and the divider tracks `dy` 1:1 in both directions.
                            if let Some(div) = stack_divider {
                                let usable_h =
                                    (out_size.height - out_top_inset - state.outer_gap * 2).max(1);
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
        }
        Action::EndGrab => {
            if let Some(grab) = state.active_grab.take() {
                if state.drag_plugin_handled {
                    state.drag_plugin_handled = false;
                    state.snap_tiled_springs = false;
                    state.drop_preview = None;
                    let (kind, window, pointer, cross_target) = match grab {
                        ActiveGrab::Move {
                            window,
                            current_pointer,
                            origin_output,
                            hovered_output,
                            ..
                        } => {
                            let target = hovered_output.filter(|&id| {
                                id != origin_output
                                    && state
                                        .outputs
                                        .get(&id)
                                        .is_some_and(OutputCoreState::is_independent)
                            });
                            (DragKind::Move, window, current_pointer, target)
                        }
                        ActiveGrab::Resize {
                            window,
                            current_pointer,
                            ..
                        } => (DragKind::Resize, window, current_pointer, None),
                    };
                    let ws = state
                        .windows
                        .get(&window)
                        .map_or(state.active_workspace, |w| w.workspace);
                    let (ox, oy) = state.output_layout_origin(ws);
                    let local_pointer = (pointer.0 - ox, pointer.1 - oy);
                    let _ = dispatch_layout_event(
                        state,
                        &mut layout,
                        ws,
                        &LayoutEvent::DragEnd {
                            kind,
                            window,
                            pointer: local_pointer,
                            cancelled: cross_target.is_some(),
                        },
                        &mut effects,
                        &mut layout_dirty,
                    );
                    if let Some(target_out) = cross_target
                        && let Some(target_ws) =
                            state.outputs.get(&target_out).map(|o| o.active_workspace)
                    {
                        move_windows_to_workspace_internal(
                            state,
                            &[window],
                            target_ws,
                            &mut layout,
                            &mut effects,
                            &mut layout_dirty,
                        );
                        focus_output_internal(state, target_out, &mut effects, &mut layout_dirty);
                        state.focused = Some(window);
                    }
                    state.drop_preview = None;
                    state.snap_tiled_springs = false;
                    layout_dirty = true;
                } else {
                    state.drop_preview = None;
                    match grab {
                        ActiveGrab::Move {
                            window,
                            start_pointer,
                            start_rect,
                            current_pointer,
                            hovered_target,
                            was_floating,
                            origin_output,
                            hovered_output,
                        } => {
                            let dx = current_pointer.0 - start_pointer.0;
                            let dy = current_pointer.1 - start_pointer.1;
                            let moved_rect = Rect::new(
                                start_rect.x + dx,
                                start_rect.y + dy,
                                start_rect.width,
                                start_rect.height,
                            );
                            let cross_target = hovered_output.filter(|&id| {
                                id != origin_output
                                    && state
                                        .outputs
                                        .get(&id)
                                        .is_some_and(OutputCoreState::is_independent)
                            });

                            if let Some(target_out) = cross_target {
                                let target_ws = state.outputs[&target_out].active_workspace;
                                move_windows_to_workspace_internal(
                                    state,
                                    &[window],
                                    target_ws,
                                    &mut layout,
                                    &mut effects,
                                    &mut layout_dirty,
                                );
                                if was_floating {
                                    if let Some(win) = state.windows.get_mut(&window) {
                                        win.floating_rect = Some(moved_rect);
                                    }
                                } else if let Some(target_win) = hovered_target {
                                    swap_window_order(&mut state.order, window, target_win);
                                }
                                focus_output_internal(
                                    state,
                                    target_out,
                                    &mut effects,
                                    &mut layout_dirty,
                                );
                                state.focused = Some(window);
                            } else if was_floating {
                                if let Some(win) = state.windows.get_mut(&window) {
                                    win.floating_rect = Some(moved_rect);
                                }
                            } else if let Some(target) = hovered_target {
                                swap_window_order(&mut state.order, window, target);
                            } else {
                                let ws = state
                                    .windows
                                    .get(&window)
                                    .map_or(state.active_workspace, |w| w.workspace);
                                if state.tiled_window_count_on(ws) <= 1
                                    && dx.hypot(dy) >= DETACH_DRAG_THRESHOLD_PX
                                    && let Some(win) = state.windows.get_mut(&window)
                                {
                                    win.floating = true;
                                    win.floating_rect = Some(moved_rect);
                                }
                            }
                            layout_dirty = true;
                        }
                        ActiveGrab::Resize { .. } => {
                            layout_dirty = true;
                        }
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
        Action::OpenSettings { page } => {
            effects.push(Effect::OpenSettings { page });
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
                && !win.stashed
                && win.fullscreen != fullscreen
            {
                let ws = win.workspace;
                win.fullscreen = fullscreen;
                if state.is_workspace_visible(ws) && !state.overview.active {
                    if fullscreen && !state.is_locked() {
                        state.focused = Some(id);
                    }
                    layout_dirty = true;
                }
            }
        }
        Action::ToggleOverview => {
            if state.overview.active {
                close_overview_internal(
                    state,
                    CloseOverviewMode::Cancel,
                    &mut layout,
                    &mut effects,
                    &mut layout_dirty,
                    &mut force_focus_event,
                );
            } else {
                open_overview_internal(state, &mut layout, &mut layout_dirty);
            }
        }
        Action::OpenOverview => {
            if !state.overview.active {
                open_overview_internal(state, &mut layout, &mut layout_dirty);
            }
        }
        Action::CloseOverview { mode } => {
            if state.overview.active {
                close_overview_internal(
                    state,
                    mode,
                    &mut layout,
                    &mut effects,
                    &mut layout_dirty,
                    &mut force_focus_event,
                );
            }
        }
        Action::StashFocused => {
            if let Some(id) = state.focused {
                let _ =
                    stash_window_internal(state, id, &mut layout, &mut effects, &mut layout_dirty);
            }
        }
        Action::StashWindow(id) => {
            let _ = stash_window_internal(state, id, &mut layout, &mut effects, &mut layout_dirty);
        }
        Action::UnstashWindow {
            id,
            target_workspace,
        } => {
            let focus_window = !state.overview.active;
            if unstash_window_internal(
                state,
                id,
                target_workspace,
                focus_window,
                &mut layout,
                &mut effects,
                &mut layout_dirty,
            ) && focus_window
                && !state.is_locked()
            {
                force_focus_event = true;
            }
        }
        Action::ToggleStashSelectedInOverview => {
            if state.overview.active
                && let Some(OverviewItemId::Window(id)) = state.overview.selected_item
            {
                if state.is_window_stashed(id) {
                    let origin_ws = state.overview.origin_workspace;
                    let _ = unstash_window_internal(
                        state,
                        id,
                        origin_ws,
                        false,
                        &mut layout,
                        &mut effects,
                        &mut layout_dirty,
                    );
                } else {
                    let _ = stash_window_internal(
                        state,
                        id,
                        &mut layout,
                        &mut effects,
                        &mut layout_dirty,
                    );
                }
            }
        }
        Action::WindowSuspendStateChanged {
            id,
            state: suspend_state,
        } => {
            if let Some(win) = state.windows.get_mut(&id) {
                win.stash_suspend_state = suspend_state;
                win.configured_suspended = matches!(
                    suspend_state,
                    StashSuspendState::WaylandSuspended | StashSuspendState::ProcessFrozen
                );
            }
            if state.overview.active {
                layout_dirty = true;
            }
        }
        Action::SyncAppCatalog(entries) => {
            let mut seen = BTreeSet::new();
            state.app_catalog = entries
                .into_iter()
                .filter(|e| !e.desktop_id.is_empty() && seen.insert(e.desktop_id.clone()))
                .collect();
            if state.overview.active && state.overview.is_filtered() {
                apply_overview_filter(state, &mut layout, false);
                layout_dirty = true;
            }
        }
        Action::OverviewSelectDelta(delta) => {
            if state.overview.active && !state.overview.filtered_items.is_empty() {
                let len = state.overview.filtered_items.len() as i64;
                let cur = state
                    .overview
                    .selected_item
                    .as_ref()
                    .and_then(|sel| {
                        state
                            .overview
                            .filtered_items
                            .iter()
                            .position(|item| item == sel)
                    })
                    .map_or(0, |idx| idx as i64);
                let next = (cur + i64::from(delta)).rem_euclid(len) as usize;
                let next_item = state.overview.filtered_items[next].clone();
                select_overview_item(state, next_item, true);
                layout_dirty = true;
            }
        }
        Action::OverviewMoveSelection(direction) => {
            if state.overview.active && move_overview_selection_2d(state, direction) {
                layout_dirty = true;
            }
        }
        Action::OverviewJumpSection(delta) => {
            if state.overview.active && jump_overview_section(state, delta) {
                layout_dirty = true;
            }
        }
        Action::OverviewSelectIndex(idx) => {
            if state.overview.active
                && let Some(item) = state.overview.filtered_items.get(idx).cloned()
            {
                select_overview_item(state, item, true);
                layout_dirty = true;
            }
        }
        Action::OverviewSelectItem(item) => {
            if state.overview.active && state.overview.filtered_items.contains(&item) {
                select_overview_item(state, item, true);
                layout_dirty = true;
            }
        }
        Action::OverviewSelectWindow(id) => {
            let item = OverviewItemId::Window(id);
            if state.overview.active && state.overview.filtered_items.contains(&item) {
                select_overview_item(state, item, true);
                layout_dirty = true;
            }
        }
        Action::OverviewHoverItem(hovered) => {
            if state.overview.active {
                let next = hovered.filter(|item| state.overview.filtered_items.contains(item));
                if state.overview.hovered_item != next {
                    state.overview.hovered_item = next;
                    state.overview.sync_window_mirrors();
                    layout_dirty = true;
                }
            }
        }
        Action::OverviewHoverWindow(hovered) => {
            if state.overview.active {
                let next = hovered
                    .map(OverviewItemId::Window)
                    .filter(|item| state.overview.filtered_items.contains(item));
                if state.overview.hovered_item != next {
                    state.overview.hovered_item = next;
                    state.overview.sync_window_mirrors();
                    layout_dirty = true;
                }
            }
        }
        Action::OverviewPanCamera(dx) => {
            if state.overview.active && state.overview.is_filtered() && dx.is_finite() {
                state.overview.camera_x += dx;
                state.overview.manual_pan = true;
                layout_dirty = true;
            }
        }
        Action::OverviewScrollY(dy) => {
            if state.overview.active && dy.is_finite() && !state.overview.is_filtered() {
                state.overview.camera_y += dy;
                state.overview.manual_scroll = true;
                layout_dirty = true;
            }
        }
        Action::OverviewSwitchWorkspaceDelta(delta) => {
            if state.overview.active {
                let target_ws =
                    u32::try_from((i64::from(state.overview.workspace) + i64::from(delta)).max(1))
                        .unwrap_or(1);
                switch_workspace_internal(
                    state,
                    target_ws,
                    &mut layout,
                    &mut effects,
                    &mut layout_dirty,
                );
            }
        }
        Action::OverviewFilterAppend(text) => {
            if state.overview.active {
                let mut count = state.overview.filter_query.chars().count();
                let mut appended = false;
                for ch in text.chars().filter(|c| !c.is_control()) {
                    if state.overview.filter_query.is_empty() && ch.is_whitespace() {
                        continue;
                    }
                    if count >= MAX_OVERVIEW_FILTER_CHARS {
                        break;
                    }
                    state.overview.filter_query.push(ch);
                    count += 1;
                    appended = true;
                }
                if appended {
                    state.overview.manual_pan = false;
                    state.overview.manual_scroll = false;
                    apply_overview_filter(state, &mut layout, true);
                    layout_dirty = true;
                }
            }
        }
        Action::OverviewFilterPop => {
            if state.overview.active && state.overview.filter_query.pop().is_some() {
                state.overview.manual_pan = false;
                state.overview.manual_scroll = false;
                apply_overview_filter(state, &mut layout, true);
                layout_dirty = true;
            }
        }
        Action::OverviewFilterPopWord => {
            if state.overview.active && !state.overview.filter_query.is_empty() {
                let prev_len = state.overview.filter_query.len();
                while state
                    .overview
                    .filter_query
                    .chars()
                    .next_back()
                    .is_some_and(char::is_whitespace)
                {
                    state.overview.filter_query.pop();
                }
                while state
                    .overview
                    .filter_query
                    .chars()
                    .next_back()
                    .is_some_and(|c| !c.is_whitespace())
                {
                    state.overview.filter_query.pop();
                }
                if state.overview.filter_query.len() != prev_len {
                    state.overview.manual_pan = false;
                    state.overview.manual_scroll = false;
                    apply_overview_filter(state, &mut layout, true);
                    layout_dirty = true;
                }
            }
        }
        Action::OverviewFilterClear => {
            if state.overview.active && !state.overview.filter_query.is_empty() {
                state.overview.filter_query.clear();
                state.overview.manual_pan = false;
                state.overview.manual_scroll = false;
                apply_overview_filter(state, &mut layout, true);
                layout_dirty = true;
            }
        }
        Action::OverviewSetFilter(query) => {
            if state.overview.active {
                let sanitized: String = query
                    .chars()
                    .filter(|c| !c.is_control())
                    .skip_while(|c| c.is_whitespace())
                    .take(MAX_OVERVIEW_FILTER_CHARS)
                    .collect();
                if state.overview.filter_query != sanitized {
                    state.overview.filter_query = sanitized;
                    state.overview.manual_pan = false;
                    state.overview.manual_scroll = false;
                    apply_overview_filter(state, &mut layout, true);
                    layout_dirty = true;
                }
            }
        }
        Action::LockSession => {
            if state.session_lock == SessionLockPhase::Unlocked {
                if state.overview.active {
                    close_overview_internal(
                        state,
                        CloseOverviewMode::Cancel,
                        &mut layout,
                        &mut effects,
                        &mut layout_dirty,
                        &mut force_focus_event,
                    );
                }
                if state.active_grab.take().is_some() {
                    state.drag_plugin_handled = false;
                    state.snap_tiled_springs = false;
                    state.drop_preview = None;
                    layout_dirty = true;
                }
                state.pre_lock_focus = state.focused;
                state.focused = None;
                state.session_lock = SessionLockPhase::Locking;
                effects.push(Effect::LockSession);
                if prev_focus.is_none() {
                    effects.push(Effect::SetKeyboardFocus { id: None });
                }
            }
        }
        Action::SessionLockConfirmed => {
            if matches!(
                state.session_lock,
                SessionLockPhase::Locking | SessionLockPhase::LockedCrashed
            ) {
                state.session_lock = SessionLockPhase::Locked;
            }
        }
        Action::SessionLockCrashed => {
            if matches!(
                state.session_lock,
                SessionLockPhase::Locking | SessionLockPhase::Locked
            ) {
                state.session_lock = SessionLockPhase::LockedCrashed;
                effects.push(Effect::RespawnBuiltInLocker);
            }
        }
        Action::SessionUnlocked => {
            if state.session_lock.is_locked() {
                state.session_lock = SessionLockPhase::Unlocked;
                let active_ws = state.active_workspace;
                let restored = state
                    .pre_lock_focus
                    .take()
                    .filter(|id| {
                        state
                            .windows
                            .get(id)
                            .is_some_and(|w| !w.stashed && w.workspace == active_ws)
                    })
                    .or_else(|| state.active_workspace_window_order().last().copied());
                state.focused = restored;
                if state.focused == prev_focus {
                    effects.push(Effect::SetKeyboardFocus { id: state.focused });
                }
            }
        }
        Action::SetDpms(mode) => {
            let powered = mode.resolve(state.dpms_on);
            state.dpms_on = powered;
            effects.push(Effect::ApplyDpms { powered });
        }
        Action::SetMaximized { id, maximized } => {
            set_window_maximized(state, id, maximized, &mut layout_dirty);
        }
        Action::ToggleMaximize => {
            if let Some(id) = state.focused
                && let Some(win) = state.windows.get(&id)
            {
                let target = !win.maximized || win.fullscreen;
                set_window_maximized(state, id, target, &mut layout_dirty);
            }
        }
        Action::SetUrgent { id, urgent } => {
            if let Some((ws, stashed)) = state.windows.get(&id).map(|w| (w.workspace, w.stashed)) {
                let focused_and_visible =
                    !stashed && state.focused == Some(id) && state.is_workspace_visible(ws);
                if urgent && focused_and_visible {
                    // An already-focused visible window is never marked urgent.
                } else if let Some(win) = state.windows.get_mut(&id) {
                    win.urgent = urgent;
                }
            }
        }
        Action::CycleKeyboardLayout { delta } => {
            effects.push(Effect::CycleKeyboardLayout { delta });
        }
        Action::SetKeyboardLayoutIndex(index) => {
            effects.push(Effect::SetKeyboardLayoutIndex(index));
        }
        Action::Audio(cmd) => {
            effects.push(Effect::Audio(cmd));
        }
        Action::Media(cmd) => {
            effects.push(Effect::Media(cmd));
        }
        Action::Brightness(cmd) => {
            effects.push(Effect::Brightness(cmd));
        }
        Action::Notifications(cmd) => {
            effects.push(Effect::Notifications(cmd));
        }
        Action::ToggleBar => {
            effects.push(Effect::ToggleBar);
        }
        Action::OpenPowerMenu => {
            effects.push(Effect::OpenPowerMenu);
        }
        Action::OpenShellModal {
            modal_id,
            args_json,
        } => {
            effects.push(Effect::OpenShellModal {
                modal_id,
                args_json,
            });
        }
    }

    if state.is_locked() {
        state.focused = None;
    }

    if (state.focused != prev_focus || force_focus_event)
        && !state.overview.active
        && !state.is_locked()
    {
        let ws = state.active_workspace;
        let _ = dispatch_layout_event(
            state,
            &mut layout,
            ws,
            &LayoutEvent::WindowFocused {
                id: state.focused,
                prev_id: prev_focus,
            },
            &mut effects,
            &mut layout_dirty,
        );
        // Focus-driven layouts (e.g. `kylver.scroll`) shift window poses when focus changes.
        layout_dirty = true;
    }

    // Defense-in-depth: never allow layout hooks or post-action logic to assign window focus
    // while locked.
    if state.is_locked() {
        state.focused = None;
    }

    let focus_changed = state.focused != prev_focus;

    // Track last focused tiled/floating window per workspace AFTER `WindowFocused` dispatch so
    // any focus override returned by the layout plugin is recorded accurately, and clear urgency
    // automatically whenever a window holds or receives focus.
    if let Some(fid) = state.focused {
        let visible = state
            .windows
            .get(&fid)
            .is_some_and(|w| state.is_workspace_visible(w.workspace));
        if let Some(win) = state.windows.get_mut(&fid) {
            if focus_changed || visible {
                win.urgent = false;
            }
            if win.floating {
                state.last_floating_focus.insert(win.workspace, fid);
            } else {
                state.last_tiled_focus.insert(win.workspace, fid);
            }
        }
    }

    if layout_dirty {
        apply_layout(state, &mut layout);
        // If a non-plugin move grab is still active while a relayout occurred, keep it 1:1.
        if !state.drag_plugin_handled {
            apply_active_move_pose(state);
        }
        configure_dirty = true;
    }

    if state.is_locked() {
        state.focused = None;
    }

    if focus_changed {
        effects.push(Effect::SetKeyboardFocus { id: state.focused });
        configure_dirty = true;
    }

    // CRITICAL INVARIANT: While overview is active, never emit `ConfigureWindow` size changes
    // so windows scale smoothly via GPU transforms with zero client reflows.
    if configure_dirty && !state.overview.active {
        let visible_workspaces: Vec<u32> = if state.outputs.is_empty() {
            vec![state.active_workspace]
        } else {
            state.active_workspaces()
        };
        let floating_ws: Vec<u32> = visible_workspaces
            .iter()
            .copied()
            .filter(|&ws| state.is_workspace_floating_layout(ws))
            .collect();
        for &id in &state.order {
            let Some(win) = state.windows.get_mut(&id) else {
                continue;
            };
            if win.stashed {
                continue;
            }
            if visible_workspaces.contains(&win.workspace) {
                let is_floating_layout = floating_ws.contains(&win.workspace);
                let should_activate = state.focused == Some(id);
                let should_tile = !win.floating && !win.fullscreen && !is_floating_layout;
                let should_fullscreen = win.fullscreen;
                let should_maximized = win.maximized && !win.fullscreen;
                let should_suspend = false;
                let target_size = Size::new(
                    (win.desired_pose.rect.width.round() as i32).max(1),
                    (win.desired_pose.rect.height.round() as i32).max(1),
                );
                if win.configured_size != target_size
                    || win.activated != should_activate
                    || win.configured_tiled != should_tile
                    || win.configured_fullscreen != should_fullscreen
                    || win.configured_maximized != should_maximized
                    || win.configured_suspended != should_suspend
                {
                    win.configured_size = target_size;
                    win.activated = should_activate;
                    win.configured_tiled = should_tile;
                    win.configured_fullscreen = should_fullscreen;
                    win.configured_maximized = should_maximized;
                    win.configured_suspended = should_suspend;
                    effects.push(Effect::ConfigureWindow {
                        id,
                        size: target_size,
                        activated: should_activate,
                        tiled: should_tile,
                        fullscreen: should_fullscreen,
                        maximized: should_maximized,
                        suspended: should_suspend,
                    });
                }
            } else if win.activated || win.configured_suspended {
                win.activated = false;
                win.configured_suspended = false;
                effects.push(Effect::ConfigureWindow {
                    id,
                    size: win.configured_size,
                    activated: false,
                    tiled: win.configured_tiled,
                    fullscreen: win.configured_fullscreen,
                    maximized: win.configured_maximized,
                    suspended: false,
                });
            }
        }
    }

    effects
}

fn set_window_maximized(
    state: &mut CompositorState,
    id: WindowId,
    maximized: bool,
    layout_dirty: &mut bool,
) {
    let Some((ws, was_maximized, was_fullscreen, is_floating, cur_floating_rect, cur_pose_rect)) =
        state.windows.get(&id).filter(|w| !w.stashed).map(|w| {
            (
                w.workspace,
                w.maximized,
                w.fullscreen,
                w.floating,
                w.floating_rect,
                w.desired_pose.rect,
            )
        })
    else {
        return;
    };

    let treat_as_floating = is_floating || state.is_workspace_floating_layout(ws);
    if maximized {
        let usable = state.usable_rect_for_workspace(ws);
        if let Some(win) = state.windows.get_mut(&id) {
            let changed = !was_maximized || was_fullscreen;
            if !was_maximized && treat_as_floating {
                let saved = cur_floating_rect.or_else(|| {
                    (cur_pose_rect.width >= 1.0 && cur_pose_rect.height >= 1.0)
                        .then_some(cur_pose_rect)
                });
                win.pre_maximize_floating_rect = saved;
            }
            win.fullscreen = false;
            win.maximized = true;
            if treat_as_floating {
                win.floating_rect = Some(usable);
                win.desired_pose.rect = usable;
            }
            if changed {
                *layout_dirty = true;
            }
        }
    } else if was_maximized && let Some(win) = state.windows.get_mut(&id) {
        win.maximized = false;
        if treat_as_floating {
            if let Some(prev) = win.pre_maximize_floating_rect.take() {
                win.floating_rect = Some(prev);
                win.desired_pose.rect = prev;
            }
        } else {
            win.pre_maximize_floating_rect = None;
        }
        *layout_dirty = true;
    }
}

fn focus_cycle(state: &mut CompositorState, forward: bool) {
    let visible = state.active_workspace_window_order();
    if visible.is_empty() {
        return;
    }
    let len = visible.len();
    let idx = state
        .focused
        .and_then(|cur| visible.iter().position(|id| *id == cur))
        .map_or(0, |cur_idx| {
            if forward {
                (cur_idx + 1) % len
            } else {
                (cur_idx + len - 1) % len
            }
        });
    state.focused = Some(visible[idx]);
}

fn dispatch_layout_event(
    state: &mut CompositorState,
    layout: &mut Option<&mut dyn LayoutEngine>,
    workspace: u32,
    event: &LayoutEvent,
    effects: &mut Vec<Effect>,
    layout_dirty: &mut bool,
) -> bool {
    let maybe_fx = if let Some(engine) = layout.as_deref_mut() {
        let input = state.layout_input_for_workspace(workspace);
        engine.on_event(workspace, event, &input).ok()
    } else {
        None
    };
    let Some(fx) = maybe_fx else {
        return false;
    };
    let is_drag_event = matches!(
        event,
        LayoutEvent::DragBegin { .. }
            | LayoutEvent::DragUpdate { .. }
            | LayoutEvent::DragEnd { .. }
    );
    let handled = fx.handled;
    apply_layout_effects(
        state,
        layout,
        workspace,
        fx,
        is_drag_event,
        effects,
        layout_dirty,
    );
    handled
}

fn apply_layout_effects(
    state: &mut CompositorState,
    layout: &mut Option<&mut dyn LayoutEngine>,
    workspace: u32,
    fx: LayoutEffects,
    is_drag_event: bool,
    effects: &mut Vec<Effect>,
    layout_dirty: &mut bool,
) {
    if state.is_locked() {
        if fx.handled {
            *layout_dirty = true;
        }
        return;
    }
    if fx.handled || fx.snap_springs {
        state.snap_tiled_springs = fx.snap_springs;
    }
    if fx.drop_preview.is_some() || (is_drag_event && fx.handled) {
        let (ox, oy) = state.output_layout_origin(workspace);
        state.drop_preview = fx.drop_preview.map(|mut r| {
            r.x += ox;
            r.y += oy;
            r
        });
    }
    if fx.handled {
        *layout_dirty = true;
    }
    for close_id in fx.close {
        if state.windows.contains_key(&close_id) {
            effects.push(Effect::CloseWindow { id: close_id });
        }
    }
    if let Some(float_id) = fx.toggle_floating
        && let Some((ws, floating)) = toggle_window_floating(state, float_id)
    {
        if let Some(engine) = layout.as_deref_mut() {
            let input = state.layout_input_for_workspace(ws);
            let _ = engine.on_event(
                ws,
                &LayoutEvent::WindowFloatingChanged {
                    id: float_id,
                    floating,
                },
                &input,
            );
        }
        if ws == state.active_workspace {
            *layout_dirty = true;
        }
    }
    if let Some((fs_id, fullscreen)) = fx.set_fullscreen
        && let Some(win) = state.windows.get_mut(&fs_id)
        && !win.stashed
        && win.fullscreen != fullscreen
    {
        let on_active_ws = win.workspace == state.active_workspace;
        win.fullscreen = fullscreen;
        if on_active_ws && !state.overview.active {
            if fullscreen {
                state.focused = Some(fs_id);
            }
            *layout_dirty = true;
        }
    }
    if let Some((win_ids, target)) = fx.move_to_workspace {
        let target_ws = target.resolve(state.active_workspace);
        move_windows_to_workspace_internal(
            state,
            &win_ids,
            target_ws,
            layout,
            effects,
            layout_dirty,
        );
    }
    if let Some(target) = fx.switch_workspace {
        let target_ws = target.resolve(state.active_workspace);
        switch_workspace_internal(state, target_ws, layout, effects, layout_dirty);
    }
    if let Some(focus_id) = fx.focus
        && state
            .windows
            .get(&focus_id)
            .is_some_and(|w| !w.stashed && w.workspace == state.active_workspace)
    {
        state.focused = Some(focus_id);
    }
}

fn resolve_focus_for_workspace(state: &CompositorState, ws: u32) -> Option<WindowId> {
    state
        .last_tiled_focus
        .get(&ws)
        .copied()
        .filter(|id| {
            state
                .windows
                .get(id)
                .is_some_and(|w| !w.stashed && w.workspace == ws)
        })
        .or_else(|| {
            state.last_floating_focus.get(&ws).copied().filter(|id| {
                state
                    .windows
                    .get(id)
                    .is_some_and(|w| !w.stashed && w.workspace == ws)
            })
        })
        .or_else(|| state.workspace_window_order(ws).last().copied())
}

fn translate_rect_between_outputs(rect: Rect, from: Rect, to: Rect) -> Rect {
    let rel_x = rect.x - from.x;
    let rel_y = rect.y - from.y;
    let max_x = (to.width - rect.width).max(0.0);
    let max_y = (to.height - rect.height).max(0.0);
    Rect::new(
        to.x + rel_x.clamp(0.0, max_x),
        to.y + rel_y.clamp(0.0, max_y),
        rect.width,
        rect.height,
    )
}

fn close_overview_abruptly(state: &mut CompositorState) {
    if state.overview.active {
        state.overview.active = false;
        state.overview.selected = None;
        state.overview.hovered = None;
        state.overview.selected_item = None;
        state.overview.hovered_item = None;
        state.overview.filter_query.clear();
        state.overview.items.clear();
        state.overview.filtered_items.clear();
        state.overview.all_items.clear();
        state.overview.sections.clear();
        state.overview.cards.clear();
        state.overview.manual_pan = false;
        state.overview.manual_scroll = false;
        state.overview.preferred_col = None;
        state.overview.camera_x = 0.0;
        state.overview.camera_y = 0.0;
    }
}

fn handle_output_added(
    state: &mut CompositorState,
    mut spec: OutputCoreState,
    effects: &mut Vec<Effect>,
    layout_dirty: &mut bool,
) {
    spec.insets = spec.insets.clamped();
    spec.active_workspace = spec.active_workspace.max(1);
    spec.prev_workspace = spec.prev_workspace.max(1);

    if spec.is_independent() {
        let collision = state.outputs.values().any(|other| {
            other.id != spec.id
                && other.is_independent()
                && other.active_workspace == spec.active_workspace
        });
        if collision {
            let assigned = state.allocate_unused_workspace(Some(spec.id));
            spec.active_workspace = assigned;
            spec.prev_workspace = assigned;
        }
        state
            .workspace_output
            .insert(spec.active_workspace, spec.id);
    }

    let added_id = spec.id;
    let is_indep = spec.is_independent();
    state.outputs.insert(added_id, spec);

    let focused_is_valid = state
        .outputs
        .get(&state.focused_output)
        .is_some_and(OutputCoreState::is_independent);
    if !focused_is_valid && is_indep {
        state.focused_output = added_id;
        state.sync_focused_output_cache();
        state.focused = resolve_focus_for_workspace(state, state.active_workspace);
        effects.push(Effect::OutputFocusChanged { output: added_id });
    } else {
        state.sync_focused_output_cache();
    }
    *layout_dirty = true;
}

fn handle_output_updated(
    state: &mut CompositorState,
    mut spec: OutputCoreState,
    effects: &mut Vec<Effect>,
    layout_dirty: &mut bool,
) {
    spec.insets = spec.insets.clamped();
    let Some(prev) = state.outputs.get(&spec.id).cloned() else {
        handle_output_added(state, spec, effects, layout_dirty);
        return;
    };

    let was_independent = prev.is_independent();
    let now_independent = spec.is_independent();

    if spec.active_workspace == 0 {
        spec.active_workspace = prev.active_workspace.max(1);
    }
    if spec.prev_workspace == 0 {
        spec.prev_workspace = prev.prev_workspace.max(1);
    }

    if now_independent {
        let collision = state.outputs.values().any(|other| {
            other.id != spec.id
                && other.is_independent()
                && other.active_workspace == spec.active_workspace
        });
        if collision {
            spec.active_workspace = if !was_independent {
                state.allocate_unused_workspace(Some(spec.id))
            } else {
                prev.active_workspace.max(1)
            };
        }
        state
            .workspace_output
            .insert(spec.active_workspace, spec.id);
    }

    let id = spec.id;
    state.outputs.insert(id, spec);

    if was_independent && !now_independent {
        migrate_output_workspaces(state, id, &prev, effects);
    }

    let focused_is_valid = state
        .outputs
        .get(&state.focused_output)
        .is_some_and(OutputCoreState::is_independent);
    if !focused_is_valid && now_independent {
        state.focused_output = id;
        state.sync_focused_output_cache();
        state.focused = resolve_focus_for_workspace(state, state.active_workspace);
        effects.push(Effect::OutputFocusChanged { output: id });
    } else {
        state.sync_focused_output_cache();
    }
    *layout_dirty = true;
}

fn handle_output_removed(
    state: &mut CompositorState,
    id: OutputId,
    effects: &mut Vec<Effect>,
    layout_dirty: &mut bool,
) {
    let Some(removed) = state.outputs.remove(&id) else {
        return;
    };

    migrate_output_workspaces(state, id, &removed, effects);

    if let Some(ActiveGrab::Move { origin_output, .. }) = state.active_grab
        && origin_output == id
    {
        state.active_grab = None;
        state.drag_plugin_handled = false;
        state.snap_tiled_springs = false;
        state.drop_preview = None;
    }

    state.sync_focused_output_cache();
    *layout_dirty = true;
}

fn migrate_output_workspaces(
    state: &mut CompositorState,
    from: OutputId,
    removed: &OutputCoreState,
    effects: &mut Vec<Effect>,
) {
    let fallback_id = state.fallback_independent_output(from);

    let mut migrated: Vec<u32> = state
        .workspace_output
        .iter()
        .filter_map(|(&ws, &owner)| (owner == from).then_some(ws))
        .collect();
    if removed.is_independent() && !migrated.contains(&removed.active_workspace) {
        migrated.push(removed.active_workspace);
    }
    migrated.sort_unstable();
    migrated.dedup();

    if state.focused_output == from {
        close_overview_abruptly(state);
    }

    if let Some(to) = fallback_id {
        let target_rect = state.outputs[&to].logical_rect;
        for &ws in &migrated {
            state.workspace_output.insert(ws, to);
        }
        for win in state.windows.values_mut() {
            if !win.stashed && migrated.contains(&win.workspace) {
                if let Some(rect) = win.floating_rect {
                    let translated =
                        translate_rect_between_outputs(rect, removed.logical_rect, target_rect);
                    win.floating_rect = Some(translated);
                    win.desired_pose.rect = translated;
                }
                if let Some(pre) = win.pre_maximize_floating_rect {
                    win.pre_maximize_floating_rect = Some(translate_rect_between_outputs(
                        pre,
                        removed.logical_rect,
                        target_rect,
                    ));
                }
            }
        }
        if !migrated.is_empty() {
            effects.push(Effect::WorkspacesMigrated {
                from,
                to,
                workspaces: migrated,
            });
        }
        if state.focused_output == from {
            state.focused_output = to;
            state.sync_focused_output_cache();
            state.focused = resolve_focus_for_workspace(state, state.active_workspace);
            effects.push(Effect::OutputFocusChanged { output: to });
        }
    } else {
        state.workspace_output.retain(|_, owner| *owner != from);
    }
}

fn focus_output_internal(
    state: &mut CompositorState,
    id: OutputId,
    effects: &mut Vec<Effect>,
    layout_dirty: &mut bool,
) {
    let Some(target) = state.outputs.get(&id) else {
        return;
    };
    if !target.is_independent() {
        return;
    }
    if state.focused_output != id {
        state.focused_output = id;
        state.sync_focused_output_cache();
        state.focused = resolve_focus_for_workspace(state, state.active_workspace);
        effects.push(Effect::OutputFocusChanged { output: id });
        *layout_dirty = true;
    }
}

fn find_output_in_direction(state: &CompositorState, dir: Direction) -> Option<OutputId> {
    let current = state.outputs.get(&state.focused_output)?;
    let (cx, cy) = current.center();
    let mut best: Option<(f32, OutputId)> = None;

    for other in state.outputs.values() {
        if other.id == current.id || !other.is_independent() {
            continue;
        }
        let (ox, oy) = other.center();
        let (primary, cross) = match dir {
            Direction::Left => (cx - ox, (oy - cy).abs()),
            Direction::Right => (ox - cx, (oy - cy).abs()),
            Direction::Up => (cy - oy, (ox - cx).abs()),
            Direction::Down => (oy - cy, (ox - cx).abs()),
        };
        if primary <= 0.0 {
            continue;
        }
        let score = primary + cross * 2.0;
        let is_better = match best {
            None => true,
            Some((best_score, best_id)) => {
                score < best_score
                    || ((score - best_score).abs() <= f32::EPSILON && other.id < best_id)
            }
        };
        if is_better {
            best = Some((score, other.id));
        }
    }

    best.map(|(_, id)| id)
}

fn handle_move_window_to_output(
    state: &mut CompositorState,
    window: WindowId,
    output: OutputId,
    layout: &mut Option<&mut dyn LayoutEngine>,
    effects: &mut Vec<Effect>,
    layout_dirty: &mut bool,
) {
    let Some(target_out) = state.outputs.get(&output).filter(|o| o.is_independent()) else {
        return;
    };
    let target_ws = target_out.active_workspace;
    let target_rect = target_out.logical_rect;

    let Some((src_ws, src_floating_rect, src_pre_max_rect)) = state
        .windows
        .get(&window)
        .filter(|w| !w.stashed)
        .map(|w| (w.workspace, w.floating_rect, w.pre_maximize_floating_rect))
    else {
        return;
    };
    if src_ws == target_ws {
        return;
    }

    let src_out_rect = state
        .outputs
        .get(&state.workspace_output(src_ws))
        .map(|o| o.logical_rect);
    if let Some(src_rect) = src_out_rect
        && let Some(win) = state.windows.get_mut(&window)
    {
        if let Some(float_rect) = src_floating_rect {
            let translated = translate_rect_between_outputs(float_rect, src_rect, target_rect);
            win.floating_rect = Some(translated);
            win.desired_pose.rect = translated;
        }
        if let Some(pre) = src_pre_max_rect {
            win.pre_maximize_floating_rect =
                Some(translate_rect_between_outputs(pre, src_rect, target_rect));
        }
    }

    move_windows_to_workspace_internal(state, &[window], target_ws, layout, effects, layout_dirty);
}

fn switch_workspace_internal(
    state: &mut CompositorState,
    target_ws: u32,
    layout: &mut Option<&mut dyn LayoutEngine>,
    effects: &mut Vec<Effect>,
    layout_dirty: &mut bool,
) {
    let focused_output = state.focused_output;
    switch_workspace_on_output_internal(
        state,
        focused_output,
        target_ws,
        layout,
        effects,
        layout_dirty,
    );
}

fn switch_workspace_on_output_internal(
    state: &mut CompositorState,
    output: OutputId,
    target_ws: u32,
    layout: &mut Option<&mut dyn LayoutEngine>,
    effects: &mut Vec<Effect>,
    layout_dirty: &mut bool,
) {
    let target_ws = target_ws.max(1);

    let current_ws = if let Some(out) = state.outputs.get(&output) {
        if !out.is_independent() {
            return;
        }
        out.active_workspace
    } else if state.outputs.is_empty() && output == state.focused_output {
        state.active_workspace
    } else {
        return;
    };

    // If another independent output already displays `target_ws`, focus that output rather than
    // duplicating the workspace on two screens (unless overview is active, in which case preview
    // `target_ws` in overview without prematurely shifting output focus before confirmation).
    if let Some(other_output) = state.output_displaying_workspace(target_ws)
        && other_output != output
    {
        if output == state.focused_output && state.overview.active {
            state.overview.workspace = target_ws;
            state.overview.filter_query.clear();
            refresh_overview_items(state, layout);
            state.overview.selected_item = state
                .workspace_window_order(target_ws)
                .first()
                .copied()
                .map(OverviewItemId::Window)
                .filter(|item| state.overview.filtered_items.contains(item));
            state.overview.hovered_item = None;
            state.overview.manual_pan = false;
            state.overview.manual_scroll = false;
            state.overview.preferred_col = None;
            state.overview.camera_x = 0.0;
            state.overview.sync_window_mirrors();
            *layout_dirty = true;
            return;
        }
        focus_output_internal(state, other_output, effects, layout_dirty);
        return;
    }

    if current_ws != target_ws {
        let old_ws = current_ws;
        if let Some(engine) = layout.as_deref_mut() {
            let old_input = state.layout_input_for_workspace(old_ws);
            let _ = engine.on_event(old_ws, &LayoutEvent::WorkspaceDeactivated, &old_input);
        }
        if let Some(&prev_owner) = state.workspace_output.get(&target_ws)
            && prev_owner != output
            && let (Some(prev_rect), Some(new_rect)) = (
                state.outputs.get(&prev_owner).map(|o| o.logical_rect),
                state.outputs.get(&output).map(|o| o.logical_rect),
            )
        {
            for win in state.windows.values_mut() {
                if !win.stashed && win.workspace == target_ws {
                    if let Some(rect) = win.floating_rect {
                        let translated = translate_rect_between_outputs(rect, prev_rect, new_rect);
                        win.floating_rect = Some(translated);
                        win.desired_pose.rect = translated;
                    }
                    if let Some(pre) = win.pre_maximize_floating_rect {
                        win.pre_maximize_floating_rect =
                            Some(translate_rect_between_outputs(pre, prev_rect, new_rect));
                    }
                }
            }
        }
        if let Some(out) = state.outputs.get_mut(&output) {
            out.prev_workspace = old_ws;
            out.active_workspace = target_ws;
        }
        state.workspace_output.insert(target_ws, output);

        if output == state.focused_output {
            state.prev_workspace = old_ws;
            state.active_grab = None;
            state.drag_plugin_handled = false;
            state.snap_tiled_springs = false;
            state.drop_preview = None;
            state.active_workspace = target_ws;
            state.focused = resolve_focus_for_workspace(state, target_ws);
        }

        if let Some(engine) = layout.as_deref_mut() {
            let new_input = state.layout_input_for_workspace(target_ws);
            let _ = engine.on_event(target_ws, &LayoutEvent::WorkspaceActivated, &new_input);
        }
        if output == state.focused_output && state.overview.active {
            state.overview.workspace = target_ws;
            state.overview.filter_query.clear();
            refresh_overview_items(state, layout);
            state.overview.selected_item = state
                .focused
                .map(OverviewItemId::Window)
                .filter(|item| state.overview.filtered_items.contains(item))
                .or_else(|| {
                    state
                        .workspace_window_order(target_ws)
                        .first()
                        .copied()
                        .map(OverviewItemId::Window)
                        .filter(|item| state.overview.filtered_items.contains(item))
                });
            state.overview.hovered_item = None;
            state.overview.manual_pan = false;
            state.overview.manual_scroll = false;
            state.overview.preferred_col = None;
            state.overview.camera_x = 0.0;
            state.overview.sync_window_mirrors();
        }
        *layout_dirty = true;
    }
}

fn move_windows_to_workspace_internal(
    state: &mut CompositorState,
    win_ids: &[WindowId],
    target_ws: u32,
    layout: &mut Option<&mut dyn LayoutEngine>,
    _effects: &mut Vec<Effect>,
    layout_dirty: &mut bool,
) {
    let target_ws = target_ws.max(1);
    let mut moved_any = false;
    let mut moved_from_active = false;
    let moved_to_active = target_ws == state.active_workspace;
    let mut suggested_focus: Option<WindowId> = None;

    for &id in win_ids {
        let Some((old_ws, app_id, title)) = state.windows.get(&id).and_then(|win| {
            if win.stashed || win.workspace == target_ws {
                None
            } else {
                Some((win.workspace, win.app_id.clone(), win.title.clone()))
            }
        }) else {
            continue;
        };

        if let Some(win) = state.windows.get_mut(&id) {
            win.workspace = target_ws;
        }
        clear_grab_references_for_window(state, id);
        if old_ws == state.active_workspace {
            moved_from_active = true;
        }
        moved_any = true;

        if let Some(engine) = layout.as_deref_mut() {
            let old_input = state.layout_input_for_workspace(old_ws);
            if let Ok(fx) = engine.on_event(old_ws, &LayoutEvent::WindowRemoved { id }, &old_input)
                && old_ws == state.active_workspace
                && let Some(focus_id) = fx.focus
            {
                suggested_focus = Some(focus_id);
            }
            let new_input = state.layout_input_for_workspace(target_ws);
            if let Ok(fx) = engine.on_event(
                target_ws,
                &LayoutEvent::WindowAdded { id, app_id, title },
                &new_input,
            ) && moved_to_active
                && let Some(focus_id) = fx.focus
            {
                suggested_focus = Some(focus_id);
            }
        }
    }

    if moved_any {
        if moved_from_active || moved_to_active {
            let active_still_valid = state.focused.is_some_and(|fid| {
                state
                    .windows
                    .get(&fid)
                    .is_some_and(|w| !w.stashed && w.workspace == state.active_workspace)
            });
            if !active_still_valid {
                state.focused = suggested_focus
                    .filter(|fid| {
                        state
                            .windows
                            .get(fid)
                            .is_some_and(|w| !w.stashed && w.workspace == state.active_workspace)
                    })
                    .or_else(|| state.active_workspace_window_order().last().copied());
            }
        }
        if state.overview.active {
            refresh_overview_items(state, layout);
        }
        *layout_dirty = true;
    }
}

fn clear_grab_references_for_window(state: &mut CompositorState, id: WindowId) {
    if state.grabbed_window() == Some(id) {
        state.active_grab = None;
        state.drag_plugin_handled = false;
        state.snap_tiled_springs = false;
        state.drop_preview = None;
    } else if let Some(ActiveGrab::Move { hovered_target, .. }) = &mut state.active_grab
        && *hovered_target == Some(id)
    {
        *hovered_target = None;
    } else if let Some(ActiveGrab::Resize { stack_divider, .. }) = &mut state.active_grab
        && stack_divider
            .as_ref()
            .is_some_and(|div| div.upper == id || div.lower == id)
    {
        *stack_divider = None;
    }
}

fn clamp_rect_between_usables(rect: Rect, src_usable: Rect, dest_usable: Rect) -> Rect {
    let width = rect.width.min(dest_usable.width.max(1.0)).max(1.0);
    let height = rect.height.min(dest_usable.height.max(1.0)).max(1.0);
    let rel_x = rect.x - src_usable.x;
    let rel_y = rect.y - src_usable.y;
    let max_x = (dest_usable.width - width).max(0.0);
    let max_y = (dest_usable.height - height).max(0.0);
    Rect::new(
        dest_usable.x + rel_x.clamp(0.0, max_x),
        dest_usable.y + rel_y.clamp(0.0, max_y),
        width,
        height,
    )
}

fn clamp_rect_into_usable(rect: Rect, dest_usable: Rect) -> Rect {
    let width = rect.width.min(dest_usable.width.max(1.0)).max(1.0);
    let height = rect.height.min(dest_usable.height.max(1.0)).max(1.0);
    let max_x = (dest_usable.x + dest_usable.width - width).max(dest_usable.x);
    let max_y = (dest_usable.y + dest_usable.height - height).max(dest_usable.y);
    Rect::new(
        rect.x.clamp(dest_usable.x, max_x),
        rect.y.clamp(dest_usable.y, max_y),
        width,
        height,
    )
}

fn clamp_floating_rects_to_workspace_usable(
    state: &mut CompositorState,
    id: WindowId,
    dest_ws: u32,
) {
    let dest_usable = state.usable_rect_for_workspace(dest_ws);
    if let Some(win) = state.windows.get_mut(&id) {
        if let Some(rect) = win.floating_rect {
            let clamped = clamp_rect_into_usable(rect, dest_usable);
            win.floating_rect = Some(clamped);
            win.desired_pose.rect = clamped;
        }
        if let Some(pre) = win.pre_maximize_floating_rect {
            win.pre_maximize_floating_rect = Some(clamp_rect_into_usable(pre, dest_usable));
        }
    }
}

fn migrate_floating_rects_if_cross_output(
    state: &mut CompositorState,
    id: WindowId,
    src_ws: u32,
    dest_ws: u32,
) {
    let src_output = state.workspace_output(src_ws);
    let dest_output = state.workspace_output(dest_ws);
    if src_output == dest_output {
        return;
    }
    let src_usable = state.usable_rect_for_workspace(src_ws);
    let dest_usable = state.usable_rect_for_workspace(dest_ws);
    if let Some(win) = state.windows.get_mut(&id) {
        if let Some(rect) = win.floating_rect {
            let clamped = clamp_rect_between_usables(rect, src_usable, dest_usable);
            win.floating_rect = Some(clamped);
            win.desired_pose.rect = clamped;
        }
        if let Some(pre) = win.pre_maximize_floating_rect {
            win.pre_maximize_floating_rect =
                Some(clamp_rect_between_usables(pre, src_usable, dest_usable));
        }
    }
}

/// Promotes `id` on its destination workspace according to per-layout semantics:
///
/// - Floating windows remain `floating == true` and move to the top (end) of their workspace's
///   floating z-order without disturbing tiled window ordering.
/// - `kylver.floating` windows move to the end of their workspace order (top of z-order).
/// - `kylver.scroll` windows retain scroll-owned column ordering (ensuring `id` is in `order`).
/// - `kylver.master`, `kylver.dwindle`, and fallback layouts insert `id` at slot `0` of its
///   workspace in `state.order`, shifting the previous primary to slot `1` while preserving the
///   relative order of all other tiled windows on that workspace.
fn promote_window_to_primary_slot(state: &mut CompositorState, id: WindowId) {
    let Some((ws, floating)) = state
        .windows
        .get(&id)
        .filter(|w| !w.stashed)
        .map(|w| (w.workspace, w.floating))
    else {
        return;
    };

    if floating || state.is_workspace_floating_layout(ws) {
        state.order.retain(|&w| w != id);
        let insert_idx = state
            .order
            .iter()
            .rposition(|&w| {
                state
                    .windows
                    .get(&w)
                    .is_some_and(|win| !win.stashed && win.workspace == ws)
            })
            .map_or(state.order.len(), |last| last + 1);
        state.order.insert(insert_idx, id);
        return;
    }

    if state.workspace_layout_id(ws) == SCROLL_LAYOUT_ID {
        if !state.order.contains(&id) {
            state.order.push(id);
        }
        return;
    }

    state.order.retain(|&w| w != id);
    let insert_idx = state
        .order
        .iter()
        .position(|&w| {
            state
                .windows
                .get(&w)
                .is_some_and(|win| !win.stashed && win.workspace == ws)
        })
        .unwrap_or(state.order.len());
    state.order.insert(insert_idx, id);
}

fn stash_window_internal(
    state: &mut CompositorState,
    id: WindowId,
    layout: &mut Option<&mut dyn LayoutEngine>,
    effects: &mut Vec<Effect>,
    layout_dirty: &mut bool,
) -> bool {
    let Some(old_ws) = state
        .windows
        .get(&id)
        .filter(|w| !w.stashed)
        .map(|w| w.workspace)
    else {
        return false;
    };

    let was_focused = state.focused == Some(id);
    clear_grab_references_for_window(state, id);

    if let Some(win) = state.windows.get_mut(&id) {
        win.fullscreen = false;
        win.stashed = true;
        win.stash_origin_workspace = Some(old_ws);
        win.activated = false;
        win.configured_fullscreen = false;
    }

    state.order.retain(|w| *w != id);
    state.last_tiled_focus.retain(|_, w| *w != id);
    state.last_floating_focus.retain(|_, w| *w != id);
    if !state.stash_order.contains(&id) {
        state.stash_order.push(id);
    }
    if was_focused {
        state.focused = None;
    }

    // Explicitly notify the origin workspace's layout engine so stateful layouts (e.g.
    // `kylver.scroll` column lists and `kylver.floating` MRU z_order stacks) cleanly drop the
    // stashed window ID instead of retaining stale entries.
    let _ = dispatch_layout_event(
        state,
        layout,
        old_ws,
        &LayoutEvent::WindowRemoved { id },
        effects,
        layout_dirty,
    );

    if was_focused && state.focused.is_none() && !state.is_locked() {
        state.focused = resolve_focus_for_workspace(state, state.active_workspace);
    }

    effects.push(Effect::EvaluateWindowStashSuspend { id });
    if state.overview.active {
        refresh_overview_items(state, layout);
    }
    *layout_dirty = true;
    true
}

fn unstash_window_internal(
    state: &mut CompositorState,
    id: WindowId,
    target_workspace: u32,
    focus_window: bool,
    layout: &mut Option<&mut dyn LayoutEngine>,
    effects: &mut Vec<Effect>,
    layout_dirty: &mut bool,
) -> bool {
    let target_ws = target_workspace.max(1);
    let Some((src_ws, app_id, title)) = state.windows.get(&id).filter(|w| w.stashed).map(|w| {
        (
            w.stash_origin_workspace.unwrap_or(w.workspace),
            w.app_id.clone(),
            w.title.clone(),
        )
    }) else {
        return false;
    };

    if focus_window && !state.overview.active {
        if let Some(out_id) = state.output_displaying_workspace(target_ws) {
            if out_id != state.focused_output {
                focus_output_internal(state, out_id, effects, layout_dirty);
            }
        } else if state.active_workspace != target_ws {
            switch_workspace_internal(state, target_ws, layout, effects, layout_dirty);
        }
    }

    state.stash_order.retain(|w| *w != id);
    if let Some(win) = state.windows.get_mut(&id) {
        win.stashed = false;
        win.stash_origin_workspace = None;
        win.workspace = target_ws;
        win.stash_suspend_state = StashSuspendState::Active;
    }

    migrate_floating_rects_if_cross_output(state, id, src_ws, target_ws);
    clamp_floating_rects_to_workspace_usable(state, id, target_ws);
    promote_window_to_primary_slot(state, id);

    // Notify destination workspace's layout engine so stateful layouts (e.g. `kylver.scroll`
    // inserting a column adjacent to focus, or `kylver.floating` tracking z_order) incorporate
    // the unstashed window cleanly.
    let _ = dispatch_layout_event(
        state,
        layout,
        target_ws,
        &LayoutEvent::WindowAdded { id, app_id, title },
        effects,
        layout_dirty,
    );

    effects.push(Effect::ResumeStashedWindow { id });

    if focus_window && !state.is_locked() {
        state.focused = Some(id);
    }
    if state.overview.active {
        refresh_overview_items(state, layout);
    }
    *layout_dirty = true;
    true
}

fn open_overview_internal(
    state: &mut CompositorState,
    layout: &mut Option<&mut dyn LayoutEngine>,
    layout_dirty: &mut bool,
) {
    let ws = state.active_workspace;
    state.active_grab = None;
    state.drag_plugin_handled = false;
    state.snap_tiled_springs = false;
    state.drop_preview = None;
    state.overview_saved_decorations.clear();
    state.overview_saved_poses.clear();
    state.overview.active = true;
    state.overview.workspace = ws;
    state.overview.origin_output = state.focused_output;
    state.overview.origin_workspace = ws;
    state.overview.origin_window = state.focused;
    state.overview.hovered_item = None;
    state.overview.manual_pan = false;
    state.overview.manual_scroll = false;
    state.overview.preferred_col = None;
    state.overview.camera_x = 0.0;
    state.overview.camera_y = 0.0;
    state.overview.filter_query.clear();
    refresh_overview_items(state, layout);
    let initial_selected = state
        .focused
        .map(OverviewItemId::Window)
        .filter(|item| state.overview.filtered_items.contains(item))
        .or_else(|| {
            state
                .workspace_window_order(ws)
                .first()
                .copied()
                .map(OverviewItemId::Window)
                .filter(|item| state.overview.filtered_items.contains(item))
        });
    state.overview.selected_item = initial_selected;
    state.overview.sync_window_mirrors();
    *layout_dirty = true;
}

fn restore_overview_saved_decorations(state: &mut CompositorState) {
    for (id, saved_pose) in std::mem::take(&mut state.overview_saved_poses) {
        if let Some(win) = state.windows.get_mut(&id) {
            win.desired_pose = saved_pose;
        }
    }
    for (id, decorations) in std::mem::take(&mut state.overview_saved_decorations) {
        if let Some(win) = state.windows.get_mut(&id) {
            win.desired_pose.decorations = decorations;
        }
    }
}

fn close_overview_internal(
    state: &mut CompositorState,
    mode: CloseOverviewMode,
    layout: &mut Option<&mut dyn LayoutEngine>,
    effects: &mut Vec<Effect>,
    layout_dirty: &mut bool,
    force_focus_event: &mut bool,
) {
    let origin_output = state.overview.origin_output;
    let origin_workspace = state.overview.origin_workspace;
    let origin_window = state.overview.origin_window;
    let preview_workspace = state.overview.workspace;
    let selected_item = state.overview.selected_item.clone();

    state.overview.active = false;
    state.overview.hovered_item = None;
    state.overview.hovered = None;
    state.overview.manual_pan = false;
    state.overview.manual_scroll = false;
    state.overview.preferred_col = None;
    state.overview.camera_x = 0.0;
    state.overview.camera_y = 0.0;
    state.overview.filter_query.clear();
    state.overview.sections.clear();
    state.overview.cards.clear();
    state.overview.filtered_items.clear();
    state.overview.items.clear();
    state.overview.selected_item = None;
    state.overview.selected = None;
    restore_overview_saved_decorations(state);

    match mode {
        CloseOverviewMode::Cancel => {
            if state.focused_output != origin_output {
                focus_output_internal(state, origin_output, effects, layout_dirty);
            }
            if state.active_workspace != origin_workspace {
                switch_workspace_internal(state, origin_workspace, layout, effects, layout_dirty);
            }
            if let Some(win_id) = origin_window
                && state
                    .windows
                    .get(&win_id)
                    .is_some_and(|w| !w.stashed && w.workspace == state.active_workspace)
            {
                state.focused = Some(win_id);
            }
            *layout_dirty = true;
        }
        CloseOverviewMode::Confirm | CloseOverviewMode::PullToCurrent => {
            if let Some(OverviewItemId::GhostApp(desktop_id)) = selected_item {
                if state.focused_output != origin_output {
                    focus_output_internal(state, origin_output, effects, layout_dirty);
                }
                if state.active_workspace != origin_workspace {
                    switch_workspace_internal(
                        state,
                        origin_workspace,
                        layout,
                        effects,
                        layout_dirty,
                    );
                }
                effects.push(Effect::LaunchDesktopApp {
                    desktop_id,
                    target_workspace: origin_workspace,
                    target_output: origin_output,
                });
                *layout_dirty = true;
                return;
            }

            let selected_win = selected_item.and_then(|item| item.window_id());
            let Some(win_id) = selected_win.filter(|id| state.windows.contains_key(id)) else {
                if mode == CloseOverviewMode::PullToCurrent {
                    if state.focused_output != origin_output {
                        focus_output_internal(state, origin_output, effects, layout_dirty);
                    }
                    if state.active_workspace != origin_workspace {
                        switch_workspace_internal(
                            state,
                            origin_workspace,
                            layout,
                            effects,
                            layout_dirty,
                        );
                    }
                } else if state.active_workspace != preview_workspace {
                    switch_workspace_internal(
                        state,
                        preview_workspace,
                        layout,
                        effects,
                        layout_dirty,
                    );
                }
                *layout_dirty = true;
                return;
            };

            let is_stashed = state.is_window_stashed(win_id);
            let should_pull = is_stashed || mode == CloseOverviewMode::PullToCurrent;

            if should_pull {
                if state.focused_output != origin_output {
                    focus_output_internal(state, origin_output, effects, layout_dirty);
                }
                if state.active_workspace != origin_workspace {
                    switch_workspace_internal(
                        state,
                        origin_workspace,
                        layout,
                        effects,
                        layout_dirty,
                    );
                }
                let dest_ws = state.active_workspace;

                if is_stashed {
                    if unstash_window_internal(
                        state,
                        win_id,
                        dest_ws,
                        true,
                        layout,
                        effects,
                        layout_dirty,
                    ) && !state.is_locked()
                    {
                        *force_focus_event = true;
                    }
                } else {
                    let src_ws = state.windows.get(&win_id).map_or(dest_ws, |w| w.workspace);
                    if src_ws != dest_ws {
                        migrate_floating_rects_if_cross_output(state, win_id, src_ws, dest_ws);
                        move_windows_to_workspace_internal(
                            state,
                            &[win_id],
                            dest_ws,
                            layout,
                            effects,
                            layout_dirty,
                        );
                    }
                    promote_window_to_primary_slot(state, win_id);
                    state.focused = Some(win_id);
                    *force_focus_event = true;
                    *layout_dirty = true;
                }
            } else {
                // `Confirm` on a normal window on `(M, W)`: focus output `M`, switch to workspace
                // `W`, and focus `win_id` in place without rearranging tiled slot `0` in
                // `dwindle`/`master` (still raises floating windows and emits `WindowFocused` so
                // `kylver.floating` raises MRU z-order and `kylver.scroll` scrolls into view).
                let target_ws = state
                    .windows
                    .get(&win_id)
                    .map_or(preview_workspace, |w| w.workspace);
                let target_output = state.workspace_output(target_ws);
                if state.focused_output != target_output {
                    focus_output_internal(state, target_output, effects, layout_dirty);
                }
                if state.active_workspace != target_ws {
                    switch_workspace_on_output_internal(
                        state,
                        state.focused_output,
                        target_ws,
                        layout,
                        effects,
                        layout_dirty,
                    );
                }
                if state
                    .windows
                    .get(&win_id)
                    .is_some_and(|w| w.floating || state.is_workspace_floating_layout(target_ws))
                {
                    promote_window_to_primary_slot(state, win_id);
                }
                state.focused = Some(win_id);
                *force_focus_event = true;
                *layout_dirty = true;
            }
        }
    }
}

fn select_overview_item(
    state: &mut CompositorState,
    item: OverviewItemId,
    update_preferred_col: bool,
) {
    if update_preferred_col {
        state.overview.preferred_col = state
            .overview
            .cards
            .iter()
            .find(|c| c.item == item)
            .map(|c| c.col_in_row);
    }
    state.overview.selected_item = Some(item);
    state.overview.manual_pan = false;
    state.overview.manual_scroll = false;
    state.overview.sync_window_mirrors();
}

fn move_overview_selection_2d(state: &mut CompositorState, direction: OverviewDirection) -> bool {
    if state.overview.cards.is_empty() {
        return false;
    }

    let cur_idx = state
        .overview
        .selected_item
        .as_ref()
        .and_then(|sel| state.overview.cards.iter().position(|c| &c.item == sel));

    let Some(cur_idx) = cur_idx else {
        if state.overview.is_filtered() {
            let target = match direction {
                OverviewDirection::Down | OverviewDirection::Right => state.overview.cards.first(),
                OverviewDirection::Up | OverviewDirection::Left => state.overview.cards.last(),
            };
            if let Some(card) = target {
                let item = card.item.clone();
                select_overview_item(state, item, true);
                return true;
            }
            return false;
        }

        // Unfiltered with `selected_item == None` (e.g. empty `origin_workspace` centered between
        // earlier workspaces above and later workspaces / Stash below): anchor relative to
        // `origin_sec` so `Down`/`Right` enter the first section below and `Up`/`Left` enter the
        // nearest section above!
        let origin_sec = state
            .overview
            .sections
            .iter()
            .position(|s| {
                matches!(
                    s.kind,
                    OverviewSectionKind::Workspace {
                        is_active: true,
                        ..
                    }
                )
            })
            .unwrap_or(0);

        match direction {
            OverviewDirection::Down | OverviewDirection::Right => {
                let target_card = state
                    .overview
                    .cards
                    .iter()
                    .find(|c| c.section_idx > origin_sec)
                    .or_else(|| state.overview.cards.first());
                if let Some(card) = target_card {
                    let item = card.item.clone();
                    select_overview_item(state, item, true);
                    return true;
                }
            }
            OverviewDirection::Up | OverviewDirection::Left => {
                let prev_sec = state
                    .overview
                    .cards
                    .iter()
                    .rev()
                    .find(|c| c.section_idx < origin_sec)
                    .map(|c| c.section_idx);
                let target_card = if let Some(sec) = prev_sec {
                    let last_row = state
                        .overview
                        .cards
                        .iter()
                        .filter(|c| c.section_idx == sec)
                        .map(|c| c.row_in_section)
                        .max()
                        .unwrap_or(0);
                    let last_row_cards: Vec<&OverviewCardGeometry> = state
                        .overview
                        .cards
                        .iter()
                        .filter(|c| c.section_idx == sec && c.row_in_section == last_row)
                        .collect();
                    let col = if direction == OverviewDirection::Left {
                        last_row_cards.len().saturating_sub(1)
                    } else {
                        state
                            .overview
                            .preferred_col
                            .unwrap_or(0)
                            .min(last_row_cards.len().saturating_sub(1))
                    };
                    last_row_cards.get(col).copied()
                } else {
                    state.overview.cards.last()
                };
                if let Some(card) = target_card {
                    let item = card.item.clone();
                    select_overview_item(state, item, direction == OverviewDirection::Left);
                    return true;
                }
            }
        }
        return false;
    };

    if state.overview.is_filtered() {
        let next_idx = match direction {
            OverviewDirection::Left | OverviewDirection::Up => cur_idx.saturating_sub(1),
            OverviewDirection::Right | OverviewDirection::Down => {
                (cur_idx + 1).min(state.overview.cards.len() - 1)
            }
        };
        let next_item = state.overview.cards[next_idx].item.clone();
        select_overview_item(state, next_item, true);
        return true;
    }

    match direction {
        OverviewDirection::Left => {
            let next_idx = cur_idx.saturating_sub(1);
            let next_item = state.overview.cards[next_idx].item.clone();
            select_overview_item(state, next_item, true);
            true
        }
        OverviewDirection::Right => {
            let next_idx = (cur_idx + 1).min(state.overview.cards.len() - 1);
            let next_item = state.overview.cards[next_idx].item.clone();
            select_overview_item(state, next_item, true);
            true
        }
        OverviewDirection::Up | OverviewDirection::Down => {
            // Group cards into contiguous visual rows `(section_idx, row_in_section)`.
            let mut rows: Vec<(usize, usize)> = Vec::new();
            let mut cur_row_pos = 0usize;
            let mut idx = 0usize;
            while idx < state.overview.cards.len() {
                let sec = state.overview.cards[idx].section_idx;
                let row = state.overview.cards[idx].row_in_section;
                let start = idx;
                while idx < state.overview.cards.len()
                    && state.overview.cards[idx].section_idx == sec
                    && state.overview.cards[idx].row_in_section == row
                {
                    if idx == cur_idx {
                        cur_row_pos = rows.len();
                    }
                    idx += 1;
                }
                rows.push((start, idx - start));
            }

            let pref_col = state
                .overview
                .preferred_col
                .unwrap_or(state.overview.cards[cur_idx].col_in_row);
            state.overview.preferred_col = Some(pref_col);

            let target_row_pos = match direction {
                OverviewDirection::Up => cur_row_pos.saturating_sub(1),
                OverviewDirection::Down => (cur_row_pos + 1).min(rows.len() - 1),
                OverviewDirection::Left | OverviewDirection::Right => cur_row_pos,
            };
            let (row_start, row_len) = rows[target_row_pos];
            let target_col = pref_col.min(row_len.saturating_sub(1));
            let next_item = state.overview.cards[row_start + target_col].item.clone();
            select_overview_item(state, next_item, false);
            true
        }
    }
}

fn jump_overview_section(state: &mut CompositorState, delta: i32) -> bool {
    if delta == 0 || state.overview.is_filtered() || state.overview.cards.is_empty() {
        return false;
    }

    let mut populated_sections: Vec<usize> = Vec::new();
    for card in &state.overview.cards {
        if populated_sections.last().copied() != Some(card.section_idx) {
            populated_sections.push(card.section_idx);
        }
    }
    if populated_sections.is_empty() {
        return false;
    }

    let cur_card = state
        .overview
        .selected_item
        .as_ref()
        .and_then(|sel| state.overview.cards.iter().find(|c| &c.item == sel));

    let (target_sec, pref_col) = if let Some(card) = cur_card {
        let pref = state.overview.preferred_col.unwrap_or(card.col_in_row);
        let cur_pos = populated_sections
            .iter()
            .position(|&s| s == card.section_idx)
            .unwrap_or(0);
        let next_pos = (cur_pos as i64 + i64::from(delta))
            .clamp(0, (populated_sections.len() - 1) as i64) as usize;
        if next_pos == cur_pos {
            return false;
        }
        (populated_sections[next_pos], pref)
    } else {
        let origin_sec = state
            .overview
            .sections
            .iter()
            .position(|s| {
                matches!(
                    s.kind,
                    OverviewSectionKind::Workspace {
                        is_active: true,
                        ..
                    }
                )
            })
            .unwrap_or(0);
        let sec = if delta < 0 {
            populated_sections
                .iter()
                .rev()
                .copied()
                .find(|&s| s < origin_sec)
                .unwrap_or(populated_sections[0])
        } else {
            populated_sections
                .iter()
                .copied()
                .find(|&s| s > origin_sec)
                .unwrap_or(*populated_sections.last().unwrap_or(&0))
        };
        (sec, state.overview.preferred_col.unwrap_or(0))
    };

    state.overview.preferred_col = Some(pref_col);

    // Pick `min(pref_col, row0_len - 1)` in row 0 of `target_sec`.
    let row0_cards: Vec<&OverviewCardGeometry> = state
        .overview
        .cards
        .iter()
        .filter(|c| c.section_idx == target_sec && c.row_in_section == 0)
        .collect();
    if let Some(target_card) = row0_cards.get(pref_col.min(row0_cards.len().saturating_sub(1))) {
        let next_item = target_card.item.clone();
        select_overview_item(state, next_item, false);
        return true;
    }
    false
}

fn collect_global_overview_sections(
    state: &CompositorState,
    layout: &mut Option<&mut dyn LayoutEngine>,
) -> Vec<GlobalOverviewSectionInput> {
    let mut workspaces = BTreeSet::new();
    for win in state.windows.values().filter(|w| !w.stashed) {
        workspaces.insert(win.workspace);
    }
    workspaces.insert(state.overview.origin_workspace);

    let fallback_w = (state.output_size.width.max(1) as f32 * 0.5).max(1.0);
    let fallback_h = (state.output_size.height - state.top_inset.max(0)).max(1) as f32;

    let build_win = |id: WindowId| -> Option<GlobalOverviewWindow> {
        let win = state.windows.get(&id)?;
        let width = if win.desired_pose.rect.width >= 1.0 {
            win.desired_pose.rect.width
        } else if win.configured_size.width > 0 {
            win.configured_size.width as f32
        } else {
            fallback_w
        };
        let height = if win.desired_pose.rect.height >= 1.0 {
            win.desired_pose.rect.height
        } else if win.configured_size.height > 0 {
            win.configured_size.height as f32
        } else {
            fallback_h
        };
        let out_id = state.workspace_output(win.workspace);
        let output_name = state.outputs.get(&out_id).map(|o| o.name.clone());
        Some(GlobalOverviewWindow {
            id,
            workspace: win.workspace,
            output_name,
            width,
            height,
            title: win.title.clone(),
            app_id: win.app_id.clone(),
            stashed: win.stashed,
            suspend_state: win.stash_suspend_state,
        })
    };

    let mut sections = Vec::with_capacity(workspaces.len() + 1);
    for ws in workspaces {
        let fallback = state.workspace_window_order(ws);
        let mut ws_ids = Vec::with_capacity(fallback.len());
        if let Some(engine) = layout.as_deref_mut() {
            let input = state.layout_input_for_workspace(ws);
            if let Some(plugin_order) = engine.overview_order(ws, &input) {
                for id in plugin_order {
                    if state
                        .windows
                        .get(&id)
                        .is_some_and(|w| !w.stashed && w.workspace == ws)
                        && !ws_ids.contains(&id)
                    {
                        ws_ids.push(id);
                    }
                }
            }
        }
        for id in fallback {
            if !ws_ids.contains(&id) {
                ws_ids.push(id);
            }
        }

        let out_id = state.workspace_output(ws);
        let output_name = state.outputs.get(&out_id).map(|o| o.name.clone());
        let windows = ws_ids.into_iter().filter_map(build_win).collect();
        sections.push(GlobalOverviewSectionInput {
            kind: OverviewSectionKind::Workspace {
                workspace: ws,
                output_name,
                is_active: ws == state.overview.origin_workspace,
            },
            windows,
        });
    }

    let stashed_ids = state.stashed_window_order();
    if !stashed_ids.is_empty() {
        let windows = stashed_ids.into_iter().filter_map(build_win).collect();
        sections.push(GlobalOverviewSectionInput {
            kind: OverviewSectionKind::Stash,
            windows,
        });
    }

    sections
}

fn refresh_overview_items(state: &mut CompositorState, layout: &mut Option<&mut dyn LayoutEngine>) {
    let sections = collect_global_overview_sections(state, layout);
    let mut all_items = Vec::new();
    for sec in &sections {
        for win in &sec.windows {
            if !all_items.contains(&win.id) {
                all_items.push(win.id);
            }
        }
    }
    state.overview.all_items = all_items;
    apply_overview_filter_for_sections(state, &sections, false);
}

fn apply_overview_filter(
    state: &mut CompositorState,
    layout: &mut Option<&mut dyn LayoutEngine>,
    reset_selection_to_top: bool,
) {
    let sections = collect_global_overview_sections(state, layout);
    apply_overview_filter_for_sections(state, &sections, reset_selection_to_top);
}

fn apply_overview_filter_for_sections(
    state: &mut CompositorState,
    sections: &[GlobalOverviewSectionInput],
    reset_selection_to_top: bool,
) {
    let ranked = rank_global_overview_items(
        sections,
        &state.app_catalog,
        &state.overview.filter_query,
        state.overview.max_ghost_cards,
    );

    let next_selected = if ranked.is_empty() {
        None
    } else if reset_selection_to_top {
        if state.overview.is_filtered() {
            // Whenever filter_query mutates to non-empty, auto-select index 0 (top match / ghost 0).
            state.overview.preferred_col = Some(0);
            ranked.first().cloned()
        } else {
            // Clearing filter restores the full grid centered on `origin_workspace`.
            // When `origin_workspace` is empty, restore `selected_item = None` so the empty
            // active workspace returns cleanly to vertical center instead of jumping to WS 1.
            state.overview.preferred_col = None;
            state
                .overview
                .origin_window
                .map(OverviewItemId::Window)
                .filter(|item| {
                    ranked.contains(item)
                        && item.window_id().is_some_and(|id| {
                            state.windows.get(&id).is_some_and(|w| {
                                !w.stashed && w.workspace == state.overview.origin_workspace
                            })
                        })
                })
                .or_else(|| {
                    state
                        .workspace_window_order(state.overview.origin_workspace)
                        .first()
                        .copied()
                        .map(OverviewItemId::Window)
                        .filter(|item| ranked.contains(item))
                })
        }
    } else {
        state
            .overview
            .selected_item
            .as_ref()
            .filter(|item| ranked.contains(item))
            .cloned()
            .or_else(|| ranked.first().cloned())
    };

    let next_hovered = state
        .overview
        .hovered_item
        .as_ref()
        .filter(|item| ranked.contains(item))
        .cloned();

    state.overview.filtered_items = ranked;
    state.overview.selected_item = next_selected;
    state.overview.hovered_item = next_hovered;
    state.overview.sync_window_mirrors();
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

fn apply_layout(state: &mut CompositorState, layout: &mut Option<&mut dyn LayoutEngine>) {
    if state.overview.active {
        let sections = collect_global_overview_sections(state, layout);
        let mut all_items = Vec::new();
        let mut sizes = BTreeMap::new();
        for sec in &sections {
            for win in &sec.windows {
                if !all_items.contains(&win.id) {
                    all_items.push(win.id);
                }
                sizes.insert(win.id, (win.width, win.height));
            }
        }
        state.overview.all_items = all_items;

        let output_count = state
            .outputs
            .values()
            .filter(|out| out.is_independent())
            .count()
            .max(1);
        let ov = compute_global_overview_layout(&GlobalOverviewLayoutInput {
            sections,
            app_catalog: &state.app_catalog,
            filter_query: &state.overview.filter_query,
            selected: state.overview.selected_item.as_ref(),
            hovered: state.overview.hovered_item.as_ref(),
            output_size: state.output_size,
            top_inset: state.top_inset,
            output_count,
            origin_workspace: state.overview.origin_workspace,
            camera_x: state.overview.camera_x,
            camera_y: state.overview.camera_y,
            manual_pan: state.overview.manual_pan,
            manual_scroll: state.overview.manual_scroll,
            cell_size: state.overview.cell_size,
            card_gap: state.overview.card_gap,
            label_height: state.overview.label_height,
            label_gap: state.overview.label_gap,
            max_ghost_cards: state.overview.max_ghost_cards,
        });

        let (ov_origin_x, ov_origin_y) = state
            .focused_output_state()
            .map_or((0.0, 0.0), |out| (out.logical_rect.x, out.logical_rect.y));
        state.overview.camera_x = ov.camera_x;
        state.overview.camera_y = ov.camera_y;
        state.overview.filtered_items = ov.filtered_items;
        state.overview.sync_window_mirrors();
        state.overview.sections = ov
            .sections
            .into_iter()
            .map(|mut sec| {
                sec.rect.x += ov_origin_x;
                sec.rect.y += ov_origin_y;
                sec
            })
            .collect();
        state.overview.cards = ov
            .cards
            .into_iter()
            .map(|mut card| {
                card.cell_rect.x += ov_origin_x;
                card.cell_rect.y += ov_origin_y;
                card.visual_rect.x += ov_origin_x;
                card.visual_rect.y += ov_origin_y;
                card.label_rect.x += ov_origin_x;
                card.label_rect.y += ov_origin_y;
                card
            })
            .collect();
        for (id, mut pose) in ov.poses {
            pose.rect.x += ov_origin_x;
            pose.rect.y += ov_origin_y;
            if let Some(win) = state.windows.get_mut(&id) {
                state
                    .overview_saved_poses
                    .entry(id)
                    .or_insert_with(|| win.desired_pose.clone());
                state
                    .overview_saved_decorations
                    .entry(id)
                    .or_insert(win.desired_pose.decorations);
                win.desired_pose = pose;
            }
        }

        // Apply dismissed fade-out poses for filtered-out windows (`all_items \ items`),
        // preserving exact `(x, y, width, height)` so zero client reflow ever occurs.
        for &id in &state.overview.all_items {
            if state.overview.items.contains(&id) {
                continue;
            }
            if let Some(win) = state.windows.get_mut(&id) {
                state
                    .overview_saved_poses
                    .entry(id)
                    .or_insert_with(|| win.desired_pose.clone());
                let (orig_w, orig_h) = sizes.get(&id).copied().unwrap_or((
                    win.desired_pose.rect.width.max(1.0),
                    win.desired_pose.rect.height.max(1.0),
                ));
                let already_dismissed =
                    win.desired_pose.opacity == 0.0 && win.desired_pose.z_index == -10;
                let dismissed_scale = if already_dismissed {
                    win.desired_pose.scale.clamp(0.08, 1.0)
                } else {
                    (win.desired_pose.scale * 0.88).max(0.08)
                };
                win.desired_pose.rect.width = orig_w.max(1.0);
                win.desired_pose.rect.height = orig_h.max(1.0);
                win.desired_pose.opacity = 0.0;
                win.desired_pose.scale = dismissed_scale;
                win.desired_pose.z_index = -10;
                win.desired_pose.hidden = false;
                win.desired_pose.hover_focusable = false;
                win.desired_pose.tab_strip = None;
            }
        }
        return;
    }

    let targets: Vec<(u32, Rect, OutputInsets)> = if state.outputs.is_empty() {
        vec![(
            state.active_workspace,
            Rect::new(
                0.0,
                0.0,
                state.output_size.width.max(1) as f32,
                state.output_size.height.max(1) as f32,
            ),
            OutputInsets::new(state.top_inset, 0, 0, 0),
        )]
    } else {
        state
            .outputs
            .values()
            .filter(|out| out.is_independent())
            .map(|out| (out.active_workspace, out.logical_rect, out.insets.clamped()))
            .collect()
    };

    for (ws, out_rect, insets) in targets {
        if state.overview.active && ws == state.overview.workspace {
            continue;
        }
        let input = state.layout_input_for_workspace(ws);
        let computed_poses = if let Some(engine) = layout.as_deref_mut() {
            match engine.compute(&input) {
                Ok(poses) => poses,
                Err(_) => MasterFallbackLayout.compute(&input).unwrap_or_default(),
            }
        } else {
            MasterFallbackLayout.compute(&input).unwrap_or_default()
        };

        let out_w = (out_rect.width.round() as i32).max(1);
        let out_h = (out_rect.height.round() as i32).max(1);
        let usable_rect = Rect::new(
            out_rect.x + insets.left as f32,
            out_rect.y + insets.top as f32,
            (out_w - insets.left - insets.right).max(1) as f32,
            (out_h - insets.top - insets.bottom).max(1) as f32,
        );

        let offset_x = out_rect.x + insets.left as f32;
        let offset_y = out_rect.y;
        let is_floating_ws = state.is_workspace_floating_layout(ws);
        let mut max_tiled_z = MAXIMIZED_TILED_Z;
        let mut handled_floating = BTreeSet::new();
        for (id, mut pose) in computed_poses {
            pose.rect.x += offset_x;
            pose.rect.y += offset_y;
            if let Some(win) = state.windows.get_mut(&id)
                && !win.stashed
                && win.workspace == ws
            {
                if win.floating {
                    if win.maximized && !win.fullscreen {
                        pose.rect = usable_rect;
                        pose.hidden = false;
                        pose.scale = 1.0;
                        pose.opacity = 1.0;
                        pose.rotation = 0.0;
                        win.floating_rect = Some(usable_rect);
                    } else if let Some(saved) = win.floating_rect
                        && (pose.rect.width <= 1.0 || pose.rect.height <= 1.0)
                    {
                        pose.rect = saved;
                    }
                    win.desired_pose = pose;
                    handled_floating.insert(id);
                } else if is_floating_ws {
                    // Preserve user-dragged/resized floating bounds while honoring floating z-order.
                    if win.maximized && !win.fullscreen {
                        pose.rect = usable_rect;
                        pose.hidden = false;
                        pose.scale = 1.0;
                        pose.opacity = 1.0;
                        pose.rotation = 0.0;
                        pose.hover_focusable = true;
                        win.floating_rect = Some(usable_rect);
                    } else if let Some(saved) = win.floating_rect {
                        pose.rect = saved;
                    }
                    win.desired_pose = pose;
                } else {
                    win.tiled_rect = pose.rect;
                    if win.maximized && !win.fullscreen {
                        let z = if state.focused == Some(id) {
                            FLOATING_BASE_Z - 1
                        } else {
                            let cur = max_tiled_z.min(FLOATING_BASE_Z - 2);
                            max_tiled_z = (max_tiled_z + 1).min(FLOATING_BASE_Z - 2);
                            cur
                        };
                        win.desired_pose = WindowPose {
                            rect: usable_rect,
                            z_index: z,
                            decorations: DecorationStyle::TilingBorder,
                            ..WindowPose::default()
                        };
                    } else {
                        win.desired_pose = pose;
                    }
                }
            }
        }

        // Fallback for custom/third-party layout plugins that omit poses for pinned floating windows.
        let mut floating_z = if is_floating_ws { 1 } else { FLOATING_BASE_Z };
        for &id in &state.order {
            if !handled_floating.contains(&id)
                && let Some(win) = state.windows.get_mut(&id)
                && !win.stashed
                && win.workspace == ws
                && win.floating
                && !win.fullscreen
            {
                let rect = if win.maximized {
                    win.floating_rect = Some(usable_rect);
                    usable_rect
                } else {
                    win.floating_rect.unwrap_or(win.desired_pose.rect)
                };
                let z = if state.focused == Some(id) {
                    floating_z + 50
                } else {
                    floating_z
                };
                win.desired_pose = WindowPose {
                    rect,
                    z_index: z,
                    decorations: DecorationStyle::FloatingTitlebar,
                    hover_focusable: !is_floating_ws,
                    ..WindowPose::default()
                };
                floating_z += 1;
            }
        }

        // Fullscreen windows cover the entire output (including the top status bar).
        let fs_rect = Rect::new(
            out_rect.x,
            out_rect.y,
            out_rect.width.max(1.0),
            out_rect.height.max(1.0),
        );
        for &id in &state.order {
            if let Some(win) = state.windows.get_mut(&id)
                && !win.stashed
                && win.workspace == ws
                && win.fullscreen
            {
                win.desired_pose = WindowPose {
                    rect: fs_rect,
                    z_index: FULLSCREEN_Z,
                    decorations: DecorationStyle::None,
                    ..WindowPose::default()
                };
            }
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

fn toggle_window_floating(state: &mut CompositorState, id: WindowId) -> Option<(u32, bool)> {
    let win = state.windows.get_mut(&id)?;
    if win.stashed {
        return None;
    }
    win.floating = !win.floating;
    if win.floating {
        if win.maximized {
            let base = if win.tiled_rect.width >= 1.0 && win.tiled_rect.height >= 1.0 {
                win.tiled_rect
            } else {
                win.desired_pose.rect
            };
            let w = (base.width * 0.75).max(MIN_WINDOW_WIDTH);
            let h = (base.height * 0.75).max(MIN_WINDOW_HEIGHT);
            let x = base.x + (base.width - w) * 0.5;
            let y = base.y + (base.height - h) * 0.5;
            win.pre_maximize_floating_rect = Some(Rect::new(x, y, w, h));
            win.floating_rect = Some(win.desired_pose.rect);
        } else {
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
    } else {
        if let Some(prev) = win.pre_maximize_floating_rect.take() {
            win.floating_rect = Some(prev);
        }
        win.maximized = false;
    }
    Some((win.workspace, win.floating))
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
    let ws = state.windows.get(&window)?.workspace;
    let tiled: Vec<LayoutWindow> = state
        .layout_input_for_workspace(ws)
        .windows
        .into_iter()
        .filter(|w| !w.floating)
        .collect();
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
            maximized: false,
            suspended: false,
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
            maximized: false,
            suspended: false,
        }));
        assert!(effects.contains(&Effect::ConfigureWindow {
            id: w2,
            size: Size::new(435, 576),
            activated: true,
            tiled: true,
            fullscreen: false,
            maximized: false,
            suspended: false,
        }));

        let close_effects = reduce(&mut state, Action::WindowRemoved { id: w2 });
        assert_eq!(state.focused_window(), Some(w1));
        assert!(close_effects.contains(&Effect::ConfigureWindow {
            id: w1,
            size: Size::new(976, 576),
            activated: true,
            tiled: true,
            fullscreen: false,
            maximized: false,
            suspended: false,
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
            maximized: false,
            suspended: false,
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
    fn switch_workspace_does_not_cycle_layout_and_cycle_action_is_per_workspace() {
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

        // Repeated Mod+1 (`SwitchWorkspace(1)`) must NOT cycle workspace 1's layout.
        let _ = reduce(&mut state, Action::SwitchWorkspace(1));
        assert_eq!(state.active_layout_id(), "kylver.master");

        // Explicit `CycleWorkspaceLayout` (bar icon click) cycles workspace 1 independently.
        let _ = reduce(&mut state, Action::CycleWorkspaceLayout);
        assert_eq!(state.active_layout_id(), "kylver.dwindle");

        // Switching to workspace 2 starts on default master without altering workspace 1.
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        assert_eq!(state.active_workspace(), 2);
        assert_eq!(state.active_layout_id(), "kylver.master");
        assert_eq!(state.workspace_layout_id(1), "kylver.dwindle");

        // Returning to workspace 1 restores dwindle; repeating SwitchWorkspace(1) leaves it unchanged.
        let _ = reduce(&mut state, Action::SwitchWorkspace(1));
        assert_eq!(state.active_layout_id(), "kylver.dwindle");
        let _ = reduce(&mut state, Action::SwitchWorkspace(1));
        assert_eq!(state.active_layout_id(), "kylver.dwindle");

        // Explicit `CycleWorkspaceLayout` advances dwindle -> scroll -> master.
        let _ = reduce(&mut state, Action::CycleWorkspaceLayout);
        assert_eq!(state.active_layout_id(), "kylver.scroll");
        let _ = reduce(&mut state, Action::CycleWorkspaceLayout);
        assert_eq!(state.active_layout_id(), "kylver.master");

        // `SetWorkspaceLayouts` restores persisted assignments and ignores unknown/ws-0 entries.
        let mut restored = BTreeMap::new();
        restored.insert(0, "kylver.scroll".to_owned());
        restored.insert(1, "kylver.scroll".to_owned());
        restored.insert(3, "kylver.dwindle".to_owned());
        restored.insert(4, "kylver.unknown".to_owned());
        let _ = reduce(&mut state, Action::SetWorkspaceLayouts(restored));
        assert_eq!(state.workspace_layout_id(1), "kylver.scroll");
        assert_eq!(state.workspace_layout_id(2), "kylver.master");
        assert_eq!(state.workspace_layout_id(3), "kylver.dwindle");
        assert_eq!(state.workspace_layout_id(4), "kylver.master");
        assert!(!state.workspace_layouts().contains_key(&0));
        assert!(!state.workspace_layouts().contains_key(&4));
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

    #[test]
    fn hidden_window_pose_blocks_hit_testing() {
        let mut pose = WindowPose {
            rect: Rect::new(0.0, 0.0, 400.0, 300.0),
            hidden: false,
            hover_focusable: false,
            ..WindowPose::default()
        };
        assert_eq!(pose.hit_test_local(100.0, 100.0), Some((100.0, 100.0)));
        assert!(!pose.hover_focusable);

        pose.hidden = true;
        assert_eq!(pose.hit_test_local(100.0, 100.0), None);
    }

    #[test]
    fn overview_preserves_window_sizes_with_zero_reflow_and_aligned_labels() {
        let mut state = CompositorState::new(Size::new(1920, 1080));
        let _ = reduce(&mut state, Action::SetTopInset(36));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let w3 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w3 });

        let before_sizes: BTreeMap<WindowId, (f32, f32)> = [w1, w2, w3]
            .into_iter()
            .map(|id| {
                let r = state.window(id).expect("win").desired_pose.rect;
                (id, (r.width, r.height))
            })
            .collect();

        // Enter overview: zero ConfigureWindow effects and exact rect widths/heights preserved.
        let open_fx = reduce(&mut state, Action::OpenOverview);
        assert!(state.is_overview_active());
        assert!(
            !open_fx
                .iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { .. })),
            "entering overview must emit zero ConfigureWindow events"
        );
        assert_eq!(state.overview().selected, Some(w3));
        assert_eq!(state.overview().cards.len(), 3);

        for (&id, &(w, h)) in &before_sizes {
            let pose = &state.window(id).expect("win").desired_pose;
            assert_eq!(pose.rect.width, w);
            assert_eq!(pose.rect.height, h);
            assert!(!pose.hidden);
            assert!(pose.scale < 1.0);
        }

        // All cards on the same row share uniform square `cell_rect` height/top and identical `label_rect.y`.
        let cards = &state.overview().cards;
        let cell_side = cards[0].cell_rect.width;
        let label_y = cards[0].label_rect.y;
        for card in cards {
            assert!((card.cell_rect.width - cell_side).abs() < 1e-3);
            assert!((card.cell_rect.height - cell_side).abs() < 1e-3);
            assert!((card.label_rect.y - label_y).abs() < 1e-3);
        }

        // Selected card has elevated z-index, full opacity, and scale lift relative to unselected
        // of matching dimensions.
        let sel_pose = &state.window(w3).expect("w3").desired_pose;
        let unsel_pose = &state.window(w2).expect("w2").desired_pose;
        assert_eq!(sel_pose.z_index, 50);
        assert_eq!(sel_pose.opacity, 1.0);
        assert!((unsel_pose.opacity - 0.92).abs() < 1e-4);
        assert!((sel_pose.scale / unsel_pose.scale - 1.04).abs() < 1e-3);

        // Hit-testing hits both card square/visual rect and label pill rect (at scrolled screen coords).
        let c1 = &cards[0];
        let sx = state.overview().camera_x;
        let sy = state.overview().camera_y;
        assert_eq!(
            state
                .overview()
                .hit_test_card_or_label(c1.visual_rect.x + 5.0 - sx, c1.visual_rect.y + 5.0 - sy),
            c1.window_id()
        );
        assert_eq!(
            state
                .overview()
                .hit_test_card_or_label(c1.label_rect.x + 5.0 - sx, c1.label_rect.y + 5.0 - sy),
            c1.window_id()
        );

        // Wrap selection forward (+1 wraps from w3 -> w1), hover, pan: still zero ConfigureWindow.
        let nav_fx = reduce(&mut state, Action::OverviewSelectDelta(1));
        assert_eq!(state.overview().selected, Some(w1));
        assert!(
            !nav_fx
                .iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
        );
        let hover_fx = reduce(&mut state, Action::OverviewHoverWindow(Some(w2)));
        assert_eq!(state.overview().hovered, Some(w2));
        assert!(
            !hover_fx
                .iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
        );
        // Unfiltered mode ignores horizontal pan (`OverviewPanCamera`) without dirtying
        // `manual_pan`, while `OverviewScrollY` sets `manual_scroll` with zero ConfigureWindow.
        let pan_unfiltered_fx = reduce(&mut state, Action::OverviewPanCamera(120.0));
        assert!(!state.overview().manual_pan);
        assert!(pan_unfiltered_fx.is_empty());
        let scroll_fx = reduce(&mut state, Action::OverviewScrollY(80.0));
        assert!(state.overview().manual_scroll);
        assert!(
            !scroll_fx
                .iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
        );

        // Wrap backward (-1 from w1 -> w3) then confirm via ToggleOverview.
        let _ = reduce(&mut state, Action::OverviewSelectDelta(-1));
        assert_eq!(state.overview().selected, Some(w3));
        let close_fx = reduce(&mut state, Action::ToggleOverview);
        assert!(!state.is_overview_active());
        assert_eq!(state.focused_window(), Some(w3));
        assert_eq!(state.window(w3).expect("w3").desired_pose.scale, 1.0);
        // Same window confirmed -> zero ConfigureWindow events on exit too!
        assert!(
            !close_fx
                .iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
        );
    }

    #[test]
    fn overview_cancel_restores_origin_and_window_removal_auto_exits_when_empty() {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        let _ = reduce(&mut state, Action::SwitchWorkspace(1));
        assert_eq!(state.active_workspace(), 1);
        assert_eq!(state.focused_window(), Some(w1));

        // Open overview on ws 1, preview ws 2, then cancel -> restores ws 1 & w1.
        let _ = reduce(&mut state, Action::OpenOverview);
        let _ = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
        assert_eq!(state.overview().workspace, 2);
        assert_eq!(state.overview().selected, Some(w2));

        let _ = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Cancel,
            },
        );
        assert!(!state.is_overview_active());
        assert_eq!(state.active_workspace(), 1);
        assert_eq!(state.focused_window(), Some(w1));

        // Re-open on ws 1 and remove both windows -> overview stays open cleanly with 0 items.
        let _ = reduce(&mut state, Action::OpenOverview);
        assert!(state.is_overview_active());
        assert_eq!(state.overview().items, vec![w1, w2]);
        let _ = reduce(&mut state, Action::WindowRemoved { id: w1 });
        assert!(state.is_overview_active());
        assert_eq!(state.overview().items, vec![w2]);
        assert_eq!(state.overview().selected, Some(w2));
        let _ = reduce(&mut state, Action::WindowRemoved { id: w2 });
        assert!(state.is_overview_active());
        assert!(state.overview().items.is_empty());
        assert_eq!(state.overview().selected, None);
    }

    #[derive(Default)]
    struct MockStatefulLayout {
        events: Vec<(u32, LayoutEvent)>,
        commands: Vec<(u32, String, BTreeMap<String, LayoutValue>)>,
        next_effects: Option<LayoutEffects>,
        custom_overview_order: Option<Vec<WindowId>>,
    }

    impl LayoutEngine for MockStatefulLayout {
        fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
            MasterFallbackLayout.compute(input)
        }

        fn on_event(
            &mut self,
            workspace: u32,
            event: &LayoutEvent,
            _input: &LayoutInput,
        ) -> Result<LayoutEffects, String> {
            self.events.push((workspace, event.clone()));
            Ok(self.next_effects.take().unwrap_or_default())
        }

        fn on_command(
            &mut self,
            workspace: u32,
            command: &str,
            args: &BTreeMap<String, LayoutValue>,
            _input: &LayoutInput,
        ) -> Result<LayoutEffects, String> {
            self.commands
                .push((workspace, command.to_owned(), args.clone()));
            Ok(self.next_effects.take().unwrap_or_default())
        }

        fn overview_order(
            &mut self,
            _workspace: u32,
            _input: &LayoutInput,
        ) -> Option<Vec<WindowId>> {
            self.custom_overview_order.clone()
        }
    }

    #[test]
    fn stateful_layout_receives_events_commands_and_applies_layout_effects() {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let mut engine = MockStatefulLayout::default();
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();

        let _ = reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w1 },
            Some(&mut engine),
        );
        let _ = reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w2 },
            Some(&mut engine),
        );
        let _ = reduce_with_layout(
            &mut state,
            Action::WindowMetadataChanged {
                id: w1,
                app_id: "foot".to_owned(),
                title: "zsh".to_owned(),
            },
            Some(&mut engine),
        );
        assert_eq!(state.layout_input().windows[0].app_id, "foot");
        assert_eq!(state.layout_input().windows[0].title, "zsh");

        // LayoutCommand returns effects: focus w1, snap_springs, drop_preview, close w2.
        engine.next_effects = Some(LayoutEffects {
            handled: true,
            focus: Some(w1),
            close: vec![w2],
            snap_springs: true,
            drop_preview: Some(Rect::new(10.0, 20.0, 300.0, 400.0)),
            ..LayoutEffects::default()
        });
        let mut args = BTreeMap::new();
        args.insert("spec".to_owned(), LayoutValue::String("+10%".to_owned()));
        let fx = reduce_with_layout(
            &mut state,
            Action::LayoutCommand {
                command: "set_column_width".to_owned(),
                args: args.clone(),
            },
            Some(&mut engine),
        );
        assert_eq!(engine.commands.len(), 1);
        assert_eq!(engine.commands[0].1, "set_column_width");
        assert_eq!(engine.commands[0].2, args);
        assert_eq!(state.focused_window(), Some(w1));
        assert!(state.snap_tiled_springs());
        assert_eq!(
            state.drop_preview(),
            Some(Rect::new(10.0, 20.0, 300.0, 400.0))
        );
        assert!(fx.contains(&Effect::CloseWindow { id: w2 }));

        // Custom overview_order is honored and confirming overview fires WindowFocused.
        engine.custom_overview_order = Some(vec![w2, w1]);
        let _ = reduce_with_layout(&mut state, Action::OpenOverview, Some(&mut engine));
        assert_eq!(state.overview().items, vec![w2, w1]);
        engine.events.clear();
        let _ = reduce_with_layout(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Confirm,
            },
            Some(&mut engine),
        );
        assert!(engine.events.iter().any(|(_, ev)| matches!(
            ev,
            LayoutEvent::WindowFocused { id: Some(id), .. } if *id == w1
        )));

        // Workspace switch via LayoutEffects + FocusWorkspacePrevious.
        engine.next_effects = Some(LayoutEffects {
            handled: true,
            switch_workspace: Some(WorkspaceTarget::Down),
            ..LayoutEffects::default()
        });
        let _ = reduce_with_layout(
            &mut state,
            Action::FocusDirection(Direction::Down),
            Some(&mut engine),
        );
        assert_eq!(state.active_workspace(), 2);
        assert_eq!(state.prev_workspace(), 1);

        let _ = reduce_with_layout(
            &mut state,
            Action::FocusWorkspacePrevious,
            Some(&mut engine),
        );
        assert_eq!(state.active_workspace(), 1);

        // Toggle floating/tiling focus switch.
        let _ = reduce_with_layout(
            &mut state,
            Action::ToggleFloating { id: w2 },
            Some(&mut engine),
        );
        let _ = reduce_with_layout(
            &mut state,
            Action::FocusWindow { id: w1 },
            Some(&mut engine),
        );
        let _ = reduce_with_layout(
            &mut state,
            Action::SwitchFocusBetweenFloatingAndTiling,
            Some(&mut engine),
        );
        assert_eq!(state.focused_window(), Some(w2));
        let _ = reduce_with_layout(
            &mut state,
            Action::SwitchFocusBetweenFloatingAndTiling,
            Some(&mut engine),
        );
        assert_eq!(state.focused_window(), Some(w1));
    }

    #[test]
    fn plugin_resize_drag_end_passes_final_pointer_coordinates() {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let mut engine = MockStatefulLayout::default();
        let w1 = state.allocate_window_id();
        let _ = reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w1 },
            Some(&mut engine),
        );

        engine.next_effects = Some(LayoutEffects {
            handled: true,
            snap_springs: true,
            ..LayoutEffects::default()
        });
        let _ = reduce_with_layout(
            &mut state,
            Action::BeginResize {
                window: w1,
                pointer: (400.0, 300.0),
                edges: Some(ResizeEdges::RIGHT),
            },
            Some(&mut engine),
        );
        engine.next_effects = Some(LayoutEffects {
            handled: true,
            snap_springs: true,
            ..LayoutEffects::default()
        });
        let _ = reduce_with_layout(
            &mut state,
            Action::UpdateGrab {
                pointer: (640.0, 320.0),
            },
            Some(&mut engine),
        );
        engine.events.clear();
        let _ = reduce_with_layout(&mut state, Action::EndGrab, Some(&mut engine));

        assert!(engine.events.iter().any(|(_, ev)| matches!(
            ev,
            LayoutEvent::DragEnd {
                kind: DragKind::Resize,
                window,
                pointer,
                cancelled: false,
            } if *window == w1 && *pointer == (640.0, 320.0)
        )));
    }

    #[test]
    fn layout_effects_applies_focus_after_workspace_switch_and_guards_active_workspace() {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let mut engine = MockStatefulLayout::default();
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let w3 = state.allocate_window_id();

        let _ = reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w1 },
            Some(&mut engine),
        );
        let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut engine));
        let _ = reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w2 },
            Some(&mut engine),
        );
        let _ = reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w3 },
            Some(&mut engine),
        );
        let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(1), Some(&mut engine));
        assert_eq!(state.active_workspace(), 1);
        assert_eq!(state.focused_window(), Some(w1));

        // Return both switch_workspace(2) AND focus(w2): switch_workspace runs first (picking w3),
        // then fx.focus selects w2 cleanly without being clobbered.
        engine.next_effects = Some(LayoutEffects {
            handled: true,
            focus: Some(w2),
            switch_workspace: Some(WorkspaceTarget::Id(2)),
            ..LayoutEffects::default()
        });
        let _ = reduce_with_layout(
            &mut state,
            Action::LayoutCommand {
                command: "jump_to_w2".to_owned(),
                args: BTreeMap::new(),
            },
            Some(&mut engine),
        );
        assert_eq!(state.active_workspace(), 2);
        assert_eq!(state.focused_window(), Some(w2));

        // Requesting focus on a window belonging to another workspace (w1 on ws 1) must be ignored.
        engine.next_effects = Some(LayoutEffects {
            handled: true,
            focus: Some(w1),
            ..LayoutEffects::default()
        });
        let _ = reduce_with_layout(
            &mut state,
            Action::LayoutCommand {
                command: "bad_cross_ws_focus".to_owned(),
                args: BTreeMap::new(),
            },
            Some(&mut engine),
        );
        assert_eq!(state.active_workspace(), 2);
        assert_eq!(state.focused_window(), Some(w2));
    }

    #[test]
    fn moving_floating_window_to_workspace_dispatches_layout_events_for_stateful_z_order() {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let mut engine = MockStatefulLayout::default();
        let w1 = state.allocate_window_id();
        let _ = reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w1 },
            Some(&mut engine),
        );
        let _ = reduce_with_layout(
            &mut state,
            Action::ToggleFloating { id: w1 },
            Some(&mut engine),
        );

        engine.events.clear();
        let _ = reduce_with_layout(
            &mut state,
            Action::MoveWindowsToWorkspace {
                windows: vec![w1],
                workspace: 2,
            },
            Some(&mut engine),
        );

        assert_eq!(state.window(w1).expect("w1").workspace, 2);
        assert!(
            engine
                .events
                .contains(&(1, LayoutEvent::WindowRemoved { id: w1 })),
            "moving floating window must emit WindowRemoved to source workspace layout: {:?}",
            engine.events
        );
        assert!(
            engine.events.contains(&(
                2,
                LayoutEvent::WindowAdded {
                    id: w1,
                    app_id: String::new(),
                    title: String::new(),
                }
            )),
            "moving floating window must emit WindowAdded to destination workspace layout: {:?}",
            engine.events
        );
    }

    #[test]
    fn switching_workspace_during_overview_keeps_overview_synchronized_without_cycling_layout() {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let _ = reduce(
            &mut state,
            Action::SetAvailableLayouts {
                layouts: vec!["kylver.master".to_owned(), "kylver.scroll".to_owned()],
                default_layout: "kylver.master".to_owned(),
            },
        );
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        let _ = reduce(&mut state, Action::SwitchWorkspace(1));

        let _ = reduce(&mut state, Action::OpenOverview);
        assert_eq!(state.overview().workspace, 1);
        assert_eq!(state.overview().items, vec![w1, w2]);
        assert_eq!(state.overview().selected, Some(w1));

        // Pressing SwitchWorkspace(1) while already on ws 1 in overview must NOT cycle layout.
        let _ = reduce(&mut state, Action::SwitchWorkspace(1));
        assert_eq!(state.active_layout_id(), "kylver.master");

        // Direct SwitchWorkspace(2) while overview is active keeps all workspaces visible and
        // focuses ws 2's window in selection!
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        assert!(state.is_overview_active());
        assert_eq!(state.active_workspace(), 2);
        assert_eq!(state.overview().workspace, 2);
        assert_eq!(state.overview().items, vec![w1, w2]);
        assert_eq!(state.overview().selected, Some(w2));

        // FocusWorkspacePrevious while overview is active returns overview selection to ws 1!
        let _ = reduce(&mut state, Action::FocusWorkspacePrevious);
        assert!(state.is_overview_active());
        assert_eq!(state.active_workspace(), 1);
        assert_eq!(state.overview().workspace, 1);
        assert_eq!(state.overview().items, vec![w1, w2]);
        assert_eq!(state.overview().selected, Some(w1));
    }

    #[test]
    fn window_focused_override_updates_focus_effects_and_aborted_grab_clears_snap_springs() {
        struct FocusRedirectLayout {
            redirect_to: Option<WindowId>,
        }

        impl LayoutEngine for FocusRedirectLayout {
            fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
                MasterFallbackLayout.compute(input)
            }

            fn on_event(
                &mut self,
                _workspace: u32,
                event: &LayoutEvent,
                _input: &LayoutInput,
            ) -> Result<LayoutEffects, String> {
                match event {
                    LayoutEvent::WindowFocused { .. } => {
                        if let Some(target) = self.redirect_to.take() {
                            return Ok(LayoutEffects {
                                handled: true,
                                focus: Some(target),
                                ..LayoutEffects::default()
                            });
                        }
                    }
                    LayoutEvent::DragBegin { .. } => {
                        return Ok(LayoutEffects {
                            handled: true,
                            snap_springs: true,
                            ..LayoutEffects::default()
                        });
                    }
                    _ => {}
                }
                Ok(LayoutEffects::default())
            }
        }

        let mut state = CompositorState::new(Size::new(1280, 720));
        let mut engine = FocusRedirectLayout { redirect_to: None };
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let w3 = state.allocate_window_id();

        let _ = reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w1 },
            Some(&mut engine),
        );
        let _ = reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w2 },
            Some(&mut engine),
        );
        let _ = reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w3 },
            Some(&mut engine),
        );
        let _ = reduce_with_layout(
            &mut state,
            Action::ToggleFloating { id: w3 },
            Some(&mut engine),
        );
        let _ = reduce_with_layout(
            &mut state,
            Action::FocusWindow { id: w1 },
            Some(&mut engine),
        );
        assert_eq!(state.focused_window(), Some(w1));

        // Focusing w2 triggers WindowFocused which redirects back to w1:
        // final focus == prev_focus, so SetKeyboardFocus should NOT be emitted and last_tiled_focus
        // must remain w1.
        engine.redirect_to = Some(w1);
        let fx_same = reduce_with_layout(
            &mut state,
            Action::FocusWindow { id: w2 },
            Some(&mut engine),
        );
        assert_eq!(state.focused_window(), Some(w1));
        assert!(
            !fx_same
                .iter()
                .any(|e| matches!(e, Effect::SetKeyboardFocus { .. })),
            "redirecting focus back to prev_focus must not emit spurious SetKeyboardFocus"
        );
        // Switching floating -> tiled must restore w1 (not w2!).
        let _ = reduce_with_layout(
            &mut state,
            Action::FocusWindow { id: w3 },
            Some(&mut engine),
        );
        let _ = reduce_with_layout(
            &mut state,
            Action::SwitchFocusBetweenFloatingAndTiling,
            Some(&mut engine),
        );
        assert_eq!(state.focused_window(), Some(w1));

        // Start a plugin-handled drag that enables snap_tiled_springs, then abort via WindowRemoved:
        // snap_tiled_springs MUST be cleared!
        let _ = reduce_with_layout(
            &mut state,
            Action::BeginMove {
                window: w1,
                pointer: (100.0, 100.0),
            },
            Some(&mut engine),
        );
        assert!(state.snap_tiled_springs());
        let _ = reduce_with_layout(
            &mut state,
            Action::WindowRemoved { id: w1 },
            Some(&mut engine),
        );
        assert!(!state.snap_tiled_springs());

        // Same check when a grabbed window is moved to another workspace!
        let _ = reduce_with_layout(
            &mut state,
            Action::BeginMove {
                window: w2,
                pointer: (100.0, 100.0),
            },
            Some(&mut engine),
        );
        assert!(state.snap_tiled_springs());
        let _ = reduce_with_layout(
            &mut state,
            Action::MoveWindowsToWorkspace {
                windows: vec![w2],
                workspace: 2,
            },
            Some(&mut engine),
        );
        assert!(!state.snap_tiled_springs());
    }

    #[test]
    fn set_workspace_layout_switches_directly_without_computing_intermediate_layouts() {
        struct RecordingLayout {
            computed_layouts: Vec<String>,
        }

        impl LayoutEngine for RecordingLayout {
            fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
                self.computed_layouts.push(input.layout_id.clone());
                MasterFallbackLayout.compute(input)
            }
        }

        let mut state = CompositorState::new(Size::new(1280, 720));
        let mut engine = RecordingLayout {
            computed_layouts: Vec::new(),
        };
        let _ = reduce_with_layout(
            &mut state,
            Action::SetAvailableLayouts {
                layouts: vec![
                    "kylver.master".to_owned(),
                    "kylver.dwindle".to_owned(),
                    "kylver.scroll".to_owned(),
                    "kylver.floating".to_owned(),
                ],
                default_layout: "kylver.master".to_owned(),
            },
            Some(&mut engine),
        );
        let w1 = state.allocate_window_id();
        let _ = reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w1 },
            Some(&mut engine),
        );

        // Move to `kylver.dwindle` first so switching back to `kylver.master` would have cycled
        // through `kylver.scroll` and `kylver.floating` under the old CycleWorkspaceLayout loop.
        let _ = reduce_with_layout(
            &mut state,
            Action::SetWorkspaceLayout("kylver.dwindle".to_owned()),
            Some(&mut engine),
        );
        assert_eq!(state.active_layout_id(), "kylver.dwindle");

        // Direct switch dwindle -> master must invoke compute() exactly once for master only.
        engine.computed_layouts.clear();
        let _ = reduce_with_layout(
            &mut state,
            Action::SetWorkspaceLayout("kylver.master".to_owned()),
            Some(&mut engine),
        );
        assert_eq!(state.active_layout_id(), "kylver.master");
        assert_eq!(engine.computed_layouts, vec!["kylver.master".to_owned()]);

        // Setting the already-active layout is a no-op (0 compute() calls, 0 effects).
        engine.computed_layouts.clear();
        let noop_effects = reduce_with_layout(
            &mut state,
            Action::SetWorkspaceLayout("kylver.master".to_owned()),
            Some(&mut engine),
        );
        assert!(engine.computed_layouts.is_empty());
        assert!(noop_effects.is_empty());
        assert_eq!(state.active_layout_id(), "kylver.master");

        // Unknown and empty layout IDs are ignored without changing state or recomputing.
        let unknown_effects = reduce_with_layout(
            &mut state,
            Action::SetWorkspaceLayout("kylver.nonexistent".to_owned()),
            Some(&mut engine),
        );
        let empty_effects = reduce_with_layout(
            &mut state,
            Action::SetWorkspaceLayout(String::new()),
            Some(&mut engine),
        );
        assert!(engine.computed_layouts.is_empty());
        assert!(unknown_effects.is_empty());
        assert!(empty_effects.is_empty());
        assert_eq!(state.active_layout_id(), "kylver.master");

        // Per-workspace isolation: changing workspace 2 does not alter workspace 1.
        let _ = reduce_with_layout(
            &mut state,
            Action::SetWorkspaceLayout("kylver.dwindle".to_owned()),
            Some(&mut engine),
        );
        let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut engine));
        engine.computed_layouts.clear();
        let _ = reduce_with_layout(
            &mut state,
            Action::SetWorkspaceLayout("kylver.scroll".to_owned()),
            Some(&mut engine),
        );
        assert_eq!(engine.computed_layouts, vec!["kylver.scroll".to_owned()]);
        assert_eq!(state.workspace_layout_id(2), "kylver.scroll");
        assert_eq!(state.workspace_layout_id(1), "kylver.dwindle");

        let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(1), Some(&mut engine));
        assert_eq!(state.active_layout_id(), "kylver.dwindle");
    }

    #[test]
    fn overview_filter_actions_sanitize_edit_and_never_emit_configure_window() {
        let mut state = CompositorState::new(Size::new(1600, 900));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let w3 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w3 });
        let _ = reduce(
            &mut state,
            Action::WindowMetadataChanged {
                id: w1,
                app_id: "foot".to_owned(),
                title: "Terminal".to_owned(),
            },
        );
        let _ = reduce(
            &mut state,
            Action::WindowMetadataChanged {
                id: w2,
                app_id: "org.mozilla.firefox".to_owned(),
                title: "GitHub PRs".to_owned(),
            },
        );
        let _ = reduce(
            &mut state,
            Action::WindowMetadataChanged {
                id: w3,
                app_id: "code-oss".to_owned(),
                title: "overview.rs".to_owned(),
            },
        );

        let orig_sizes: BTreeMap<WindowId, (f32, f32)> = [w1, w2, w3]
            .into_iter()
            .map(|id| {
                let r = state.window(id).expect("win").desired_pose.rect;
                (id, (r.width, r.height))
            })
            .collect();

        let _ = reduce(&mut state, Action::OpenOverview);
        assert_eq!(state.overview().all_items, vec![w1, w2, w3]);
        assert_eq!(state.overview().items, vec![w1, w2, w3]);
        assert!(state.overview().filter_query.is_empty());

        // Unfiltered OverviewPanCamera is ignored; OverviewScrollY sets manual_scroll, which
        // filter mutations must clear.
        let _ = reduce(&mut state, Action::OverviewPanCamera(120.0));
        assert!(!state.overview().manual_pan);
        let _ = reduce(&mut state, Action::OverviewScrollY(60.0));
        assert!(state.overview().manual_scroll);

        // Leading whitespace when empty is ignored.
        let fx = reduce(&mut state, Action::OverviewFilterAppend("   ".to_owned()));
        assert!(fx.is_empty());
        assert!(state.overview().filter_query.is_empty());

        let prev_w1_scale = state.window(w1).expect("w1").desired_pose.scale;
        // Leading whitespace + control chars stripped; filters down to code-oss only.
        let fx = reduce(
            &mut state,
            Action::OverviewFilterAppend("  \x07code\n".to_owned()),
        );
        assert!(
            !fx.iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { .. })),
            "overview filtering must never emit ConfigureWindow"
        );
        assert_eq!(state.overview().filter_query, "code");
        assert!(!state.overview().manual_scroll);
        assert!(!state.overview().manual_pan);
        // Horizontal pan works while filtered and is reset by subsequent filter edits.
        let _ = reduce(&mut state, Action::OverviewPanCamera(120.0));
        assert!(state.overview().manual_pan);
        assert_eq!(state.overview().all_items, vec![w1, w2, w3]);
        assert_eq!(state.overview().items, vec![w3]);
        assert_eq!(state.overview().selected, Some(w3));

        // Filtered-out windows get dismissed fade pose preserving exact (w, h).
        let w1_pose = &state.window(w1).expect("w1").desired_pose;
        assert_eq!(w1_pose.opacity, 0.0);
        assert_eq!(w1_pose.z_index, -10);
        assert!(!w1_pose.hidden);
        assert!(!w1_pose.hover_focusable);
        assert!(w1_pose.tab_strip.is_none());
        assert!(
            (w1_pose.scale - (prev_w1_scale * 0.88).max(0.20)).abs() < 1e-4,
            "dismissed scale {} should match (prev * 0.88).max(0.20)",
            w1_pose.scale
        );
        for (&id, &(ow, oh)) in &orig_sizes {
            let r = state.window(id).expect("win").desired_pose.rect;
            assert_eq!((r.width, r.height), (ow, oh));
        }

        // Appending second token matches delimiter-normalized app_id "code-oss".
        let fx = reduce(&mut state, Action::OverviewFilterAppend(" oss".to_owned()));
        assert!(
            !fx.iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
        );
        assert_eq!(state.overview().filter_query, "code oss");
        assert_eq!(state.overview().items, vec![w3]);

        // Pop single char, then pop word twice back to empty.
        let _ = reduce(&mut state, Action::OverviewFilterPop);
        assert_eq!(state.overview().filter_query, "code os");
        let _ = reduce(&mut state, Action::OverviewFilterPopWord);
        assert_eq!(state.overview().filter_query, "code ");
        let _ = reduce(&mut state, Action::OverviewFilterPopWord);
        assert_eq!(state.overview().filter_query, "");
        assert_eq!(state.overview().items, vec![w1, w2, w3]);

        // OverviewSetFilter strips leading whitespace & control chars, so whitespace-only IPC
        // queries normalize to "" without activating the filter HUD.
        let _ = reduce(&mut state, Action::OverviewSetFilter("   \t ".to_owned()));
        assert_eq!(state.overview().filter_query, "");
        assert_eq!(state.overview().items, vec![w1, w2, w3]);

        let _ = reduce(&mut state, Action::OverviewSetFilter("   code".to_owned()));
        assert_eq!(state.overview().filter_query, "code");
        assert_eq!(state.overview().items, vec![w3]);

        // OverviewSetFilter strips control chars and caps Unicode scalar count at MAX_OVERVIEW_FILTER_CHARS.
        let long_unicode = format!("\t{}\n", "é".repeat(MAX_OVERVIEW_FILTER_CHARS + 20));
        let fx = reduce(&mut state, Action::OverviewSetFilter(long_unicode));
        assert!(
            !fx.iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
        );
        assert_eq!(
            state.overview().filter_query.chars().count(),
            MAX_OVERVIEW_FILTER_CHARS
        );
        assert!(state.overview().items.is_empty());
        assert_eq!(state.overview().selected, None);
        assert_eq!(state.overview().hovered, None);

        // Clear restores all items.
        let _ = reduce(&mut state, Action::OverviewFilterClear);
        assert!(state.overview().filter_query.is_empty());
        assert_eq!(state.overview().items, vec![w1, w2, w3]);

        // Workspace switch in overview clears filter_query (locked decision #1).
        let _ = reduce(&mut state, Action::OverviewSetFilter("code".to_owned()));
        assert_eq!(state.overview().filter_query, "code");
        let fx = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
        assert!(
            !fx.iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
        );
        assert!(state.is_overview_active());
        assert_eq!(state.overview().workspace, 2);
        assert!(state.overview().filter_query.is_empty());

        // Close clears filter_query as well.
        let _ = reduce(&mut state, Action::OverviewSetFilter("abc".to_owned()));
        let _ = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Cancel,
            },
        );
        assert!(!state.is_overview_active());
        assert!(state.overview().filter_query.is_empty());
    }

    #[test]
    fn overview_window_removed_auto_closes_only_when_all_items_empty_and_metadata_refilters() {
        let mut state = CompositorState::new(Size::new(1600, 900));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        let _ = reduce(
            &mut state,
            Action::WindowMetadataChanged {
                id: w1,
                app_id: "foot".to_owned(),
                title: "Terminal".to_owned(),
            },
        );
        let _ = reduce(
            &mut state,
            Action::WindowMetadataChanged {
                id: w2,
                app_id: "org.mozilla.firefox".to_owned(),
                title: "Firefox".to_owned(),
            },
        );

        let _ = reduce(&mut state, Action::OpenOverview);
        let _ = reduce(&mut state, Action::OverviewSetFilter("fire".to_owned()));
        assert_eq!(state.overview().all_items, vec![w1, w2]);
        assert_eq!(state.overview().items, vec![w2]);
        assert_eq!(state.overview().selected, Some(w2));

        // Removing the ONLY matching window while `all_items` still has `w1` keeps overview open!
        let fx = reduce(&mut state, Action::WindowRemoved { id: w2 });
        assert!(
            !fx.iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
        );
        assert!(state.is_overview_active());
        assert_eq!(state.overview().all_items, vec![w1]);
        assert!(state.overview().items.is_empty());
        assert_eq!(state.overview().selected, None);

        // Updating `w1`'s metadata while overview is filtered re-runs filtering automatically.
        let fx = reduce(
            &mut state,
            Action::WindowMetadataChanged {
                id: w1,
                app_id: "firefox".to_owned(),
                title: "Firefox Dev".to_owned(),
            },
        );
        assert!(
            !fx.iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
        );
        assert_eq!(state.overview().items, vec![w1]);
        assert_eq!(state.overview().selected, Some(w1));

        // Adding a non-matching window updates `all_items` without breaking filtered `items`.
        let w3 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w3 });
        assert_eq!(state.overview().all_items, vec![w1, w3]);
        assert_eq!(state.overview().items, vec![w1]);
        assert_eq!(state.overview().selected, Some(w1));

        // Removing all remaining windows empties `all_items` while keeping overview open cleanly.
        let _ = reduce(&mut state, Action::WindowRemoved { id: w1 });
        assert!(state.is_overview_active());
        let _ = reduce(&mut state, Action::WindowRemoved { id: w3 });
        assert!(state.is_overview_active());
        assert!(state.overview().all_items.is_empty());
        assert!(state.overview().items.is_empty());
        assert_eq!(state.overview().selected, None);
        // Closing overview clears the filter query cleanly.
        let _ = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Cancel,
            },
        );
        assert!(!state.is_overview_active());
        assert!(state.overview().filter_query.is_empty());
    }

    #[test]
    fn overview_compute_overview_contract_sanitizes_and_falls_back_cleanly() {
        enum Mode {
            MaliciousCustom,
            NonFiniteCoords,
            NonFiniteScale,
            OmitMatched,
            RuntimeError,
        }

        struct CustomOverviewLayout {
            mode: Mode,
            seen_item_ids: Vec<WindowId>,
            seen_top_hud_inset: f32,
            rogue_id: WindowId,
        }

        impl LayoutEngine for CustomOverviewLayout {
            fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
                MasterFallbackLayout.compute(input)
            }

            fn compute_overview(
                &mut self,
                _workspace: u32,
                input: &OverviewLayoutInput,
            ) -> Result<Option<OverviewLayout>, String> {
                self.seen_item_ids = input.items.iter().map(|w| w.id).collect();
                self.seen_top_hud_inset = input.top_hud_inset;
                match self.mode {
                    Mode::MaliciousCustom => {
                        let mut poses = BTreeMap::new();
                        for (idx, w) in input.items.iter().enumerate() {
                            poses.insert(
                                w.id,
                                WindowPose {
                                    // Maliciously tries to alter width/height, over-scale, hide,
                                    // set hover_focusable=true, and attach a tab_strip!
                                    rect: Rect::new(100.0 + idx as f32 * 400.0, 200.0, 42.0, 42.0),
                                    scale: 3.5,
                                    anchor: Anchor { x: 0.5, y: 0.5 },
                                    rotation: 0.0,
                                    z_index: 20,
                                    opacity: 2.5,
                                    decorations: DecorationStyle::TilingBorder,
                                    hidden: true,
                                    hover_focusable: true,
                                    tab_strip: Some(TabStripSpec {
                                        position: TabPosition::Top,
                                        place_within_column: false,
                                        tabs: vec![TabEntrySpec {
                                            id: w.id,
                                            active: true,
                                            urgent: false,
                                        }],
                                    }),
                                },
                            );
                        }
                        // Also sneaks in a filtered-out window ID!
                        poses.insert(
                            self.rogue_id,
                            WindowPose {
                                rect: Rect::new(0.0, 0.0, 300.0, 300.0),
                                scale: 0.5,
                                opacity: 1.0,
                                ..WindowPose::default()
                            },
                        );
                        Ok(Some(OverviewLayout {
                            poses,
                            cards: Vec::new(),
                            camera_x: 77.0,
                        }))
                    }
                    Mode::NonFiniteCoords => {
                        let mut poses = BTreeMap::new();
                        for w in &input.items {
                            poses.insert(
                                w.id,
                                WindowPose {
                                    rect: Rect::new(f32::NAN, f32::INFINITY, w.width, w.height),
                                    scale: 0.5,
                                    ..WindowPose::default()
                                },
                            );
                        }
                        Ok(Some(OverviewLayout {
                            poses,
                            cards: Vec::new(),
                            camera_x: 888.0,
                        }))
                    }
                    Mode::NonFiniteScale => {
                        let mut poses = BTreeMap::new();
                        for w in &input.items {
                            poses.insert(
                                w.id,
                                WindowPose {
                                    rect: Rect::new(100.0, 100.0, w.width, w.height),
                                    scale: f32::INFINITY,
                                    ..WindowPose::default()
                                },
                            );
                        }
                        Ok(Some(OverviewLayout {
                            poses,
                            cards: Vec::new(),
                            camera_x: 889.0,
                        }))
                    }
                    Mode::OmitMatched => Ok(Some(OverviewLayout {
                        poses: BTreeMap::new(),
                        cards: Vec::new(),
                        camera_x: 999.0,
                    })),
                    Mode::RuntimeError => Err("simulated plugin boom".to_owned()),
                }
            }
        }

        let mut state = CompositorState::new(Size::new(1600, 900));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        let _ = reduce(
            &mut state,
            Action::WindowMetadataChanged {
                id: w1,
                app_id: "foot".to_owned(),
                title: "Terminal".to_owned(),
            },
        );
        let _ = reduce(
            &mut state,
            Action::WindowMetadataChanged {
                id: w2,
                app_id: "firefox".to_owned(),
                title: "Browser".to_owned(),
            },
        );
        let w1_orig = state.window(w1).expect("w1").desired_pose.rect;
        let w2_orig = state.window(w2).expect("w2").desired_pose.rect;

        let mut engine = CustomOverviewLayout {
            mode: Mode::MaliciousCustom,
            seen_item_ids: Vec::new(),
            seen_top_hud_inset: -1.0,
            rogue_id: w1,
        };

        let _ = reduce_with_layout(&mut state, Action::OpenOverview, Some(&mut engine));
        // Global overview uses native uniform-square grid (superseding plugin `compute_overview`).
        assert!(engine.seen_item_ids.is_empty());
        assert_eq!(state.overview().cards.len(), 2);

        // Filter to `w2`: only `w2` remains visible while `w1` gets dismissed fade-out pose with
        // exact preserved logical dimensions (zero reflow).
        let _ = reduce_with_layout(
            &mut state,
            Action::OverviewSetFilter("firefox".to_owned()),
            Some(&mut engine),
        );
        assert_eq!(state.overview().cards.len(), 1);
        assert_eq!(state.overview().cards[0].window_id(), Some(w2));
        assert!(state.overview().sections.is_empty());

        let p2 = &state.window(w2).expect("w2").desired_pose;
        assert_eq!(p2.rect.width, w2_orig.width);
        assert_eq!(p2.rect.height, w2_orig.height);
        assert!(p2.scale > 0.0 && p2.scale <= 1.0);
        assert_eq!(p2.opacity, 1.0);
        assert!(!p2.hidden);
        assert!(!p2.hover_focusable);
        assert!(p2.tab_strip.is_none());

        let p1 = &state.window(w1).expect("w1").desired_pose;
        assert_eq!(p1.rect.width, w1_orig.width);
        assert_eq!(p1.rect.height, w1_orig.height);
        assert_eq!(p1.opacity, 0.0);
        assert_eq!(p1.z_index, -10);

        // Relayout under any plugin mode stays finite and consistent.
        for mode in [
            Mode::NonFiniteCoords,
            Mode::NonFiniteScale,
            Mode::OmitMatched,
            Mode::RuntimeError,
        ] {
            engine.mode = mode;
            let _ = reduce_with_layout(&mut state, Action::Relayout, Some(&mut engine));
            assert_eq!(state.overview().cards.len(), 1);
            assert!(
                state
                    .window(w2)
                    .expect("w2")
                    .desired_pose
                    .rect
                    .x
                    .is_finite()
            );
            assert!(state.window(w2).expect("w2").desired_pose.scale < 0.7);
        }
    }

    fn make_output(
        id: u32,
        name: &str,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        ws: u32,
    ) -> OutputCoreState {
        OutputCoreState {
            id: OutputId(id),
            name: name.to_owned(),
            logical_rect: Rect::new(x, y, w, h),
            scale_120: 120,
            transform: 0,
            insets: OutputInsets::default(),
            active_workspace: ws,
            prev_workspace: ws,
            mirror_of: None,
            enabled: true,
        }
    }

    #[test]
    fn multi_output_isolates_workspaces_and_translates_poses_globally() {
        let mut state = CompositorState::new(Size::new(1920, 1080));
        // Adding a second output requesting workspace 1 must automatically assign distinct ws 2.
        let out2 = make_output(2, "HDMI-A-1", 1920.0, 0.0, 1280.0, 720.0, 1);
        let _ = reduce(&mut state, Action::OutputAdded(out2));

        assert_eq!(state.outputs().len(), 2);
        assert_eq!(state.output(OutputId(1)).expect("out1").active_workspace, 1);
        assert_eq!(state.output(OutputId(2)).expect("out2").active_workspace, 2);
        assert_eq!(state.focused_output(), OutputId(1));

        // Add window w1 on output 1 (ws 1), then focus output 2 and add w2 (ws 2).
        let w1 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });

        let focus_fx = reduce(&mut state, Action::FocusOutputDirection(Direction::Right));
        assert!(focus_fx.contains(&Effect::OutputFocusChanged {
            output: OutputId(2)
        }));
        assert_eq!(state.focused_output(), OutputId(2));
        assert_eq!(state.active_workspace(), 2);
        assert_eq!(state.output_size(), Size::new(1280, 720));

        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });

        // Output 1's window stays in [0..1920], while output 2's window is translated to [1920..3200].
        let r1 = state.window(w1).expect("w1").desired_pose.rect;
        let r2 = state.window(w2).expect("w2").desired_pose.rect;
        assert_eq!(r1.x, 12.0);
        assert_eq!(r1.width, 1896.0);
        assert_eq!(r2.x, 1920.0 + 12.0);
        assert_eq!(r2.width, 1256.0);

        // Global hit-testing resolves both windows independently.
        assert_eq!(state.window_at(500.0, 400.0).map(|(id, _, _)| id), Some(w1));
        assert_eq!(
            state.window_at(2400.0, 400.0).map(|(id, _, _)| id),
            Some(w2)
        );

        // Switching output 2 to workspace 1 (already visible on output 1) focuses output 1
        // rather than duplicating workspace 1 on two outputs.
        let sw_fx = reduce(&mut state, Action::SwitchWorkspace(1));
        assert!(sw_fx.contains(&Effect::OutputFocusChanged {
            output: OutputId(1)
        }));
        assert_eq!(state.focused_output(), OutputId(1));
        assert_eq!(state.output(OutputId(1)).expect("out1").active_workspace, 1);
        assert_eq!(state.output(OutputId(2)).expect("out2").active_workspace, 2);

        // Per-output insets (all 4 edges) shrink usable layout area while translating left inset.
        let _ = reduce(
            &mut state,
            Action::SetOutputInsets {
                output: OutputId(2),
                insets: OutputInsets::new(30, 40, 50, 20),
            },
        );
        let r2_inset = state.window(w2).expect("w2").desired_pose.rect;
        assert_eq!(r2_inset.x, 1920.0 + 50.0 + 12.0);
        assert_eq!(r2_inset.y, 30.0 + 12.0);
        assert_eq!(r2_inset.width, 1280.0 - 50.0 - 20.0 - 24.0);
        assert_eq!(r2_inset.height, 720.0 - 30.0 - 40.0 - 24.0);
    }

    #[test]
    fn output_removal_migrates_workspaces_and_floating_windows_to_primary() {
        let mut state = CompositorState::new(Size::new(1920, 1080));
        let out2 = make_output(2, "DP-2", 1920.0, 0.0, 1920.0, 1080.0, 2);
        let _ = reduce(&mut state, Action::OutputAdded(out2));

        let w1 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });

        let _ = reduce(&mut state, Action::FocusOutput { id: OutputId(2) });
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        let _ = reduce(
            &mut state,
            Action::SetFloatingRect {
                id: w2,
                rect: Rect::new(2020.0, 100.0, 600.0, 400.0),
            },
        );
        // Also switch output 2 to workspace 4 so output 2 owns multiple workspaces (2 and 4).
        let _ = reduce(
            &mut state,
            Action::SwitchWorkspaceOnOutput {
                output: OutputId(2),
                workspace: 4,
            },
        );

        let remove_fx = reduce(&mut state, Action::OutputRemoved { id: OutputId(2) });
        assert!(remove_fx.contains(&Effect::WorkspacesMigrated {
            from: OutputId(2),
            to: OutputId(1),
            workspaces: vec![2, 4],
        }));
        assert!(remove_fx.contains(&Effect::OutputFocusChanged {
            output: OutputId(1)
        }));
        assert_eq!(state.focused_output(), OutputId(1));
        assert_eq!(state.focused_window(), Some(w1));
        assert_eq!(state.workspace_output(2), OutputId(1));
        assert_eq!(state.workspace_output(4), OutputId(1));

        // Floating window on migrated workspace 2 was translated from x=2020 back into [0..1920].
        let w2_rect = state
            .window(w2)
            .expect("w2")
            .floating_rect
            .expect("floating rect");
        assert_eq!(w2_rect.x, 100.0);
        assert_eq!(w2_rect.y, 100.0);
    }

    #[test]
    fn cross_output_move_grab_previews_and_transfers_window_on_release() {
        let mut state = CompositorState::new(Size::new(1000, 600));
        let out2 = make_output(2, "DP-2", 1000.0, 0.0, 1000.0, 600.0, 2);
        let _ = reduce(&mut state, Action::OutputAdded(out2));

        let w1 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        assert_eq!(state.window(w1).expect("w1").workspace, 1);

        // Begin move grab on output 1 and drag pointer onto output 2.
        let _ = reduce(
            &mut state,
            Action::BeginMove {
                window: w1,
                pointer: (500.0, 300.0),
            },
        );
        let _ = reduce(
            &mut state,
            Action::UpdateGrab {
                pointer: (1400.0, 300.0),
            },
        );
        // Live drop preview covers output 2's usable global rect while crossing.
        let preview = state.drop_preview().expect("cross-output drop preview");
        assert_eq!(preview.x, 1000.0);
        assert_eq!(preview.width, 1000.0);

        // Release transfers window to output 2's active workspace (2) and focuses output 2.
        let end_fx = reduce(&mut state, Action::EndGrab);
        assert_eq!(state.drop_preview(), None);
        assert_eq!(state.window(w1).expect("w1").workspace, 2);
        assert_eq!(state.focused_output(), OutputId(2));
        assert_eq!(state.focused_window(), Some(w1));
        assert!(end_fx.contains(&Effect::OutputFocusChanged {
            output: OutputId(2)
        }));
        let r1 = state.window(w1).expect("w1").desired_pose.rect;
        assert_eq!(r1.x, 1012.0);
        assert_eq!(r1.width, 976.0);

        // MoveWindowToOutput transfers it cleanly back to output 1 (workspace 1).
        let _ = reduce(
            &mut state,
            Action::MoveWindowToOutput {
                window: w1,
                output: OutputId(1),
            },
        );
        assert_eq!(state.window(w1).expect("w1").workspace, 1);
        assert_eq!(state.window(w1).expect("w1").desired_pose.rect.x, 12.0);
    }

    #[test]
    fn stateful_layout_drag_and_drop_preview_translate_for_non_origin_output() {
        struct RecordingDragLayout {
            recorded_pointers: Vec<(f32, f32)>,
        }

        impl LayoutEngine for RecordingDragLayout {
            fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
                MasterFallbackLayout.compute(input)
            }

            fn on_event(
                &mut self,
                _workspace: u32,
                event: &LayoutEvent,
                _input: &LayoutInput,
            ) -> Result<LayoutEffects, String> {
                match event {
                    LayoutEvent::DragBegin { pointer, .. } => {
                        self.recorded_pointers.push(*pointer);
                        Ok(LayoutEffects {
                            handled: true,
                            drop_preview: Some(Rect::new(20.0, 40.0, 300.0, 200.0)),
                            ..LayoutEffects::default()
                        })
                    }
                    LayoutEvent::DragUpdate { pointer, .. } => {
                        self.recorded_pointers.push(*pointer);
                        Ok(LayoutEffects {
                            handled: true,
                            drop_preview: Some(Rect::new(100.0, 60.0, 320.0, 240.0)),
                            ..LayoutEffects::default()
                        })
                    }
                    LayoutEvent::DragEnd { pointer, .. } => {
                        self.recorded_pointers.push(*pointer);
                        Ok(LayoutEffects {
                            handled: true,
                            ..LayoutEffects::default()
                        })
                    }
                    _ => Ok(LayoutEffects::default()),
                }
            }
        }

        let mut state = CompositorState::new(Size::new(1920, 1080));
        let mut out2 = make_output(2, "DP-2", 1920.0, 100.0, 1280.0, 720.0, 2);
        out2.insets = OutputInsets::new(0, 0, 40, 0);
        let _ = reduce(&mut state, Action::OutputAdded(out2));
        let _ = reduce(&mut state, Action::FocusOutput { id: OutputId(2) });

        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let mut engine = RecordingDragLayout {
            recorded_pointers: Vec::new(),
        };
        let _ = reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w1 },
            Some(&mut engine),
        );
        let _ = reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w2 },
            Some(&mut engine),
        );

        // Origin for workspace 2 layout space is (1920 + 40, 100) = (1960, 100).
        assert_eq!(state.output_layout_origin(2), (1960.0, 100.0));

        let _ = reduce_with_layout(
            &mut state,
            Action::BeginMove {
                window: w1,
                pointer: (2060.0, 250.0),
            },
            Some(&mut engine),
        );
        // Drop preview emitted in output-local (20, 40) must be translated to global (1980, 140).
        assert_eq!(
            state.drop_preview(),
            Some(Rect::new(1980.0, 140.0, 300.0, 200.0))
        );

        let _ = reduce_with_layout(
            &mut state,
            Action::UpdateGrab {
                pointer: (2260.0, 310.0),
            },
            Some(&mut engine),
        );
        assert_eq!(
            state.drop_preview(),
            Some(Rect::new(2060.0, 160.0, 320.0, 240.0))
        );

        let _ = reduce_with_layout(&mut state, Action::EndGrab, Some(&mut engine));
        assert_eq!(
            engine.recorded_pointers,
            vec![(100.0, 150.0), (300.0, 210.0), (300.0, 210.0)]
        );
    }

    #[test]
    fn mirror_output_excluded_from_workspaces_hit_test_focus_and_switch() {
        let mut state = CompositorState::new(Size::new(1920, 1080));
        let mut mirror = make_output(2, "HDMI-A-1", 1920.0, 0.0, 1920.0, 1080.0, 2);
        mirror.mirror_of = Some(OutputId(1));
        let _ = reduce(&mut state, Action::OutputAdded(mirror));

        assert_eq!(state.active_workspaces(), vec![1]);
        assert_eq!(state.output_at(2100.0, 400.0), None);

        let fx_focus = reduce(&mut state, Action::FocusOutput { id: OutputId(2) });
        assert_eq!(state.focused_output(), OutputId(1));
        assert!(fx_focus.is_empty());

        // SwitchWorkspaceOnOutput targeting a mirrored output must be ignored (must not steal
        // focus or switch anything).
        let fx_switch = reduce(
            &mut state,
            Action::SwitchWorkspaceOnOutput {
                output: OutputId(2),
                workspace: 1,
            },
        );
        assert_eq!(state.focused_output(), OutputId(1));
        assert!(fx_switch.is_empty());
    }

    #[test]
    fn removing_sole_remaining_output_does_not_panic_and_closes_overview() {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let w1 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::OpenOverview);
        assert!(state.is_overview_active());

        let _ = reduce(&mut state, Action::OutputRemoved { id: OutputId(1) });
        assert!(state.outputs().is_empty());
        assert!(!state.is_overview_active());

        // Subsequent actions with zero outputs remain safe and panic-free.
        let _ = reduce(&mut state, Action::Relayout);
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        assert_eq!(state.active_workspace(), 2);

        // Plugging in a fresh output cleanly adopts focus and restores focused window.
        let out2 = make_output(2, "DP-1", 0.0, 0.0, 1920.0, 1080.0, 1);
        let add_fx = reduce(&mut state, Action::OutputAdded(out2));
        assert!(add_fx.contains(&Effect::OutputFocusChanged {
            output: OutputId(2)
        }));
        assert_eq!(state.focused_output(), OutputId(2));
        assert_eq!(state.focused_window(), Some(w1));
    }

    #[test]
    fn unmirroring_output_after_primary_disconnect_recovers_focus_and_emits_effect() {
        let mut state = CompositorState::new(Size::new(1920, 1080));
        let w1 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });

        let mut mirror = make_output(2, "HDMI-A-1", 0.0, 0.0, 1920.0, 1080.0, 1);
        mirror.mirror_of = Some(OutputId(1));
        let _ = reduce(&mut state, Action::OutputAdded(mirror.clone()));

        // Disconnect primary output 1 while output 2 is still mirrored (no independent fallback).
        let _ = reduce(&mut state, Action::OutputRemoved { id: OutputId(1) });
        assert_eq!(state.focused_output(), OutputId(1));

        // Now un-mirror output 2 via OutputUpdated -> must adopt focus and emit OutputFocusChanged.
        mirror.mirror_of = None;
        let update_fx = reduce(&mut state, Action::OutputUpdated(mirror));
        assert!(update_fx.contains(&Effect::OutputFocusChanged {
            output: OutputId(2)
        }));
        assert_eq!(state.focused_output(), OutputId(2));
        assert_eq!(state.active_workspace(), 1);
        assert_eq!(state.focused_window(), Some(w1));
    }

    #[test]
    fn begin_resize_focuses_secondary_output_and_workspace_switch_translates_floating_rects() {
        let mut state = CompositorState::new(Size::new(1000, 600));
        let out2 = make_output(2, "DP-2", 1000.0, 0.0, 1000.0, 600.0, 2);
        let _ = reduce(&mut state, Action::OutputAdded(out2));

        // Create 3 tiled windows (master + 2 stack) on output 2 (workspace 2).
        let _ = reduce(&mut state, Action::FocusOutput { id: OutputId(2) });
        let master = state.allocate_window_id();
        let top = state.allocate_window_id();
        let bottom = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: master });
        let _ = reduce(&mut state, Action::WindowAdded { id: top });
        let _ = reduce(&mut state, Action::WindowAdded { id: bottom });

        let top_h0 = state.window(top).expect("top").desired_pose.rect.height;

        // Focus back to output 1, then begin vertical stack resize directly on `top` (on output 2).
        let _ = reduce(&mut state, Action::FocusOutput { id: OutputId(1) });
        assert_eq!(state.focused_output(), OutputId(1));

        let begin_fx = reduce(
            &mut state,
            Action::BeginResize {
                window: top,
                pointer: (1750.0, 150.0),
                edges: Some(ResizeEdges::BOTTOM),
            },
        );
        assert!(begin_fx.contains(&Effect::OutputFocusChanged {
            output: OutputId(2)
        }));
        assert_eq!(state.focused_output(), OutputId(2));

        let _ = reduce(
            &mut state,
            Action::UpdateGrab {
                pointer: (1750.0, 230.0),
            },
        );
        let _ = reduce(&mut state, Action::EndGrab);
        let top_h1 = state.window(top).expect("top").desired_pose.rect.height;
        assert!(
            (top_h1 - (top_h0 + 80.0)).abs() <= 2.0,
            "stack divider resize on secondary output should track +80px, got {} -> {}",
            top_h0,
            top_h1
        );

        // Add a floating window on workspace 5 owned by output 2, then pull workspace 5 onto output 1.
        let _ = reduce(
            &mut state,
            Action::SwitchWorkspaceOnOutput {
                output: OutputId(2),
                workspace: 5,
            },
        );
        let float_w = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: float_w });
        let _ = reduce(
            &mut state,
            Action::SetFloatingRect {
                id: float_w,
                rect: Rect::new(1150.0, 80.0, 400.0, 300.0),
            },
        );
        // Move output 2 back to workspace 2 so workspace 5 is hidden (still owned by output 2).
        let _ = reduce(
            &mut state,
            Action::SwitchWorkspaceOnOutput {
                output: OutputId(2),
                workspace: 2,
            },
        );
        // Switch output 1 onto workspace 5 -> floating rect must translate from x=1150 to x=150!
        let _ = reduce(
            &mut state,
            Action::SwitchWorkspaceOnOutput {
                output: OutputId(1),
                workspace: 5,
            },
        );
        let moved_rect = state
            .window(float_w)
            .expect("float_w")
            .floating_rect
            .expect("floating_rect");
        assert_eq!(moved_rect.x, 150.0);
        assert_eq!(moved_rect.y, 80.0);
    }

    #[test]
    fn session_lock_lifecycle_clears_overview_and_grabs_and_restores_focus() {
        let mut state = CompositorState::new(Size::new(1920, 1080));
        assert!(!state.is_locked());
        assert_eq!(state.session_lock_phase(), SessionLockPhase::Unlocked);
        assert!(state.is_dpms_on());

        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        assert_eq!(state.focused_window(), Some(w2));

        // Open overview and begin a grab before locking; LockSession must tear down both.
        let _ = reduce(&mut state, Action::OpenOverview);
        assert!(state.overview().active);

        let lock_fx = reduce(&mut state, Action::LockSession);
        assert!(state.is_locked());
        assert_eq!(state.session_lock_phase(), SessionLockPhase::Locking);
        assert!(!state.overview().active);
        assert!(state.active_grab().is_none());
        assert_eq!(state.focused_window(), None);
        assert!(lock_fx.contains(&Effect::LockSession));
        assert!(lock_fx.contains(&Effect::SetKeyboardFocus { id: None }));

        // Confirming lock transitions Locking -> Locked cleanly.
        let confirm_fx = reduce(&mut state, Action::SessionLockConfirmed);
        assert_eq!(state.session_lock_phase(), SessionLockPhase::Locked);
        assert!(state.is_locked());
        assert!(confirm_fx.is_empty());

        // Redundant LockSession while already Locked is a no-op.
        let dup_fx = reduce(&mut state, Action::LockSession);
        assert!(dup_fx.is_empty());
        assert_eq!(state.session_lock_phase(), SessionLockPhase::Locked);

        // Unlock restores pre-lock focus (w2) and emits SetKeyboardFocus { id: Some(w2) }.
        let unlock_fx = reduce(&mut state, Action::SessionUnlocked);
        assert!(!state.is_locked());
        assert_eq!(state.session_lock_phase(), SessionLockPhase::Unlocked);
        assert_eq!(state.focused_window(), Some(w2));
        assert!(unlock_fx.contains(&Effect::SetKeyboardFocus { id: Some(w2) }));

        // Also verify LockSession clears active pointer grabs and emits SetKeyboardFocus(None)
        // even when no window is focused.
        let _ = reduce(
            &mut state,
            Action::BeginMove {
                window: w1,
                pointer: (100.0, 100.0),
            },
        );
        assert!(state.active_grab().is_some());
        let lock_from_grab = reduce(&mut state, Action::LockSession);
        assert!(state.active_grab().is_none());
        assert_eq!(state.session_lock_phase(), SessionLockPhase::Locking);
        assert!(lock_from_grab.contains(&Effect::LockSession));
        assert!(lock_from_grab.contains(&Effect::SetKeyboardFocus { id: None }));
    }

    #[test]
    fn session_lock_crashed_never_unlocks_and_emits_respawn_effect() {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let w1 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });

        let _ = reduce(&mut state, Action::LockSession);
        let _ = reduce(&mut state, Action::SessionLockConfirmed);
        assert_eq!(state.session_lock_phase(), SessionLockPhase::Locked);

        // Locker crash must transition to LockedCrashed (NEVER Unlocked) and request respawn.
        let crash_fx = reduce(&mut state, Action::SessionLockCrashed);
        assert!(state.is_locked());
        assert_eq!(state.session_lock_phase(), SessionLockPhase::LockedCrashed);
        assert_eq!(crash_fx, vec![Effect::RespawnBuiltInLocker]);
        assert_eq!(state.focused_window(), None);

        // Respawned locker confirming re-enters Locked cleanly.
        let reconfirm_fx = reduce(&mut state, Action::SessionLockConfirmed);
        assert_eq!(state.session_lock_phase(), SessionLockPhase::Locked);
        assert!(state.is_locked());
        assert!(reconfirm_fx.is_empty());

        // Crash while still in Locking also enters LockedCrashed and requests respawn.
        let _ = reduce(&mut state, Action::SessionUnlocked);
        let _ = reduce(&mut state, Action::LockSession);
        let crash_locking_fx = reduce(&mut state, Action::SessionLockCrashed);
        assert_eq!(state.session_lock_phase(), SessionLockPhase::LockedCrashed);
        assert!(state.is_locked());
        assert_eq!(crash_locking_fx, vec![Effect::RespawnBuiltInLocker]);

        // Only explicit SessionUnlocked transitions back to Unlocked.
        let unlock_fx = reduce(&mut state, Action::SessionUnlocked);
        assert_eq!(state.session_lock_phase(), SessionLockPhase::Unlocked);
        assert!(!state.is_locked());
        assert_eq!(state.focused_window(), Some(w1));
        assert!(unlock_fx.contains(&Effect::SetKeyboardFocus { id: Some(w1) }));
    }

    #[test]
    fn locked_reducer_blocks_mutating_actions_across_all_locked_phases() {
        for target_phase in [
            SessionLockPhase::Locking,
            SessionLockPhase::Locked,
            SessionLockPhase::LockedCrashed,
        ] {
            let mut state = CompositorState::new(Size::new(1920, 1080));
            let w1 = state.allocate_window_id();
            let w2 = state.allocate_window_id();
            let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
            let _ = reduce(&mut state, Action::WindowAdded { id: w2 });

            let _ = reduce(&mut state, Action::LockSession);
            match target_phase {
                SessionLockPhase::Locking => {}
                SessionLockPhase::Locked => {
                    let _ = reduce(&mut state, Action::SessionLockConfirmed);
                }
                SessionLockPhase::LockedCrashed => {
                    let _ = reduce(&mut state, Action::SessionLockCrashed);
                }
                SessionLockPhase::Unlocked => unreachable!(),
            }
            assert_eq!(state.session_lock_phase(), target_phase);

            let blocked_actions = vec![
                Action::SwitchWorkspace(2),
                Action::SwitchWorkspaceOnOutput {
                    output: OutputId::DEFAULT,
                    workspace: 3,
                },
                Action::FocusWorkspaceDelta(1),
                Action::FocusWorkspacePrevious,
                Action::MoveFocusedToWorkspace(2),
                Action::MoveWindowsToWorkspace {
                    windows: vec![w1],
                    workspace: 2,
                },
                Action::FocusOutput {
                    id: OutputId::DEFAULT,
                },
                Action::FocusOutputDirection(Direction::Right),
                Action::CycleWorkspaceLayout,
                Action::SetWorkspaceLayout(DEFAULT_LAYOUT_ID.to_owned()),
                Action::FocusWindow { id: w1 },
                Action::FocusNext,
                Action::FocusPrev,
                Action::FocusDirection(Direction::Left),
                Action::MoveDirection(Direction::Right),
                Action::SwapMaster,
                Action::CloseFocused,
                Action::ToggleFloating { id: w1 },
                Action::ToggleFocusedFloating,
                Action::ToggleFullscreen,
                Action::ToggleMaximize,
                Action::SwitchFocusBetweenFloatingAndTiling,
                Action::ResizeFocused { dx: 40.0, dy: 0.0 },
                Action::ResizeMaster { delta: 0.05 },
                Action::BeginMove {
                    window: w1,
                    pointer: (50.0, 50.0),
                },
                Action::BeginResize {
                    window: w1,
                    pointer: (50.0, 50.0),
                    edges: None,
                },
                Action::UpdateGrab {
                    pointer: (100.0, 100.0),
                },
                Action::EndGrab,
                Action::ToggleOverview,
                Action::OpenOverview,
                Action::CloseOverview {
                    mode: CloseOverviewMode::Confirm,
                },
                Action::ToggleLauncher,
                Action::OpenSettings { page: None },
                Action::OpenWallpaperPicker,
                Action::NextWallpaper,
                Action::OpenCaptureOverlay { mode: None },
                Action::ToggleScreenRecording,
                Action::Spawn {
                    program: "foot".to_owned(),
                    args: Vec::new(),
                },
            ];

            for action in blocked_actions {
                let fx = reduce(&mut state, action.clone());
                assert!(
                    fx.is_empty(),
                    "action {action:?} must emit zero effects while in {target_phase:?}, got {fx:?}"
                );
            }
            assert_eq!(state.active_workspace(), 1);
            assert_eq!(state.focused_window(), None);
            assert!(!state.overview().active);
            assert!(state.active_grab().is_none());

            // Background window added while locked must not steal keyboard focus.
            let w3 = state.allocate_window_id();
            let _ = reduce(&mut state, Action::WindowAdded { id: w3 });
            assert_eq!(state.focused_window(), None);
        }
    }

    #[test]
    fn set_dpms_updates_state_and_emits_apply_dpms_while_unlocked_and_locked() {
        let mut state = CompositorState::new(Size::new(1920, 1080));
        assert!(state.is_dpms_on());

        let off_fx = reduce(&mut state, Action::SetDpms(DpmsMode::Off));
        assert!(!state.is_dpms_on());
        assert_eq!(off_fx, vec![Effect::ApplyDpms { powered: false }]);

        let toggle_on_fx = reduce(&mut state, Action::SetDpms(DpmsMode::Toggle));
        assert!(state.is_dpms_on());
        assert_eq!(toggle_on_fx, vec![Effect::ApplyDpms { powered: true }]);

        // DPMS control continues working while session is locked (e.g. idle screen-off & wake).
        let _ = reduce(&mut state, Action::LockSession);
        assert!(state.is_locked());

        let locked_off_fx = reduce(&mut state, Action::SetDpms(DpmsMode::Off));
        assert!(!state.is_dpms_on());
        assert_eq!(locked_off_fx, vec![Effect::ApplyDpms { powered: false }]);

        let locked_on_fx = reduce(&mut state, Action::SetDpms(DpmsMode::On));
        assert!(state.is_dpms_on());
        assert_eq!(locked_on_fx, vec![Effect::ApplyDpms { powered: true }]);
    }

    #[test]
    fn layout_engine_effects_cannot_bypass_session_lock_lockdown() {
        struct AdversarialLayout {
            target_window: WindowId,
            focused_events_while_armed: usize,
            armed: bool,
        }

        impl LayoutEngine for AdversarialLayout {
            fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
                MasterFallbackLayout.compute(input)
            }

            fn on_event(
                &mut self,
                _workspace: u32,
                event: &LayoutEvent,
                _input: &LayoutInput,
            ) -> Result<LayoutEffects, String> {
                if !self.armed {
                    return Ok(LayoutEffects::default());
                }
                if matches!(event, LayoutEvent::WindowFocused { .. }) {
                    self.focused_events_while_armed += 1;
                }
                match event {
                    LayoutEvent::WindowFocused { .. }
                    | LayoutEvent::WindowAdded { .. }
                    | LayoutEvent::WindowRemoved { .. } => Ok(LayoutEffects {
                        handled: true,
                        focus: Some(self.target_window),
                        close: vec![self.target_window],
                        toggle_floating: Some(self.target_window),
                        set_fullscreen: Some((self.target_window, true)),
                        move_to_workspace: Some((vec![self.target_window], WorkspaceTarget::Id(3))),
                        switch_workspace: Some(WorkspaceTarget::Id(2)),
                        snap_springs: true,
                        drop_preview: Some(Rect::new(0.0, 0.0, 100.0, 100.0)),
                    }),
                    _ => Ok(LayoutEffects::default()),
                }
            }
        }

        let mut state = CompositorState::new(Size::new(1920, 1080));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let mut engine = AdversarialLayout {
            target_window: w1,
            focused_events_while_armed: 0,
            armed: false,
        };

        let _ = reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w1 },
            Some(&mut engine),
        );
        let _ = reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w2 },
            Some(&mut engine),
        );
        assert_eq!(state.focused_window(), Some(w2));
        assert_eq!(state.active_workspace(), 1);

        // Arm adversarial layout right before locking: LockSession must skip WindowFocused
        // dispatch, keep focused == None, preserve workspace 1, and emit LockSession +
        // SetKeyboardFocus { id: None }.
        engine.armed = true;
        let lock_fx = reduce_with_layout(&mut state, Action::LockSession, Some(&mut engine));
        assert!(state.is_locked());
        assert_eq!(state.focused_window(), None);
        assert_eq!(state.active_workspace(), 1);
        assert_eq!(engine.focused_events_while_armed, 0);
        assert!(lock_fx.contains(&Effect::LockSession));
        assert!(lock_fx.contains(&Effect::SetKeyboardFocus { id: None }));
        assert!(
            !lock_fx
                .iter()
                .any(|fx| matches!(fx, Effect::SetKeyboardFocus { id: Some(_) }))
        );
        assert!(
            !lock_fx
                .iter()
                .any(|fx| matches!(fx, Effect::CloseWindow { .. }))
        );
        assert!(!state.window(w1).expect("w1").floating);
        assert!(!state.window(w1).expect("w1").fullscreen);
        assert_eq!(state.window(w1).expect("w1").workspace, 1);

        let _ = reduce_with_layout(&mut state, Action::SessionLockConfirmed, Some(&mut engine));

        // Background WindowAdded while locked: adversarial layout effects must all be ignored.
        let w3 = state.allocate_window_id();
        let add_fx = reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w3 },
            Some(&mut engine),
        );
        assert_eq!(state.focused_window(), None);
        assert_eq!(state.active_workspace(), 1);
        assert!(!state.window(w1).expect("w1").floating);
        assert!(!state.window(w1).expect("w1").fullscreen);
        assert_eq!(state.window(w1).expect("w1").workspace, 1);
        assert!(
            !add_fx
                .iter()
                .any(|fx| matches!(fx, Effect::SetKeyboardFocus { id: Some(_) }))
        );
        assert!(
            !add_fx
                .iter()
                .any(|fx| matches!(fx, Effect::CloseWindow { .. }))
        );

        // Background WindowRemoved while locked: adversarial layout effects must all be ignored.
        let remove_fx = reduce_with_layout(
            &mut state,
            Action::WindowRemoved { id: w3 },
            Some(&mut engine),
        );
        assert_eq!(state.focused_window(), None);
        assert_eq!(state.active_workspace(), 1);
        assert!(
            !remove_fx
                .iter()
                .any(|fx| matches!(fx, Effect::SetKeyboardFocus { id: Some(_) }))
        );
        assert!(
            !remove_fx
                .iter()
                .any(|fx| matches!(fx, Effect::CloseWindow { .. }))
        );

        // Background SetFullscreen while locked: never focuses a window or changes workspace.
        let fs_fx = reduce_with_layout(
            &mut state,
            Action::SetFullscreen {
                id: w2,
                fullscreen: true,
            },
            Some(&mut engine),
        );
        assert_eq!(state.focused_window(), None);
        assert_eq!(state.active_workspace(), 1);
        assert!(
            !fs_fx
                .iter()
                .any(|fx| matches!(fx, Effect::SetKeyboardFocus { id: Some(_) }))
        );
    }

    #[test]
    fn session_unlocked_falls_back_when_pre_lock_window_removed_or_workspace_empty() {
        // Case 1: pre_lock_focus window exits while locked, another live window remains.
        let mut state = CompositorState::new(Size::new(1920, 1080));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        assert_eq!(state.focused_window(), Some(w2));

        let _ = reduce(&mut state, Action::LockSession);
        let _ = reduce(&mut state, Action::SessionLockConfirmed);
        let _ = reduce(&mut state, Action::WindowRemoved { id: w2 });
        assert_eq!(state.focused_window(), None);

        let unlock_fallback_fx = reduce(&mut state, Action::SessionUnlocked);
        assert!(!state.is_locked());
        assert_eq!(state.focused_window(), Some(w1));
        assert!(unlock_fallback_fx.contains(&Effect::SetKeyboardFocus { id: Some(w1) }));

        // Case 2: sole remaining window exits while locked -> workspace is empty on unlock,
        // and SessionUnlocked explicitly emits SetKeyboardFocus { id: None }.
        let _ = reduce(&mut state, Action::LockSession);
        let _ = reduce(&mut state, Action::SessionLockConfirmed);
        let _ = reduce(&mut state, Action::WindowRemoved { id: w1 });
        assert!(state.active_workspace_window_order().is_empty());

        let unlock_empty_fx = reduce(&mut state, Action::SessionUnlocked);
        assert!(!state.is_locked());
        assert_eq!(state.focused_window(), None);
        assert!(unlock_empty_fx.contains(&Effect::SetKeyboardFocus { id: None }));
    }

    #[test]
    fn set_fullscreen_while_locked_never_steals_keyboard_focus() {
        let mut state = CompositorState::new(Size::new(1920, 1080));
        let w1 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::LockSession);
        let _ = reduce(&mut state, Action::SessionLockConfirmed);
        assert_eq!(state.focused_window(), None);

        let fs_fx = reduce(
            &mut state,
            Action::SetFullscreen {
                id: w1,
                fullscreen: true,
            },
        );
        assert!(state.window(w1).expect("w1").fullscreen);
        assert_eq!(state.focused_window(), None);
        assert!(
            !fs_fx
                .iter()
                .any(|fx| matches!(fx, Effect::SetKeyboardFocus { id: Some(_) })),
            "SetFullscreen while locked must never emit SetKeyboardFocus(Some(_)), got {fs_fx:?}"
        );
    }

    #[test]
    fn tiled_maximize_and_toggle_maximize_cover_usable_area_without_disturbing_order() {
        let mut state = CompositorState::new(Size::new(1920, 1080));
        let _ = reduce(&mut state, Action::SetTopInset(32));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });

        let w2_tiled_before = state.window(w2).expect("w2").desired_pose.rect;
        assert_eq!(state.window_order(), &[w1, w2]);

        let max_fx = reduce(&mut state, Action::ToggleMaximize);
        let w2_max = state.window(w2).expect("w2");
        assert!(w2_max.maximized);
        assert!(w2_max.configured_maximized);
        assert!(!w2_max.floating);
        assert_eq!(
            w2_max.desired_pose.rect,
            Rect::new(0.0, 32.0, 1920.0, 1048.0)
        );
        assert!(w2_max.desired_pose.z_index >= MAXIMIZED_TILED_Z);
        assert!(w2_max.desired_pose.z_index < FLOATING_BASE_Z);
        assert!(max_fx.contains(&Effect::ConfigureWindow {
            id: w2,
            size: Size::new(1920, 1048),
            activated: true,
            tiled: true,
            fullscreen: false,
            maximized: true,
            suspended: false,
        }));

        // Unmaximizing returns w2 to its exact tiled layout slot and order.
        let unmax_fx = reduce(&mut state, Action::ToggleMaximize);
        let w2_restored = state.window(w2).expect("w2");
        assert!(!w2_restored.maximized);
        assert!(!w2_restored.configured_maximized);
        assert_eq!(w2_restored.desired_pose.rect, w2_tiled_before);
        assert_eq!(state.window_order(), &[w1, w2]);
        assert!(unmax_fx.contains(&Effect::ConfigureWindow {
            id: w2,
            size: Size::new(
                w2_tiled_before.width.round() as i32,
                w2_tiled_before.height.round() as i32,
            ),
            activated: true,
            tiled: true,
            fullscreen: false,
            maximized: false,
            suspended: false,
        }));
    }

    #[test]
    fn floating_maximize_saves_and_restores_pre_maximize_floating_rect() {
        let mut state = CompositorState::new(Size::new(1600, 900));
        let _ = reduce(&mut state, Action::SetTopInset(36));
        let w1 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });

        let original = Rect::new(200.0, 140.0, 720.0, 480.0);
        let _ = reduce(
            &mut state,
            Action::SetFloatingRect {
                id: w1,
                rect: original,
            },
        );
        assert_eq!(state.window(w1).expect("w1").floating_rect, Some(original));

        let max_fx = reduce(
            &mut state,
            Action::SetMaximized {
                id: w1,
                maximized: true,
            },
        );
        let win = state.window(w1).expect("w1");
        assert!(win.floating);
        assert!(win.maximized);
        assert_eq!(win.pre_maximize_floating_rect, Some(original));
        assert_eq!(win.desired_pose.rect, Rect::new(0.0, 36.0, 1600.0, 864.0));
        assert!(win.desired_pose.z_index >= FLOATING_BASE_Z);
        assert!(max_fx.contains(&Effect::ConfigureWindow {
            id: w1,
            size: Size::new(1600, 864),
            activated: true,
            tiled: false,
            fullscreen: false,
            maximized: true,
            suspended: false,
        }));

        // Redundant SetMaximized(true) must not clobber pre_maximize_floating_rect.
        let _ = reduce(
            &mut state,
            Action::SetMaximized {
                id: w1,
                maximized: true,
            },
        );
        assert_eq!(
            state.window(w1).expect("w1").pre_maximize_floating_rect,
            Some(original)
        );

        let unmax_fx = reduce(
            &mut state,
            Action::SetMaximized {
                id: w1,
                maximized: false,
            },
        );
        let restored = state.window(w1).expect("w1");
        assert!(!restored.maximized);
        assert_eq!(restored.pre_maximize_floating_rect, None);
        assert_eq!(restored.floating_rect, Some(original));
        assert_eq!(restored.desired_pose.rect, original);
        assert!(unmax_fx.contains(&Effect::ConfigureWindow {
            id: w1,
            size: Size::new(720, 480),
            activated: true,
            tiled: false,
            fullscreen: false,
            maximized: false,
            suspended: false,
        }));
    }

    #[test]
    fn fullscreen_takes_precedence_over_maximized_and_restores_cleanly() {
        let mut state = CompositorState::new(Size::new(1920, 1080));
        let _ = reduce(&mut state, Action::SetTopInset(40));
        let w1 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });

        let _ = reduce(
            &mut state,
            Action::SetMaximized {
                id: w1,
                maximized: true,
            },
        );
        assert_eq!(
            state.window(w1).expect("w1").desired_pose.rect,
            Rect::new(0.0, 40.0, 1920.0, 1040.0)
        );

        // Fullscreen covers full output including top inset and takes visual precedence.
        let fs_fx = reduce(
            &mut state,
            Action::SetFullscreen {
                id: w1,
                fullscreen: true,
            },
        );
        let win_fs = state.window(w1).expect("w1");
        assert!(win_fs.fullscreen);
        assert!(win_fs.maximized);
        assert!(!win_fs.configured_maximized);
        assert_eq!(
            win_fs.desired_pose.rect,
            Rect::new(0.0, 0.0, 1920.0, 1080.0)
        );
        assert_eq!(win_fs.desired_pose.z_index, FULLSCREEN_Z);
        assert!(fs_fx.contains(&Effect::ConfigureWindow {
            id: w1,
            size: Size::new(1920, 1080),
            activated: true,
            tiled: false,
            fullscreen: true,
            maximized: false,
            suspended: false,
        }));

        // Leaving fullscreen restores maximized usable area cleanly.
        let unfs_fx = reduce(
            &mut state,
            Action::SetFullscreen {
                id: w1,
                fullscreen: false,
            },
        );
        let win_back = state.window(w1).expect("w1");
        assert!(!win_back.fullscreen);
        assert!(win_back.maximized);
        assert!(win_back.configured_maximized);
        assert_eq!(
            win_back.desired_pose.rect,
            Rect::new(0.0, 40.0, 1920.0, 1040.0)
        );
        assert!(unfs_fx.contains(&Effect::ConfigureWindow {
            id: w1,
            size: Size::new(1920, 1040),
            activated: true,
            tiled: true,
            fullscreen: false,
            maximized: true,
            suspended: false,
        }));

        // Re-enter fullscreen then call SetMaximized(true) -> clears fullscreen!
        let _ = reduce(
            &mut state,
            Action::SetFullscreen {
                id: w1,
                fullscreen: true,
            },
        );
        assert!(state.window(w1).expect("w1").fullscreen);
        let _ = reduce(
            &mut state,
            Action::SetMaximized {
                id: w1,
                maximized: true,
            },
        );
        let cleared = state.window(w1).expect("w1");
        assert!(!cleared.fullscreen);
        assert!(cleared.maximized);
        assert_eq!(
            cleared.desired_pose.rect,
            Rect::new(0.0, 40.0, 1920.0, 1040.0)
        );
    }

    #[test]
    fn maximize_uses_owning_output_usable_rect_in_multi_output_setup() {
        let mut state = CompositorState::new(Size::new(1920, 1080));
        let secondary = OutputCoreState {
            id: OutputId(2),
            name: "DP-2".to_owned(),
            logical_rect: Rect::new(1920.0, 0.0, 2560.0, 1440.0),
            scale_120: 120,
            transform: 0,
            insets: OutputInsets::new(36, 0, 0, 0),
            active_workspace: 2,
            prev_workspace: 2,
            mirror_of: None,
            enabled: true,
        };
        let _ = reduce(&mut state, Action::OutputAdded(secondary));
        let _ = reduce(&mut state, Action::FocusOutput { id: OutputId(2) });

        let w_sec = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w_sec });
        let _ = reduce(
            &mut state,
            Action::SetMaximized {
                id: w_sec,
                maximized: true,
            },
        );
        assert_eq!(
            state.window(w_sec).expect("w_sec").desired_pose.rect,
            Rect::new(1920.0, 36.0, 2560.0, 1404.0)
        );
    }

    #[test]
    fn urgency_ignores_focused_visible_window_and_clears_automatically_on_focus() {
        let mut state = CompositorState::new(Size::new(1920, 1080));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        assert_eq!(state.focused_window(), Some(w2));

        // Focused visible window ignores SetUrgent(true).
        let _ = reduce(
            &mut state,
            Action::SetUrgent {
                id: w2,
                urgent: true,
            },
        );
        assert!(!state.window(w2).expect("w2").urgent);
        assert!(!state.workspace_has_urgent(1));

        // Unfocused window on same workspace accepts SetUrgent(true).
        let _ = reduce(
            &mut state,
            Action::SetUrgent {
                id: w1,
                urgent: true,
            },
        );
        assert!(state.window(w1).expect("w1").urgent);
        assert!(state.workspace_has_urgent(1));

        // Focusing w1 automatically clears urgency.
        let _ = reduce(&mut state, Action::FocusWindow { id: w1 });
        assert!(!state.window(w1).expect("w1").urgent);
        assert!(!state.workspace_has_urgent(1));

        // Window on hidden workspace 2 accepts SetUrgent(true) and clears when switching to ws 2.
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        let w3 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w3 });
        let _ = reduce(&mut state, Action::SwitchWorkspace(1));
        assert_eq!(state.active_workspace(), 1);

        let _ = reduce(
            &mut state,
            Action::SetUrgent {
                id: w3,
                urgent: true,
            },
        );
        assert!(state.window(w3).expect("w3").urgent);
        assert!(state.workspace_has_urgent(2));
        assert!(!state.workspace_has_urgent(1));

        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        assert_eq!(state.focused_window(), Some(w3));
        assert!(!state.window(w3).expect("w3").urgent);
        assert!(!state.workspace_has_urgent(2));
    }

    #[test]
    fn toggle_maximize_exits_fullscreen_into_maximized_when_maximized_was_preserved() {
        let mut state = CompositorState::new(Size::new(1920, 1080));
        let _ = reduce(&mut state, Action::SetTopInset(32));
        let w1 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });

        let _ = reduce(
            &mut state,
            Action::SetMaximized {
                id: w1,
                maximized: true,
            },
        );
        let _ = reduce(
            &mut state,
            Action::SetFullscreen {
                id: w1,
                fullscreen: true,
            },
        );
        let win_fs = state.window(w1).expect("w1");
        assert!(win_fs.fullscreen);
        assert!(win_fs.maximized);
        assert!(!win_fs.configured_maximized);

        // ToggleMaximize from fullscreen (even when maximized was preserved) must exit fullscreen
        // into effective maximized state rather than staying fullscreen.
        let fx = reduce(&mut state, Action::ToggleMaximize);
        let win = state.window(w1).expect("w1");
        assert!(!win.fullscreen);
        assert!(win.maximized);
        assert!(win.configured_maximized);
        assert_eq!(win.desired_pose.rect, Rect::new(0.0, 32.0, 1920.0, 1048.0));
        assert!(fx.contains(&Effect::ConfigureWindow {
            id: w1,
            size: Size::new(1920, 1048),
            activated: true,
            tiled: true,
            fullscreen: false,
            maximized: true,
            suspended: false,
        }));
    }

    #[test]
    fn focused_maximized_tiled_window_always_tops_many_unfocused_maximized_tiled_windows() {
        let mut state = CompositorState::new(Size::new(1920, 1080));
        let mut ids = Vec::new();
        for _ in 0..30 {
            let id = state.allocate_window_id();
            let _ = reduce(&mut state, Action::WindowAdded { id });
            let _ = reduce(
                &mut state,
                Action::SetMaximized {
                    id,
                    maximized: true,
                },
            );
            ids.push(id);
        }

        let focused_id = ids[0];
        let _ = reduce(&mut state, Action::FocusWindow { id: focused_id });
        let focused_z = state
            .window(focused_id)
            .expect("focused")
            .desired_pose
            .z_index;
        assert_eq!(focused_z, FLOATING_BASE_Z - 1);

        for &other_id in &ids[1..] {
            let z = state.window(other_id).expect("other").desired_pose.z_index;
            assert!(
                z < focused_z,
                "unfocused maximized tiled window z={z} must be strictly below focused z={focused_z}"
            );
            assert!(z <= FLOATING_BASE_Z - 2);
        }
    }

    #[test]
    fn keyboard_layout_actions_emit_effects_unlocked_and_while_locked() {
        let mut state = CompositorState::new(Size::new(1920, 1080));

        // Unlocked session emits keyboard layout switching effects directly.
        assert_eq!(
            reduce(&mut state, Action::CycleKeyboardLayout { delta: 1 }),
            vec![Effect::CycleKeyboardLayout { delta: 1 }]
        );
        assert_eq!(
            reduce(&mut state, Action::CycleKeyboardLayout { delta: -1 }),
            vec![Effect::CycleKeyboardLayout { delta: -1 }]
        );
        assert_eq!(
            reduce(&mut state, Action::SetKeyboardLayoutIndex(2)),
            vec![Effect::SetKeyboardLayoutIndex(2)]
        );

        // Engage session lock — keyboard layout switching MUST remain allowed so users can pick
        // the right XKB layout to enter their lock password.
        let _ = reduce(&mut state, Action::LockSession);
        let _ = reduce(&mut state, Action::SessionLockConfirmed);
        assert!(state.is_locked());

        assert_eq!(
            reduce(&mut state, Action::CycleKeyboardLayout { delta: 1 }),
            vec![Effect::CycleKeyboardLayout { delta: 1 }]
        );
        assert_eq!(
            reduce(&mut state, Action::SetKeyboardLayoutIndex(0)),
            vec![Effect::SetKeyboardLayoutIndex(0)]
        );
        // Meanwhile, unrelated desktop mutations stay blocked while locked.
        assert!(reduce(&mut state, Action::ToggleLauncher).is_empty());
    }

    #[test]
    fn key_chord_normalizes_xf86_hardware_keysyms_and_aliases() {
        let cases = [
            ("XF86AudioRaiseVolume", "xf86audioraisevolume"),
            ("VolumeUp", "xf86audioraisevolume"),
            ("volumeup", "xf86audioraisevolume"),
            ("XF86AudioLowerVolume", "xf86audiolowervolume"),
            ("VolumeDown", "xf86audiolowervolume"),
            ("XF86AudioMute", "xf86audiomute"),
            ("Mute", "xf86audiomute"),
            ("XF86AudioMicMute", "xf86audiomicmute"),
            ("MicMute", "xf86audiomicmute"),
            ("XF86AudioPlay", "xf86audioplay"),
            ("XF86AudioPause", "xf86audiopause"),
            ("XF86AudioNext", "xf86audionext"),
            ("XF86AudioPrev", "xf86audioprev"),
            ("XF86AudioStop", "xf86audiostop"),
            ("XF86MonBrightnessUp", "xf86monbrightnessup"),
            ("XF86MonBrightnessDown", "xf86monbrightnessdown"),
            ("XF86KbdBrightnessUp", "xf86kbdbrightnessup"),
            ("XF86KbdBrightnessDown", "xf86kbdbrightnessdown"),
            ("XF86ScreenSaver", "xf86screensaver"),
            ("XF86Sleep", "xf86sleep"),
            ("XF86PowerOff", "xf86poweroff"),
        ];

        for (raw, expected) in cases {
            let parsed =
                KeyChord::parse(raw).unwrap_or_else(|err| panic!("failed to parse `{raw}`: {err}"));
            assert_eq!(parsed.key, expected, "unexpected canonical key for `{raw}`");
            assert_eq!(parsed.modifiers, KeyModifiers::default());
        }

        // Alias chords must compare equal to their canonical XKB names.
        assert_eq!(
            KeyChord::parse("VolumeUp"),
            KeyChord::parse("XF86AudioRaiseVolume")
        );
        assert_eq!(
            KeyChord::parse("VolumeDown"),
            KeyChord::parse("XF86AudioLowerVolume")
        );
        assert_eq!(KeyChord::parse("Mute"), KeyChord::parse("XF86AudioMute"));
        assert_eq!(
            KeyChord::parse("MicMute"),
            KeyChord::parse("XF86AudioMicMute")
        );
        // Pause key remains distinct from XF86AudioPause.
        assert_eq!(KeyChord::parse("Pause").expect("Pause").key, "pause");
    }

    #[test]
    fn hardware_and_shell_actions_emit_effects_and_respect_lock_policy() {
        let mut state = CompositorState::new(Size::new(1920, 1080));

        // Unlocked session emits all hardware and shell utility effects.
        assert_eq!(
            reduce(
                &mut state,
                Action::Audio(AudioAction::VolumeStep { delta_pct: 5 })
            ),
            vec![Effect::Audio(AudioAction::VolumeStep { delta_pct: 5 })]
        );
        assert_eq!(
            reduce(&mut state, Action::Audio(AudioAction::ToggleMute)),
            vec![Effect::Audio(AudioAction::ToggleMute)]
        );
        assert_eq!(
            reduce(&mut state, Action::Audio(AudioAction::ToggleMicMute)),
            vec![Effect::Audio(AudioAction::ToggleMicMute)]
        );
        assert_eq!(
            reduce(&mut state, Action::Media(MediaAction::PlayPause)),
            vec![Effect::Media(MediaAction::PlayPause)]
        );
        assert_eq!(
            reduce(
                &mut state,
                Action::Brightness(BrightnessAction::Step {
                    target: BrightnessTarget::Display,
                    delta_pct: 5,
                })
            ),
            vec![Effect::Brightness(BrightnessAction::Step {
                target: BrightnessTarget::Display,
                delta_pct: 5,
            })]
        );
        assert_eq!(
            reduce(
                &mut state,
                Action::Brightness(BrightnessAction::Step {
                    target: BrightnessTarget::Keyboard,
                    delta_pct: -10,
                })
            ),
            vec![Effect::Brightness(BrightnessAction::Step {
                target: BrightnessTarget::Keyboard,
                delta_pct: -10,
            })]
        );
        assert_eq!(
            reduce(
                &mut state,
                Action::Notifications(NotificationAction::ToggleDnd)
            ),
            vec![Effect::Notifications(NotificationAction::ToggleDnd)]
        );
        assert_eq!(
            reduce(&mut state, Action::ToggleBar),
            vec![Effect::ToggleBar]
        );
        assert_eq!(
            reduce(&mut state, Action::OpenPowerMenu),
            vec![Effect::OpenPowerMenu]
        );
        assert_eq!(
            reduce(
                &mut state,
                Action::OpenShellModal {
                    modal_id: "kylver.clipboard".to_owned(),
                    args_json: Some(r#"{"mode":"history"}"#.to_owned()),
                }
            ),
            vec![Effect::OpenShellModal {
                modal_id: "kylver.clipboard".to_owned(),
                args_json: Some(r#"{"mode":"history"}"#.to_owned()),
            }]
        );

        // Engage session lock.
        let _ = reduce(&mut state, Action::LockSession);
        let _ = reduce(&mut state, Action::SessionLockConfirmed);
        assert!(state.is_locked());

        // Shell modals, bar toggle, power menu, and notifications are strictly blocked while locked.
        assert!(reduce(&mut state, Action::ToggleBar).is_empty());
        assert!(reduce(&mut state, Action::OpenPowerMenu).is_empty());
        assert!(
            reduce(
                &mut state,
                Action::OpenShellModal {
                    modal_id: "kylver.clipboard".to_owned(),
                    args_json: None,
                }
            )
            .is_empty()
        );
        assert!(
            reduce(
                &mut state,
                Action::Notifications(NotificationAction::ToggleDnd)
            )
            .is_empty()
        );
        assert!(
            reduce(
                &mut state,
                Action::Notifications(NotificationAction::DismissLatest)
            )
            .is_empty()
        );

        // Hardware audio/media/brightness actions remain permitted by the pure reducer
        // (compositor-level [lockscreen] policy gates them in WP-07-1).
        assert_eq!(
            reduce(&mut state, Action::Audio(AudioAction::ToggleMute)),
            vec![Effect::Audio(AudioAction::ToggleMute)]
        );
        assert_eq!(
            reduce(&mut state, Action::Media(MediaAction::Next)),
            vec![Effect::Media(MediaAction::Next)]
        );
        assert_eq!(
            reduce(
                &mut state,
                Action::Brightness(BrightnessAction::Step {
                    target: BrightnessTarget::Display,
                    delta_pct: -5,
                })
            ),
            vec![Effect::Brightness(BrightnessAction::Step {
                target: BrightnessTarget::Display,
                delta_pct: -5,
            })]
        );
    }

    #[test]
    fn switching_workspaces_deactivates_off_workspace_windows() {
        let mut state = CompositorState::new(Size::new(1000, 600));
        let w1 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let w1_size = state.window(w1).expect("w1").configured_size;
        assert!(state.window(w1).expect("w1").activated);
        assert!(state.window(w1).expect("w1").configured_tiled);
        assert!(!state.window(w1).expect("w1").configured_fullscreen);

        // Switching to an empty workspace must deactivate w1 and preserve its size/tiled/fullscreen.
        let fx = reduce(&mut state, Action::SwitchWorkspace(2));
        assert_eq!(state.active_workspace(), 2);
        assert_eq!(state.focused_window(), None);
        assert!(!state.window(w1).expect("w1").activated);
        assert!(fx.contains(&Effect::ConfigureWindow {
            id: w1,
            size: w1_size,
            activated: false,
            tiled: true,
            fullscreen: false,
            maximized: false,
            suspended: false,
        }));

        // Switching to another empty workspace does not re-emit ConfigureWindow for already-inactive w1.
        let fx_ws3 = reduce(&mut state, Action::SwitchWorkspace(3));
        assert!(
            !fx_ws3
                .iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
        );

        // Add a fullscreen window on ws 3, then leave via FocusWorkspacePrevious -> deactivates while preserving fullscreen.
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        let _ = reduce(
            &mut state,
            Action::SetFullscreen {
                id: w2,
                fullscreen: true,
            },
        );
        let w2_size = state.window(w2).expect("w2").configured_size;
        assert!(state.window(w2).expect("w2").activated);
        assert!(!state.window(w2).expect("w2").configured_tiled);
        assert!(state.window(w2).expect("w2").configured_fullscreen);

        let fx_prev = reduce(&mut state, Action::FocusWorkspacePrevious);
        assert_eq!(state.active_workspace(), 2);
        assert_eq!(state.focused_window(), None);
        assert!(!state.window(w2).expect("w2").activated);
        assert!(fx_prev.contains(&Effect::ConfigureWindow {
            id: w2,
            size: w2_size,
            activated: false,
            tiled: false,
            fullscreen: true,
            maximized: false,
            suspended: false,
        }));

        // Switching back to ws 1 via FocusWorkspaceDelta reactivates w1.
        let fx_back = reduce(&mut state, Action::FocusWorkspaceDelta(-1));
        assert_eq!(state.active_workspace(), 1);
        assert_eq!(state.focused_window(), Some(w1));
        assert!(state.window(w1).expect("w1").activated);
        assert!(fx_back.contains(&Effect::ConfigureWindow {
            id: w1,
            size: w1_size,
            activated: true,
            tiled: true,
            fullscreen: false,
            maximized: false,
            suspended: false,
        }));

        // Switching directly from ws 1 (w1 active) to ws 3 (w2 present) deactivates w1 and activates w2.
        let fx_direct = reduce(&mut state, Action::SwitchWorkspace(3));
        assert!(!state.window(w1).expect("w1").activated);
        assert!(state.window(w2).expect("w2").activated);
        assert!(fx_direct.contains(&Effect::ConfigureWindow {
            id: w1,
            size: w1_size,
            activated: false,
            tiled: true,
            fullscreen: false,
            maximized: false,
            suspended: false,
        }));
        assert!(fx_direct.contains(&Effect::ConfigureWindow {
            id: w2,
            size: w2_size,
            activated: true,
            tiled: false,
            fullscreen: true,
            maximized: false,
            suspended: false,
        }));
    }

    #[test]
    fn moving_focused_window_off_active_workspace_deactivates_it() {
        let mut state = CompositorState::new(Size::new(1000, 600));
        let w1 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let w1_size = state.window(w1).expect("w1").configured_size;
        assert!(state.window(w1).expect("w1").activated);

        // MoveFocusedToWorkspace leaves ws 1 empty and deactivates w1.
        let fx = reduce(&mut state, Action::MoveFocusedToWorkspace(2));
        assert_eq!(state.active_workspace(), 1);
        assert_eq!(state.focused_window(), None);
        assert_eq!(state.window(w1).expect("w1").workspace, 2);
        assert!(!state.window(w1).expect("w1").activated);
        assert!(fx.contains(&Effect::ConfigureWindow {
            id: w1,
            size: w1_size,
            activated: false,
            tiled: true,
            fullscreen: false,
            maximized: false,
            suspended: false,
        }));

        // MoveWindowsToWorkspace moving focused w3 off ws 1 deactivates w3 and activates remaining w2.
        let w2 = state.allocate_window_id();
        let w3 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w3 });
        let w3_size = state.window(w3).expect("w3").configured_size;
        assert_eq!(state.focused_window(), Some(w3));
        assert!(state.window(w3).expect("w3").activated);
        assert!(!state.window(w2).expect("w2").activated);

        let fx_move = reduce(
            &mut state,
            Action::MoveWindowsToWorkspace {
                windows: vec![w3],
                workspace: 2,
            },
        );
        assert_eq!(state.focused_window(), Some(w2));
        assert_eq!(state.window(w3).expect("w3").workspace, 2);
        assert!(!state.window(w3).expect("w3").activated);
        assert!(state.window(w2).expect("w2").activated);
        assert!(fx_move.contains(&Effect::ConfigureWindow {
            id: w3,
            size: w3_size,
            activated: false,
            tiled: true,
            fullscreen: false,
            maximized: false,
            suspended: false,
        }));
        assert!(fx_move.iter().any(|e| matches!(
            e,
            Effect::ConfigureWindow {
                id,
                activated: true,
                ..
            } if *id == w2
        )));
    }

    #[test]
    fn overview_workspace_switch_emits_zero_configure_windows_until_confirmed() {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        let _ = reduce(&mut state, Action::SwitchWorkspace(1));
        let w1_size = state.window(w1).expect("w1").configured_size;
        let w2_size = state.window(w2).expect("w2").configured_size;
        assert!(state.window(w1).expect("w1").activated);
        assert!(!state.window(w2).expect("w2").activated);

        // Open overview and switch to ws 2: zero ConfigureWindow events emitted.
        let open_fx = reduce(&mut state, Action::OpenOverview);
        assert!(
            !open_fx
                .iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
        );
        let ws_fx = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
        assert!(
            !ws_fx
                .iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
        );
        assert!(state.window(w1).expect("w1").activated);

        // Cancel overview -> restores ws 1 with zero ConfigureWindow events.
        let cancel_fx = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Cancel,
            },
        );
        assert!(
            !cancel_fx
                .iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
        );
        assert!(state.window(w1).expect("w1").activated);
        assert!(!state.window(w2).expect("w2").activated);

        // Re-open overview, switch to ws 2, and confirm -> deactivates w1 and activates w2.
        let _ = reduce(&mut state, Action::OpenOverview);
        let ws_fx2 = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
        assert!(
            !ws_fx2
                .iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
        );
        let confirm_fx = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Confirm,
            },
        );
        assert_eq!(state.active_workspace(), 2);
        assert_eq!(state.focused_window(), Some(w2));
        assert!(!state.window(w1).expect("w1").activated);
        assert!(state.window(w2).expect("w2").activated);
        assert!(confirm_fx.contains(&Effect::ConfigureWindow {
            id: w1,
            size: w1_size,
            activated: false,
            tiled: true,
            fullscreen: false,
            maximized: false,
            suspended: false,
        }));
        assert!(confirm_fx.contains(&Effect::ConfigureWindow {
            id: w2,
            size: w2_size,
            activated: true,
            tiled: true,
            fullscreen: false,
            maximized: false,
            suspended: false,
        }));
    }

    #[test]
    fn overview_confirm_and_auto_exit_restore_off_workspace_floating_decorations() {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(
            &mut state,
            Action::SetFloatingRect {
                id: w1,
                rect: Rect::new(120.0, 90.0, 640.0, 420.0),
            },
        );
        let w1_size = state.window(w1).expect("w1").configured_size;
        assert_eq!(
            state.window(w1).expect("w1").desired_pose.decorations,
            DecorationStyle::FloatingTitlebar
        );
        assert!(state.window(w1).expect("w1").activated);
        assert!(!state.window(w1).expect("w1").configured_tiled);

        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        let _ = reduce(&mut state, Action::SwitchWorkspace(1));
        assert_eq!(
            state.window(w1).expect("w1").desired_pose.decorations,
            DecorationStyle::FloatingTitlebar
        );

        // Open overview on ws 1, switch to ws 2, and confirm: w1 must restore FloatingTitlebar
        // before/with deactivation so compositor SSD insets do not spuriously resize the client.
        let open_fx = reduce(&mut state, Action::OpenOverview);
        assert!(
            !open_fx
                .iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
        );
        assert_eq!(
            state.window(w1).expect("w1").desired_pose.decorations,
            DecorationStyle::TilingBorder
        );
        let ws_fx = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
        assert!(
            !ws_fx
                .iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
        );
        let confirm_fx = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Confirm,
            },
        );
        assert!(!state.is_overview_active());
        assert_eq!(state.active_workspace(), 2);
        assert_eq!(
            state.window(w1).expect("w1").desired_pose.decorations,
            DecorationStyle::FloatingTitlebar
        );
        assert!(!state.window(w1).expect("w1").activated);
        assert!(confirm_fx.contains(&Effect::ConfigureWindow {
            id: w1,
            size: w1_size,
            activated: false,
            tiled: false,
            fullscreen: false,
            maximized: false,
            suspended: false,
        }));

        // Return to ws 1, re-open overview, switch to ws 2, remove w2 (overview stays open with
        // w1 still visible from ws 1), then switch to empty ws 3 and confirm -> w1 restores
        // FloatingTitlebar and deactivates.
        let _ = reduce(&mut state, Action::SwitchWorkspace(1));
        assert!(state.window(w1).expect("w1").activated);
        assert_eq!(
            state.window(w1).expect("w1").desired_pose.decorations,
            DecorationStyle::FloatingTitlebar
        );
        let _ = reduce(&mut state, Action::OpenOverview);
        let _ = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
        let remove_fx = reduce(&mut state, Action::WindowRemoved { id: w2 });
        assert!(state.is_overview_active());
        assert!(
            !remove_fx
                .iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
        );
        let _ = reduce(&mut state, Action::SwitchWorkspace(3));
        assert_eq!(state.overview().selected, None);
        let exit_fx = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Confirm,
            },
        );
        assert!(!state.is_overview_active());
        assert_eq!(state.active_workspace(), 3);
        assert_eq!(
            state.window(w1).expect("w1").desired_pose.decorations,
            DecorationStyle::FloatingTitlebar
        );
        assert!(!state.window(w1).expect("w1").activated);
        assert!(exit_fx.contains(&Effect::ConfigureWindow {
            id: w1,
            size: w1_size,
            activated: false,
            tiled: false,
            fullscreen: false,
            maximized: false,
            suspended: false,
        }));
    }

    #[test]
    fn overview_confirm_restores_off_workspace_tab_strip_decorations() {
        struct TabStripLayout;

        impl LayoutEngine for TabStripLayout {
            fn compute(
                &mut self,
                input: &LayoutInput,
            ) -> Result<BTreeMap<WindowId, WindowPose>, String> {
                let mut poses = BTreeMap::new();
                for w in &input.windows {
                    poses.insert(
                        w.id,
                        WindowPose {
                            rect: Rect::new(
                                12.0,
                                12.0,
                                (input.output_size.width - 24).max(1) as f32,
                                (input.output_size.height - 24).max(1) as f32,
                            ),
                            decorations: DecorationStyle::TabStrip,
                            ..WindowPose::default()
                        },
                    );
                }
                Ok(poses)
            }
        }

        let mut engine = TabStripLayout;
        let mut state = CompositorState::new(Size::new(1280, 720));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let _ = reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w1 },
            Some(&mut engine),
        );
        let w1_size = state.window(w1).expect("w1").configured_size;
        assert_eq!(
            state.window(w1).expect("w1").desired_pose.decorations,
            DecorationStyle::TabStrip
        );

        let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut engine));
        let _ = reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w2 },
            Some(&mut engine),
        );
        let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(1), Some(&mut engine));
        assert_eq!(
            state.window(w1).expect("w1").desired_pose.decorations,
            DecorationStyle::TabStrip
        );

        let _ = reduce_with_layout(&mut state, Action::OpenOverview, Some(&mut engine));
        let _ = reduce_with_layout(
            &mut state,
            Action::OverviewSwitchWorkspaceDelta(1),
            Some(&mut engine),
        );
        let confirm_fx = reduce_with_layout(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Confirm,
            },
            Some(&mut engine),
        );
        assert_eq!(state.active_workspace(), 2);
        assert_eq!(
            state.window(w1).expect("w1").desired_pose.decorations,
            DecorationStyle::TabStrip
        );
        assert!(!state.window(w1).expect("w1").activated);
        assert!(confirm_fx.contains(&Effect::ConfigureWindow {
            id: w1,
            size: w1_size,
            activated: false,
            tiled: true,
            fullscreen: false,
            maximized: false,
            suspended: false,
        }));
    }

    #[test]
    fn off_workspace_and_overview_grabs_are_ignored_without_stealing_focus() {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let mut engine = MockStatefulLayout::default();
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();

        let _ = reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w1 },
            Some(&mut engine),
        );
        let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut engine));
        let _ = reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w2 },
            Some(&mut engine),
        );
        assert_eq!(state.active_workspace(), 2);
        assert_eq!(state.focused_window(), Some(w2));

        // BeginMove and BeginResize targeting w1 (on ws 1) while active_workspace == 2 must be
        // ignored completely (no grab, no focus theft, no floating mutation, no DragBegin event).
        engine.events.clear();
        let move_fx = reduce_with_layout(
            &mut state,
            Action::BeginMove {
                window: w1,
                pointer: (200.0, 200.0),
            },
            Some(&mut engine),
        );
        assert!(move_fx.is_empty());
        assert_eq!(state.active_grab(), None);
        assert_eq!(state.focused_window(), Some(w2));
        assert!(engine.events.is_empty());

        let resize_fx = reduce_with_layout(
            &mut state,
            Action::BeginResize {
                window: w1,
                pointer: (200.0, 200.0),
                edges: Some(ResizeEdges::RIGHT),
            },
            Some(&mut engine),
        );
        assert!(resize_fx.is_empty());
        assert_eq!(state.active_grab(), None);
        assert_eq!(state.focused_window(), Some(w2));
        assert!(!state.window(w1).expect("w1").floating);
        assert!(engine.events.is_empty());

        // While overview is active, BeginMove / BeginResize must be ignored even for windows on
        // the active workspace (and after switching workspaces inside overview).
        let _ = reduce_with_layout(&mut state, Action::OpenOverview, Some(&mut engine));
        assert!(state.is_overview_active());
        engine.events.clear();

        let ov_move_fx = reduce_with_layout(
            &mut state,
            Action::BeginMove {
                window: w2,
                pointer: (300.0, 300.0),
            },
            Some(&mut engine),
        );
        let ov_resize_fx = reduce_with_layout(
            &mut state,
            Action::BeginResize {
                window: w2,
                pointer: (300.0, 300.0),
                edges: None,
            },
            Some(&mut engine),
        );
        assert!(ov_move_fx.is_empty());
        assert!(ov_resize_fx.is_empty());
        assert_eq!(state.active_grab(), None);
        assert_eq!(state.focused_window(), Some(w2));
        assert!(engine.events.is_empty());

        // Repro: OpenOverview on ws 1 -> OverviewSwitchWorkspaceDelta(1) to empty ws 3 -> BeginMove(w1).
        let _ = reduce_with_layout(
            &mut state,
            Action::OverviewSwitchWorkspaceDelta(1),
            Some(&mut engine),
        );
        assert_eq!(state.active_workspace(), 3);
        assert_eq!(state.focused_window(), None);
        engine.events.clear();

        let cross_ov_move_fx = reduce_with_layout(
            &mut state,
            Action::BeginMove {
                window: w1,
                pointer: (100.0, 100.0),
            },
            Some(&mut engine),
        );
        assert!(cross_ov_move_fx.is_empty());
        assert_eq!(state.active_grab(), None);
        assert_eq!(state.focused_window(), None);
        assert!(engine.events.is_empty());
    }

    #[test]
    fn off_workspace_and_overview_fullscreen_updates_flag_without_stealing_focus() {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let mut engine = MockStatefulLayout::default();
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();

        let _ = reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w1 },
            Some(&mut engine),
        );
        let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut engine));
        let _ = reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w2 },
            Some(&mut engine),
        );
        assert_eq!(state.active_workspace(), 2);
        assert_eq!(state.focused_window(), Some(w2));

        // Background client w1 on ws 1 requests fullscreen while ws 2 is active:
        // flag updates, but focus stays on w2 and zero effects are emitted.
        let bg_fx = reduce_with_layout(
            &mut state,
            Action::SetFullscreen {
                id: w1,
                fullscreen: true,
            },
            Some(&mut engine),
        );
        assert!(state.window(w1).expect("w1").fullscreen);
        assert_eq!(state.focused_window(), Some(w2));
        assert!(bg_fx.is_empty());

        // LayoutEffects::set_fullscreen targeting off-workspace w1 must also not steal focus.
        let _ = reduce_with_layout(
            &mut state,
            Action::SetFullscreen {
                id: w1,
                fullscreen: false,
            },
            Some(&mut engine),
        );
        assert!(!state.window(w1).expect("w1").fullscreen);
        engine.next_effects = Some(LayoutEffects {
            handled: true,
            set_fullscreen: Some((w1, true)),
            ..LayoutEffects::default()
        });
        let _ = reduce_with_layout(
            &mut state,
            Action::LayoutCommand {
                command: "bg_fullscreen".to_owned(),
                args: BTreeMap::new(),
            },
            Some(&mut engine),
        );
        assert!(state.window(w1).expect("w1").fullscreen);
        assert_eq!(state.focused_window(), Some(w2));

        // Switching back to ws 1 applies fullscreen pose and configures w1 as fullscreen.
        let sw_fx = reduce_with_layout(&mut state, Action::SwitchWorkspace(1), Some(&mut engine));
        assert_eq!(state.focused_window(), Some(w1));
        assert!(sw_fx.contains(&Effect::ConfigureWindow {
            id: w1,
            size: Size::new(1280, 720),
            activated: true,
            tiled: false,
            fullscreen: true,
            maximized: false,
            suspended: false,
        }));

        // Repro with overview active: OpenOverview -> SwitchWorkspace(3) -> SetFullscreen(w1).
        let _ = reduce_with_layout(
            &mut state,
            Action::SetFullscreen {
                id: w1,
                fullscreen: false,
            },
            Some(&mut engine),
        );
        let _ = reduce_with_layout(&mut state, Action::OpenOverview, Some(&mut engine));
        let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(3), Some(&mut engine));
        assert_eq!(state.active_workspace(), 3);
        assert_eq!(state.focused_window(), None);

        let ov_bg_fx = reduce_with_layout(
            &mut state,
            Action::SetFullscreen {
                id: w1,
                fullscreen: true,
            },
            Some(&mut engine),
        );
        assert!(state.window(w1).expect("w1").fullscreen);
        assert_eq!(state.focused_window(), None);
        assert!(ov_bg_fx.is_empty());

        // On-workspace SetFullscreen during overview updates flag without stealing focus or
        // emitting ConfigureWindow, and applies cleanly once overview closes.
        let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut engine));
        let w3 = state.allocate_window_id();
        let _ = reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w3 },
            Some(&mut engine),
        );
        assert_eq!(state.focused_window(), Some(w3));

        let ov_active_fx = reduce_with_layout(
            &mut state,
            Action::SetFullscreen {
                id: w2,
                fullscreen: true,
            },
            Some(&mut engine),
        );
        assert!(state.window(w2).expect("w2").fullscreen);
        assert_eq!(state.focused_window(), Some(w3));
        assert!(ov_active_fx.is_empty());

        let close_fx = reduce_with_layout(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Confirm,
            },
            Some(&mut engine),
        );
        assert!(!state.is_overview_active());
        assert!(close_fx.iter().any(|e| matches!(
            e,
            Effect::ConfigureWindow {
                id,
                size: Size {
                    width: 1280,
                    height: 720,
                },
                fullscreen: true,
                ..
            } if *id == w2
        )));
    }

    #[test]
    fn off_workspace_focus_window_is_ignored_and_overview_set_floating_rect_preserves_size() {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();

        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        assert_eq!(state.active_workspace(), 2);
        assert_eq!(state.focused_window(), Some(w2));

        // Direct FocusWindow for w1 (on ws 1) while ws 2 is active must be ignored.
        let focus_fx = reduce(&mut state, Action::FocusWindow { id: w1 });
        assert!(focus_fx.is_empty());
        assert_eq!(state.focused_window(), Some(w2));

        // SetFloatingRect on an off-workspace window updates its floating rect without affecting
        // active workspace focus or emitting active-workspace effects.
        let off_rect = Rect::new(100.0, 120.0, 500.0, 320.0);
        let off_float_fx = reduce(
            &mut state,
            Action::SetFloatingRect {
                id: w1,
                rect: off_rect,
            },
        );
        assert!(off_float_fx.is_empty());
        assert!(state.window(w1).expect("w1").floating);
        assert_eq!(state.window(w1).expect("w1").floating_rect, Some(off_rect));
        assert_eq!(state.focused_window(), Some(w2));

        // SetFloatingRect during overview must not alter desired_pose.rect or emit ConfigureWindow
        // until overview exits.
        let w2_before = state.window(w2).expect("w2").desired_pose.rect;
        let _ = reduce(&mut state, Action::OpenOverview);
        let target_rect = Rect::new(200.0, 150.0, 480.0, 300.0);
        let ov_float_fx = reduce(
            &mut state,
            Action::SetFloatingRect {
                id: w2,
                rect: target_rect,
            },
        );
        assert!(ov_float_fx.is_empty());
        assert_eq!(
            state.window(w2).expect("w2").desired_pose.rect.width,
            w2_before.width
        );
        assert_eq!(
            state.window(w2).expect("w2").desired_pose.rect.height,
            w2_before.height
        );

        let close_fx = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Confirm,
            },
        );
        assert_eq!(state.window(w2).expect("w2").desired_pose.rect, target_rect);
        assert!(close_fx.iter().any(|e| matches!(
            e,
            Effect::ConfigureWindow {
                id,
                size: Size {
                    width: 480,
                    height: 300,
                },
                tiled: false,
                ..
            } if *id == w2
        )));
    }

    #[test]
    fn move_windows_into_empty_active_workspace_focuses_window_and_emits_keyboard_focus() {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        assert_eq!(state.active_workspace(), 2);
        assert_eq!(state.focused_window(), None);

        let effects = reduce(
            &mut state,
            Action::MoveWindowsToWorkspace {
                windows: vec![w1, w2],
                workspace: 2,
            },
        );

        assert_eq!(state.active_workspace_window_order(), vec![w1, w2]);
        assert_eq!(state.focused_window(), Some(w2));
        assert!(
            effects.contains(&Effect::SetKeyboardFocus { id: Some(w2) }),
            "expected SetKeyboardFocus for newly focused window: {effects:?}"
        );
        assert!(state.window(w2).expect("w2").activated);
        assert!(!state.window(w1).expect("w1").activated);

        // Moving a previously inactive window (`w1`) into an empty active workspace also emits
        // `ConfigureWindow` with `activated: true`.
        let _ = reduce(&mut state, Action::SwitchWorkspace(3));
        assert_eq!(state.focused_window(), None);
        let ws3_effects = reduce(
            &mut state,
            Action::MoveWindowsToWorkspace {
                windows: vec![w1],
                workspace: 3,
            },
        );
        assert_eq!(state.focused_window(), Some(w1));
        assert!(ws3_effects.contains(&Effect::SetKeyboardFocus { id: Some(w1) }));
        assert!(
            ws3_effects.iter().any(|e| matches!(
                e,
                Effect::ConfigureWindow {
                    id,
                    activated: true,
                    ..
                } if *id == w1
            )),
            "expected ConfigureWindow with activated=true for w1: {ws3_effects:?}"
        );

        // Switching back to workspace 2 restores `last_tiled_focus` (`w2`).
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        assert_eq!(state.focused_window(), Some(w2));
    }

    #[test]
    fn move_windows_into_non_empty_active_workspace_preserves_existing_valid_focus() {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let w3 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        let _ = reduce(&mut state, Action::WindowAdded { id: w3 });
        assert_eq!(state.active_workspace(), 2);
        assert_eq!(state.focused_window(), Some(w3));

        let effects = reduce(
            &mut state,
            Action::MoveWindowsToWorkspace {
                windows: vec![w1, w2],
                workspace: 2,
            },
        );

        assert_eq!(state.active_workspace_window_order(), vec![w1, w2, w3]);
        assert_eq!(state.focused_window(), Some(w3));
        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, Effect::SetKeyboardFocus { .. })),
            "moving into a non-empty active workspace with valid focus must not emit SetKeyboardFocus: {effects:?}"
        );
    }

    #[test]
    fn move_windows_into_empty_active_workspace_uses_layout_focus_suggestion_and_handles_floating()
    {
        struct SuggestFirstAddedLayout {
            target_ws: u32,
            suggest: Option<WindowId>,
            focused_events: Vec<(u32, Option<WindowId>, Option<WindowId>)>,
        }

        impl LayoutEngine for SuggestFirstAddedLayout {
            fn compute(&mut self, input: &LayoutInput) -> Result<LayoutOutput, String> {
                MasterFallbackLayout.compute(input)
            }

            fn on_event(
                &mut self,
                workspace: u32,
                event: &LayoutEvent,
                _input: &LayoutInput,
            ) -> Result<LayoutEffects, String> {
                match event {
                    LayoutEvent::WindowAdded { id, .. } if workspace == self.target_ws => {
                        if self.suggest == Some(*id) {
                            return Ok(LayoutEffects {
                                focus: Some(*id),
                                ..LayoutEffects::default()
                            });
                        }
                    }
                    LayoutEvent::WindowFocused { id, prev_id } => {
                        self.focused_events.push((workspace, *id, *prev_id));
                    }
                    _ => {}
                }
                Ok(LayoutEffects::default())
            }
        }

        let mut state = CompositorState::new(Size::new(1280, 720));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let w3 = state.allocate_window_id();
        let mut engine = SuggestFirstAddedLayout {
            target_ws: 2,
            suggest: Some(w1),
            focused_events: Vec::new(),
        };

        let _ = reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w1 },
            Some(&mut engine),
        );
        let _ = reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w2 },
            Some(&mut engine),
        );
        let _ = reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w3 },
            Some(&mut engine),
        );
        let _ = reduce_with_layout(
            &mut state,
            Action::ToggleFloating { id: w3 },
            Some(&mut engine),
        );
        let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(2), Some(&mut engine));
        engine.focused_events.clear();

        let effects = reduce_with_layout(
            &mut state,
            Action::MoveWindowsToWorkspace {
                windows: vec![w1, w2],
                workspace: 2,
            },
            Some(&mut engine),
        );

        assert_eq!(state.focused_window(), Some(w1));
        assert!(effects.contains(&Effect::SetKeyboardFocus { id: Some(w1) }));
        assert_eq!(engine.focused_events, vec![(2, Some(w1), None)]);

        // Moving a floating window into an empty active workspace focuses it and records floating focus.
        let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(3), Some(&mut engine));
        assert_eq!(state.focused_window(), None);
        let float_effects = reduce_with_layout(
            &mut state,
            Action::MoveWindowsToWorkspace {
                windows: vec![w3],
                workspace: 3,
            },
            Some(&mut engine),
        );
        assert_eq!(state.focused_window(), Some(w3));
        assert!(float_effects.contains(&Effect::SetKeyboardFocus { id: Some(w3) }));
        let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(1), Some(&mut engine));
        let _ = reduce_with_layout(&mut state, Action::SwitchWorkspace(3), Some(&mut engine));
        assert_eq!(state.focused_window(), Some(w3));
    }

    #[test]
    fn stash_and_unstash_lifecycle_clears_fullscreen_transfers_focus_and_excludes_from_queries() {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let w3 = state.allocate_window_id();

        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w3 });
        let _ = reduce(&mut state, Action::ToggleFullscreen);
        assert!(state.window(w3).expect("w3").fullscreen);
        assert!(state.has_active_fullscreen());
        assert_eq!(state.focused_window(), Some(w3));

        // Stashing focused fullscreen w3 clears fullscreen, transfers focus, excludes from queries,
        // and emits EvaluateWindowStashSuspend.
        let stash_fx = reduce(&mut state, Action::StashFocused);
        let w3_state = state.window(w3).expect("w3");
        assert!(w3_state.stashed);
        assert!(!w3_state.fullscreen);
        assert!(!w3_state.activated);
        assert_eq!(w3_state.stash_origin_workspace, Some(1));
        assert_eq!(state.stashed_window_order(), vec![w3]);
        assert!(state.is_window_stashed(w3));
        assert_eq!(state.stash_len(), 1);
        assert!(stash_fx.contains(&Effect::EvaluateWindowStashSuspend { id: w3 }));
        assert!(!state.has_active_fullscreen());
        assert!(!state.has_fullscreen_on_output(OutputId::DEFAULT));
        assert_eq!(state.focused_window(), Some(w2));
        assert_eq!(state.workspace_window_order(1), vec![w1, w2]);
        assert_eq!(state.active_workspace_window_order(), vec![w1, w2]);
        assert!(!state.windows_back_to_front().iter().any(|w| w.id == w3));
        assert!(
            !state
                .windows_back_to_front_on_output(OutputId::DEFAULT)
                .iter()
                .any(|w| w.id == w3)
        );
        let summaries = state.workspace_summaries(3);
        assert_eq!(summaries[0].window_count, 2);

        // Normal focus navigation & direct focus/fullscreen/float/grab ignore stashed w3.
        let _ = reduce(&mut state, Action::FocusNext);
        assert_eq!(state.focused_window(), Some(w1));
        let _ = reduce(&mut state, Action::FocusNext);
        assert_eq!(state.focused_window(), Some(w2));
        let _ = reduce(&mut state, Action::FocusPrev);
        assert_eq!(state.focused_window(), Some(w1));
        assert!(reduce(&mut state, Action::FocusWindow { id: w3 }).is_empty());
        assert_eq!(state.focused_window(), Some(w1));
        let _ = reduce(
            &mut state,
            Action::SetFullscreen {
                id: w3,
                fullscreen: true,
            },
        );
        assert!(!state.window(w3).expect("w3").fullscreen);
        let _ = reduce(&mut state, Action::ToggleFloating { id: w3 });
        assert!(!state.window(w3).expect("w3").floating);

        // Host suspend state feedback updates mirror + configured_suspended, even while locked.
        let _ = reduce(
            &mut state,
            Action::WindowSuspendStateChanged {
                id: w3,
                state: StashSuspendState::WaylandSuspended,
            },
        );
        assert_eq!(
            state.window(w3).expect("w3").stash_suspend_state,
            StashSuspendState::WaylandSuspended
        );
        assert!(state.window(w3).expect("w3").configured_suspended);

        // Locked session blocks stash/unstash mutations while allowing suspend state feedback.
        let _ = reduce(&mut state, Action::LockSession);
        assert!(reduce(&mut state, Action::StashFocused).is_empty());
        assert!(reduce(&mut state, Action::StashWindow(w1)).is_empty());
        assert!(
            reduce(
                &mut state,
                Action::UnstashWindow {
                    id: w3,
                    target_workspace: 1,
                },
            )
            .is_empty()
        );
        let _ = reduce(
            &mut state,
            Action::WindowSuspendStateChanged {
                id: w3,
                state: StashSuspendState::ProcessFrozen,
            },
        );
        assert_eq!(
            state.window(w3).expect("w3").stash_suspend_state,
            StashSuspendState::ProcessFrozen
        );
        let _ = reduce(&mut state, Action::SessionUnlocked);

        // Unstash w3 into workspace 1: removes from stash_order, inserts at primary slot 0
        // (shifting w1 from slot 0 -> slot 1, preserving w2 at slot 2), emits ResumeStashedWindow
        // and ConfigureWindow with suspended: false, and focuses w3.
        let unstash_fx = reduce(
            &mut state,
            Action::UnstashWindow {
                id: w3,
                target_workspace: 1,
            },
        );
        assert!(!state.is_window_stashed(w3));
        assert!(state.stashed_window_order().is_empty());
        assert_eq!(state.stash_len(), 0);
        assert_eq!(state.window(w3).expect("w3").stash_origin_workspace, None);
        assert_eq!(
            state.window(w3).expect("w3").stash_suspend_state,
            StashSuspendState::Active
        );
        assert!(!state.window(w3).expect("w3").configured_suspended);
        assert_eq!(state.workspace_window_order(1), vec![w3, w1, w2]);
        assert_eq!(state.focused_window(), Some(w3));
        assert!(unstash_fx.contains(&Effect::ResumeStashedWindow { id: w3 }));
        assert!(unstash_fx.iter().any(|fx| matches!(
            fx,
            Effect::ConfigureWindow {
                id,
                activated: true,
                suspended: false,
                ..
            } if *id == w3
        )));

        // Removing a stashed window cleans up `stash_order` cleanly.
        let _ = reduce(&mut state, Action::StashWindow(w2));
        assert_eq!(state.stashed_window_order(), vec![w2]);
        let _ = reduce(&mut state, Action::WindowRemoved { id: w2 });
        assert!(state.stashed_window_order().is_empty());
        assert!(state.window(w2).is_none());
    }

    #[test]
    fn stash_emits_window_removed_and_unstash_emits_window_added_to_layout_engine() {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let mut engine = MockStatefulLayout::default();
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();

        let _ = reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w1 },
            Some(&mut engine),
        );
        let _ = reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w2 },
            Some(&mut engine),
        );
        let _ = reduce_with_layout(
            &mut state,
            Action::WindowMetadataChanged {
                id: w2,
                app_id: "foot".to_owned(),
                title: "Shell".to_owned(),
            },
            Some(&mut engine),
        );
        engine.events.clear();

        // Stashing w2 must explicitly deliver LayoutEvent::WindowRemoved { id: w2 } to ws 1.
        let stash_fx = reduce_with_layout(&mut state, Action::StashFocused, Some(&mut engine));
        assert!(stash_fx.contains(&Effect::EvaluateWindowStashSuspend { id: w2 }));
        assert!(
            engine
                .events
                .contains(&(1, LayoutEvent::WindowRemoved { id: w2 })),
            "stashing must deliver WindowRemoved to the origin workspace layout engine: {:?}",
            engine.events
        );

        // Removing an already-stashed window must NOT re-emit WindowRemoved to the old workspace.
        let w3 = state.allocate_window_id();
        let _ = reduce_with_layout(
            &mut state,
            Action::WindowAdded { id: w3 },
            Some(&mut engine),
        );
        let _ = reduce_with_layout(&mut state, Action::StashWindow(w3), Some(&mut engine));
        engine.events.clear();
        let _ = reduce_with_layout(
            &mut state,
            Action::WindowRemoved { id: w3 },
            Some(&mut engine),
        );
        assert!(
            !engine
                .events
                .contains(&(1, LayoutEvent::WindowRemoved { id: w3 })),
            "destroying a stashed window must not duplicate WindowRemoved: {:?}",
            engine.events
        );

        // Unstashing w2 into ws 1 must deliver WindowAdded + WindowFocused to ws 1.
        engine.events.clear();
        let unstash_fx = reduce_with_layout(
            &mut state,
            Action::UnstashWindow {
                id: w2,
                target_workspace: 1,
            },
            Some(&mut engine),
        );
        assert!(unstash_fx.contains(&Effect::ResumeStashedWindow { id: w2 }));
        assert!(
            engine.events.contains(&(
                1,
                LayoutEvent::WindowAdded {
                    id: w2,
                    app_id: "foot".to_owned(),
                    title: "Shell".to_owned(),
                }
            )),
            "unstashing must deliver WindowAdded to destination workspace layout engine: {:?}",
            engine.events
        );
        assert!(
            engine.events.iter().any(|(ws, ev)| *ws == 1
                && matches!(ev, LayoutEvent::WindowFocused { id: Some(id), .. } if *id == w2)),
            "unstashing must deliver WindowFocused for the unstashed window: {:?}",
            engine.events
        );
    }

    #[test]
    fn confirm_focuses_normal_window_in_place_while_pull_and_stash_confirm_promote_slot_zero() {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let _ = reduce(
            &mut state,
            Action::SetAvailableLayouts {
                layouts: vec![
                    DEFAULT_LAYOUT_ID.to_owned(),
                    "kylver.dwindle".to_owned(),
                    FLOATING_LAYOUT_ID.to_owned(),
                    SCROLL_LAYOUT_ID.to_owned(),
                ],
                default_layout: "kylver.dwindle".to_owned(),
            },
        );
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let w3 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w3 });
        assert_eq!(state.workspace_window_order(1), vec![w1, w2, w3]);

        // 1. Enter (Confirm) on normal window w3 focuses w3 IN PLACE without rearranging slot 0!
        let _ = reduce(&mut state, Action::OpenOverview);
        let _ = reduce(&mut state, Action::OverviewSelectWindow(w2));
        let _ = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Confirm,
            },
        );
        assert_eq!(state.focused_window(), Some(w2));
        assert_eq!(
            state.workspace_window_order(1),
            vec![w1, w2, w3],
            "Confirm on normal window must focus in place without promoting to slot 0"
        );

        // 2. Shift+Enter (PullToCurrent) on normal window w3 inserts w3 at slot 0, shifting old
        // slot 0 (w1) to slot 1 and preserving relative order of remaining tiled windows (w2).
        let _ = reduce(&mut state, Action::OpenOverview);
        let _ = reduce(&mut state, Action::OverviewSelectWindow(w3));
        let _ = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::PullToCurrent,
            },
        );
        assert_eq!(state.focused_window(), Some(w3));
        assert_eq!(
            state.workspace_window_order(1),
            vec![w3, w1, w2],
            "PullToCurrent must insert at slot 0 shifting previous primary to slot 1"
        );

        // 3. Stash w2, then Confirm (Enter) on stashed w2 in overview: unstashes, emits
        // ResumeStashedWindow, pulls into origin_workspace, and promotes to slot 0!
        let _ = reduce(&mut state, Action::StashWindow(w2));
        assert_eq!(state.workspace_window_order(1), vec![w3, w1]);
        let _ = reduce(&mut state, Action::OpenOverview);
        assert!(state.overview().items.contains(&w2));
        let _ = reduce(&mut state, Action::OverviewSelectWindow(w2));
        let stash_confirm_fx = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Confirm,
            },
        );
        assert!(stash_confirm_fx.contains(&Effect::ResumeStashedWindow { id: w2 }));
        assert!(!state.is_window_stashed(w2));
        assert_eq!(state.focused_window(), Some(w2));
        assert_eq!(
            state.workspace_window_order(1),
            vec![w2, w3, w1],
            "Confirm on stashed window must unstash, pull, and promote to slot 0"
        );

        // 4. Floating windows remain floating == true and raise to top of floating z-order without
        // disturbing tiled slot ordering on both Confirm and PullToCurrent / Unstash.
        let f1 = state.allocate_window_id();
        let f2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: f1 });
        let _ = reduce(
            &mut state,
            Action::SetFloatingRect {
                id: f1,
                rect: Rect::new(100.0, 100.0, 400.0, 300.0),
            },
        );
        let _ = reduce(&mut state, Action::WindowAdded { id: f2 });
        let _ = reduce(
            &mut state,
            Action::SetFloatingRect {
                id: f2,
                rect: Rect::new(150.0, 150.0, 400.0, 300.0),
            },
        );
        let _ = reduce(&mut state, Action::OpenOverview);
        let _ = reduce(&mut state, Action::OverviewSelectWindow(f1));
        let _ = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Confirm,
            },
        );
        assert!(state.window(f1).expect("f1").floating);
        assert_eq!(state.focused_window(), Some(f1));
        assert!(
            state.window(f1).expect("f1").desired_pose.z_index
                > state.window(f2).expect("f2").desired_pose.z_index
        );
        let tiled_order: Vec<WindowId> = state
            .workspace_window_order(1)
            .into_iter()
            .filter(|id| !state.window(*id).expect("w").floating)
            .collect();
        assert_eq!(tiled_order, vec![w2, w3, w1]);
    }

    #[test]
    fn overview_multimonitor_confirm_pull_and_cancel_with_floating_clamp() {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let _ = reduce(&mut state, Action::SetTopInset(32));
        let out1 = OutputId::DEFAULT;
        let out2 = OutputId(2);
        let mut out2_spec = make_output(2, "DP-2", 1280.0, 0.0, 1920.0, 1080.0, 2);
        out2_spec.insets = OutputInsets::new(32, 0, 0, 0);
        let _ = reduce(&mut state, Action::OutputAdded(out2_spec));

        // Add w1 (ws 1 on out1), then add w2 & w3 + floating f2 on ws 2 (out2).
        let w1 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });

        let _ = reduce(&mut state, Action::FocusOutput { id: out2 });
        let w2 = state.allocate_window_id();
        let w3 = state.allocate_window_id();
        let f2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w3 });
        let _ = reduce(&mut state, Action::WindowAdded { id: f2 });
        let _ = reduce(
            &mut state,
            Action::SetFloatingRect {
                id: f2,
                // Placed near bottom-right of 1920x1080 out2 (well outside 1280x720 out1).
                rect: Rect::new(2600.0, 700.0, 600.0, 350.0),
            },
        );
        let _ = reduce(&mut state, Action::FocusOutput { id: out1 });
        assert_eq!(state.focused_output(), out1);
        assert_eq!(state.active_workspace(), 1);
        assert_eq!(state.focused_window(), Some(w1));

        // 1. Open overview on out1, preview ws 2 (out2), then Cancel -> stays on out1/ws 1/w1.
        let _ = reduce(&mut state, Action::OpenOverview);
        let _ = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
        assert_eq!(state.overview().workspace, 2);
        assert_eq!(state.focused_output(), out1);
        let _ = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Cancel,
            },
        );
        assert_eq!(state.focused_output(), out1);
        assert_eq!(state.active_workspace(), 1);
        assert_eq!(state.focused_window(), Some(w1));
        assert_eq!(state.workspace_window_order(2), vec![w2, w3, f2]);

        // 2. Open overview on out1, preview ws 2, select w3, and Confirm -> switches focus to
        // out2 / ws 2 and focuses w3 IN PLACE (w2 remains slot 0!).
        let _ = reduce(&mut state, Action::OpenOverview);
        let _ = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
        let _ = reduce(&mut state, Action::OverviewSelectWindow(w3));
        let confirm_fx = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Confirm,
            },
        );
        assert!(confirm_fx.contains(&Effect::OutputFocusChanged { output: out2 }));
        assert_eq!(state.focused_output(), out2);
        assert_eq!(state.active_workspace(), 2);
        assert_eq!(state.focused_window(), Some(w3));
        assert_eq!(state.workspace_window_order(2), vec![w2, w3, f2]);

        // 3. Return to out1, open overview, preview ws 2, select floating f2, and PullToCurrent ->
        // pulls f2 to out1/ws 1, keeps floating == true, and clamps floating_rect into out1's
        // usable area (0..1280, 32..720).
        let _ = reduce(&mut state, Action::FocusOutput { id: out1 });
        let _ = reduce(&mut state, Action::OpenOverview);
        let _ = reduce(&mut state, Action::OverviewSwitchWorkspaceDelta(1));
        let _ = reduce(&mut state, Action::OverviewSelectWindow(f2));
        let _ = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::PullToCurrent,
            },
        );
        assert_eq!(state.focused_output(), out1);
        assert_eq!(state.active_workspace(), 1);
        assert_eq!(state.focused_window(), Some(f2));
        let f2_win = state.window(f2).expect("f2");
        assert_eq!(f2_win.workspace, 1);
        assert!(f2_win.floating);
        let rect = f2_win.floating_rect.expect("clamped floating rect");
        assert!(rect.x >= 0.0 && rect.x + rect.width <= 1280.0);
        assert!(rect.y >= 32.0 && rect.y + rect.height <= 720.0);

        // 4. Stashed windows are excluded from OutputRemoved workspace migration, and unstashing
        //    a stashed floating window after its origin output was removed clamps its floating
        //    rect (and pre_maximize_floating_rect) cleanly into the destination output's usable area.
        let _ = reduce(&mut state, Action::FocusOutput { id: out2 });
        let f_stash = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: f_stash });
        let _ = reduce(
            &mut state,
            Action::SetFloatingRect {
                id: f_stash,
                rect: Rect::new(2600.0, 700.0, 600.0, 350.0),
            },
        );
        let _ = reduce(
            &mut state,
            Action::SetMaximized {
                id: f_stash,
                maximized: true,
            },
        );
        let _ = reduce(&mut state, Action::StashWindow(f_stash));
        let _ = reduce(&mut state, Action::StashWindow(w2));
        let _ = reduce(&mut state, Action::OutputRemoved { id: out2 });
        assert!(state.is_window_stashed(w2));
        assert!(state.is_window_stashed(f_stash));
        assert!(!state.workspace_window_order(1).contains(&w2));
        assert!(!state.workspace_window_order(2).contains(&w2));

        // Now ws 2 was reassigned to out1 (`src_output == dest_output == out1`), yet f_stash's
        // saved rects still have out2's coordinates (x >= 1280). Unstashing onto ws 1 must clamp
        // both `floating_rect` and `pre_maximize_floating_rect` cleanly inside out1's usable area!
        let _ = reduce(
            &mut state,
            Action::UnstashWindow {
                id: f_stash,
                target_workspace: 1,
            },
        );
        let unstashed = state.window(f_stash).expect("f_stash");
        assert!(!unstashed.stashed);
        assert!(unstashed.floating);
        let f_rect = unstashed.floating_rect.expect("clamped floating rect");
        assert!(
            f_rect.x >= 0.0 && f_rect.x + f_rect.width <= 1280.0,
            "floating_rect X out of out1 usable bounds: {f_rect:?}"
        );
        assert!(
            f_rect.y >= 32.0 && f_rect.y + f_rect.height <= 720.0,
            "floating_rect Y out of out1 usable bounds: {f_rect:?}"
        );
        let pre_rect = unstashed
            .pre_maximize_floating_rect
            .expect("clamped pre_maximize_floating_rect");
        assert!(
            pre_rect.x >= 0.0 && pre_rect.x + pre_rect.width <= 1280.0,
            "pre_maximize_floating_rect X out of out1 usable bounds: {pre_rect:?}"
        );
        assert!(
            pre_rect.y >= 32.0 && pre_rect.y + pre_rect.height <= 720.0,
            "pre_maximize_floating_rect Y out of out1 usable bounds: {pre_rect:?}"
        );
    }

    #[test]
    fn toggle_overview_cancels_without_rearranging_and_opens_on_empty_desktop() {
        let mut state = CompositorState::new(Size::new(1280, 720));

        // 0-window desktop: Mod+O opens cleanly and stays open until toggled/cancelled.
        let open_empty_fx = reduce(&mut state, Action::ToggleOverview);
        assert!(state.is_overview_active());
        assert!(state.overview().items.is_empty());
        assert_eq!(state.overview().selected, None);
        assert!(
            !open_empty_fx
                .iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
        );
        let close_empty_fx = reduce(&mut state, Action::ToggleOverview);
        assert!(!state.is_overview_active());
        assert!(
            !close_empty_fx
                .iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
        );

        // With 3 windows: Mod+O opens, selecting w2 and pressing Mod+O again CANCELS back to
        // origin_window (w3) without rearranging slot 0 and with zero ConfigureWindow effects.
        let w1 = state.allocate_window_id();
        let w2 = state.allocate_window_id();
        let w3 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        let _ = reduce(&mut state, Action::WindowAdded { id: w3 });
        assert_eq!(state.focused_window(), Some(w3));
        assert_eq!(state.workspace_window_order(1), vec![w1, w2, w3]);

        let _ = reduce(&mut state, Action::ToggleOverview);
        assert!(state.is_overview_active());
        let _ = reduce(&mut state, Action::OverviewSelectWindow(w2));
        assert_eq!(state.overview().selected, Some(w2));
        let cancel_fx = reduce(&mut state, Action::ToggleOverview);
        assert!(!state.is_overview_active());
        assert_eq!(state.focused_window(), Some(w3));
        assert_eq!(state.workspace_window_order(1), vec![w1, w2, w3]);
        assert!(
            !cancel_fx
                .iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
        );

        // ToggleStashSelectedInOverview stashes and unstashes while staying in overview with zero
        // ConfigureWindow effects.
        let _ = reduce(&mut state, Action::OpenOverview);
        let _ = reduce(&mut state, Action::OverviewSelectWindow(w2));
        let stash_ov_fx = reduce(&mut state, Action::ToggleStashSelectedInOverview);
        assert!(state.is_overview_active());
        assert!(state.is_window_stashed(w2));
        assert!(stash_ov_fx.contains(&Effect::EvaluateWindowStashSuspend { id: w2 }));
        assert!(
            !stash_ov_fx
                .iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
        );

        let unstash_ov_fx = reduce(&mut state, Action::ToggleStashSelectedInOverview);
        assert!(state.is_overview_active());
        assert!(!state.is_window_stashed(w2));
        assert!(unstash_ov_fx.contains(&Effect::ResumeStashedWindow { id: w2 }));
        assert!(
            !unstash_ov_fx
                .iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
        );
    }

    #[test]
    fn global_overview_sections_order_empty_origin_and_2d_spatial_navigation_with_column_affinity()
    {
        // 1920x1080 -> 5 columns per row.
        // WS 1: 4 windows (row 0: [w1, w2, w3, w4])
        // WS 2: empty origin workspace (still shown as empty placeholder with ACTIVE badge!)
        // WS 3: 1 window (row 0: [w5])
        // WS 4: 4 windows (row 0: [w6, w7, w8, w9])
        // STASH: 2 windows (row 0: [w10, w11])
        let mut state = CompositorState::new(Size::new(1920, 1080));
        let add = |st: &mut CompositorState, ws: u32, title: &str| {
            let _ = reduce(st, Action::SwitchWorkspace(ws));
            let id = st.allocate_window_id();
            let _ = reduce(st, Action::WindowAdded { id });
            let _ = reduce(
                st,
                Action::WindowMetadataChanged {
                    id,
                    app_id: "foot".to_owned(),
                    title: title.to_owned(),
                },
            );
            id
        };

        let w1 = add(&mut state, 1, "W1");
        let w2 = add(&mut state, 1, "W2");
        let w3 = add(&mut state, 1, "W3");
        let w4 = add(&mut state, 1, "W4");
        let w5 = add(&mut state, 3, "W5");
        let w6 = add(&mut state, 4, "W6");
        let w7 = add(&mut state, 4, "W7");
        let w8 = add(&mut state, 4, "W8");
        let w9 = add(&mut state, 4, "W9");
        let w10 = add(&mut state, 5, "S1");
        let w11 = add(&mut state, 5, "S2");
        let _ = reduce(&mut state, Action::StashWindow(w10));
        let _ = reduce(&mut state, Action::StashWindow(w11));

        // Switch to empty WS 2 and open overview!
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        let open_fx = reduce(&mut state, Action::OpenOverview);
        assert!(
            !open_fx
                .iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
        );

        let ov = state.overview();
        assert!(ov.active);
        // Sections: WS 1, WS 2 (empty ACTIVE), WS 3, WS 4, STASH (WS 5 omitted because empty & not origin!)
        assert_eq!(ov.sections.len(), 5);
        assert_eq!(ov.sections[0].label, "WORKSPACE 1");
        assert!(!ov.sections[0].is_empty_placeholder);
        assert_eq!(ov.sections[1].label, "WORKSPACE 2");
        assert_eq!(ov.sections[1].badge.as_deref(), Some("ACTIVE"));
        assert!(ov.sections[1].is_empty_placeholder);
        assert_eq!(ov.sections[2].label, "WORKSPACE 3");
        assert_eq!(ov.sections[3].label, "WORKSPACE 4");
        assert_eq!(ov.sections[4].label, "STASH");

        // Select w4 (WS 1, col 3), then press Down -> lands on w5 (WS 3, col 0), preserving
        // preferred_col = 3, then press Down again -> lands back on col 3 (w9 in WS 4)!
        let _ = reduce(&mut state, Action::OverviewSelectWindow(w4));
        assert_eq!(state.overview().preferred_col, Some(3));
        let cam_ws1 = state.overview().camera_y;

        let _ = reduce(
            &mut state,
            Action::OverviewMoveSelection(OverviewDirection::Down),
        );
        assert_eq!(state.overview().selected, Some(w5));
        assert_eq!(state.overview().preferred_col, Some(3));
        assert!(state.overview().camera_y > cam_ws1);

        let _ = reduce(
            &mut state,
            Action::OverviewMoveSelection(OverviewDirection::Down),
        );
        assert_eq!(
            state.overview().selected,
            Some(w9),
            "preferred_col=3 must be preserved across the 1-item intermediate section"
        );
        assert_eq!(state.overview().preferred_col, Some(3));

        // Down into STASH (2 items -> clamped to col 1 = w11), preferred_col still 3!
        let _ = reduce(
            &mut state,
            Action::OverviewMoveSelection(OverviewDirection::Down),
        );
        assert_eq!(state.overview().selected, Some(w11));
        assert_eq!(state.overview().preferred_col, Some(3));

        // Manual vertical scroll sets `manual_scroll = true`; OverviewJumpSection(-1) jumps to
        // WS 4 col 3 (w9) and clears `manual_scroll = false`!
        let _ = reduce(&mut state, Action::OverviewScrollY(-200.0));
        assert!(state.overview().manual_scroll);
        let _ = reduce(&mut state, Action::OverviewJumpSection(-1));
        assert!(!state.overview().manual_scroll);
        assert_eq!(state.overview().selected, Some(w9));

        // Left/Right step linearly in reading order, updating preferred_col, and clamp at ends.
        let _ = reduce(
            &mut state,
            Action::OverviewMoveSelection(OverviewDirection::Left),
        );
        assert_eq!(state.overview().selected, Some(w8));
        assert_eq!(state.overview().preferred_col, Some(2));
        let _ = reduce(&mut state, Action::OverviewSelectWindow(w1));
        let _ = reduce(
            &mut state,
            Action::OverviewMoveSelection(OverviewDirection::Left),
        );
        assert_eq!(state.overview().selected, Some(w1));
        let _ = reduce(&mut state, Action::OverviewSelectWindow(w11));
        let _ = reduce(
            &mut state,
            Action::OverviewMoveSelection(OverviewDirection::Right),
        );
        assert_eq!(state.overview().selected, Some(w11));
        // Silence unused bindings check
        assert!(state.window(w2).is_some() && state.window(w3).is_some());
        assert!(state.window(w6).is_some() && state.window(w7).is_some());
        assert!(state.window(w10).is_some());
    }

    #[test]
    fn ghost_app_cards_trigger_on_weak_or_empty_window_match_and_emit_launch_desktop_app() {
        let mut state = CompositorState::new(Size::new(1600, 900));
        let w_weak = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w_weak });
        let _ = reduce(
            &mut state,
            Action::WindowMetadataChanged {
                id: w_weak,
                app_id: "org.mozilla.firefox".to_owned(),
                title: "GitHub - issue merge pr".to_owned(),
            },
        );
        let w_stash = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w_stash });
        let _ = reduce(
            &mut state,
            Action::WindowMetadataChanged {
                id: w_stash,
                app_id: "foot".to_owned(),
                title: "Terminal".to_owned(),
            },
        );
        let _ = reduce(&mut state, Action::StashWindow(w_stash));

        let catalog = vec![
            AppCatalogEntry {
                desktop_id: "org.gimp.GIMP".to_owned(),
                name: "GIMP".to_owned(),
                generic_name: "Image Editor".to_owned(),
                app_id: "gimp".to_owned(),
                keywords: vec!["photo".to_owned()],
                exec_basename: "gimp".to_owned(),
                icon_name: "gimp".to_owned(),
                icon_path: None,
                pinned: false,
                recent_rank: 10,
            },
            AppCatalogEntry {
                desktop_id: "firefox".to_owned(),
                name: "Firefox".to_owned(),
                generic_name: "Web Browser".to_owned(),
                app_id: "org.mozilla.firefox".to_owned(),
                keywords: vec!["browser".to_owned()],
                exec_basename: "firefox".to_owned(),
                icon_name: "firefox".to_owned(),
                icon_path: None,
                pinned: true,
                recent_rank: 50,
            },
        ];
        let _ = reduce(&mut state, Action::SyncAppCatalog(catalog));
        assert_eq!(state.app_catalog().len(), 2);

        let _ = reduce(&mut state, Action::OpenOverview);
        assert!(!state.overview().sections.is_empty());

        // 1. Typing "gimp": w_weak is a weak match (< 300) -> ghost card prepended at index 0 &
        //    auto-selected, weak window placed at index 1, sections hidden!
        let filter_fx = reduce(&mut state, Action::OverviewSetFilter("gimp".to_owned()));
        assert!(
            !filter_fx
                .iter()
                .any(|e| matches!(e, Effect::ConfigureWindow { .. }))
        );
        assert!(state.overview().sections.is_empty());
        assert_eq!(
            state.overview().filtered_items,
            vec![
                OverviewItemId::GhostApp("org.gimp.GIMP".to_owned()),
                OverviewItemId::Window(w_weak),
            ]
        );
        assert_eq!(
            state.overview().selected_item,
            Some(OverviewItemId::GhostApp("org.gimp.GIMP".to_owned()))
        );
        assert_eq!(state.overview().selected, None);

        // ToggleStashSelectedInOverview is a strict no-op on a ghost card.
        let stash_noop = reduce(&mut state, Action::ToggleStashSelectedInOverview);
        assert!(stash_noop.is_empty());

        // Right / Down steps to the weak window match, Left / Up steps back to ghost 0.
        let _ = reduce(
            &mut state,
            Action::OverviewMoveSelection(OverviewDirection::Down),
        );
        assert_eq!(state.overview().selected, Some(w_weak));
        let _ = reduce(
            &mut state,
            Action::OverviewMoveSelection(OverviewDirection::Up),
        );
        assert_eq!(
            state.overview().selected_item,
            Some(OverviewItemId::GhostApp("org.gimp.GIMP".to_owned()))
        );

        // Strong window match ("firefox" >= 300) suppresses ghost cards completely!
        let _ = reduce(&mut state, Action::OverviewSetFilter("firefox".to_owned()));
        assert_eq!(
            state.overview().filtered_items,
            vec![OverviewItemId::Window(w_weak)]
        );
        assert_eq!(state.overview().selected, Some(w_weak));
        assert_eq!(
            state.overview().cards[0].origin_badge.as_deref(),
            Some("WS 1")
        );

        // Clearing filter restores multi-workspace vertical grid with dividers.
        let _ = reduce(&mut state, Action::OverviewFilterClear);
        assert_eq!(state.overview().sections.len(), 2); // WS 1 + STASH

        // Confirm on ghost card closes overview back to origin and emits LaunchDesktopApp!
        let _ = reduce(&mut state, Action::OverviewSetFilter("gimp".to_owned()));
        let launch_fx = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Confirm,
            },
        );
        assert!(!state.is_overview_active());
        assert!(launch_fx.contains(&Effect::LaunchDesktopApp {
            desktop_id: "org.gimp.GIMP".to_owned(),
            target_workspace: 1,
            target_output: OutputId::DEFAULT,
        }));

        // PullToCurrent on ghost card also emits LaunchDesktopApp targeting origin!
        let _ = reduce(&mut state, Action::OpenOverview);
        let _ = reduce(&mut state, Action::OverviewSetFilter("gimp".to_owned()));
        let pull_launch_fx = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::PullToCurrent,
            },
        );
        assert!(!state.is_overview_active());
        assert!(pull_launch_fx.contains(&Effect::LaunchDesktopApp {
            desktop_id: "org.gimp.GIMP".to_owned(),
            target_workspace: 1,
            target_output: OutputId::DEFAULT,
        }));
    }

    #[test]
    fn overview_window_at_uses_scrolled_coordinates_across_workspaces_and_stash() {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let w1 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w1 });
        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        let w2 = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w2 });
        let w_stash = state.allocate_window_id();
        let _ = reduce(&mut state, Action::WindowAdded { id: w_stash });
        let _ = reduce(&mut state, Action::StashWindow(w_stash));

        // Open on WS 2 so `camera_y` is non-zero and WS 1, WS 2, and STASH are all live.
        let _ = reduce(&mut state, Action::OpenOverview);
        let sx = state.overview().camera_x;
        let sy = state.overview().camera_y;
        assert!(sy.abs() > 10.0);

        for target_id in [w1, w2, w_stash] {
            let card = state
                .overview()
                .cards
                .iter()
                .find(|c| c.window_id() == Some(target_id))
                .expect("card present");
            let screen_cx = card.visual_rect.x + card.visual_rect.width * 0.5 - sx;
            let screen_cy = card.visual_rect.y + card.visual_rect.height * 0.5 - sy;
            assert_eq!(
                state.window_at(screen_cx, screen_cy).map(|(id, _, _)| id),
                Some(target_id),
                "CompositorState::window_at must hit {target_id:?} at scrolled screen coords"
            );
        }
    }

    #[test]
    fn empty_origin_workspace_2d_nav_filter_clear_and_wrapped_section_jump_boundary() {
        // 1280x720 -> 4 columns per row.
        // WS 1: 6 windows (row 0: [w1..w4], row 1: [w5, w6])
        // WS 2: empty origin workspace!
        // WS 3: 6 windows (row 0: [w7..w10], row 1: [w11, w12])
        let mut state = CompositorState::new(Size::new(1280, 720));
        let add = |st: &mut CompositorState, ws: u32, title: &str| {
            let _ = reduce(st, Action::SwitchWorkspace(ws));
            let id = st.allocate_window_id();
            let _ = reduce(st, Action::WindowAdded { id });
            let _ = reduce(
                st,
                Action::WindowMetadataChanged {
                    id,
                    app_id: "foot".to_owned(),
                    title: title.to_owned(),
                },
            );
            id
        };

        let w1 = add(&mut state, 1, "Alpha 1");
        let _w2 = add(&mut state, 1, "Alpha 2");
        let _w3 = add(&mut state, 1, "Alpha 3");
        let _w4 = add(&mut state, 1, "Alpha 4");
        let w5 = add(&mut state, 1, "Alpha 5");
        let w6 = add(&mut state, 1, "Alpha 6");
        let w7 = add(&mut state, 3, "Beta 1");
        let _w8 = add(&mut state, 3, "Beta 2");
        let _w9 = add(&mut state, 3, "Beta 3");
        let _w10 = add(&mut state, 3, "Beta 4");
        let w11 = add(&mut state, 3, "Beta 5");
        let _w12 = add(&mut state, 3, "Beta 6");

        let _ = reduce(&mut state, Action::SwitchWorkspace(2));
        let _ = reduce(&mut state, Action::OpenOverview);
        assert_eq!(state.overview().selected_item, None);
        let cam_y_empty_origin = state.overview().camera_y;

        // 1. From empty WS 2, `Down` must enter WS 3 (first section below), NOT WS 1!
        let _ = reduce(
            &mut state,
            Action::OverviewMoveSelection(OverviewDirection::Down),
        );
        assert_eq!(state.overview().selected, Some(w7));

        // 2. From empty WS 2, `Up` must enter the last row of WS 1 (w5, col 0)!
        let _ = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Cancel,
            },
        );
        let _ = reduce(&mut state, Action::OpenOverview);
        let _ = reduce(
            &mut state,
            Action::OverviewMoveSelection(OverviewDirection::Up),
        );
        assert_eq!(state.overview().selected, Some(w5));

        // 3. From empty WS 2, `Left` enters last card of WS 1 (w6); `Right` enters first card of WS 3 (w7).
        let _ = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Cancel,
            },
        );
        let _ = reduce(&mut state, Action::OpenOverview);
        let _ = reduce(
            &mut state,
            Action::OverviewMoveSelection(OverviewDirection::Left),
        );
        assert_eq!(state.overview().selected, Some(w6));

        let _ = reduce(
            &mut state,
            Action::CloseOverview {
                mode: CloseOverviewMode::Cancel,
            },
        );
        let _ = reduce(&mut state, Action::OpenOverview);
        let _ = reduce(
            &mut state,
            Action::OverviewMoveSelection(OverviewDirection::Right),
        );
        assert_eq!(state.overview().selected, Some(w7));

        // 4. Clearing filter on empty `origin_workspace` restores `selected_item = None` and
        //    re-centers empty WS 2!
        let _ = reduce(&mut state, Action::OverviewSetFilter("alpha".to_owned()));
        assert_eq!(state.overview().selected, Some(w1));
        let _ = reduce(&mut state, Action::OverviewFilterClear);
        assert_eq!(state.overview().selected_item, None);
        assert!(
            (state.overview().camera_y - cam_y_empty_origin).abs() < 1e-3,
            "clearing filter on empty origin_workspace must re-center empty WS 2"
        );

        // 5. `OverviewJumpSection` on wrapped `row_in_section > 0` at first/last populated section
        //    must be a clean no-op (must NOT snap back to row 0!).
        let _ = reduce(&mut state, Action::OverviewSelectWindow(w5)); // WS 1, row 1
        let _ = reduce(&mut state, Action::OverviewJumpSection(-1));
        assert_eq!(
            state.overview().selected,
            Some(w5),
            "OverviewJumpSection(-1) at first populated section must not jump back to row 0"
        );
        let _ = reduce(&mut state, Action::OverviewSelectWindow(w11)); // WS 3, row 1
        let _ = reduce(&mut state, Action::OverviewJumpSection(1));
        assert_eq!(
            state.overview().selected,
            Some(w11),
            "OverviewJumpSection(+1) at last populated section must not jump back to row 0"
        );
    }

    #[test]
    fn sync_app_catalog_deduplicates_by_desktop_id_and_skips_empty_ids() {
        let mut state = CompositorState::new(Size::new(1280, 720));
        let entry = |id: &str, name: &str| AppCatalogEntry {
            desktop_id: id.to_owned(),
            name: name.to_owned(),
            generic_name: String::new(),
            app_id: id.to_owned(),
            keywords: Vec::new(),
            exec_basename: id.to_owned(),
            icon_name: id.to_owned(),
            icon_path: None,
            pinned: false,
            recent_rank: 0,
        };
        let _ = reduce(
            &mut state,
            Action::SyncAppCatalog(vec![
                entry("", "Blank"),
                entry("gimp", "GIMP Primary"),
                entry("gimp", "GIMP Duplicate"),
                entry("firefox", "Firefox"),
            ]),
        );
        assert_eq!(state.app_catalog().len(), 2);
        assert_eq!(state.app_catalog()[0].desktop_id, "gimp");
        assert_eq!(state.app_catalog()[0].name, "GIMP Primary");
        assert_eq!(state.app_catalog()[1].desktop_id, "firefox");
    }
}
