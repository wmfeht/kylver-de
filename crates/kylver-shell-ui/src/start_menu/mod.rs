// SPDX-License-Identifier: MIT

pub mod state;
pub mod view;

use kylver_kit::fonts::{
    ShellFonts, apply_shell_fonts_to_runtime, register_shell_fonts_on_runtime,
};
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::{ServiceSlice, ShellSnapshot};
use kylver_shell_core::{
    ComponentHost, KeyboardMode, PanelBlurRect, PanelDriver, PanelRuntimeError, RunePanelComponent,
    ShellComponent, ShellDispatcher, SurfaceContext, SurfaceSpec,
};
use rune::{Cx, El, KeyEvent, Tx};

pub use state::{
    ALL_APPS_BUTTON_KEY, ActiveShelfDrag, BROWSE_APPS_EMPTY_KEY, BROWSE_TARGET_HEIGHT,
    COMPACT_WIDTH_THRESHOLD, COPY_RETRY_BUTTON_KEY, CUSTOMIZE_CANCEL_BUTTON_KEY,
    CUSTOMIZE_CLEAR_BUTTON_KEY, CUSTOMIZE_COLOR_APPLY_KEY, CUSTOMIZE_COLOR_CANCEL_KEY,
    CUSTOMIZE_COLOR_CUSTOM_KEY, CUSTOMIZE_COLOR_DEFAULT_KEY, CUSTOMIZE_COLOR_RESET_KEY,
    CUSTOMIZE_DIALOG_KEY, CUSTOMIZE_DONE_BUTTON_KEY, CUSTOMIZE_EMOJI_BUTTON_KEY,
    CUSTOMIZE_EMOJI_QUERY_KEY, CUSTOMIZE_HEX_FIELD_KEY, CUSTOMIZE_ICON_CHOICES,
    CUSTOMIZE_ICON_DEFAULT_KEY, CUSTOMIZE_NAME_FIELD_KEY, CUSTOMIZE_NAME_RESET_KEY,
    ClipboardCopyState, ContextMenuOrigin, ContextMenuState, CustomizeDialogState, CustomizeOrigin,
    CustomizeSaveState, FOOTER_POWER_ACTIONS, FooterPowerAction, GLYPH_GRID_COLUMNS, HomeFocus,
    LAUNCH_EDIT_BUTTON_KEY, LAUNCH_REMOVE_RECENT_BUTTON_KEY, LAUNCH_RETRY_BUTTON_KEY,
    LIST_VIEWPORT_KEY, LOCK_BUTTON_KEY, LOGOUT_BUTTON_KEY, LaunchAttempt, LaunchRecoveryState,
    LaunchTarget, MAX_SHELF_SLOTS, MENU_VIEWPORT_KEY, OMACAST_HEIGHT, OMACAST_WIDTH, PAGE_STEP,
    PANEL_BOTTOM_MARGIN, PINNED_VIEWPORT_KEY, PanelAnchor, PinShelfDragState, PinnedTile,
    QUERY_FIELD_KEY, REBOOT_BUTTON_KEY, RECENT_FOLDER_ID, RELOAD_THEME_ITEM_ID,
    SEARCH_MAX_VISIBLE_ROWS, SEARCH_MIN_VISIBLE_ROWS, SEARCH_ROW_GAP, SEARCH_ROW_HEIGHT,
    SETTINGS_BUTTON_KEY, SHELF_BOTTOM_INSET, SHELF_COLUMNS, SHELF_CONTAINER_KEY,
    SHELF_DRAG_ACTIVATE_THRESHOLD_PX, SHELF_FOOTER_HEIGHT, SHELF_GAP, SHELF_HEADER_HEIGHT,
    SHELF_INSET_X, SHELF_ONE_ROW_HEIGHT, SHELF_TILE_HEIGHT, SHELF_TOP_INSET, SHELF_TWO_ROW_HEIGHT,
    SHELF_WIDTH, SHUTDOWN_BUTTON_KEY, START_MENU_ID, START_MENU_SLICES, SUSPEND_BUTTON_KEY,
    SearchRow, SearchSection, SharedPendingRegistry, StartMenuState, TreeRow, TreeRowKind,
    UNPIN_UNDO_BUTTON_KEY, UndoablePin, ViewMode, customize_color_preset_key,
    customize_emoji_choice_key, customize_icon_choice_key, digit_to_pin_index,
    effective_panel_width, is_compact_width, max_panel_height_for_viewport, monogram_for,
    panel_anchor_top, panel_size, physical_digit_to_pin_index, pin_grip_key, pin_move_earlier_key,
    pin_move_later_key, pin_remove_key, pinned_tile_key, row_element_key, session_power_action_for,
    shelf_panel_height, shelf_row_count, tree_row_key,
};
pub use view::{component_view, view};

pub struct StartMenu {
    state: StartMenuState,
    explicit_fonts: Option<ShellFonts>,
}

impl Default for StartMenu {
    fn default() -> Self {
        Self::new()
    }
}

impl StartMenu {
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: StartMenuState::default(),
            explicit_fonts: None,
        }
    }

    #[must_use]
    pub const fn from_state(state: StartMenuState) -> Self {
        Self {
            state,
            explicit_fonts: None,
        }
    }

    #[must_use]
    pub fn from_snapshot(snapshot: &ShellSnapshot) -> Self {
        Self {
            state: StartMenuState::from_snapshot(snapshot),
            explicit_fonts: None,
        }
    }

    #[must_use]
    pub fn with_shell_fonts(mut self, fonts: ShellFonts) -> Self {
        self.explicit_fonts = Some(fonts);
        self
    }

    #[must_use]
    pub fn surface_spec() -> SurfaceSpec {
        SurfaceSpec::launcher(START_MENU_ID)
    }

    #[must_use]
    pub const fn subscribed_slices() -> &'static [ServiceSlice] {
        START_MENU_SLICES
    }

    #[must_use]
    pub const fn state(&self) -> &StartMenuState {
        &self.state
    }

    #[must_use]
    pub const fn state_mut(&mut self) -> &mut StartMenuState {
        &mut self.state
    }

    #[must_use]
    pub const fn keyboard_mode(&self) -> KeyboardMode {
        self.state.keyboard_mode()
    }

    pub fn into_rune_panel(
        mut self,
    ) -> Result<RunePanelComponent<StartMenuState>, PanelRuntimeError> {
        let spec = Self::surface_spec();
        let initial_families = self.state.look.families.clone();
        if let Some(fonts) = self.explicit_fonts.clone() {
            self.state.set_shell_fonts(Some(fonts));
        }
        let mut component = RunePanelComponent::new(spec, self.state, view::view)?
            .with_interested_slices(START_MENU_SLICES)
            .with_on_snapshot_tx(|state, ctx, tx| state.apply_context_with_tx(ctx, Some(tx)))
            .with_on_viewport(|state, size, _scale| state.set_viewport(size))
            .with_on_key(StartMenuState::handle_fallback_key)
            .with_on_command_tx(|state, action, args, dispatcher, tx| {
                let call = state::CommandCall {
                    action,
                    args,
                    dispatcher,
                };
                state.handle_command_with_tx(call, Some(tx))
            })
            .with_on_action_drain(StartMenuState::drain_actions)
            .with_on_show(StartMenuState::on_show)
            .with_on_hide(StartMenuState::on_hide)
            .with_glass_fn(StartMenuState::glass_spec)
            .with_blur_rect_fn(StartMenuState::blur_rect)
            .with_keyboard_mode_fn(|state, _spec| state.keyboard_mode());

        let rt = component.cpu_runtime_mut().runtime_mut();
        match self.explicit_fonts {
            Some(fonts) => apply_shell_fonts_to_runtime(rt, &fonts, Some(&initial_families)),
            None => {
                let _ = register_shell_fonts_on_runtime(rt, Some(&initial_families));
            }
        }
        Ok(component)
    }

    pub fn into_panel_driver(self) -> Result<Box<dyn PanelDriver>, PanelRuntimeError> {
        Ok(Box::new(self.into_rune_panel()?))
    }

    pub fn panel_driver(
        snapshot: &ShellSnapshot,
    ) -> Result<Box<dyn PanelDriver>, PanelRuntimeError> {
        Self::from_snapshot(snapshot).into_panel_driver()
    }
}

impl ShellComponent for StartMenu {
    fn spec(&self) -> SurfaceSpec {
        Self::surface_spec()
    }

    fn view(&self, ctx: &SurfaceContext, cx: &mut Cx<ComponentHost>) -> El {
        view::component_view(&self.state, ctx, cx)
    }

    fn interested_slices(&self) -> &'static [ServiceSlice] {
        START_MENU_SLICES
    }

    fn glass_spec(&self, ctx: &SurfaceContext) -> PanelGlassSpec {
        let look = crate::look_from_snapshot_with_transparency(
            &ctx.snapshot,
            ctx.snapshot.config.launcher.transparency,
        );
        crate::panel_glass_spec_from_look(&look)
    }

    fn font_families(&self, ctx: &SurfaceContext) -> Option<(String, String)> {
        let look = crate::look_from_snapshot(&ctx.snapshot);
        Some(crate::shell_font_families_for_look(
            &look,
            self.explicit_fonts.as_ref(),
        ))
    }

    fn on_show(&mut self) {
        self.state.on_show();
    }

    fn on_hide(&mut self) {
        self.state.on_hide();
    }

    fn on_context(&mut self, ctx: &SurfaceContext) {
        let _ = self.state.apply_context(ctx);
    }

    fn on_key(
        &mut self,
        ctx: &SurfaceContext,
        key: &KeyEvent,
        tx: &mut Tx,
        dispatcher: &ShellDispatcher,
    ) -> bool {
        let _ = self.state.apply_context(ctx);
        let handled = self.state.handle_fallback_key(key, tx);
        self.state.drain_actions(dispatcher);
        handled
    }

    fn on_command(
        &mut self,
        action: &str,
        args: &[String],
        dispatcher: &ShellDispatcher,
    ) -> Result<serde_json::Value, String> {
        self.state.handle_command(action, args, dispatcher)
    }

    fn has_custom_blur_rect(&self) -> bool {
        true
    }

    fn blur_rect(
        &self,
        ctx: &SurfaceContext,
        elements: &[rune::ElementInfo],
    ) -> Option<PanelBlurRect> {
        if !ctx.visible || !ctx.snapshot.config.launcher.transparency {
            return None;
        }
        let look = crate::look_from_snapshot_with_transparency(
            &ctx.snapshot,
            ctx.snapshot.config.launcher.transparency,
        );
        self.state.blur_rect_for_look(&look, elements)
    }
}

#[cfg(test)]
mod tests;
