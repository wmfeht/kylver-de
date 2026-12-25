// SPDX-License-Identifier: MIT

//! Reactive state, layout bounds, blur rectangle computation, and keyboard dispatch for
//! [`super::HdrPopoverSurface`].

use std::sync::Mutex;

use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::{PanelStyle, resolve_panel_radius};
use kylver_protocol::ipc::{HdrPopoverStateSnapshot, HdrRevertPendingSnapshot};
use kylver_shell_core::{
    DEFAULT_OUTPUT_HEIGHT, DEFAULT_OUTPUT_WIDTH, HDR_POPOVER_SURFACE_ID, LogicalRect,
    PanelBlurRect, ShellAction, ShellDispatcher, SurfaceContext,
};
use rune::{Key, KeyEvent, Tx};

/// Fixed popover card width in logical pixels.
pub const HDR_POPOVER_CARD_WIDTH: f32 = 372.0;
/// Outer horizontal and bottom margin from the output edges in logical pixels.
pub const HDR_POPOVER_MARGIN_PX: f32 = 16.0;
/// Top offset below the status bar in logical pixels.
pub const HDR_POPOVER_TOP_OFFSET_PX: f32 = 44.0;
/// Base outer card corner radius in logical pixels at 100% roundness.
pub const HDR_POPOVER_BASE_RADIUS_PX: f32 = 14.0;
pub(super) const HDR_BODY_SCROLL_KEY: &str = "hdr-popover-body-scroll";
const SLIDER_TRACK_HORIZONTAL_INSET_PX: f32 = 2.0 * (14.0 + 1.0 + 4.0 + 1.0);
const MIN_SLIDER_TRACK_WIDTH: f32 = 60.0;

/// Active tab inside [`super::HdrPopoverSurface`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HdrPopoverTab {
    /// Per-window SDR -> HDR or native HDR mapping controls.
    #[default]
    Window,
    /// Per-output HDR toggle, dimmer, calibration, and signaling controls.
    Output,
}

/// Screen edge where the 372px HDR card docks inside the fullscreen overlay.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HdrDockSide {
    /// Dock along the left output edge (`[` key).
    Left,
    /// Dock along the right output edge (`]` key, default).
    #[default]
    Right,
}

/// Focusable control row identifier used for keyboard navigation (`↑`/`↓`, `←`/`→`, `Backspace`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HdrControlRow {
    // Native HDR controls
    /// Exposure trim EV slider (`-2.0..=+2.0`).
    ExposureEv,
    /// Target peak luminance slider (`Auto` or `100..=10000`).
    TargetPeakNits,
    /// Tone-mapping operator selector.
    ToneMap,
    /// Spline shoulder roll-off knee slider.
    RolloffKnee,
    /// PQ midtone gamma slider.
    MidtoneGamma,
    /// PQ black floor trim slider.
    HdrBlackLevel,
    /// Native HDR color saturation slider.
    HdrSaturation,
    /// Collapsible `▸ Advanced` toggle row.
    AdvancedToggle,
    /// Surface source `MaxCLL` override slider.
    SourceMaxNitsOverride,
    /// Surface color-space interpretation override selector.
    ColorOverride,

    // SDR -> HDR controls
    /// SDR diffuse white level slider (`50..=1000`).
    SdrWhiteNits,
    /// SDR EOTF decode curve selector.
    SdrEotf,
    /// Custom SDR power gamma slider (`1.8..=2.8`).
    SdrCustomGamma,
    /// White-pinned SDR mid-gray contrast slider.
    SdrContrast,
    /// Perceptual electrical black level offset slider.
    SdrBlackLevel,
    /// SDR color saturation slider.
    SdrSaturation,
    /// SDR gamut mapping selector.
    GamutMapping,
    /// SDR gamut expansion blend slider.
    GamutExpansion,
    /// Inverse tone-mapping mode selector.
    InverseToneMap,
    /// ITM highlight peak luminance slider.
    ItmPeakNits,
    /// ITM knee fraction slider.
    ItmKnee,
    /// AutoHDR expansion strength slider.
    ItmStrength,

    // Display Output controls
    /// Binary per-output HDR toggle.
    OutputHdrEnabled,
    /// Global software master HDR dimmer (`25–100%`).
    OutputDimmer,
    /// Desktop chrome SDR diffuse white slider (`80..=600`).
    DesktopWhite,
    /// Link desktop chrome white to output SDR default toggle.
    LinkDesktopWhite,
    /// Output calibrated peak luminance slider (`Auto` or `200..=10000`).
    PeakLuminance,
    /// Output sustained `MaxFALL` slider (`Auto` or `100..=4000`).
    MaxFall,
    /// Output panel black floor slider (`Auto` or `0.0..=1.0`).
    MinLuminance,
    /// Output peak ceiling clamp slider (`Auto` or `150..=10000`).
    OutputPeakCap,
    /// Static `HDR_OUTPUT_METADATA` mode selector.
    MetadataMode,
    /// Preferred connector `"max bpc"` selector.
    OutputBpc,
    /// Escape hatch allowing HDR on displays lacking CTA-861 HDR blocks.
    ForceHdrCapable,
}

/// Complete Rune state hosted inside [`super::HdrPopoverSurface`].
pub struct HdrPopoverState {
    /// Latest compositor-pushed HDR popover snapshot.
    pub snapshot: HdrPopoverStateSnapshot,
    /// Active theme look tokens (dark/light, roundness, transparency).
    pub look: KylverLook,
    /// Active font stacks `(sans, mono)`.
    pub font_families: Option<(String, String)>,
    /// Current fullscreen viewport logical dimensions `(width, height)`.
    pub viewport: (f32, f32),
    /// Currently selected tab.
    pub active_tab: HdrPopoverTab,
    /// Screen edge docking side (`Left` or `Right`).
    pub dock_side: HdrDockSide,
    /// Whether the native HDR `▸ Advanced` section is expanded.
    pub advanced_expanded: bool,
    /// Whether the footer `Save for App ▾` scope menu is expanded.
    pub save_menu_open: bool,
    /// Shows a subtle `"Target window closed"` notice after target closes mid-session.
    pub window_closed_notice: bool,
    /// Currently keyboard-focused control row.
    pub focused_row: Option<HdrControlRow>,
    /// Exact measured card rect captured from Rune's `on_layout`.
    pub measured_card_rect: Option<[f32; 4]>,
    pending_actions: Mutex<Vec<ShellAction>>,
}

impl Default for HdrPopoverState {
    fn default() -> Self {
        Self {
            snapshot: HdrPopoverStateSnapshot::default(),
            look: KylverLook::default(),
            font_families: None,
            viewport: (DEFAULT_OUTPUT_WIDTH, DEFAULT_OUTPUT_HEIGHT),
            active_tab: HdrPopoverTab::Window,
            dock_side: HdrDockSide::Right,
            advanced_expanded: false,
            save_menu_open: false,
            window_closed_notice: false,
            focused_row: None,
            measured_card_rect: None,
            pending_actions: Mutex::new(Vec::new()),
        }
    }
}

impl HdrPopoverState {
    pub(super) fn push_action(&self, action: ShellAction) {
        self.pending_actions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(action);
    }

    pub(super) fn drain_actions(&self, dispatcher: &ShellDispatcher) {
        let drained = {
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

    pub(super) fn set_viewport(&mut self, size: (f32, f32)) {
        if self.viewport != size {
            self.viewport = size;
            self.measured_card_rect = None;
        }
    }

    pub(super) fn apply_context(&mut self, ctx: &SurfaceContext, tx: Option<&mut Tx>) -> bool {
        let next_look = crate::look_from_snapshot(&ctx.snapshot);
        let look_changed = self.look.roundness != next_look.roundness
            || self.look.is_light != next_look.is_light
            || self.look.bg_overlay != next_look.bg_overlay
            || self.look.accent != next_look.accent
            || self.look.transparency != next_look.transparency
            || self.look.families != next_look.families;
        self.look = next_look;

        let fonts = crate::shell_font_families_for_look(&self.look, None);
        if self.font_families.as_ref() != Some(&fonts) {
            if let Some(tx) = tx {
                tx.set_font_families(&fonts.0, &fonts.1);
            }
            self.font_families = Some(fonts);
        }
        if look_changed {
            self.measured_card_rect = None;
        }
        look_changed
    }

    pub(super) fn handle_command(
        &mut self,
        action: &str,
        args: &[String],
    ) -> Result<serde_json::Value, String> {
        match action {
            "open" => {
                let win_id = args
                    .first()
                    .and_then(|s| s.parse::<u64>().ok())
                    .filter(|&id| id != 0);
                let output = args.get(1).map(String::as_str).unwrap_or("");
                self.apply_open_command(win_id, output);
                Ok(serde_json::json!({ "ok": true }))
            }
            "snapshot" => {
                let json = args
                    .first()
                    .ok_or_else(|| "hdr-popover snapshot requires JSON argument".to_owned())?;
                let snapshot: HdrPopoverStateSnapshot =
                    serde_json::from_str(json).map_err(|err| err.to_string())?;
                self.apply_snapshot(snapshot);
                Ok(serde_json::json!({ "ok": true }))
            }
            "revert-pending" => {
                let output_name = args.first().map(String::as_str).unwrap_or("");
                let remaining_secs = args.get(1).and_then(|s| s.parse::<u8>().ok()).unwrap_or(0);
                let error_message = args
                    .get(2)
                    .map(|s| s.as_str())
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                self.apply_revert_pending(output_name, remaining_secs, error_message);
                Ok(serde_json::json!({ "ok": true }))
            }
            other => Err(format!("unknown hdr-popover command `{other}`")),
        }
    }

    pub(super) fn apply_open_command(&mut self, target_window_id: Option<u64>, output_name: &str) {
        self.window_closed_notice = false;
        self.save_menu_open = false;
        self.measured_card_rect = None;
        self.snapshot.target_window_id = target_window_id;
        if !output_name.is_empty() {
            self.snapshot.output_name = output_name.to_owned();
        }
        self.active_tab = if target_window_id.is_some() {
            HdrPopoverTab::Window
        } else {
            HdrPopoverTab::Output
        };
        self.focused_row = self.visible_rows().first().copied();
    }

    pub(super) fn apply_snapshot(&mut self, next: HdrPopoverStateSnapshot) {
        let target_closed =
            self.snapshot.target_window_id.is_some() && next.target_window_id.is_none();
        let target_changed = self.snapshot.target_window_id != next.target_window_id;
        if target_closed {
            self.active_tab = HdrPopoverTab::Output;
            self.window_closed_notice = true;
            self.save_menu_open = false;
        } else if next.target_window_id.is_some() && target_changed {
            self.window_closed_notice = false;
        }
        if next.target_window_id.is_none() {
            self.active_tab = HdrPopoverTab::Output;
            self.save_menu_open = false;
        }
        let layout_changed = self.layout_differs(&next);
        self.snapshot = next;
        if layout_changed {
            self.measured_card_rect = None;
        }
        self.sync_focused_row();
    }

    fn layout_differs(&self, next: &HdrPopoverStateSnapshot) -> bool {
        let a = &self.snapshot;
        a.target_window_id.is_some() != next.target_window_id.is_some()
            || a.target_content_is_hdr != next.target_content_is_hdr
            || a.output_hdr_enabled != next.output_hdr_enabled
            || a.output_config.link_desktop_to_sdr_default
                != next.output_config.link_desktop_to_sdr_default
            || a.revert_pending.is_some() != next.revert_pending.is_some()
            || a.inherited_from_window_title.is_some() != next.inherited_from_window_title.is_some()
            || a.resolved_window.hdr.tone_map != next.resolved_window.hdr.tone_map
            || super::adjust::eotf_index(a.resolved_window.sdr.eotf)
                != super::adjust::eotf_index(next.resolved_window.sdr.eotf)
            || a.resolved_window.sdr.gamut_mapping != next.resolved_window.sdr.gamut_mapping
            || a.resolved_window.sdr.inverse_tone_map != next.resolved_window.sdr.inverse_tone_map
            || a.resolved_window.matched_rule_id.is_some()
                != next.resolved_window.matched_rule_id.is_some()
    }

    pub(super) fn apply_revert_pending(
        &mut self,
        output_name: &str,
        remaining_secs: u8,
        error_message: Option<String>,
    ) {
        let was_some = self.snapshot.revert_pending.is_some();
        if remaining_secs == 0 && error_message.is_none() {
            let matches_current = self
                .snapshot
                .revert_pending
                .as_ref()
                .is_some_and(|p| p.output_name.is_empty() || p.output_name == output_name);
            if matches_current {
                self.snapshot.revert_pending = None;
            }
        } else {
            self.snapshot.revert_pending = Some(HdrRevertPendingSnapshot {
                output_name: output_name.to_owned(),
                remaining_secs,
                error_message,
            });
        }
        if was_some != self.snapshot.revert_pending.is_some() {
            self.measured_card_rect = None;
        }
    }

    pub(super) fn set_tab(&mut self, tab: HdrPopoverTab) {
        if tab == HdrPopoverTab::Window && self.snapshot.target_window_id.is_none() {
            return;
        }
        if self.active_tab != tab {
            self.active_tab = tab;
            self.save_menu_open = false;
            self.measured_card_rect = None;
            self.focused_row = self.visible_rows().first().copied();
        }
    }

    pub(super) fn toggle_tab(&mut self) {
        if self.snapshot.target_window_id.is_none() {
            return;
        }
        let next = match self.active_tab {
            HdrPopoverTab::Window => HdrPopoverTab::Output,
            HdrPopoverTab::Output => HdrPopoverTab::Window,
        };
        self.set_tab(next);
    }

    pub(super) fn set_dock_side(&mut self, side: HdrDockSide) {
        if self.dock_side != side {
            self.dock_side = side;
            self.measured_card_rect = None;
        }
    }

    pub(super) fn toggle_dock_side(&mut self) {
        let next = match self.dock_side {
            HdrDockSide::Left => HdrDockSide::Right,
            HdrDockSide::Right => HdrDockSide::Left,
        };
        self.set_dock_side(next);
    }

    pub(super) fn toggle_advanced(&mut self) {
        self.advanced_expanded = !self.advanced_expanded;
        self.measured_card_rect = None;
        self.sync_focused_row();
    }

    pub(super) fn toggle_save_menu(&mut self) {
        self.save_menu_open = !self.save_menu_open;
        self.measured_card_rect = None;
    }

    pub(super) fn request_close(&mut self) {
        self.save_menu_open = false;
        let _ = self.set_ab_bypass(false);
        self.push_action(ShellAction::HidePanel(HDR_POPOVER_SURFACE_ID.to_owned()));
    }

    pub(super) fn open_display_settings(&mut self) {
        let output = self.snapshot.output_name.trim();
        let target = if output.is_empty() {
            "displays#hdr".to_owned()
        } else {
            format!("displays#hdr:{output}")
        };
        self.request_close();
        self.push_action(ShellAction::OpenSettings(Some(target)));
    }

    pub(super) fn set_ab_bypass(&mut self, bypass: bool) -> bool {
        let Some(window_id) = self.snapshot.target_window_id else {
            let changed = self.snapshot.ab_bypass;
            self.snapshot.ab_bypass = false;
            return changed;
        };
        let changed = self.snapshot.ab_bypass != bypass;
        self.snapshot.ab_bypass = bypass;
        if changed {
            self.push_action(ShellAction::SetHdrAbCompare { window_id, bypass });
        }
        changed
    }

    pub(super) fn handle_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if self.handle_navigation_key(&event.key, event.mods, tx) {
            return true;
        }
        match &event.key {
            Key::Escape => {
                self.request_close();
                true
            }
            Key::Backspace | Key::Delete => self.clear_focused_row(),
            Key::Enter => self.activate_focused_and_reveal(tx),
            Key::Command(ch) => self.handle_command_shortcut(*ch),
            Key::Text(s) => self.handle_text_shortcut(s, event.mods),
            _ => false,
        }
    }

    fn handle_navigation_key(&mut self, key: &Key, mods: rune::Mods, tx: &mut Tx) -> bool {
        match key {
            Key::Tab => self.toggle_tab_and_reveal(tx),
            Key::Up => self.move_focus_and_reveal(-1, tx),
            Key::Down => self.move_focus_and_reveal(1, tx),
            Key::Left => self.adjust_focused_and_reveal(-1.0, mods, tx),
            Key::Right => self.adjust_focused_and_reveal(1.0, mods, tx),
            _ => false,
        }
    }

    fn handle_command_shortcut(&mut self, ch: char) -> bool {
        if ch.eq_ignore_ascii_case(&'s') {
            self.save_for_app_shortcut()
        } else if ch.eq_ignore_ascii_case(&'r') {
            self.reset_window(false)
        } else {
            false
        }
    }

    fn handle_text_shortcut(&mut self, text: &str, mods: rune::Mods) -> bool {
        if mods.alt {
            return false;
        }
        if mods.ctrl {
            if text.eq_ignore_ascii_case("s") {
                return self.save_for_app_shortcut();
            }
            if text.eq_ignore_ascii_case("r") {
                return self.reset_window(false);
            }
            return false;
        }
        match text {
            "[" => self.set_dock_side(HdrDockSide::Left),
            "]" => self.set_dock_side(HdrDockSide::Right),
            _ => return false,
        }
        true
    }

    fn toggle_tab_and_reveal(&mut self, tx: &mut Tx) -> bool {
        self.toggle_tab();
        self.scroll_focused_into_view(tx);
        true
    }

    fn move_focus_and_reveal(&mut self, delta: isize, tx: &mut Tx) -> bool {
        self.move_focus(delta);
        self.scroll_focused_into_view(tx);
        true
    }

    fn activate_focused_and_reveal(&mut self, tx: &mut Tx) -> bool {
        let handled = self.activate_focused_row();
        if handled {
            self.scroll_focused_into_view(tx);
        }
        handled
    }

    fn sync_focused_row(&mut self) {
        let rows = self.visible_rows();
        if rows.is_empty() {
            self.focused_row = None;
        } else if self.focused_row.is_none_or(|r| !rows.contains(&r)) {
            self.focused_row = rows.first().copied();
        }
    }

    fn adjust_focused_and_reveal(&mut self, dir: f32, mods: rune::Mods, tx: &mut Tx) -> bool {
        let handled = self.adjust_focused(dir, mods);
        if handled {
            self.scroll_focused_into_view(tx);
        }
        handled
    }

    fn scroll_focused_into_view(&self, tx: &mut Tx) {
        if let Some(row) = self.focused_row {
            tx.scroll_into_view_in(HDR_BODY_SCROLL_KEY, row.element_key());
        }
    }

    pub(super) fn slider_track_width(&self) -> f32 {
        let card_w = self.card_rect().width;
        (card_w - SLIDER_TRACK_HORIZONTAL_INSET_PX).max(MIN_SLIDER_TRACK_WIDTH)
    }

    fn move_focus(&mut self, delta: isize) {
        let rows = self.visible_rows();
        if rows.is_empty() {
            self.focused_row = None;
            return;
        }
        let current = self
            .focused_row
            .and_then(|r| rows.iter().position(|&item| item == r))
            .unwrap_or(0);
        let len = rows.len() as isize;
        let next = (current as isize + delta).rem_euclid(len) as usize;
        self.focused_row = Some(rows[next]);
    }

    /// Computes the current card bounding rectangle in panel-local logical coordinates.
    #[must_use]
    pub fn card_rect(&self) -> LogicalRect {
        let (vw, vh) = (
            if self.viewport.0.is_finite() && self.viewport.0 > 0.0 {
                self.viewport.0
            } else {
                DEFAULT_OUTPUT_WIDTH
            },
            if self.viewport.1.is_finite() && self.viewport.1 > 0.0 {
                self.viewport.1
            } else {
                DEFAULT_OUTPUT_HEIGHT
            },
        );
        let width = HDR_POPOVER_CARD_WIDTH.min((vw - 2.0 * HDR_POPOVER_MARGIN_PX).max(200.0));
        let max_h = (vh - HDR_POPOVER_TOP_OFFSET_PX - HDR_POPOVER_MARGIN_PX).max(160.0);
        let height = self
            .measured_card_rect
            .map_or_else(|| self.estimated_card_height(), |r| r[3])
            .clamp(120.0, max_h);
        let x = match self.dock_side {
            HdrDockSide::Left => HDR_POPOVER_MARGIN_PX,
            HdrDockSide::Right => (vw - width - HDR_POPOVER_MARGIN_PX).max(HDR_POPOVER_MARGIN_PX),
        };
        let y = HDR_POPOVER_TOP_OFFSET_PX.min((vh - height - HDR_POPOVER_MARGIN_PX).max(8.0));
        LogicalRect {
            x,
            y,
            width,
            height,
        }
    }

    /// Returns the card's corner radius in logical pixels respecting theme roundness.
    #[must_use]
    pub fn card_corner_radius(&self) -> f32 {
        let style = PanelStyle::from_look(&self.look);
        resolve_panel_radius(
            self.look.round(HDR_POPOVER_BASE_RADIUS_PX),
            style.corner_radius,
        )
    }

    /// Returns the exact panel-local [`PanelBlurRect`] covering only the popover card.
    #[must_use]
    pub fn blur_rect(&self) -> PanelBlurRect {
        let rect = self.card_rect();
        let corner_radius_px = self.card_corner_radius().round().max(0.0) as u32;
        PanelBlurRect {
            x: rect.x.round() as i32,
            y: rect.y.round() as i32,
            width: rect.width.round().max(1.0) as u32,
            height: rect.height.round().max(1.0) as u32,
            corner_radius_px,
        }
    }

    fn estimated_card_height(&self) -> f32 {
        let mut h = 152.0; // header + target summary + tabs + padding
        if self.snapshot.revert_pending.is_some() {
            h += 54.0;
        }
        if self.snapshot.inherited_from_window_title.is_some() {
            h += 24.0;
        }
        h += match self.active_tab {
            HdrPopoverTab::Output => 480.0,
            HdrPopoverTab::Window
                if !self.snapshot.target_content_is_hdr && !self.snapshot.output_hdr_enabled =>
            {
                136.0
            }
            HdrPopoverTab::Window if self.snapshot.target_content_is_hdr => {
                let mut rows = 360.0;
                if self.advanced_expanded {
                    rows += 92.0;
                }
                rows + 52.0
            }
            HdrPopoverTab::Window => {
                let mut rows = 380.0;
                if self.snapshot.resolved_window.sdr.inverse_tone_map
                    != kylver_tokens::hdr::InverseToneMapMode::Off
                {
                    rows += 84.0;
                }
                rows + 52.0
            }
        };
        if self.save_menu_open {
            h += 140.0;
        }
        h
    }
}
