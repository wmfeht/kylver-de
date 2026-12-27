// SPDX-License-Identifier: MIT

use std::sync::Mutex;

use kylver_kit::look::KylverLook;
use kylver_kit::panel_ui::{PanelStyle, resolve_panel_radius};
use kylver_protocol::ipc::{HdrPopoverStateSnapshot, HdrRevertPendingSnapshot};
use kylver_shell_core::{
    DEFAULT_OUTPUT_HEIGHT, DEFAULT_OUTPUT_WIDTH, HDR_POPOVER_SURFACE_ID, LogicalRect,
    PanelBlurRect, ShellAction, ShellDispatcher, SurfaceContext,
};
use rune::{Key, KeyEvent, Tx};

pub const HDR_POPOVER_CARD_WIDTH: f32 = 372.0;
pub const HDR_POPOVER_MARGIN_PX: f32 = 16.0;
pub const HDR_POPOVER_TOP_OFFSET_PX: f32 = 44.0;
pub const HDR_POPOVER_BASE_RADIUS_PX: f32 = 14.0;
pub(super) const HDR_BODY_SCROLL_KEY: &str = "hdr-popover-body-scroll";
pub(super) const SAVE_TOGGLE_KEY: &str = "hdr-btn-save-toggle";
pub(super) const SAVE_MENU_KEY: &str = "hdr-save-menu";
const SLIDER_TRACK_HORIZONTAL_INSET_PX: f32 = 2.0 * (14.0 + 1.0 + 4.0 + 1.0);
const MIN_SLIDER_TRACK_WIDTH: f32 = 60.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HdrSaveScope {
    AppGlobal,
    AppOutput,
    WindowGlobal,
    WindowOutput,
}

impl HdrSaveScope {
    pub const ALL: [Self; 4] = [
        Self::AppGlobal,
        Self::AppOutput,
        Self::WindowGlobal,
        Self::WindowOutput,
    ];

    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::AppGlobal => "hdr-save-app-global",
            Self::AppOutput => "hdr-save-app-output",
            Self::WindowGlobal => "hdr-save-win-global",
            Self::WindowOutput => "hdr-save-win-output",
        }
    }

    #[must_use]
    pub const fn scope_arg(self) -> &'static str {
        match self {
            Self::AppGlobal | Self::AppOutput => "app",
            Self::WindowGlobal | Self::WindowOutput => "window",
        }
    }

    #[must_use]
    pub const fn output_scoped(self) -> bool {
        matches!(self, Self::AppOutput | Self::WindowOutput)
    }

    #[must_use]
    pub const fn target_label(self) -> &'static str {
        match self {
            Self::AppGlobal | Self::AppOutput => "App",
            Self::WindowGlobal | Self::WindowOutput => "Window",
        }
    }

    #[must_use]
    pub const fn monitor_label(self) -> &'static str {
        match self {
            Self::AppGlobal | Self::WindowGlobal => "All Monitors",
            Self::AppOutput | Self::WindowOutput => "This Monitor",
        }
    }

    #[must_use]
    pub fn a11y_label(self) -> String {
        format!("{} — {}", self.target_label(), self.monitor_label())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HdrPopoverTab {
    #[default]
    Window,
    Output,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HdrDockSide {
    Left,
    #[default]
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HdrControlRow {
    // Native HDR controls
    ExposureEv,
    TargetPeakNits,
    ToneMap,
    RolloffKnee,
    MidtoneGamma,
    HdrBlackLevel,
    HdrSaturation,
    AdvancedToggle,
    SourceMaxNitsOverride,
    ColorOverride,

    // SDR -> HDR controls
    SdrWhiteNits,
    SdrEotf,
    SdrCustomGamma,
    SdrContrast,
    SdrBlackLevel,
    SdrSaturation,
    GamutMapping,
    GamutExpansion,
    InverseToneMap,
    ItmPeakNits,
    ItmKnee,
    ItmStrength,

    // Display Output controls
    OutputHdrEnabled,
    OutputDimmer,
    DesktopWhite,
    LinkDesktopWhite,
    PeakLuminance,
    MaxFall,
    MinLuminance,
    OutputPeakCap,
    MetadataMode,
    OutputBpc,
    ForceHdrCapable,
}

pub struct HdrPopoverState {
    pub snapshot: HdrPopoverStateSnapshot,
    pub look: KylverLook,
    pub font_families: Option<(String, String)>,
    pub viewport: (f32, f32),
    pub active_tab: HdrPopoverTab,
    pub dock_side: HdrDockSide,
    pub advanced_expanded: bool,
    pub save_menu_open: bool,
    pub save_menu_focused_scope: Option<HdrSaveScope>,
    pub save_button_focused: bool,
    pub window_closed_notice: bool,
    pub focused_row: Option<HdrControlRow>,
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
            save_menu_focused_scope: None,
            save_button_focused: false,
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
        self.clear_save_menu_state();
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
            self.clear_save_menu_state();
        } else if next.target_window_id.is_some() && target_changed {
            self.window_closed_notice = false;
        }
        if next.target_window_id.is_none() {
            self.active_tab = HdrPopoverTab::Output;
            self.clear_save_menu_state();
        }
        let layout_changed = self.layout_differs(&next);
        self.snapshot = next;
        if layout_changed {
            self.measured_card_rect = None;
        }
        self.sync_focused_row();
        self.sync_save_menu_focus();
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
        self.save_button_focused = false;
        if self.active_tab != tab {
            self.active_tab = tab;
            self.clear_save_menu_state();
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
        self.save_button_focused = false;
        self.advanced_expanded = !self.advanced_expanded;
        self.measured_card_rect = None;
        self.sync_focused_row();
    }

    pub(super) fn row_is_focused(&self, row: HdrControlRow) -> bool {
        !self.save_menu_open && !self.save_button_focused && self.focused_row == Some(row)
    }

    pub(super) fn enabled_save_scopes(&self) -> Vec<HdrSaveScope> {
        HdrSaveScope::ALL
            .into_iter()
            .filter(|scope| self.can_save_scope(scope.scope_arg(), scope.output_scoped()))
            .collect()
    }

    pub(super) fn open_save_menu(&mut self, tx: &mut Tx) {
        if self.snapshot.target_window_id.is_none() {
            return;
        }
        self.save_menu_open = true;
        self.save_button_focused = false;
        self.save_menu_focused_scope = self.enabled_save_scopes().first().copied();
        self.measured_card_rect = None;
        if let Some(scope) = self.save_menu_focused_scope {
            tx.focus(scope.key(), true);
        }
    }

    pub(super) fn close_save_menu_to_trigger(&mut self, tx: &mut Tx) {
        self.save_menu_open = false;
        self.save_menu_focused_scope = None;
        self.save_button_focused = true;
        self.measured_card_rect = None;
        tx.focus(SAVE_TOGGLE_KEY, true);
    }

    pub(super) fn toggle_save_menu_with_tx(&mut self, tx: &mut Tx) {
        if self.save_menu_open {
            self.close_save_menu_to_trigger(tx);
        } else {
            self.open_save_menu(tx);
        }
    }

    pub(super) fn clear_save_menu_state(&mut self) {
        self.save_menu_open = false;
        self.save_menu_focused_scope = None;
        self.save_button_focused = false;
    }

    pub(super) fn sync_save_menu_focus(&mut self) {
        if !self.save_menu_open {
            self.save_menu_focused_scope = None;
            return;
        }
        let enabled = self.enabled_save_scopes();
        if enabled.is_empty() {
            self.save_menu_focused_scope = None;
        } else if self
            .save_menu_focused_scope
            .is_none_or(|scope| !enabled.contains(&scope))
        {
            self.save_menu_focused_scope = enabled.first().copied();
        }
    }

    pub(super) fn request_close(&mut self) {
        self.clear_save_menu_state();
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
        if self.save_menu_open {
            return self.handle_save_menu_key(&event.key, event.mods, tx);
        }
        if self.save_button_focused && self.handle_save_button_key(&event.key, event.mods, tx) {
            return true;
        }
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

    fn handle_save_menu_key(&mut self, key: &Key, mods: rune::Mods, tx: &mut Tx) -> bool {
        match key {
            Key::Escape => {
                self.close_save_menu_to_trigger(tx);
                true
            }
            Key::Up => {
                self.move_save_menu_focus(-1, tx);
                true
            }
            Key::Down => {
                self.move_save_menu_focus(1, tx);
                true
            }
            Key::Tab => {
                let delta = if mods.shift { -1 } else { 1 };
                self.move_save_menu_focus(delta, tx);
                true
            }
            Key::Enter => {
                if let Some(scope) = self.save_menu_focused_scope {
                    let _ = self.save_window_hdr(scope.scope_arg(), scope.output_scoped());
                }
                true
            }
            Key::Left | Key::Right | Key::Backspace | Key::Delete => true,
            _ => false,
        }
    }

    fn handle_save_button_key(&mut self, key: &Key, mods: rune::Mods, tx: &mut Tx) -> bool {
        match key {
            Key::Enter => {
                self.open_save_menu(tx);
                true
            }
            Key::Up => {
                self.save_button_focused = false;
                self.move_focus_and_reveal(-1, tx)
            }
            Key::Down => {
                self.save_button_focused = false;
                self.move_focus_and_reveal(1, tx)
            }
            Key::Tab => {
                self.save_button_focused = false;
                self.toggle_tab_and_reveal(tx)
            }
            Key::Left | Key::Right | Key::Backspace | Key::Delete => true,
            Key::Escape => {
                self.request_close();
                true
            }
            Key::Command(ch) => self.handle_command_shortcut(*ch),
            Key::Text(s) => self.handle_text_shortcut(s, mods),
            _ => false,
        }
    }

    fn move_save_menu_focus(&mut self, delta: isize, tx: &mut Tx) {
        let enabled = self.enabled_save_scopes();
        if enabled.is_empty() {
            self.save_menu_focused_scope = None;
            return;
        }
        let current = self
            .save_menu_focused_scope
            .and_then(|s| enabled.iter().position(|&item| item == s))
            .unwrap_or(0);
        let len = enabled.len() as isize;
        let next = (current as isize + delta).rem_euclid(len) as usize;
        let target = enabled[next];
        self.save_menu_focused_scope = Some(target);
        tx.focus(target.key(), true);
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

    #[must_use]
    pub fn card_corner_radius(&self) -> f32 {
        let style = PanelStyle::from_look(&self.look);
        resolve_panel_radius(
            self.look.round(HDR_POPOVER_BASE_RADIUS_PX),
            style.corner_radius,
        )
    }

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
            h += 184.0;
        }
        h
    }
}
