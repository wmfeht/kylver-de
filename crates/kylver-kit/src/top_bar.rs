//! Minimal Omarchy/RuneShell-inspired top status bar and interactive workspace switcher rendered
//! with Rune and driven by [`kylver_tokens::SemanticTokens`].

use kylver_core::WorkspaceSummary;
use kylver_tokens::SemanticTokens;
use rune::{Cursor, Cx, El, TextStyle, el, row, spacer, text};

use crate::to_rune_color;

/// Default logical height of the horizontal top bar (matches RuneShell `base_size = 12`).
pub const BAR_HEIGHT: f32 = 30.0;

/// Minimum workspace pills always displayed in the switcher (`1..=5`).
pub const MIN_WORKSPACE_SLOTS: u32 = 5;

/// Scaled top bar layout metrics adapted from `runeshell-components::bar_chrome::BarMetrics`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BarMetrics {
    /// Base font size in points (`12.0` default).
    pub base_size: f32,
    /// Scale factor (`base_size / 12.0`).
    pub font_scale: f32,
    /// Horizontal bar height (`30.0 * font_scale`).
    pub size_horizontal: f32,
    /// Workspace pill width (`24.0 * font_scale`).
    pub workspace_slot_width: f32,
    /// Outer horizontal padding at bar edges (`8.0 * font_scale`).
    pub edge_margin: f32,
    /// Bottom hairline thickness (`1.0`).
    pub border_width: f32,
    /// Active workspace bottom accent indicator thickness (`2.0`).
    pub active_indicator_thickness: f32,
}

impl Default for BarMetrics {
    fn default() -> Self {
        Self::from_base_size(12.0)
    }
}

impl BarMetrics {
    /// Derives scaled bar metrics from a base font size.
    #[must_use]
    pub fn from_base_size(base_size: f32) -> Self {
        let base = if base_size.is_finite() && base_size > 0.0 {
            base_size
        } else {
            12.0
        };
        let scale = base / 12.0;
        Self {
            base_size: base,
            font_scale: scale,
            size_horizontal: BAR_HEIGHT * scale,
            workspace_slot_width: 24.0 * scale,
            edge_margin: 8.0 * scale,
            border_width: 1.0,
            active_indicator_thickness: 2.0,
        }
    }
}

/// Reactive state owned by the Rune top bar runtime.
#[derive(Debug, Clone, PartialEq)]
pub struct TopBarState {
    /// Semantic design tokens.
    pub tokens: SemanticTokens,
    /// Scaled bar layout metrics.
    pub metrics: BarMetrics,
    /// Ordered workspace summaries (`1..=5` + any higher active/occupied workspace).
    pub workspaces: Vec<WorkspaceSummary>,
    /// Active layout plugin display label (e.g. `"master"`).
    pub active_layout: String,
    /// Total windows on the active workspace.
    pub active_window_count: usize,
    /// Whether the currently focused window is floating.
    pub focused_floating: bool,
    /// Pending workspace switch requested by clicking a workspace pill.
    pub pending_workspace_switch: Option<u32>,
    /// Pending Start Menu toggle requested by clicking the brand badge.
    pub pending_launcher_toggle: bool,
}

impl Default for TopBarState {
    fn default() -> Self {
        let workspaces = (1..=MIN_WORKSPACE_SLOTS)
            .map(|id| WorkspaceSummary {
                id,
                window_count: 0,
                active: id == 1,
            })
            .collect();
        Self {
            tokens: SemanticTokens::dark_default(),
            metrics: BarMetrics::default(),
            workspaces,
            active_layout: "master".to_owned(),
            active_window_count: 0,
            focused_floating: false,
            pending_workspace_switch: None,
            pending_launcher_toggle: false,
        }
    }
}

impl TopBarState {
    /// Updates the bar snapshot from compositor state; returns `true` if any visible field changed.
    pub fn sync_snapshot(
        &mut self,
        workspaces: Vec<WorkspaceSummary>,
        active_layout: &str,
        focused_floating: bool,
    ) -> bool {
        let layout_label = active_layout
            .rsplit('.')
            .next()
            .unwrap_or(active_layout)
            .to_owned();
        let active_window_count = workspaces
            .iter()
            .find(|w| w.active)
            .map_or(0, |w| w.window_count);

        if self.workspaces == workspaces
            && self.active_layout == layout_label
            && self.active_window_count == active_window_count
            && self.focused_floating == focused_floating
        {
            return false;
        }

        self.workspaces = workspaces;
        self.active_layout = layout_label;
        self.active_window_count = active_window_count;
        self.focused_floating = focused_floating;
        true
    }

    /// Consumes any workspace ID clicked since the previous frame.
    pub fn take_workspace_switch(&mut self) -> Option<u32> {
        self.pending_workspace_switch.take()
    }

    /// Consumes a pending Start Menu toggle click on the brand badge.
    pub fn take_launcher_toggle(&mut self) -> bool {
        std::mem::replace(&mut self.pending_launcher_toggle, false)
    }
}

/// Builds the top status bar Rune element tree (left: brand + workspace switcher; right: layout &
/// window count status pill).
pub fn view(state: &TopBarState, _cx: &mut Cx<TopBarState>) -> El {
    let t = &state.tokens;
    let m = state.metrics;

    let bg_bar = to_rune_color(t.surface.bar);
    let bg_elevated = to_rune_color(t.surface.elevated);
    let border_subtle = to_rune_color(t.border.subtle);
    let accent = to_rune_color(t.surface.accent);
    let text_strong = to_rune_color(t.text.strong);
    let text_muted = to_rune_color(t.text.muted);
    let text_accent = to_rune_color(t.text.accent);

    let radius = t.scaled_radius(t.base_radius);
    let font_label = TextStyle::new(11.5 * m.font_scale, 500.0);
    let font_brand = TextStyle::new(11.5 * m.font_scale, 600.0);
    let font_meta = TextStyle::new(11.0 * m.font_scale, 400.0);

    // Brand badge on far left (clicking opens/toggles the Start Menu launcher).
    let brand = el()
        .key("bar-brand")
        .role("button")
        .label("Toggle Start Menu")
        .h(m.size_horizontal - 8.0)
        .px(8.0 * m.font_scale)
        .center()
        .radius(radius)
        .fill(bg_elevated)
        .hover_fill(accent.alpha(0.22))
        .press_fill(accent.alpha(0.32))
        .press_scale(0.95)
        .cursor(Cursor::Pointer)
        .on_press(|s: &mut TopBarState| {
            s.pending_launcher_toggle = true;
        })
        .child(text("KYLVER").font(font_brand).color(text_accent));

    // Interactive workspace switcher strip (adapted from runeshell's `workspace_strip`).
    let mut strip = row()
        .key("bar-workspaces")
        .role("tablist")
        .label("Workspaces")
        .h(m.size_horizontal)
        .gap(2.0)
        .items_center();

    for ws in &state.workspaces {
        let ws_id = ws.id;
        let active = ws.active;
        let occupied = ws.window_count > 0;

        let fill = if active {
            accent.alpha(0.20)
        } else {
            bg_bar.alpha(0.0)
        };
        let ink = if active {
            text_accent
        } else if occupied {
            text_strong
        } else {
            text_muted.alpha(0.65)
        };

        let mut pill = el()
            .key(format!("bar-ws-{ws_id}"))
            .role("tab")
            .label(format!("Workspace {ws_id}"))
            .w(m.workspace_slot_width)
            .h(m.size_horizontal)
            .center()
            .radius(radius)
            .fill(fill)
            .hover_fill(text_strong.alpha(0.08))
            .press_fill(text_strong.alpha(0.18))
            .press_scale(0.9)
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut TopBarState| {
                s.pending_workspace_switch = Some(ws_id);
            })
            .child(text(ws_id.to_string()).font(font_label).color(ink));

        if active {
            pill = pill.border_sides([0.0, 0.0, m.active_indicator_thickness, 0.0], accent);
        } else if occupied {
            pill = pill.border_sides([0.0, 0.0, 1.5, 0.0], text_muted.alpha(0.55));
        }

        strip = strip.child(pill);
    }

    // Right status indicator: active layout plugin + floating hint + window count.
    let mode_text = if state.focused_floating {
        format!("{} · float", state.active_layout)
    } else {
        state.active_layout.clone()
    };
    let count_text = match state.active_window_count {
        0 => "empty".to_owned(),
        1 => "1 win".to_owned(),
        n => format!("{n} wins"),
    };

    let right_pill = row()
        .key("bar-status")
        .h(m.size_horizontal - 8.0)
        .px(8.0 * m.font_scale)
        .gap(8.0 * m.font_scale)
        .items_center()
        .radius(radius)
        .fill(bg_elevated)
        .child(text(mode_text).font(font_label).color(text_strong))
        .child(text(count_text).font(font_meta).color(text_muted));

    row()
        .key("kylver-top-bar")
        .w_full()
        .h(m.size_horizontal)
        .px(m.edge_margin)
        .gap(8.0 * m.font_scale)
        .items_center()
        .fill(bg_bar)
        .border_sides([0.0, 0.0, m.border_width, 0.0], border_subtle)
        .child(brand)
        .child(strip)
        .child(spacer())
        .child(right_pill)
}
