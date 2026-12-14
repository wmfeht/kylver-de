//! Native Rune Start Menu & application launcher for `kylver-shell`.
//!
//! Renders a GPU-free, Kylver-themed overlay panel (`PanelRole::Launcher`,
//! `SurfaceLayer::Overlay`, `KeyboardMode::Exclusive` while visible) supporting:
//! - Two-column [`ViewMode::Home`] layout (Kylver menu tree with collapsible Recent folder +
//!   3×3 [`kylver_services::LauncherLayout::StartMenu`] or 4×4
//!   [`kylver_services::LauncherLayout::Omacast`] Pinned quick-launch grid with `Alt+1..9`
//!   shortcuts).
//! - Full-width [`ViewMode::Browse`] submenu browser with clickable breadcrumbs (`Apps`,
//!   `Open Windows`, `Recent`, `Appearance › Themes`, `Session`).
//! - Automatic full-width sectioned ranked search across Pinned items, Open Windows, Applications,
//!   Recent Files, and System actions whenever the search query is non-empty.
//! - Right-click context menu (`Pin to Start` / `Unpin from Start`) and typed
//!   [`kylver_shell_core::ShellAction`] dispatch with zero direct compositor/GPU coupling.

pub mod state;
pub mod view;

use kylver_kit::fonts::{
    ShellFonts, apply_shell_fonts_to_runtime, register_shell_fonts_on_runtime,
};
use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::{ServiceSlice, ShellSnapshot};
use kylver_shell_core::{
    ComponentHost, KeyboardMode, PanelDriver, PanelRuntimeError, RunePanelComponent,
    ShellComponent, ShellDispatcher, SurfaceContext, SurfaceSpec,
};
use rune::{Cx, El, KeyEvent, Tx};

pub use state::{
    ContextMenuOrigin, ContextMenuState, FOOTER_POWER_ACTIONS, FooterPowerAction, HomeFocus,
    LIST_VIEWPORT_KEY, MENU_VIEWPORT_KEY, OMACAST_HEIGHT, OMACAST_PIN_GRID_COLS, OMACAST_WIDTH,
    PAGE_STEP, PIN_GRID_COLS, PINNED_VIEWPORT_KEY, PinnedTile, QUERY_FIELD_KEY, RECENT_FOLDER_ID,
    RELOAD_THEME_ITEM_ID, SETTINGS_BUTTON_KEY, START_MENU_HEIGHT, START_MENU_ID, START_MENU_SLICES,
    START_MENU_WIDTH, SearchRow, SearchSection, StartMenuState, TreeRow, TreeRowKind, ViewMode,
    alt_digit_to_pin_index, monogram_for, panel_size, physical_digit_to_pin_index, pinned_tile_key,
    row_element_key, session_power_action_for, tree_row_key,
};
pub use view::{component_view, view};

/// Kylver Start Menu [`ShellComponent`] and [`PanelDriver`] factory.
///
/// Mount directly onto [`kylver_shell_core::ShellHost`] via [`Self::into_panel_driver`] (or
/// [`Self::panel_driver`]) for full native Rune `text_input`, `context_menu`, and `ScrollBar`
/// interactivity, or use as a [`ShellComponent`] trait object.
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
    /// Creates a hidden [`StartMenu`] backed by offline defaults until the first
    /// [`SurfaceContext`] snapshot arrives.
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: StartMenuState::default(),
            explicit_fonts: None,
        }
    }

    /// Creates a [`StartMenu`] initialized from an explicit [`StartMenuState`].
    #[must_use]
    pub const fn from_state(state: StartMenuState) -> Self {
        Self {
            state,
            explicit_fonts: None,
        }
    }

    /// Creates a [`StartMenu`] pre-populated from a live [`ShellSnapshot`].
    #[must_use]
    pub fn from_snapshot(snapshot: &ShellSnapshot) -> Self {
        Self {
            state: StartMenuState::from_snapshot(snapshot),
            explicit_fonts: None,
        }
    }

    /// Configures explicit [`ShellFonts`] applied via [`apply_shell_fonts_to_runtime`] instead of
    /// querying host system fonts (useful for deterministic headless tests).
    #[must_use]
    pub fn with_shell_fonts(mut self, fonts: ShellFonts) -> Self {
        self.explicit_fonts = Some(fonts);
        self
    }

    /// Returns the canonical [`SurfaceSpec`] for the Start Menu (`panel_id = "launcher"`,
    /// `PanelRole::Launcher`, `SurfaceLayer::Overlay`, `KeyboardMode::Exclusive`,
    /// `initially_visible = false`).
    #[must_use]
    pub fn surface_spec() -> SurfaceSpec {
        SurfaceSpec::launcher(START_MENU_ID)
    }

    /// Returns the reactive [`ServiceSlice`] subscriptions (explicitly excluding
    /// [`ServiceSlice::Clock`]).
    #[must_use]
    pub const fn subscribed_slices() -> &'static [ServiceSlice] {
        START_MENU_SLICES
    }

    /// Returns a shared reference to the inner [`StartMenuState`].
    #[must_use]
    pub const fn state(&self) -> &StartMenuState {
        &self.state
    }

    /// Returns a mutable reference to the inner [`StartMenuState`].
    #[must_use]
    pub const fn state_mut(&mut self) -> &mut StartMenuState {
        &mut self.state
    }

    /// Returns the active [`KeyboardMode`] (`Exclusive` when visible, `None` when hidden).
    #[must_use]
    pub const fn keyboard_mode(&self) -> KeyboardMode {
        self.state.keyboard_mode()
    }

    /// Converts this [`StartMenu`] into a GPU-free [`RunePanelComponent<StartMenuState>`] driving
    /// native `text_input`, `context_menu`, `ScrollBar`, dynamic [`KeyboardMode`], and
    /// [`kylver_protocol::shm_ring::PanelGlassSpec`].
    ///
    /// # Errors
    /// Returns [`PanelRuntimeError`] if creating the backing `memfd` ring fails.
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
            .with_on_key(StartMenuState::handle_fallback_key)
            .with_on_command(StartMenuState::handle_command)
            .with_on_action_drain(StartMenuState::drain_actions)
            .with_on_show(StartMenuState::on_show)
            .with_on_hide(StartMenuState::on_hide)
            .with_glass_fn(StartMenuState::glass_spec)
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

    /// Converts this [`StartMenu`] into a boxed [`PanelDriver`] ready for
    /// [`kylver_shell_core::ShellHost::with_panel`] or `register_panel`.
    ///
    /// # Errors
    /// Returns [`PanelRuntimeError`] if creating the backing `memfd` ring fails.
    pub fn into_panel_driver(self) -> Result<Box<dyn PanelDriver>, PanelRuntimeError> {
        Ok(Box::new(self.into_rune_panel()?))
    }

    /// Convenience constructor building a boxed [`PanelDriver`] directly from `snapshot`.
    ///
    /// # Errors
    /// Returns [`PanelRuntimeError`] if creating the backing `memfd` ring fails.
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
        let look = crate::look_from_snapshot(&ctx.snapshot);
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
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, mpsc};

    use kylver_kit::look::KylverLook;
    use kylver_protocol::shm_ring::ShmRingReader;
    use kylver_services::launcher::{
        AppBadge, DesktopApp, LauncherSnapshot, OpenWindowEntry, PinStore, PowerActionKind,
        RecentFile, build_kylver_menu_tree,
    };
    use kylver_services::{
        LauncherConfig, LauncherLayout, ServiceHub, ServiceSlice, SessionPowerAction,
    };
    use kylver_shell_core::{
        ComponentPanelDriver, CpuPanelRuntime, KeyboardMode, PanelDriver, PanelRole, ShellAction,
        ShellComponent, ShellDispatcher, SurfaceContext, SurfaceLayer,
    };
    use rune::{FontSmoothing, Key, KeyEvent, KeyModifierState, Mods, PointerButton, PointerPress};

    use super::*;

    fn sample_app(
        desktop_id: &str,
        name: &str,
        exec: &str,
        terminal: bool,
        badge: AppBadge,
        keywords: &[&str],
    ) -> DesktopApp {
        DesktopApp {
            id: format!("apps.{desktop_id}"),
            desktop_id: desktop_id.to_owned(),
            name: name.to_owned(),
            generic_name: format!("{name} App"),
            comment: format!("Launch {name}"),
            exec: exec.to_owned(),
            raw_exec: exec.to_owned(),
            icon_name: desktop_id.to_owned(),
            icon_path: None,
            keywords: keywords.iter().map(|s| (*s).to_owned()).collect(),
            categories: vec!["Utility".to_owned()],
            terminal,
            startup_wm_class: None,
            badge,
            desktop_file: PathBuf::from(format!("/usr/share/applications/{desktop_id}.desktop")),
        }
    }

    fn fixture_launcher() -> LauncherSnapshot {
        let apps = vec![
            sample_app(
                "foot",
                "Foot Terminal",
                "foot --title Shell",
                false,
                AppBadge::None,
                &["terminal", "shell"],
            ),
            sample_app(
                "firefox",
                "Firefox",
                "firefox --new-window",
                false,
                AppBadge::None,
                &["browser", "web"],
            ),
            sample_app(
                "btop",
                "Btop Monitor",
                "btop --utf-force",
                true,
                AppBadge::Tui,
                &["monitor", "cpu"],
            ),
            sample_app(
                "custom-app",
                "Kylver Notes",
                "kylver-notes",
                false,
                AppBadge::WebApp,
                &["notes"],
            ),
        ];
        let menu_tree = build_kylver_menu_tree(&apps, kylver_services::bundled_preset_names());
        let pins = PinStore::from_ids(["apps.foot".to_owned(), "apps.firefox".to_owned()]);
        let open_windows = vec![
            OpenWindowEntry {
                window_id: 42,
                app_id: "firefox".to_owned(),
                title: "Rust Docs Reference".to_owned(),
                workspace_id: 2,
                focused: false,
                floating: false,
                fullscreen: false,
            },
            OpenWindowEntry {
                window_id: 77,
                app_id: "foot".to_owned(),
                title: "Cargo Test Runner".to_owned(),
                workspace_id: 1,
                focused: true,
                floating: false,
                fullscreen: false,
            },
        ];
        let recent_files = vec![RecentFile {
            path: PathBuf::from("/home/tester/notes/design-plan.md"),
            name: "design-plan.md".to_owned(),
            parent_display: "~/notes".to_owned(),
            is_dir: false,
            modified_unix: 1_700_000_000,
            relative_time: "5 min ago".to_owned(),
        }];

        LauncherSnapshot {
            apps,
            open_windows,
            recent_files,
            pins,
            menu_tree,
            ..LauncherSnapshot::default()
        }
    }

    fn fixture_panel(
        layout: LauncherLayout,
    ) -> (
        RunePanelComponent<StartMenuState>,
        ShellDispatcher,
        mpsc::Receiver<ShellAction>,
    ) {
        let state = StartMenuState::new(
            KylverLook::default(),
            fixture_launcher(),
            LauncherConfig {
                layout,
                max_recent: 8,
                show_open_windows: true,
                ..LauncherConfig::default()
            },
        );
        let mut panel = StartMenu::from_state(state)
            .into_rune_panel()
            .expect("create start menu rune panel");
        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        panel.set_viewport((1440.0, 900.0), 1.0);
        panel.set_visible(true);
        let _ = panel.step_frame(0.0, &dispatcher).expect("initial frame");
        (panel, dispatcher, rx)
    }

    fn drain_rx(rx: &mpsc::Receiver<ShellAction>) -> Vec<ShellAction> {
        let mut out = Vec::new();
        while let Ok(action) = rx.try_recv() {
            out.push(action);
        }
        out
    }

    fn key_text(s: &str, mods: Mods) -> KeyEvent {
        KeyEvent {
            key: Key::Text(s.to_owned()),
            mods,
        }
    }

    fn key_code(key: Key, mods: Mods) -> KeyEvent {
        KeyEvent { key, mods }
    }

    fn send_key(driver: &mut dyn PanelDriver, ev: KeyEvent, dispatcher: &ShellDispatcher) {
        driver.on_key(ev, true, false, dispatcher);
        let _ = driver
            .step_frame(1.0 / 60.0, dispatcher)
            .expect("step after key");
    }

    #[test]
    fn start_menu_metadata_excludes_clock_and_toggles_exclusive_keyboard_mode() {
        let menu = StartMenu::new();
        let spec = menu.spec();
        assert_eq!(spec.panel_id, START_MENU_ID);
        assert_eq!(spec.role, PanelRole::Launcher);
        assert_eq!(spec.layer, SurfaceLayer::Overlay);
        assert!(!spec.initially_visible);
        assert_eq!(spec.keyboard_mode, KeyboardMode::Exclusive);

        let slices = menu.interested_slices();
        assert!(slices.contains(&ServiceSlice::Launcher));
        assert!(slices.contains(&ServiceSlice::Compositor));
        assert!(slices.contains(&ServiceSlice::Theme));
        assert!(slices.contains(&ServiceSlice::Config));
        assert!(
            !slices.contains(&ServiceSlice::Clock),
            "hidden launcher must never subscribe to ServiceSlice::Clock"
        );

        let mut panel = menu.into_rune_panel().expect("rune panel");
        assert!(!panel.is_visible());
        assert_eq!(panel.keyboard_mode(), KeyboardMode::None);

        panel.set_visible(true);
        assert!(panel.is_visible());
        assert_eq!(panel.keyboard_mode(), KeyboardMode::Exclusive);

        panel.set_visible(false);
        assert!(!panel.is_visible());
        assert_eq!(panel.keyboard_mode(), KeyboardMode::None);
    }

    #[test]
    fn cpu_panel_runtime_renders_home_view_instances_and_r8_glyph_atlas_into_memfd() {
        let state = StartMenuState::new(
            KylverLook::default(),
            fixture_launcher(),
            LauncherConfig::default(),
        );
        let mut rt = CpuPanelRuntime::new(START_MENU_ID, state, view::view, (1440.0, 900.0), 1.0)
            .expect("create cpu runtime");
        assert_eq!(rt.font_smoothing(), FontSmoothing::Off);

        let spec = StartMenu::surface_spec();
        let glass = rt.runtime().state.glass_spec(&spec);
        let meta = rt
            .step_frame(0.0, glass)
            .expect("step frame")
            .expect("initial commit");

        assert!(
            meta.instance_count > 10,
            "expected rich Start Menu instances"
        );
        assert!(
            meta.atlas_dirty_y_end > meta.atlas_dirty_y_start,
            "expected CPU R8 glyph atlas rows for rendered labels"
        );
        assert!(meta.glass.blur_px > 0);
        assert!(meta.glass.opacity_u8 > 0);

        let fd = rt.try_clone_ring_fd().expect("clone memfd");
        let reader = ShmRingReader::from_fd(fd, rt.ring_byte_size() as usize).expect("reader");
        reader.layout().validate_commit(&meta).expect("valid meta");

        let mut inst_bytes = Vec::new();
        reader
            .read_slot_instances(meta.slot_idx as usize, meta.instance_count, &mut inst_bytes)
            .expect("read instances");
        assert_eq!(inst_bytes.len(), meta.instance_count as usize * 128);

        let mut atlas_bytes = Vec::new();
        reader
            .read_slot_atlas_rows(
                meta.slot_idx as usize,
                meta.atlas_dirty_y_start,
                meta.atlas_dirty_y_end,
                &mut atlas_bytes,
            )
            .expect("read atlas rows");
        assert!(
            atlas_bytes.iter().any(|&b| b > 0),
            "expected non-zero R8 glyph coverage in memfd"
        );
    }

    #[test]
    fn typing_filters_apps_and_windows_and_return_dispatches_launch_or_focus() {
        let (mut panel, dispatcher, rx) = fixture_panel(LauncherLayout::StartMenu);
        panel.on_keyboard_enter();

        // Type "btop" -> filters to TUI app Btop Monitor.
        for ch in ["b", "t", "o", "p"] {
            send_key(&mut panel, key_text(ch, Mods::default()), &dispatcher);
        }
        assert!(panel.cpu_runtime().runtime().state.is_searching());
        assert_eq!(
            panel.cpu_runtime().runtime().state.search_rows[0]
                .row
                .item_id,
            "apps.btop"
        );

        // Press Return -> dispatches LaunchApp (terminal = true) + HideLauncher.
        send_key(
            &mut panel,
            key_code(Key::Enter, Mods::default()),
            &dispatcher,
        );
        let actions = drain_rx(&rx);
        assert_eq!(
            actions,
            vec![
                ShellAction::LaunchApp {
                    program: "btop".to_owned(),
                    args: vec!["--utf-force".to_owned()],
                    terminal: true,
                },
                ShellAction::HideLauncher,
            ]
        );

        // Re-show and search for open window "Rust Docs" -> Return focuses window 42.
        panel.set_visible(true);
        let _ = panel.step_frame(0.0, &dispatcher).expect("frame");
        for ch in ["R", "u", "s", "t", " ", "D", "o", "c", "s"] {
            send_key(&mut panel, key_text(ch, Mods::default()), &dispatcher);
        }
        assert_eq!(
            panel.cpu_runtime().runtime().state.search_rows[0].section,
            SearchSection::Windows
        );
        send_key(
            &mut panel,
            key_code(Key::Enter, Mods::default()),
            &dispatcher,
        );
        assert_eq!(
            drain_rx(&rx),
            vec![ShellAction::FocusWindow(42), ShellAction::HideLauncher]
        );

        // Re-show and search for recent file "design-plan" -> Return dispatches OpenFile.
        panel.set_visible(true);
        let _ = panel.step_frame(0.0, &dispatcher).expect("frame");
        for ch in ["d", "e", "s", "i", "g", "n"] {
            send_key(&mut panel, key_text(ch, Mods::default()), &dispatcher);
        }
        assert_eq!(
            panel.cpu_runtime().runtime().state.search_rows[0].section,
            SearchSection::Recent
        );
        send_key(
            &mut panel,
            key_code(Key::Enter, Mods::default()),
            &dispatcher,
        );
        assert_eq!(
            drain_rx(&rx),
            vec![
                ShellAction::OpenFile("/home/tester/notes/design-plan.md".to_owned()),
                ShellAction::HideLauncher,
            ]
        );
    }

    #[test]
    fn alt_1_through_9_launches_pinned_slots_and_omacast_uses_4_columns() {
        let (mut panel, dispatcher, rx) = fixture_panel(LauncherLayout::Omacast);
        assert_eq!(panel.cpu_runtime().runtime().state.pinned_cols(), 4);
        assert_eq!(panel_size(LauncherLayout::Omacast), (960.0, 600.0));
        assert_eq!(panel_size(LauncherLayout::StartMenu), (780.0, 760.0));

        panel.on_keyboard_enter();
        let alt = Mods {
            alt: true,
            ..Mods::default()
        };

        // Alt+2 launches second pinned slot (apps.firefox).
        send_key(&mut panel, key_text("2", alt), &dispatcher);
        assert_eq!(
            drain_rx(&rx),
            vec![
                ShellAction::LaunchApp {
                    program: "firefox".to_owned(),
                    args: vec!["--new-window".to_owned()],
                    terminal: false,
                },
                ShellAction::HideLauncher,
            ]
        );

        // Re-show and press Alt+1 -> launches first pinned slot (apps.foot).
        panel.set_visible(true);
        let _ = panel.step_frame(0.0, &dispatcher).expect("frame");
        send_key(&mut panel, key_text("1", alt), &dispatcher);
        assert_eq!(
            drain_rx(&rx),
            vec![
                ShellAction::LaunchApp {
                    program: "foot".to_owned(),
                    args: vec!["--title".to_owned(), "Shell".to_owned()],
                    terminal: false,
                },
                ShellAction::HideLauncher,
            ]
        );
    }

    #[test]
    fn route_navigation_toggles_switches_closes_and_applies_themes_and_power() {
        let state = StartMenuState::new(
            KylverLook::default(),
            fixture_launcher(),
            LauncherConfig::default(),
        );
        let mut panel = StartMenu::from_state(state)
            .into_rune_panel()
            .expect("panel");
        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        panel.set_viewport((1440.0, 900.0), 1.0);

        // Initially hidden -> toggle("apps") opens Apps browse mode.
        let opened = panel
            .on_command("toggle", &["apps".to_owned()], &dispatcher)
            .expect("toggle apps");
        assert_eq!(opened["visible"], true);
        assert_eq!(opened["action"], "opened");
        assert!(matches!(
            &panel.cpu_runtime().runtime().state.mode,
            ViewMode::Browse { route, breadcrumbs }
                if route == "apps" && breadcrumbs == &["Apps".to_owned()]
        ));
        assert_eq!(
            drain_rx(&rx),
            vec![ShellAction::ShowPanel(START_MENU_ID.to_owned())]
        );

        // Different route while visible -> toggle("themes") switches without closing.
        let switched_themes = panel
            .on_command("toggle", &["themes".to_owned()], &dispatcher)
            .expect("toggle themes");
        assert_eq!(switched_themes["visible"], true);
        assert_eq!(switched_themes["action"], "switched");
        assert!(matches!(
            &panel.cpu_runtime().runtime().state.mode,
            ViewMode::Browse { route, breadcrumbs }
                if route == "appearance.themes"
                    && breadcrumbs == &["Appearance".to_owned(), "Themes".to_owned()]
        ));

        // Selecting a theme preset dispatches ApplyThemePreset cleanly (stays open for preview).
        panel.on_keyboard_enter();
        send_key(
            &mut panel,
            key_code(Key::Enter, Mods::default()),
            &dispatcher,
        );
        let theme_actions = drain_rx(&rx);
        assert_eq!(theme_actions.len(), 1);
        assert!(matches!(theme_actions[0], ShellAction::ApplyThemePreset(_)));
        assert!(panel.cpu_runtime().runtime().state.visible);

        // Different route -> toggle("windows") switches to Open Windows.
        let switched_win = panel
            .on_command("toggle", &["windows".to_owned()], &dispatcher)
            .expect("toggle windows");
        assert_eq!(switched_win["visible"], true);
        assert_eq!(switched_win["action"], "switched");
        assert_eq!(panel.cpu_runtime().runtime().state.browse_rows.len(), 2);

        // Same route -> toggle("windows") closes cleanly.
        let closed = panel
            .on_command("toggle", &["windows".to_owned()], &dispatcher)
            .expect("toggle same route closes");
        assert_eq!(closed["visible"], false);
        assert_eq!(closed["action"], "closed");
        assert_eq!(
            drain_rx(&rx),
            vec![ShellAction::HidePanel(START_MENU_ID.to_owned())]
        );

        // Power route & Logout action dispatches RequestSessionAction (confirm required).
        let _ = panel
            .on_command("show", &["power".to_owned()], &dispatcher)
            .expect("show power");
        let _ = drain_rx(&rx);
        let logout_idx = panel
            .cpu_runtime()
            .runtime()
            .state
            .browse_rows
            .iter()
            .position(|r| r.item_id == "session.logout")
            .expect("logout item");
        panel.cpu_runtime_mut().update_state(|s, _tx| {
            s.browse_selected = logout_idx;
            s.activate_browse_index(logout_idx, None);
            true
        });
        panel
            .cpu_runtime_mut()
            .inspect_state(|s| s.drain_actions(&dispatcher));
        assert_eq!(
            drain_rx(&rx),
            vec![
                ShellAction::HideLauncher,
                ShellAction::RequestSessionAction {
                    action: SessionPowerAction::Logout,
                    skip_confirm: false,
                },
            ]
        );
    }

    #[test]
    fn power_actions_emit_request_session_action_for_all_five_variants_without_subprocesses() {
        let expected = [
            (PowerActionKind::Lock, SessionPowerAction::Lock, true),
            (PowerActionKind::Logout, SessionPowerAction::Logout, false),
            (PowerActionKind::Suspend, SessionPowerAction::Suspend, false),
            (PowerActionKind::Reboot, SessionPowerAction::Reboot, false),
            (
                PowerActionKind::Shutdown,
                SessionPowerAction::Shutdown,
                false,
            ),
        ];

        for (kind, session_action, expected_skip_confirm) in expected {
            let mut state = StartMenuState::new(
                KylverLook::default(),
                fixture_launcher(),
                LauncherConfig::default(),
            );
            state.on_show();
            assert!(state.visible);

            state.trigger_power_action(kind, None);

            assert!(!state.visible);
            let actions = state.take_actions();
            assert!(
                !actions.iter().any(|a| matches!(
                    a,
                    ShellAction::LaunchApp { program, .. }
                        if program == "systemctl" || program == "loginctl"
                )),
                "StartMenu must never spawn systemctl/loginctl for {kind:?}: {actions:?}"
            );
            assert!(
                !actions
                    .iter()
                    .any(|a| matches!(a, ShellAction::Quit | ShellAction::QuitSession)),
                "StartMenu must never emit bare Quit/QuitSession for {kind:?}: {actions:?}"
            );
            assert_eq!(
                actions,
                vec![
                    ShellAction::HideLauncher,
                    ShellAction::RequestSessionAction {
                        action: session_action,
                        skip_confirm: expected_skip_confirm,
                    },
                ],
                "unexpected actions for {kind:?}"
            );
        }

        // Explicit skip_confirm = true bypasses confirmation for destructive actions.
        for (kind, session_action) in [
            (PowerActionKind::Logout, SessionPowerAction::Logout),
            (PowerActionKind::Suspend, SessionPowerAction::Suspend),
            (PowerActionKind::Reboot, SessionPowerAction::Reboot),
            (PowerActionKind::Shutdown, SessionPowerAction::Shutdown),
        ] {
            let mut state = StartMenuState::new(
                KylverLook::default(),
                fixture_launcher(),
                LauncherConfig::default(),
            );
            state.on_show();
            state.trigger_power_action_with_confirm(kind, true, None);
            assert_eq!(
                state.take_actions(),
                vec![
                    ShellAction::HideLauncher,
                    ShellAction::RequestSessionAction {
                        action: session_action,
                        skip_confirm: true,
                    },
                ]
            );
        }
    }

    #[test]
    fn power_route_shift_enter_bypasses_confirmation_and_plain_enter_confirms() {
        let (mut panel, dispatcher, rx) = fixture_panel(LauncherLayout::StartMenu);
        panel.on_keyboard_enter();

        // Open power route and select Reboot.
        let _ = panel
            .on_command("show", &["power".to_owned()], &dispatcher)
            .expect("show power");
        let _ = drain_rx(&rx);
        let _ = panel.step_frame(0.0, &dispatcher).expect("frame");

        let reboot_idx = panel
            .cpu_runtime()
            .runtime()
            .state
            .browse_rows
            .iter()
            .position(|r| r.item_id == "session.reboot")
            .expect("reboot item");

        // Plain Enter -> RequestSessionAction { action: Reboot, skip_confirm: false }.
        panel.cpu_runtime_mut().update_state(|s, _tx| {
            s.browse_selected = reboot_idx;
            true
        });
        send_key(
            &mut panel,
            key_code(Key::Enter, Mods::default()),
            &dispatcher,
        );
        assert_eq!(
            drain_rx(&rx),
            vec![
                ShellAction::HideLauncher,
                ShellAction::RequestSessionAction {
                    action: SessionPowerAction::Reboot,
                    skip_confirm: false,
                },
            ]
        );

        // Re-open power route and press Shift+Enter -> skip_confirm: true.
        let _ = panel
            .on_command("show", &["power".to_owned()], &dispatcher)
            .expect("re-show power");
        let _ = drain_rx(&rx);
        let _ = panel.step_frame(0.0, &dispatcher).expect("frame");
        panel.cpu_runtime_mut().update_state(|s, _tx| {
            s.browse_selected = reboot_idx;
            true
        });
        let shift = Mods {
            shift: true,
            ..Mods::default()
        };
        send_key(&mut panel, key_code(Key::Enter, shift), &dispatcher);
        assert_eq!(
            drain_rx(&rx),
            vec![
                ShellAction::HideLauncher,
                ShellAction::RequestSessionAction {
                    action: SessionPowerAction::Reboot,
                    skip_confirm: true,
                },
            ]
        );

        // Shift-click on footer power button (Shut Down) bypasses confirmation end-to-end via
        // PanelDriver::on_modifiers -> Rune PhysicalInput::Modifiers -> tx.mods().shift.
        panel.set_visible(true);
        let _ = panel.step_frame(0.0, &dispatcher).expect("frame");
        panel.on_modifiers(shift, KeyModifierState::default());
        let (sx, sy) = panel
            .cpu_runtime()
            .runtime()
            .find("startmenu-power-4")
            .expect("shutdown footer button laid out");
        panel.on_pointer_move(sx, sy);
        panel.on_pointer_button(sx, sy, PointerButton::Primary, true);
        panel.on_pointer_button(sx, sy, PointerButton::Primary, false);
        let _ = panel
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("after shift shutdown click");
        assert_eq!(
            drain_rx(&rx),
            vec![
                ShellAction::HideLauncher,
                ShellAction::RequestSessionAction {
                    action: SessionPowerAction::Shutdown,
                    skip_confirm: true,
                },
            ]
        );

        // Clearing Shift modifier restores default confirmation (skip_confirm: false).
        panel.set_visible(true);
        let _ = panel.step_frame(0.0, &dispatcher).expect("frame");
        panel.on_modifiers(Mods::default(), KeyModifierState::default());
        panel.on_pointer_move(sx, sy);
        panel.on_pointer_button(sx, sy, PointerButton::Primary, true);
        panel.on_pointer_button(sx, sy, PointerButton::Primary, false);
        let _ = panel
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("after plain shutdown click");
        assert_eq!(
            drain_rx(&rx),
            vec![
                ShellAction::HideLauncher,
                ShellAction::RequestSessionAction {
                    action: SessionPowerAction::Shutdown,
                    skip_confirm: false,
                },
            ]
        );

        // Shift-click on a Browse power row (Reboot) also bypasses confirmation.
        let _ = panel
            .on_command("show", &["power".to_owned()], &dispatcher)
            .expect("re-show power for browse shift-click");
        let _ = drain_rx(&rx);
        let _ = panel.step_frame(0.0, &dispatcher).expect("frame");
        let reboot_key = row_element_key(reboot_idx);
        let (rx_pos, ry_pos) = panel
            .cpu_runtime()
            .runtime()
            .find(&reboot_key)
            .expect("reboot browse row laid out");
        panel.on_modifiers(shift, KeyModifierState::default());
        panel.on_pointer_move(rx_pos, ry_pos);
        panel.on_pointer_button(rx_pos, ry_pos, PointerButton::Primary, true);
        panel.on_pointer_button(rx_pos, ry_pos, PointerButton::Primary, false);
        let _ = panel
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("after shift-click on reboot row");
        assert_eq!(
            drain_rx(&rx),
            vec![
                ShellAction::HideLauncher,
                ShellAction::RequestSessionAction {
                    action: SessionPowerAction::Reboot,
                    skip_confirm: true,
                },
            ]
        );
    }

    #[test]
    fn context_menu_and_commands_dispatch_pin_and_unpin_actions() {
        let (mut panel, dispatcher, rx) = fixture_panel(LauncherLayout::StartMenu);

        // Right-click opens context menu on an unpinned app in Browse Apps, then pinning emits PinItem.
        panel.cpu_runtime_mut().update_state(|s, _tx| {
            s.open_all_apps(None);
            s.open_context_menu(
                "apps.btop".to_owned(),
                "Btop Monitor".to_owned(),
                false,
                ContextMenuOrigin::MenuItem,
                PointerPress { x: 120.0, y: 220.0 },
            );
            true
        });
        let _ = panel.step_frame(0.0, &dispatcher).expect("render ctx menu");
        assert!(panel.cpu_runtime().runtime().state.context_menu.is_some());

        // Pin via state/command dispatches ShellAction::PinItem and updates pinned tiles.
        let pin_res = panel
            .on_command("pin", &["apps.btop".to_owned()], &dispatcher)
            .expect("pin command");
        assert_eq!(pin_res["pinned"], true);
        assert_eq!(pin_res["changed"], true);
        assert_eq!(
            drain_rx(&rx),
            vec![ShellAction::PinItem("apps.btop".to_owned())]
        );
        assert!(
            panel
                .cpu_runtime()
                .runtime()
                .state
                .pinned_tiles
                .iter()
                .any(|t| t.item_id == "apps.btop")
        );

        // Unpin dispatches ShellAction::UnpinItem and removes the tile.
        let unpin_res = panel
            .on_command("unpin", &["apps.btop".to_owned()], &dispatcher)
            .expect("unpin command");
        assert_eq!(unpin_res["pinned"], false);
        assert_eq!(unpin_res["changed"], true);
        assert_eq!(
            drain_rx(&rx),
            vec![ShellAction::UnpinItem("apps.btop".to_owned())]
        );
        assert!(
            !panel
                .cpu_runtime()
                .runtime()
                .state
                .pinned_tiles
                .iter()
                .any(|t| t.item_id == "apps.btop")
        );
    }

    #[test]
    fn escape_clears_query_first_then_dismisses_and_scrim_click_dismisses() {
        let (mut panel, dispatcher, rx) = fixture_panel(LauncherLayout::StartMenu);
        panel.on_keyboard_enter();

        // Type query "fire".
        for ch in ["f", "i", "r", "e"] {
            send_key(&mut panel, key_text(ch, Mods::default()), &dispatcher);
        }
        assert_eq!(panel.cpu_runtime().runtime().state.query.text, "fire");

        // First Escape clears query without dismissing.
        send_key(
            &mut panel,
            key_code(Key::Escape, Mods::default()),
            &dispatcher,
        );
        assert!(panel.cpu_runtime().runtime().state.query.text.is_empty());
        assert!(drain_rx(&rx).is_empty());
        assert!(panel.cpu_runtime().runtime().state.visible);

        // Second Escape dispatches HideLauncher.
        send_key(
            &mut panel,
            key_code(Key::Escape, Mods::default()),
            &dispatcher,
        );
        assert_eq!(drain_rx(&rx), vec![ShellAction::HideLauncher]);
        assert!(!panel.cpu_runtime().runtime().state.visible);

        // Re-show and click on scrim outside the centered 780x760 panel at (10, 10).
        panel.set_visible(true);
        let _ = panel.step_frame(0.0, &dispatcher).expect("frame");
        panel.on_pointer_move(10.0, 10.0);
        panel.on_pointer_button(10.0, 10.0, PointerButton::Primary, true);
        panel.on_pointer_button(10.0, 10.0, PointerButton::Primary, false);
        let _ = panel.step_frame(0.0, &dispatcher).expect("after scrim");
        assert_eq!(drain_rx(&rx), vec![ShellAction::HideLauncher]);
    }

    #[test]
    fn keyboard_navigation_ctrl_shortcuts_and_collapsible_recent_folder() {
        let (mut panel, dispatcher, rx) = fixture_panel(LauncherLayout::StartMenu);
        panel.on_keyboard_enter();

        // Tab switches Home focus from Menu to Pinned and back.
        assert_eq!(
            panel.cpu_runtime().runtime().state.home_focus,
            HomeFocus::Menu
        );
        send_key(&mut panel, key_code(Key::Tab, Mods::default()), &dispatcher);
        assert_eq!(
            panel.cpu_runtime().runtime().state.home_focus,
            HomeFocus::Pinned
        );
        send_key(&mut panel, key_code(Key::Tab, Mods::default()), &dispatcher);
        assert_eq!(
            panel.cpu_runtime().runtime().state.home_focus,
            HomeFocus::Menu
        );

        // Ctrl+N moves down, Ctrl+P moves back up.
        let ctrl = Mods {
            ctrl: true,
            ..Mods::default()
        };
        let initial = panel.cpu_runtime().runtime().state.tree_selected;
        send_key(&mut panel, key_text("n", ctrl), &dispatcher);
        assert_eq!(
            panel.cpu_runtime().runtime().state.tree_selected,
            initial + 1
        );
        send_key(&mut panel, key_text("p", ctrl), &dispatcher);
        assert_eq!(panel.cpu_runtime().runtime().state.tree_selected, initial);

        // Expand and collapse the inline Recent folder with Right / Left.
        let recent_idx = panel
            .cpu_runtime()
            .runtime()
            .state
            .tree_rows
            .iter()
            .position(|r| matches!(r.row_kind, TreeRowKind::RecentFolder))
            .expect("recent folder row");
        panel.cpu_runtime_mut().update_state(|s, _tx| {
            s.tree_selected = recent_idx;
            true
        });
        send_key(
            &mut panel,
            key_code(Key::Right, Mods::default()),
            &dispatcher,
        );
        assert!(panel.cpu_runtime().runtime().state.recent_expanded);
        assert!(
            panel
                .cpu_runtime()
                .runtime()
                .state
                .tree_rows
                .iter()
                .any(|r| matches!(r.row_kind, TreeRowKind::RecentFile(_)))
        );
        send_key(
            &mut panel,
            key_code(Key::Left, Mods::default()),
            &dispatcher,
        );
        assert!(!panel.cpu_runtime().runtime().state.recent_expanded);

        // Ctrl+W deletes last word, Ctrl+U clears query, Ctrl+R reloads theme.
        for ch in ["f", "o", "o", " ", "b", "a", "r"] {
            send_key(&mut panel, key_text(ch, Mods::default()), &dispatcher);
        }
        send_key(&mut panel, key_text("w", ctrl), &dispatcher);
        assert_eq!(panel.cpu_runtime().runtime().state.query.text, "foo ");
        send_key(&mut panel, key_text("u", ctrl), &dispatcher);
        assert!(panel.cpu_runtime().runtime().state.query.text.is_empty());

        send_key(&mut panel, key_text("r", ctrl), &dispatcher);
        assert_eq!(drain_rx(&rx), vec![ShellAction::ReloadTheme]);
    }

    #[test]
    fn shell_component_adapter_renders_and_handles_commands() {
        let hub = ServiceHub::offline();
        let snap = Arc::new(hub.snapshot());
        let ctx = SurfaceContext::new(START_MENU_ID, snap, None, (1440.0, 900.0), 1.0, true);
        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);

        let mut driver =
            ComponentPanelDriver::new(Box::new(StartMenu::new()), ctx, dispatcher.clone())
                .expect("component panel driver");

        let meta = driver
            .step_frame(0.0, &dispatcher)
            .expect("step")
            .expect("commit");
        assert!(meta.instance_count > 0);
        assert!(meta.atlas_dirty_y_end > meta.atlas_dirty_y_start);

        let status = driver
            .on_command("status", &[], &dispatcher)
            .expect("status command");
        assert_eq!(status["panel_id"], START_MENU_ID);

        driver.on_keyboard_enter();
        send_key(
            &mut driver,
            key_code(Key::Escape, Mods::default()),
            &dispatcher,
        );
        assert_eq!(drain_rx(&rx), vec![ShellAction::HideLauncher]);
    }

    #[test]
    fn context_menu_click_dispatches_pin_and_unpin_via_rune_pointer_events() {
        let (mut panel, dispatcher, rx) = fixture_panel(LauncherLayout::StartMenu);

        // Open context menu on unpinned `apps.btop` in Browse Apps, render it, locate `ctx-pin`,
        // and click it.
        panel.cpu_runtime_mut().update_state(|s, _tx| {
            s.open_all_apps(None);
            s.open_context_menu(
                "apps.btop".to_owned(),
                "Btop Monitor".to_owned(),
                false,
                ContextMenuOrigin::MenuItem,
                PointerPress { x: 420.0, y: 260.0 },
            );
            true
        });
        let _ = panel.step_frame(0.0, &dispatcher).expect("render ctx menu");
        let (cx, cy) = panel
            .cpu_runtime()
            .runtime()
            .find("ctx-pin")
            .expect("ctx-pin must be laid out");

        panel.on_pointer_move(cx, cy);
        panel.on_pointer_button(cx, cy, PointerButton::Primary, true);
        panel.on_pointer_button(cx, cy, PointerButton::Primary, false);
        let _ = panel
            .step_frame(0.0, &dispatcher)
            .expect("after ctx-pin click");

        assert_eq!(
            drain_rx(&rx),
            vec![ShellAction::PinItem("apps.btop".to_owned())]
        );
        assert!(panel.cpu_runtime().runtime().state.context_menu.is_none());

        // Re-open context menu on now-pinned `apps.btop`, locate `ctx-unpin`, and click it.
        panel.cpu_runtime_mut().update_state(|s, _tx| {
            s.open_context_menu(
                "apps.btop".to_owned(),
                "Btop Monitor".to_owned(),
                false,
                ContextMenuOrigin::MenuItem,
                PointerPress { x: 420.0, y: 260.0 },
            );
            true
        });
        let _ = panel
            .step_frame(0.0, &dispatcher)
            .expect("render unpin ctx menu");
        let (ux, uy) = panel
            .cpu_runtime()
            .runtime()
            .find("ctx-unpin")
            .expect("ctx-unpin must be laid out");

        panel.on_pointer_move(ux, uy);
        panel.on_pointer_button(ux, uy, PointerButton::Primary, true);
        panel.on_pointer_button(ux, uy, PointerButton::Primary, false);
        let _ = panel
            .step_frame(0.0, &dispatcher)
            .expect("after ctx-unpin click");

        assert_eq!(
            drain_rx(&rx),
            vec![ShellAction::UnpinItem("apps.btop".to_owned())]
        );
    }

    #[test]
    fn page_navigation_shift_tab_breadcrumb_back_and_context_sync() {
        let (mut panel, dispatcher, _rx) = fixture_panel(LauncherLayout::StartMenu);
        panel.on_keyboard_enter();

        // Navigate via dotted path `appearance.themes`, verify breadcrumbs, then Backspace back.
        let _ = panel
            .on_command("show", &["appearance.themes".to_owned()], &dispatcher)
            .expect("show dotted route");
        let _ = panel.step_frame(0.0, &dispatcher).expect("frame");
        assert!(matches!(
            &panel.cpu_runtime().runtime().state.mode,
            ViewMode::Browse { route, breadcrumbs }
                if route == "appearance.themes"
                    && breadcrumbs == &["Appearance".to_owned(), "Themes".to_owned()]
        ));

        // PageDown / PageUp and Tab / Shift+Tab navigate the theme list.
        let count = panel.cpu_runtime().runtime().state.browse_rows.len();
        assert!(count >= 4);
        send_key(
            &mut panel,
            key_code(Key::PageDown, Mods::default()),
            &dispatcher,
        );
        assert_eq!(
            panel.cpu_runtime().runtime().state.browse_selected,
            count - 1
        );
        send_key(
            &mut panel,
            key_code(Key::PageUp, Mods::default()),
            &dispatcher,
        );
        assert_eq!(panel.cpu_runtime().runtime().state.browse_selected, 0);

        send_key(&mut panel, key_code(Key::Tab, Mods::default()), &dispatcher);
        assert_eq!(panel.cpu_runtime().runtime().state.browse_selected, 1);
        let shift = Mods {
            shift: true,
            ..Mods::default()
        };
        send_key(&mut panel, key_code(Key::Tab, shift), &dispatcher);
        assert_eq!(panel.cpu_runtime().runtime().state.browse_selected, 0);

        // Backspace steps back from `appearance.themes` -> `appearance` -> `Home`.
        send_key(
            &mut panel,
            key_code(Key::Backspace, Mods::default()),
            &dispatcher,
        );
        assert!(matches!(
            &panel.cpu_runtime().runtime().state.mode,
            ViewMode::Browse { route, .. } if route == "appearance"
        ));
        send_key(
            &mut panel,
            key_code(Key::Left, Mods::default()),
            &dispatcher,
        );
        assert_eq!(panel.cpu_runtime().runtime().state.mode, ViewMode::Home);

        // Context sync applies live theme preset from ServiceHub without touching disk.
        let hub = ServiceHub::offline();
        let _ = hub.apply_theme_preset("nord").expect("apply nord preset");
        let snap = Arc::new(hub.snapshot());
        let ctx = SurfaceContext::new(START_MENU_ID, snap, None, (1440.0, 900.0), 1.0, true);
        panel.on_context(&ctx);
        assert_eq!(panel.cpu_runtime().runtime().state.look.name, "nord");
    }

    #[test]
    fn panel_background_click_absorbs_without_dismissing_and_preserves_child_clicks() {
        let (mut panel, dispatcher, rx) = fixture_panel(LauncherLayout::StartMenu);
        panel.on_keyboard_enter();

        // Focus the query input by typing a character first, then click a non-interactive area
        // inside `startmenu-panel` (the passive pinned preview strip).
        send_key(&mut panel, key_text("a", Mods::default()), &dispatcher);
        send_key(
            &mut panel,
            key_code(Key::Escape, Mods::default()),
            &dispatcher,
        );
        assert!(panel.cpu_runtime().runtime().state.query.text.is_empty());
        assert!(drain_rx(&rx).is_empty());

        let (px, py) = panel
            .cpu_runtime()
            .runtime()
            .find("startmenu-pinned-preview")
            .expect("pinned preview strip laid out");
        panel.on_pointer_move(px, py);
        panel.on_pointer_button(px, py, PointerButton::Primary, true);
        panel.on_pointer_button(px, py, PointerButton::Primary, false);
        let _ = panel
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("after non-interactive panel click");

        assert!(
            panel.cpu_runtime().runtime().state.visible,
            "clicking a non-interactive region inside startmenu-panel must not dismiss"
        );
        assert!(
            drain_rx(&rx).is_empty(),
            "non-interactive panel click must emit no HideLauncher"
        );

        // Clicking an interactive control inside `startmenu-panel` must fire normally.
        assert!(
            panel
                .cpu_runtime()
                .runtime()
                .find("startmenu-reload-theme-btn")
                .is_none(),
            "duplicate footer reload-theme button must not be rendered"
        );

        let (apps_x, apps_y) = panel
            .cpu_runtime()
            .runtime()
            .find("startmenu-all-apps-btn")
            .expect("all apps button laid out");
        panel.on_pointer_move(apps_x, apps_y);
        panel.on_pointer_button(apps_x, apps_y, PointerButton::Primary, true);
        panel.on_pointer_button(apps_x, apps_y, PointerButton::Primary, false);
        let _ = panel
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("after all apps button click");
        assert!(matches!(
            &panel.cpu_runtime().runtime().state.mode,
            ViewMode::Browse { route, .. } if route == "apps"
        ));

        let (settings_x, settings_y) = panel
            .cpu_runtime()
            .runtime()
            .find(SETTINGS_BUTTON_KEY)
            .expect("footer settings button laid out");
        panel.on_pointer_move(settings_x, settings_y);
        panel.on_pointer_button(settings_x, settings_y, PointerButton::Primary, true);
        panel.on_pointer_button(settings_x, settings_y, PointerButton::Primary, false);
        let _ = panel
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("after settings button click");
        assert_eq!(
            drain_rx(&rx),
            vec![ShellAction::OpenSettings(None), ShellAction::HideLauncher]
        );

        // Also verify component_view absorbs interior clicks and dismisses on scrim clicks.
        let hub = ServiceHub::offline();
        let snap = Arc::new(hub.snapshot());
        let ctx = SurfaceContext::new(START_MENU_ID, snap, None, (1440.0, 900.0), 1.0, true);
        let (comp_tx, comp_rx) = mpsc::channel();
        let comp_disp = ShellDispatcher::from_mpsc(comp_tx);
        let mut comp_driver =
            ComponentPanelDriver::new(Box::new(StartMenu::new()), ctx, comp_disp.clone())
                .expect("component panel driver");
        let _ = comp_driver.step_frame(0.0, &comp_disp).expect("frame");

        // Center of 1440x900 viewport is inside the centered 780x760 panel.
        comp_driver.on_pointer_move(720.0, 450.0);
        comp_driver.on_pointer_button(720.0, 450.0, PointerButton::Primary, true);
        comp_driver.on_pointer_button(720.0, 450.0, PointerButton::Primary, false);
        let _ = comp_driver
            .step_frame(1.0 / 60.0, &comp_disp)
            .expect("step");
        assert!(
            drain_rx(&comp_rx).is_empty(),
            "component_view interior click must not dismiss"
        );

        // Top-left corner (10, 10) is on the scrim outside the centered panel.
        comp_driver.on_pointer_move(10.0, 10.0);
        comp_driver.on_pointer_button(10.0, 10.0, PointerButton::Primary, true);
        comp_driver.on_pointer_button(10.0, 10.0, PointerButton::Primary, false);
        let _ = comp_driver
            .step_frame(1.0 / 60.0, &comp_disp)
            .expect("step");
        assert_eq!(drain_rx(&comp_rx), vec![ShellAction::HideLauncher]);
    }

    #[test]
    fn toggle_route_identity_is_symmetric_across_builtin_aliases_and_submenu_ids() {
        let state = StartMenuState::new(
            KylverLook::default(),
            fixture_launcher(),
            LauncherConfig::default(),
        );
        let mut panel = StartMenu::from_state(state)
            .into_rune_panel()
            .expect("panel");
        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);

        // Pair 1: "themes" <-> "appearance.themes" in both directions.
        for (open_arg, close_arg) in [
            ("themes", "appearance.themes"),
            ("appearance.themes", "themes"),
        ] {
            let opened = panel
                .on_command("toggle", &[open_arg.to_owned()], &dispatcher)
                .expect("open route");
            assert_eq!(opened["visible"], true);
            assert_eq!(opened["action"], "opened");
            assert_eq!(opened["route_key"], "builtin:themes");
            assert_eq!(
                drain_rx(&rx),
                vec![ShellAction::ShowPanel(START_MENU_ID.to_owned())]
            );

            let closed = panel
                .on_command("toggle", &[close_arg.to_owned()], &dispatcher)
                .expect("symmetric close route");
            assert_eq!(closed["visible"], false);
            assert_eq!(closed["action"], "closed");
            assert_eq!(closed["route_key"], "builtin:themes");
            assert_eq!(
                drain_rx(&rx),
                vec![ShellAction::HidePanel(START_MENU_ID.to_owned())]
            );
        }

        // Pair 2: "power" <-> "session" in both directions.
        for (open_arg, close_arg) in [("power", "session"), ("session", "power")] {
            let opened = panel
                .on_command("toggle", &[open_arg.to_owned()], &dispatcher)
                .expect("open route");
            assert_eq!(opened["visible"], true);
            assert_eq!(opened["action"], "opened");
            assert_eq!(opened["route_key"], "builtin:power");
            assert_eq!(
                drain_rx(&rx),
                vec![ShellAction::ShowPanel(START_MENU_ID.to_owned())]
            );

            let closed = panel
                .on_command("toggle", &[close_arg.to_owned()], &dispatcher)
                .expect("symmetric close route");
            assert_eq!(closed["visible"], false);
            assert_eq!(closed["action"], "closed");
            assert_eq!(closed["route_key"], "builtin:power");
            assert_eq!(
                drain_rx(&rx),
                vec![ShellAction::HidePanel(START_MENU_ID.to_owned())]
            );
        }
    }

    #[test]
    fn ctrl_comma_and_settings_menu_item_emit_open_settings_and_hide_launcher() {
        let (mut panel, dispatcher, rx) = fixture_panel(LauncherLayout::StartMenu);
        panel.on_keyboard_enter();

        // 1. Ctrl+, emits OpenSettings(None) followed by HideLauncher.
        let ctrl = Mods {
            ctrl: true,
            ..Mods::default()
        };
        send_key(&mut panel, key_text(",", ctrl), &dispatcher);
        assert_eq!(
            drain_rx(&rx),
            vec![ShellAction::OpenSettings(None), ShellAction::HideLauncher]
        );

        // 2. Top-level "Settings" entry exists in the built-in menu tree and activating it emits
        //    OpenSettings(None) + HideLauncher.
        let mut state = StartMenuState::new(
            KylverLook::default(),
            fixture_launcher(),
            LauncherConfig::default(),
        );
        let settings_idx = state
            .tree_rows
            .iter()
            .position(|row| row.item_id == "settings")
            .expect("top-level settings entry present");
        assert_eq!(state.tree_rows[settings_idx].label, "Settings");
        state.activate_tree_row(settings_idx, None);
        assert_eq!(
            state.take_actions(),
            vec![ShellAction::OpenSettings(None), ShellAction::HideLauncher]
        );
    }

    #[test]
    fn start_menu_respects_pinned_layout_top_inset_backdrop_dim_and_scrollbars() {
        use kylver_services::{BarPosition, PinnedLayout};

        let hub = ServiceHub::offline();
        let mut snap = hub.snapshot();
        snap.launcher = fixture_launcher();
        snap.config.launcher.pinned_layout = PinnedLayout::List;
        snap.config.launcher.top_inset_auto = true;
        snap.config.launcher.top_inset_px = 72.0;
        snap.config.launcher.backdrop_dim = 55;
        snap.config.bar.position = BarPosition::Top;
        snap.config.bar.floating = true;
        snap.config.bar.floating_margin_y = 12.0;
        snap.config.scrollbars.expand_on_hover = true;
        snap.config.scrollbars.hover_width = 14;

        let mut state = StartMenuState::from_snapshot(&snap);
        assert_eq!(state.pinned_cols(), 1);
        assert!(state.effective_top_inset() >= 36.0);
        assert_eq!(state.look.scrollbar_hover_width, Some(14.0));

        // Switching to explicit top_inset_px & disabled scrollbar hover expansion updates live.
        snap.config.launcher.top_inset_auto = false;
        snap.config.launcher.pinned_layout = PinnedLayout::Tiles;
        snap.config.scrollbars.expand_on_hover = false;
        snap.slices.bump(ServiceSlice::Config);
        let ctx = SurfaceContext::new(
            START_MENU_ID,
            Arc::new(snap),
            None,
            (1440.0, 900.0),
            1.0,
            true,
        );
        assert!(state.apply_context(&ctx));
        assert_eq!(state.pinned_cols(), PIN_GRID_COLS);
        assert!((state.effective_top_inset() - 72.0).abs() < 0.01);
        assert_eq!(state.look.scrollbar_hover_width, None);
    }

    #[test]
    fn scrollbars_only_config_change_marks_dirty_and_switch_theme_preserves_hover_width() {
        let hub = ServiceHub::offline();
        let mut snap = hub.snapshot();
        snap.launcher = fixture_launcher();
        snap.config.scrollbars.expand_on_hover = true;
        snap.config.scrollbars.hover_width = 12;

        let mut state = StartMenuState::from_snapshot(&snap);
        assert_eq!(state.look.scrollbar_hover_width, Some(12.0));

        // 1. Changing ONLY `config.scrollbars.hover_width` (with theme, launcher, bar unchanged)
        //    must still return `true` from `apply_context` and refresh `look.scrollbar_hover_width`.
        snap.config.scrollbars.hover_width = 18;
        snap.slices.bump(ServiceSlice::Config);
        let ctx_widen = SurfaceContext::new(
            START_MENU_ID,
            Arc::new(snap.clone()),
            None,
            (1440.0, 900.0),
            1.0,
            true,
        );
        assert!(
            state.apply_context(&ctx_widen),
            "changing only config.scrollbars.hover_width must mark StartMenuState dirty"
        );
        assert_eq!(state.look.scrollbar_hover_width, Some(18.0));

        // 2. Disabling ONLY `config.scrollbars.expand_on_hover` must also mark dirty.
        snap.config.scrollbars.expand_on_hover = false;
        snap.slices.bump(ServiceSlice::Config);
        let ctx_disable = SurfaceContext::new(
            START_MENU_ID,
            Arc::new(snap.clone()),
            None,
            (1440.0, 900.0),
            1.0,
            true,
        );
        assert!(
            state.apply_context(&ctx_disable),
            "disabling only config.scrollbars.expand_on_hover must mark StartMenuState dirty"
        );
        assert_eq!(state.look.scrollbar_hover_width, None);

        // 3. Re-enabling scrollbar hover expansion and switching theme inline must preserve
        //    `scrollbar_hover_width`.
        snap.config.scrollbars.expand_on_hover = true;
        snap.config.scrollbars.hover_width = 15;
        snap.slices.bump(ServiceSlice::Config);
        let ctx_enable = SurfaceContext::new(
            START_MENU_ID,
            Arc::new(snap),
            None,
            (1440.0, 900.0),
            1.0,
            true,
        );
        assert!(state.apply_context(&ctx_enable));
        assert_eq!(state.look.scrollbar_hover_width, Some(15.0));

        state.open_route("themes", None);
        assert!(
            !state.browse_rows.is_empty(),
            "built-in themes route contains theme presets"
        );
        state.activate_browse_index(0, None);
        assert!(
            matches!(
                state.take_actions().as_slice(),
                [ShellAction::ApplyThemePreset(_)]
            ),
            "activating first row in themes route must execute SwitchTheme"
        );
        assert_eq!(
            state.look.scrollbar_hover_width,
            Some(15.0),
            "SwitchTheme must preserve configured scrollbar_hover_width"
        );
    }

    #[test]
    fn start_menu_rune_panel_handles_ime_preedit_commit_and_touch() {
        use rune::TouchPhase;

        let hub = ServiceHub::offline();
        let mut snap = hub.snapshot();
        snap.launcher = fixture_launcher();
        let mut panel = StartMenu::from_snapshot(&snap)
            .into_rune_panel()
            .expect("build start menu rune panel");
        let dispatcher = ShellDispatcher::noop();

        panel.set_viewport((1440.0, 900.0), 1.0);
        panel.set_visible(true);
        panel.on_keyboard_enter();
        let _ = panel.step_frame(0.0, &dispatcher).expect("initial layout");

        let ime_state = panel.ime_state();
        assert!(
            ime_state.enabled && !ime_state.secure && ime_state.cursor_rect.is_some(),
            "visible StartMenu search text_input must publish enabled non-secure PanelImeState with caret rect; got {ime_state:?}"
        );

        panel.on_ime_focus(true);
        panel.on_ime_preedit(Some("ふ".to_owned()), 0, 3);
        let _ = panel
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("preedit frame");
        assert!(
            panel.cpu_runtime().runtime().state.query.is_composing(),
            "StartMenu search field must show active IME composition during preedit"
        );

        panel.on_ime_commit("Foot".to_owned());
        let _ = panel
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("commit frame");
        assert_eq!(panel.cpu_runtime().runtime().state.query.text, "Foot");
        assert!(!panel.cpu_runtime().runtime().state.query.is_composing());
        assert!(panel.cpu_runtime().runtime().state.is_searching());

        // Forward a touch tap on the backdrop scrim (top-left corner) to dismiss cleanly.
        panel.on_touch(0, TouchPhase::Started, 8.0, 8.0, 100);
        let _ = panel
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("touch start");
        panel.on_touch(0, TouchPhase::Ended, 8.0, 8.0, 130);
        let _ = panel
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("touch end");
    }

    #[test]
    fn modal_redirect_commands_open_modal_without_flashing_start_menu() {
        let (mut panel, dispatcher, rx) = fixture_panel(LauncherLayout::StartMenu);
        panel.set_visible(false);
        let _ = drain_rx(&rx);

        // 1. From hidden state: `toggle clipboard` opens the modal without showing StartMenu,
        //    and repeated `toggle clipboard` behaves identically without stale route_key state.
        for _ in 0..2 {
            let reply = panel
                .on_command("toggle", &["clipboard".to_owned()], &dispatcher)
                .expect("toggle clipboard");
            assert_eq!(reply["visible"], false);
            assert_eq!(reply["action"], "modal_redirect");
            assert_eq!(reply["modal_id"], "kylver.clipboard");
            assert_eq!(reply["route_key"], "modal:kylver.clipboard");
            assert!(!panel.cpu_runtime().runtime().state.visible);
            assert_eq!(
                panel
                    .cpu_runtime()
                    .runtime()
                    .state
                    .active_route_key
                    .as_deref(),
                Some("builtin:root")
            );
            assert_eq!(
                drain_rx(&rx),
                vec![ShellAction::open_modal_with_args(
                    "kylver.clipboard",
                    serde_json::json!({})
                )]
            );
        }

        // 2. From hidden state: `show theme-picker` redirects directly with visible=false.
        let show_reply = panel
            .on_command("show", &["theme-picker".to_owned()], &dispatcher)
            .expect("show theme-picker");
        assert_eq!(show_reply["visible"], false);
        assert_eq!(show_reply["action"], "modal_redirect");
        assert_eq!(show_reply["modal_id"], "kylver.theme-picker");
        assert!(!panel.cpu_runtime().runtime().state.visible);
        assert_eq!(
            drain_rx(&rx),
            vec![ShellAction::open_modal_with_args(
                "kylver.theme-picker",
                serde_json::json!({})
            )]
        );

        // 3. From visible state: open StartMenu first, then `toggle emojis` hides StartMenu
        //    cleanly and opens `kylver.emojis` without emitting ShowPanel.
        let opened = panel
            .on_command("show", &["apps".to_owned()], &dispatcher)
            .expect("open apps");
        assert_eq!(opened["visible"], true);
        assert_eq!(
            drain_rx(&rx),
            vec![ShellAction::ShowPanel(START_MENU_ID.to_owned())]
        );

        let emoji_reply = panel
            .on_command("toggle", &["emojis".to_owned()], &dispatcher)
            .expect("toggle emojis from visible");
        assert_eq!(emoji_reply["visible"], false);
        assert_eq!(emoji_reply["action"], "modal_redirect");
        assert_eq!(emoji_reply["modal_id"], "kylver.emojis");
        assert!(!panel.cpu_runtime().runtime().state.visible);
        assert_eq!(
            panel
                .cpu_runtime()
                .runtime()
                .state
                .active_route_key
                .as_deref(),
            Some("builtin:root")
        );
        assert_eq!(
            drain_rx(&rx),
            vec![
                ShellAction::HidePanel(START_MENU_ID.to_owned()),
                ShellAction::open_modal_with_args("kylver.emojis", serde_json::json!({})),
            ]
        );

        // 4. From visible state: `show clipboard` with JSON args forwards args and hides StartMenu.
        let _ = panel
            .on_command("show", &["root".to_owned()], &dispatcher)
            .expect("open root");
        let _ = drain_rx(&rx);
        let clip_args = r#"{"route":"clipboard","args":{"filter":"pinned"}}"#.to_owned();
        let clip_reply = panel
            .on_command("show", &[clip_args], &dispatcher)
            .expect("show clipboard with args");
        assert_eq!(clip_reply["visible"], false);
        assert_eq!(clip_reply["modal_id"], "kylver.clipboard");
        assert!(!panel.cpu_runtime().runtime().state.visible);
        assert_eq!(
            drain_rx(&rx),
            vec![
                ShellAction::HidePanel(START_MENU_ID.to_owned()),
                ShellAction::open_modal_with_args(
                    "kylver.clipboard",
                    serde_json::json!({"filter": "pinned"})
                ),
            ]
        );

        // 5. Direct `StartMenuState::open_route` guards `dismiss` on `self.visible`.
        let mut state = StartMenuState::new(
            KylverLook::default(),
            fixture_launcher(),
            LauncherConfig::default(),
        );
        state.open_route("clipboard", None);
        assert!(!state.visible);
        assert_eq!(
            state.take_actions(),
            vec![ShellAction::open_modal_with_args(
                "kylver.clipboard",
                serde_json::json!({})
            )]
        );

        state.visible = true;
        state.open_route("emojis", None);
        assert!(!state.visible);
        assert_eq!(
            state.take_actions(),
            vec![
                ShellAction::open_modal_with_args("kylver.emojis", serde_json::json!({})),
                ShellAction::HideLauncher,
            ]
        );
    }

    #[test]
    fn calculator_provider_ranks_top_copies_on_ctrl_c_keeping_open_and_enter_dismisses() {
        let (mut panel, dispatcher, rx) = fixture_panel(LauncherLayout::StartMenu);
        panel.on_keyboard_enter();

        for ch in ["2", "^", "1", "0", " ", "+", " ", "2", "4"] {
            send_key(&mut panel, key_text(ch, Mods::default()), &dispatcher);
        }

        let (section, kind, label, detail, path) = {
            let s = &panel.cpu_runtime().runtime().state;
            assert!(!s.search_rows.is_empty());
            let first = &s.search_rows[0];
            (
                first.section,
                first.row.kind,
                first.row.label.clone(),
                first.row.detail.clone(),
                first.row.path.clone(),
            )
        };
        assert_eq!(section, SearchSection::Calculator);
        assert_eq!(section.title(), "CALCULATOR");
        assert_eq!(kind, kylver_services::launcher::MenuKind::Calculator);
        assert_eq!(label, "1048");
        assert!(!detail.is_empty());
        assert!(
            path.contains("0x418"),
            "expected hex alternate base: {path}"
        );

        // Ctrl+C copies calculator result, sets footer status_hint, and keeps Start Menu open.
        let ctrl = Mods {
            ctrl: true,
            ..Mods::default()
        };
        send_key(&mut panel, key_text("c", ctrl), &dispatcher);
        assert_eq!(
            drain_rx(&rx),
            vec![ShellAction::CopyToClipboard {
                text: "1048".to_owned(),
                feedback: "Copied 1048".to_owned(),
            }]
        );
        assert!(
            panel.cpu_runtime().runtime().state.visible,
            "Ctrl+C must keep Start Menu open so user can chain calculations"
        );
        assert_eq!(
            panel.cpu_runtime().runtime().state.status_hint.as_deref(),
            Some("Copied 1048")
        );

        // Enter copies calculator result and dismisses cleanly.
        send_key(
            &mut panel,
            key_code(Key::Enter, Mods::default()),
            &dispatcher,
        );
        assert_eq!(
            drain_rx(&rx),
            vec![
                ShellAction::CopyToClipboard {
                    text: "1048".to_owned(),
                    feedback: "Copied 1048".to_owned(),
                },
                ShellAction::HideLauncher,
            ]
        );
        assert!(!panel.cpu_runtime().runtime().state.visible);
        assert_eq!(
            panel.cpu_runtime().runtime().state.status_hint.as_deref(),
            Some("Copied 1048")
        );
    }

    #[test]
    fn calculator_disabled_in_config_produces_zero_calculator_rows() {
        let mut state = StartMenuState::new(
            KylverLook::default(),
            fixture_launcher(),
            LauncherConfig {
                enable_calculator: false,
                ..LauncherConfig::default()
            },
        );
        state.set_query("2^10 + 24");
        assert!(
            !state
                .search_rows
                .iter()
                .any(|entry| entry.section == SearchSection::Calculator
                    || entry.row.kind == kylver_services::launcher::MenuKind::Calculator),
            "enable_calculator = false must produce zero calculator rows"
        );
    }

    #[test]
    fn command_runner_mode_tab_completes_and_enter_vs_shift_enter_dispatch_terminal_flag() {
        use kylver_services::launcher::{CommandHistoryStore, MenuKind};

        let mut history = CommandHistoryStore::default();
        history.record("htop", true, 1_700_000_000);
        let launcher = fixture_launcher()
            .with_command_runner_data(history, vec!["firefox".to_owned(), "fish".to_owned()]);
        let state = StartMenuState::new(KylverLook::default(), launcher, LauncherConfig::default());
        let mut panel = StartMenu::from_state(state)
            .into_rune_panel()
            .expect("create start menu panel");
        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        panel.set_viewport((1440.0, 900.0), 1.0);
        panel.set_visible(true);
        let _ = panel.step_frame(0.0, &dispatcher).expect("initial frame");
        panel.on_keyboard_enter();

        // Type "> fir" -> exclusive command mode with cmd.run + cmd.path.firefox.
        for ch in [">", " ", "f", "i", "r"] {
            send_key(&mut panel, key_text(ch, Mods::default()), &dispatcher);
        }
        {
            let s = &panel.cpu_runtime().runtime().state;
            assert!(s.is_command_mode());
            assert!(!s.search_rows.is_empty());
            assert!(
                s.search_rows
                    .iter()
                    .all(|entry| entry.section == SearchSection::Command
                        && entry.row.kind == MenuKind::Command),
                "command mode must exclusively emit SearchSection::Command rows"
            );
            assert_eq!(SearchSection::Command.title(), "RUN COMMAND");
            assert_eq!(s.search_rows[0].row.item_id, "cmd.run");
            assert!(
                s.search_rows
                    .iter()
                    .any(|entry| entry.row.item_id == "cmd.path.firefox")
            );
        }

        // Tab on primary cmd.run row smartly completes `> firefox ` with caret at end.
        send_key(&mut panel, key_code(Key::Tab, Mods::default()), &dispatcher);
        {
            let s = &panel.cpu_runtime().runtime().state;
            assert_eq!(s.query.text, "> firefox ");
            assert_eq!(s.query.focus, s.query.text.len());
            assert_eq!(s.query.anchor, s.query.text.len());
        }

        // Plain Enter dispatches RunCommand { command: "firefox", terminal: false } + HideLauncher.
        send_key(
            &mut panel,
            key_code(Key::Enter, Mods::default()),
            &dispatcher,
        );
        assert_eq!(
            drain_rx(&rx),
            vec![
                ShellAction::RunCommand {
                    command: "firefox".to_owned(),
                    terminal: false,
                },
                ShellAction::HideLauncher,
            ]
        );
        assert!(!panel.cpu_runtime().runtime().state.visible);

        // Re-show, type "> fir", Tab-complete, and press Shift+Enter -> terminal: true.
        panel.set_visible(true);
        let _ = panel.step_frame(0.0, &dispatcher).expect("re-show frame");
        for ch in [">", " ", "f", "i", "r"] {
            send_key(&mut panel, key_text(ch, Mods::default()), &dispatcher);
        }
        send_key(&mut panel, key_code(Key::Tab, Mods::default()), &dispatcher);
        assert_eq!(panel.cpu_runtime().runtime().state.query.text, "> firefox ");

        let shift = Mods {
            shift: true,
            ..Mods::default()
        };
        send_key(&mut panel, key_code(Key::Enter, shift), &dispatcher);
        assert_eq!(
            drain_rx(&rx),
            vec![
                ShellAction::RunCommand {
                    command: "firefox".to_owned(),
                    terminal: true,
                },
                ShellAction::HideLauncher,
            ]
        );

        // Re-show, type ">" to inspect MRU history (`htop`, recorded with terminal: true), and
        // press plain Enter -> preserves row's terminal: true.
        panel.set_visible(true);
        let _ = panel.step_frame(0.0, &dispatcher).expect("re-show frame");
        send_key(&mut panel, key_text(">", Mods::default()), &dispatcher);
        assert_eq!(
            panel.cpu_runtime().runtime().state.search_rows[0]
                .row
                .item_id,
            "cmd.history.0"
        );
        send_key(
            &mut panel,
            key_code(Key::Enter, Mods::default()),
            &dispatcher,
        );
        assert_eq!(
            drain_rx(&rx),
            vec![
                ShellAction::RunCommand {
                    command: "htop".to_owned(),
                    terminal: true,
                },
                ShellAction::HideLauncher,
            ]
        );

        // Re-show, type "> fi" (matching both `fish` and `firefox`), Down twice to highlight
        // `cmd.path.firefox`, and press Tab -> completes `> firefox `.
        panel.set_visible(true);
        let _ = panel.step_frame(0.0, &dispatcher).expect("re-show frame");
        for ch in [">", " ", "f", "i"] {
            send_key(&mut panel, key_text(ch, Mods::default()), &dispatcher);
        }
        let firefox_idx = panel
            .cpu_runtime()
            .runtime()
            .state
            .search_rows
            .iter()
            .position(|entry| entry.row.item_id == "cmd.path.firefox")
            .expect("firefox path completion present");
        for _ in 0..firefox_idx {
            send_key(
                &mut panel,
                key_code(Key::Down, Mods::default()),
                &dispatcher,
            );
        }
        send_key(&mut panel, key_code(Key::Tab, Mods::default()), &dispatcher);
        assert_eq!(panel.cpu_runtime().runtime().state.query.text, "> firefox ");

        // When `enable_command_runner = false`, `>` does not enter command mode.
        let mut disabled = StartMenuState::new(
            KylverLook::default(),
            fixture_launcher().with_command_runner_data(
                CommandHistoryStore::default(),
                vec!["firefox".to_owned()],
            ),
            LauncherConfig {
                enable_command_runner: false,
                ..LauncherConfig::default()
            },
        );
        disabled.set_query("> fir");
        assert!(!disabled.is_command_mode());
        assert!(
            !disabled
                .search_rows
                .iter()
                .any(|entry| entry.section == SearchSection::Command)
        );
    }

    #[test]
    fn modal_routes_and_menu_tree_modal_items_emit_open_modal_cleanly() {
        // Direct open_route redirects for clipboard / emojis / theme-picker without showing panel.
        for (route, expected_modal) in [
            ("clipboard", "kylver.clipboard"),
            ("emojis", "kylver.emojis"),
            ("theme-picker", "kylver.theme-picker"),
        ] {
            let mut state = StartMenuState::new(
                KylverLook::default(),
                fixture_launcher(),
                LauncherConfig::default(),
            );
            state.open_route(route, None);
            assert!(
                !state.visible,
                "open_route({route}) must not flash Start Menu"
            );
            assert_eq!(
                state.take_actions(),
                vec![ShellAction::open_modal(expected_modal)]
            );
        }

        // Activating menu-tree modal items emits ShellAction::open_modal + HideLauncher.
        for (item_id, expected_modal) in [
            ("appearance.theme-picker", "kylver.theme-picker"),
            ("appearance.wallpapers", "kylver.wallpaper-picker"),
            ("utilities.clipboard", "kylver.clipboard"),
            ("utilities.emojis", "kylver.emojis"),
        ] {
            let mut state = StartMenuState::new(
                KylverLook::default(),
                fixture_launcher(),
                LauncherConfig::default(),
            );
            state.on_show();
            state.activate_item_by_id(item_id, None);
            assert!(!state.visible);
            assert_eq!(
                state.take_actions(),
                vec![
                    ShellAction::open_modal(expected_modal),
                    ShellAction::HideLauncher,
                ],
                "unexpected actions for menu-tree modal item {item_id}"
            );
        }
    }

    #[test]
    fn trigger_power_action_respects_confirm_power_actions_and_never_emits_quit() {
        // confirm_power_actions = true -> Logout/Reboot/Shutdown/Suspend require confirmation,
        // Lock always skips confirmation, and Quit is NEVER emitted.
        for (kind, session_action, expected_skip) in [
            (PowerActionKind::Lock, SessionPowerAction::Lock, true),
            (PowerActionKind::Logout, SessionPowerAction::Logout, false),
            (PowerActionKind::Suspend, SessionPowerAction::Suspend, false),
            (PowerActionKind::Reboot, SessionPowerAction::Reboot, false),
            (
                PowerActionKind::Shutdown,
                SessionPowerAction::Shutdown,
                false,
            ),
        ] {
            let mut state = StartMenuState::new(
                KylverLook::default(),
                fixture_launcher(),
                LauncherConfig {
                    confirm_power_actions: true,
                    ..LauncherConfig::default()
                },
            );
            state.on_show();
            state.trigger_power_action(kind, None);
            assert!(!state.visible);
            let actions = state.take_actions();
            assert!(!actions.iter().any(|a| matches!(a, ShellAction::Quit)));
            assert_eq!(
                actions,
                vec![
                    ShellAction::HideLauncher,
                    ShellAction::RequestSessionAction {
                        action: session_action,
                        skip_confirm: expected_skip,
                    },
                ]
            );
        }

        // confirm_power_actions = false -> Logout/Reboot/Shutdown/Suspend emit skip_confirm: true
        // and STILL never emit ShellAction::Quit.
        for (kind, session_action) in [
            (PowerActionKind::Lock, SessionPowerAction::Lock),
            (PowerActionKind::Logout, SessionPowerAction::Logout),
            (PowerActionKind::Suspend, SessionPowerAction::Suspend),
            (PowerActionKind::Reboot, SessionPowerAction::Reboot),
            (PowerActionKind::Shutdown, SessionPowerAction::Shutdown),
        ] {
            let mut state = StartMenuState::new(
                KylverLook::default(),
                fixture_launcher(),
                LauncherConfig {
                    confirm_power_actions: false,
                    ..LauncherConfig::default()
                },
            );
            state.on_show();
            state.trigger_power_action(kind, None);
            assert!(!state.visible);
            let actions = state.take_actions();
            assert!(!actions.iter().any(|a| matches!(a, ShellAction::Quit)));
            assert_eq!(
                actions,
                vec![
                    ShellAction::HideLauncher,
                    ShellAction::RequestSessionAction {
                        action: session_action,
                        skip_confirm: true,
                    },
                ]
            );
        }
    }

    #[test]
    fn cpu_panel_runtime_renders_calculator_card_and_command_mode_cleanly() {
        use kylver_services::launcher::CommandHistoryStore;

        // 1. Calculator result card active (including alternate HEX/BIN strip).
        let mut calc_state = StartMenuState::new(
            KylverLook::default(),
            fixture_launcher(),
            LauncherConfig::default(),
        );
        calc_state.on_show();
        calc_state.set_query("6 * 7");
        assert_eq!(calc_state.search_rows[0].section, SearchSection::Calculator);
        assert_eq!(calc_state.search_rows[0].row.label, "42");
        assert!(calc_state.search_rows[0].row.path.contains("0x2A"));

        let mut calc_rt =
            CpuPanelRuntime::new(START_MENU_ID, calc_state, view::view, (1440.0, 900.0), 1.0)
                .expect("create calculator cpu runtime");
        assert_eq!(calc_rt.font_smoothing(), FontSmoothing::Off);
        let spec = StartMenu::surface_spec();
        let glass = calc_rt.runtime().state.glass_spec(&spec);
        let calc_meta = calc_rt
            .step_frame(0.0, glass)
            .expect("step calculator frame")
            .expect("calculator frame commit");
        assert!(calc_meta.instance_count > 10);
        assert!(
            calc_rt.max_seen_atlas_row() > 0,
            "calculator hero card must populate R8 CPU glyph atlas rows"
        );
        assert!(
            calc_meta.atlas_dirty_y_end > calc_meta.atlas_dirty_y_start,
            "calculator hero card must emit dirty R8 glyph atlas rows"
        );
        assert!(
            calc_rt
                .runtime()
                .find("startmenu-calc-copy-pill-0")
                .is_some(),
            "calculator card copy pill must be laid out"
        );
        assert!(
            calc_rt.runtime().find(&row_element_key(0)).is_some(),
            "calculator card row must be laid out"
        );
        calc_rt.on_frame_done(calc_meta.slot_idx, calc_meta.frame_seq);

        // 2. Command runner mode active (`> fir`) with header Run Command pill + completions.
        let mut cmd_state = StartMenuState::new(
            KylverLook::default(),
            fixture_launcher().with_command_runner_data(
                CommandHistoryStore::default(),
                vec!["firefox".to_owned(), "fish".to_owned()],
            ),
            LauncherConfig::default(),
        );
        cmd_state.on_show();
        cmd_state.set_query("> fir");
        assert!(cmd_state.is_command_mode());
        assert_eq!(cmd_state.search_rows[0].section, SearchSection::Command);

        let mut cmd_rt =
            CpuPanelRuntime::new(START_MENU_ID, cmd_state, view::view, (1440.0, 900.0), 1.0)
                .expect("create command-mode cpu runtime");
        assert_eq!(cmd_rt.font_smoothing(), FontSmoothing::Off);
        let cmd_glass = cmd_rt.runtime().state.glass_spec(&spec);
        let cmd_meta = cmd_rt
            .step_frame(0.0, cmd_glass)
            .expect("step command-mode frame")
            .expect("command-mode frame commit");
        assert!(cmd_meta.instance_count > 10);
        assert!(
            cmd_rt.max_seen_atlas_row() > 0,
            "command runner list must populate R8 CPU glyph atlas rows"
        );
        assert!(
            cmd_meta.atlas_dirty_y_end > cmd_meta.atlas_dirty_y_start,
            "command runner list must emit dirty R8 glyph atlas rows"
        );
        assert!(
            cmd_rt
                .runtime()
                .find("startmenu-command-mode-pill")
                .is_some(),
            "header Run Command mode pill must be laid out in > command mode"
        );
        assert!(
            cmd_rt.runtime().find(&row_element_key(0)).is_some(),
            "primary command row must be laid out"
        );
        cmd_rt.on_frame_done(cmd_meta.slot_idx, cmd_meta.frame_seq);
    }

    #[test]
    fn calculator_ctrl_c_ignores_non_calculator_selection_and_respects_query_text_selection() {
        use kylver_services::launcher::MenuKind;

        // Include an app matching "2+2" so both a Calculator row (index 0) and a non-calculator
        // row (index 1) appear simultaneously for the same query.
        let mut launcher = fixture_launcher();
        launcher.apps.push(sample_app(
            "math-notes",
            "2+2 Scratchpad",
            "math-notes",
            false,
            AppBadge::None,
            &["2+2", "math"],
        ));
        launcher.menu_tree =
            build_kylver_menu_tree(&launcher.apps, kylver_services::bundled_preset_names());

        let state = StartMenuState::new(KylverLook::default(), launcher, LauncherConfig::default());
        let mut panel = StartMenu::from_state(state)
            .into_rune_panel()
            .expect("create start menu panel");
        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        panel.set_viewport((1440.0, 900.0), 1.0);
        panel.set_visible(true);
        let _ = panel.step_frame(0.0, &dispatcher).expect("initial frame");
        panel.on_keyboard_enter();

        for ch in ["2", "+", "2"] {
            send_key(&mut panel, key_text(ch, Mods::default()), &dispatcher);
        }
        {
            let s = &panel.cpu_runtime().runtime().state;
            assert!(
                s.search_rows.len() >= 2,
                "expected calculator row plus matching app row; got {:?}",
                s.search_rows
            );
            assert_eq!(s.search_rows[0].row.kind, MenuKind::Calculator);
            assert_ne!(s.search_rows[1].row.kind, MenuKind::Calculator);
            assert_eq!(s.search_selected, 0);
        }

        let ctrl = Mods {
            ctrl: true,
            ..Mods::default()
        };

        // 1. Move selection down onto the non-calculator row -> Ctrl+C must be a no-op (must NOT
        //    silently copy search_rows[0]).
        send_key(
            &mut panel,
            key_code(Key::Down, Mods::default()),
            &dispatcher,
        );
        assert_eq!(panel.cpu_runtime().runtime().state.search_selected, 1);
        send_key(&mut panel, key_text("c", ctrl), &dispatcher);
        assert!(
            drain_rx(&rx).is_empty(),
            "Ctrl+C must not copy calculator result when a non-calculator row is selected"
        );
        assert!(panel.cpu_runtime().runtime().state.status_hint.is_none());
        assert!(panel.cpu_runtime().runtime().state.visible);

        // 2. Move back to the calculator row (index 0) and select text inside `query`
        //    (`anchor != focus`) -> Ctrl+C must fall through to `text_input` rather than emitting
        //    `ShellAction::CopyToClipboard` for the calculator answer.
        send_key(&mut panel, key_code(Key::Up, Mods::default()), &dispatcher);
        assert_eq!(panel.cpu_runtime().runtime().state.search_selected, 0);
        panel.cpu_runtime_mut().update_state(|s, _tx| {
            s.query.anchor = 0;
            s.query.focus = s.query.text.len();
            true
        });
        send_key(&mut panel, key_text("c", ctrl), &dispatcher);
        assert!(
            drain_rx(&rx).is_empty(),
            "Ctrl+C with active query selection must fall through to text_input"
        );
        assert!(panel.cpu_runtime().runtime().state.status_hint.is_none());

        // 3. Collapse the query selection -> Ctrl+C copies the highlighted calculator row.
        panel.cpu_runtime_mut().update_state(|s, _tx| {
            let end = s.query.text.len();
            s.query.anchor = end;
            s.query.focus = end;
            true
        });
        send_key(&mut panel, key_text("c", ctrl), &dispatcher);
        assert_eq!(
            drain_rx(&rx),
            vec![ShellAction::CopyToClipboard {
                text: "4".to_owned(),
                feedback: "Copied 4".to_owned(),
            }]
        );
        assert!(panel.cpu_runtime().runtime().state.visible);
        assert_eq!(
            panel.cpu_runtime().runtime().state.status_hint.as_deref(),
            Some("Copied 4")
        );
    }

    #[test]
    fn command_runner_and_calculator_edge_cases_and_browse_submenu_preservation() {
        use kylver_services::launcher::CommandHistoryStore;

        // 1. Empty history: `> ` + Enter is a clean no-op (no empty RunCommand, stays visible),
        //    and `> zzznonexistent` + Tab leaves query.text untouched.
        let (mut panel, dispatcher, rx) = fixture_panel(LauncherLayout::StartMenu);
        panel.on_keyboard_enter();

        for ch in [">", " "] {
            send_key(&mut panel, key_text(ch, Mods::default()), &dispatcher);
        }
        assert!(panel.cpu_runtime().runtime().state.is_command_mode());
        assert!(panel.cpu_runtime().runtime().state.search_rows.is_empty());
        send_key(
            &mut panel,
            key_code(Key::Enter, Mods::default()),
            &dispatcher,
        );
        assert!(
            drain_rx(&rx).is_empty(),
            "`> ` + Enter with empty history must not emit an empty RunCommand"
        );
        assert!(panel.cpu_runtime().runtime().state.visible);

        for ch in [
            "z", "z", "z", "n", "o", "n", "e", "x", "i", "s", "t", "e", "n", "t",
        ] {
            send_key(&mut panel, key_text(ch, Mods::default()), &dispatcher);
        }
        assert_eq!(
            panel.cpu_runtime().runtime().state.query.text,
            "> zzznonexistent"
        );
        send_key(&mut panel, key_code(Key::Tab, Mods::default()), &dispatcher);
        assert_eq!(
            panel.cpu_runtime().runtime().state.query.text,
            "> zzznonexistent",
            "`> zzznonexistent` + Tab must leave query.text untouched when no completions exist"
        );

        // 2. Non-empty history: `> ` + Tab completes the highlighted history item.
        let mut history = CommandHistoryStore::default();
        history.record("btop --utf-force", true, 1_700_000_000);
        history.record("htop", true, 1_700_000_001);
        let hist_launcher = fixture_launcher().with_command_runner_data(history, Vec::new());
        let hist_state = StartMenuState::new(
            KylverLook::default(),
            hist_launcher,
            LauncherConfig::default(),
        );
        let mut hist_panel = StartMenu::from_state(hist_state)
            .into_rune_panel()
            .expect("create history panel");
        let (htx, _hrx) = mpsc::channel();
        let hdisp = ShellDispatcher::from_mpsc(htx);
        hist_panel.set_viewport((1440.0, 900.0), 1.0);
        hist_panel.set_visible(true);
        let _ = hist_panel.step_frame(0.0, &hdisp).expect("frame");
        hist_panel.on_keyboard_enter();

        for ch in [">", " "] {
            send_key(&mut hist_panel, key_text(ch, Mods::default()), &hdisp);
        }
        assert_eq!(
            hist_panel.cpu_runtime().runtime().state.search_rows[0]
                .row
                .label,
            "htop"
        );
        send_key(&mut hist_panel, key_code(Key::Tab, Mods::default()), &hdisp);
        assert_eq!(
            hist_panel.cpu_runtime().runtime().state.query.text,
            "> htop "
        );

        // 3. Typing `"2+2"` and `"> foot"` inside a Browse submenu (`appearance.themes`) and
        //    pressing Escape clears the query while preserving Browse mode & `nav_stack`.
        let (mut browse_panel, bdisp, brx) = fixture_panel(LauncherLayout::StartMenu);
        let _ = browse_panel
            .on_command("show", &["appearance.themes".to_owned()], &bdisp)
            .expect("show appearance.themes");
        let _ = drain_rx(&brx);
        let _ = browse_panel.step_frame(0.0, &bdisp).expect("frame");
        browse_panel.on_keyboard_enter();

        let expected_mode = browse_panel.cpu_runtime().runtime().state.mode.clone();
        let expected_nav = browse_panel.cpu_runtime().runtime().state.nav_stack.clone();
        assert_eq!(
            expected_nav,
            vec!["root".to_owned(), "appearance".to_owned()]
        );

        for query_chars in [vec!["2", "+", "2"], vec![">", " ", "f", "o", "o", "t"]] {
            for ch in query_chars {
                send_key(&mut browse_panel, key_text(ch, Mods::default()), &bdisp);
            }
            assert!(browse_panel.cpu_runtime().runtime().state.is_searching());
            send_key(
                &mut browse_panel,
                key_code(Key::Escape, Mods::default()),
                &bdisp,
            );
            let s = &browse_panel.cpu_runtime().runtime().state;
            assert!(s.visible);
            assert!(s.query.text.is_empty());
            assert_eq!(s.mode, expected_mode);
            assert_eq!(s.nav_stack, expected_nav);
            assert!(drain_rx(&brx).is_empty());
        }
    }

    #[test]
    fn pinned_tile_context_menu_closes_on_pin_and_unpin_mutations() {
        let (mut panel, dispatcher, rx) = fixture_panel(LauncherLayout::StartMenu);

        // Open context menu on pinned tile 0 ("apps.foot") and confirm it lays out `ctx-unpin`.
        panel.cpu_runtime_mut().update_state(|s, _tx| {
            s.open_context_menu(
                "apps.foot".to_owned(),
                "Foot Terminal".to_owned(),
                false,
                ContextMenuOrigin::PinnedTile { index: 0 },
                PointerPress { x: 640.0, y: 260.0 },
            );
            true
        });
        let _ = panel
            .step_frame(0.0, &dispatcher)
            .expect("render pinned ctx menu");
        assert!(panel.cpu_runtime().runtime().state.context_menu.is_some());
        assert!(
            panel.cpu_runtime().runtime().find("ctx-unpin").is_some(),
            "valid pinned tile context menu must render ctx-unpin"
        );

        // Unpinning via IPC command (`unpin_item`) must close the stale context menu.
        let unpin_res = panel
            .on_command("unpin", &["apps.foot".to_owned()], &dispatcher)
            .expect("unpin command");
        assert_eq!(unpin_res["changed"], true);
        assert_eq!(
            drain_rx(&rx),
            vec![ShellAction::UnpinItem("apps.foot".to_owned())]
        );
        assert!(
            panel.cpu_runtime().runtime().state.context_menu.is_none(),
            "unpinning the targeted pinned tile must close its stale context menu"
        );
        let _ = panel
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("frame after unpin");
        assert!(
            panel.cpu_runtime().runtime().find("ctx-unpin").is_none(),
            "closed context menu must no longer render ctx-unpin"
        );

        // Direct state checks: unpinning a preceding tile invalidates index 1, and pinning a new
        // item invalidates an open PinnedTile menu, while a no-op pin leaves it open.
        let mut state = StartMenuState::new(
            KylverLook::default(),
            fixture_launcher(),
            LauncherConfig::default(),
        );
        state.visible = true;
        state.open_context_menu(
            "apps.firefox".to_owned(),
            "Firefox".to_owned(),
            false,
            ContextMenuOrigin::PinnedTile { index: 1 },
            PointerPress { x: 720.0, y: 260.0 },
        );
        assert!(state.unpin_item("apps.foot"));
        assert!(
            state.context_menu.is_none(),
            "unpinning an earlier tile must close a shifted/out-of-bounds PinnedTile context menu"
        );

        state.open_context_menu(
            "apps.firefox".to_owned(),
            "Firefox".to_owned(),
            false,
            ContextMenuOrigin::PinnedTile { index: 0 },
            PointerPress { x: 640.0, y: 260.0 },
        );
        assert!(
            !state.pin_item("apps.firefox"),
            "pinning an already-pinned item is a no-op"
        );
        assert!(
            state.context_menu.is_some(),
            "no-op pin_item must not dismiss an open context menu"
        );
        assert!(state.pin_item("apps.btop"));
        assert!(
            state.context_menu.is_none(),
            "mutating pins via pin_item must close an open PinnedTile context menu"
        );
    }

    #[test]
    fn context_menu_reconciles_on_apply_context_pin_mutations_and_survives_unrelated_ticks() {
        use kylver_services::PinnedLayout;

        let hub = ServiceHub::offline();
        let mut snap = hub.snapshot();
        snap.launcher = fixture_launcher();

        let mut state = StartMenuState::from_snapshot(&snap);
        state.visible = true;

        let make_ctx = |snapshot: &ShellSnapshot, visible: bool| {
            SurfaceContext::new(
                START_MENU_ID,
                Arc::new(snapshot.clone()),
                None,
                (1440.0, 900.0),
                1.0,
                visible,
            )
        };

        // Open context menu on PinnedTile { index: 0 } ("apps.foot").
        state.open_context_menu(
            "apps.foot".to_owned(),
            "Foot Terminal".to_owned(),
            false,
            ContextMenuOrigin::PinnedTile { index: 0 },
            PointerPress { x: 640.0, y: 260.0 },
        );

        // 1. Unrelated clock tick (no subscribed slice changed) preserves the context menu.
        snap.slices.bump(ServiceSlice::Clock);
        assert!(!state.apply_context(&make_ctx(&snap, true)));
        assert!(
            state.context_menu.is_some(),
            "clock tick must not dismiss an open context menu"
        );

        // 2. Unrelated compositor open-window update (pins & apps unchanged) preserves it.
        snap.launcher.open_windows.push(OpenWindowEntry {
            window_id: 99,
            app_id: "btop".to_owned(),
            title: "System Monitor".to_owned(),
            workspace_id: 3,
            focused: false,
            floating: false,
            fullscreen: false,
        });
        snap.slices.bump(ServiceSlice::Compositor);
        assert!(state.apply_context(&make_ctx(&snap, true)));
        assert!(
            state.context_menu.as_ref().is_some_and(|m| {
                m.item_id == "apps.foot" && m.origin == ContextMenuOrigin::PinnedTile { index: 0 }
            }),
            "unrelated compositor update must preserve an unchanged PinnedTile context menu"
        );

        // 3. Reordering pins via `apply_context` (e.g. Settings / pins.toml reload) closes it.
        snap.launcher.pins =
            PinStore::from_ids(["apps.firefox".to_owned(), "apps.foot".to_owned()]);
        snap.slices.bump(ServiceSlice::Launcher);
        assert!(state.apply_context(&make_ctx(&snap, true)));
        assert!(
            state.context_menu.is_none(),
            "reordering pins via apply_context must close stale PinnedTile context menu"
        );

        // 4. Removing the targeted pin via `apply_context` closes it.
        state.open_context_menu(
            "apps.firefox".to_owned(),
            "Firefox".to_owned(),
            false,
            ContextMenuOrigin::PinnedTile { index: 0 },
            PointerPress { x: 640.0, y: 260.0 },
        );
        snap.launcher.pins = PinStore::from_ids(["apps.foot".to_owned()]);
        snap.slices.bump(ServiceSlice::Launcher);
        assert!(state.apply_context(&make_ctx(&snap, true)));
        assert!(
            state.context_menu.is_none(),
            "removing the targeted pin via apply_context must close stale PinnedTile context menu"
        );

        // 5. Appending a new pin via `apply_context` closes an open PinnedTile context menu.
        state.open_context_menu(
            "apps.foot".to_owned(),
            "Foot Terminal".to_owned(),
            false,
            ContextMenuOrigin::PinnedTile { index: 0 },
            PointerPress { x: 640.0, y: 260.0 },
        );
        snap.launcher.pins = PinStore::from_ids(["apps.foot".to_owned(), "apps.btop".to_owned()]);
        snap.slices.bump(ServiceSlice::Launcher);
        assert!(state.apply_context(&make_ctx(&snap, true)));
        assert!(
            state.context_menu.is_none(),
            "mutating pins via apply_context must close an open PinnedTile context menu"
        );

        // 6. Flipping pin state of a MenuItem target via `apply_context` closes its context menu.
        state.open_all_apps(None);
        state.open_context_menu(
            "apps.firefox".to_owned(),
            "Firefox".to_owned(),
            false,
            ContextMenuOrigin::MenuItem,
            PointerPress { x: 240.0, y: 260.0 },
        );
        assert!(
            state
                .context_menu
                .as_ref()
                .is_some_and(|ctx| state.is_context_menu_valid(ctx)),
            "MenuItem context menu for an item in Browse Apps must be valid"
        );
        snap.launcher.pins.pin("apps.firefox");
        snap.slices.bump(ServiceSlice::Launcher);
        assert!(state.apply_context(&make_ctx(&snap, true)));
        assert!(
            state.context_menu.is_none(),
            "pinning a MenuItem target via apply_context must close its stale context menu"
        );

        // 7. Switching pinned layout or hiding via `apply_context` closes the context menu.
        state.return_home(None);
        state.open_context_menu(
            "apps.foot".to_owned(),
            "Foot Terminal".to_owned(),
            false,
            ContextMenuOrigin::PinnedTile { index: 0 },
            PointerPress { x: 640.0, y: 260.0 },
        );
        snap.config.launcher.pinned_layout = PinnedLayout::List;
        snap.slices.bump(ServiceSlice::Config);
        assert!(state.apply_context(&make_ctx(&snap, true)));
        assert!(
            state.context_menu.is_none(),
            "changing pinned_layout must close a positioned context menu"
        );

        state.open_context_menu(
            "apps.foot".to_owned(),
            "Foot Terminal".to_owned(),
            false,
            ContextMenuOrigin::PinnedTile { index: 0 },
            PointerPress { x: 640.0, y: 260.0 },
        );
        assert!(state.apply_context(&make_ctx(&snap, false)));
        assert!(
            state.context_menu.is_none(),
            "hiding via apply_context must close an open context menu"
        );

        // 8. Direct `rebuild_all` reconciles a stale context menu even if `launcher.pins` was
        //    mutated directly.
        state.visible = true;
        state.open_context_menu(
            "apps.foot".to_owned(),
            "Foot Terminal".to_owned(),
            false,
            ContextMenuOrigin::PinnedTile { index: 0 },
            PointerPress { x: 640.0, y: 260.0 },
        );
        assert!(state.launcher.pins.unpin("apps.foot"));
        state.rebuild_all();
        assert!(
            state.context_menu.is_none(),
            "rebuild_all must reconcile and close stale pinned tile context menus"
        );
    }

    #[test]
    fn menu_item_context_menu_validates_active_view_layout_shifts_and_reload_theme_activation() {
        let hub = ServiceHub::offline();
        let mut snap = hub.snapshot();
        snap.launcher = fixture_launcher();

        let mut state = StartMenuState::from_snapshot(&snap);
        state.visible = true;

        let make_ctx = |snapshot: &ShellSnapshot, visible: bool| {
            SurfaceContext::new(
                START_MENU_ID,
                Arc::new(snapshot.clone()),
                None,
                (1440.0, 900.0),
                1.0,
                visible,
            )
        };

        // 1. A MenuItem that exists in `menu_tree` but is NOT displayed in the current Home root
        //    view (`apps.btop` lives under `apps`) must be rejected by `is_context_menu_valid`.
        state.open_context_menu(
            "apps.btop".to_owned(),
            "Btop Monitor".to_owned(),
            false,
            ContextMenuOrigin::MenuItem,
            PointerPress { x: 160.0, y: 220.0 },
        );
        assert!(
            !state
                .context_menu
                .as_ref()
                .is_some_and(|ctx| state.is_context_menu_valid(ctx)),
            "MenuItem not rendered in current Home root tree_rows must not be valid"
        );
        state.rebuild_all();
        assert!(state.context_menu.is_none());

        // 2. Search mode: target in search_rows stays valid across unrelated non-matching window
        //    updates, closes when matching search_rows shift, and closes if target stops matching.
        state.set_query("cpu");
        assert!(
            state
                .search_rows
                .iter()
                .any(|entry| entry.row.item_id == "apps.btop"),
            "query 'cpu' must match apps.btop via keyword"
        );
        state.open_context_menu(
            "apps.btop".to_owned(),
            "Btop Monitor".to_owned(),
            false,
            ContextMenuOrigin::MenuItem,
            PointerPress { x: 240.0, y: 200.0 },
        );
        assert!(
            state
                .context_menu
                .as_ref()
                .is_some_and(|ctx| state.is_context_menu_valid(ctx))
        );

        // Unrelated open window that does not match "cpu" leaves search_rows unchanged.
        snap.launcher.open_windows.push(OpenWindowEntry {
            window_id: 201,
            app_id: "foot".to_owned(),
            title: "Unrelated Terminal".to_owned(),
            workspace_id: 2,
            focused: false,
            floating: false,
            fullscreen: false,
        });
        snap.slices.bump(ServiceSlice::Compositor);
        assert!(state.apply_context(&make_ctx(&snap, true)));
        assert!(
            state.context_menu.is_some(),
            "non-matching open window update must preserve an unchanged search context menu"
        );

        // Matching open window changes search_rows and must invalidate the open context menu.
        snap.launcher.open_windows.push(OpenWindowEntry {
            window_id: 202,
            app_id: "foot".to_owned(),
            title: "CPU Profiler".to_owned(),
            workspace_id: 2,
            focused: false,
            floating: false,
            fullscreen: false,
        });
        snap.slices.bump(ServiceSlice::Compositor);
        assert!(state.apply_context(&make_ctx(&snap, true)));
        assert!(
            state.context_menu.is_none(),
            "matching search_rows change via apply_context must close open search context menu"
        );

        // Re-open in search mode, then mutate menu_tree entry aliases so apps.btop stays in
        // menu_tree with the same label/kind but no longer matches query "cpu".
        state.open_context_menu(
            "apps.btop".to_owned(),
            "Btop Monitor".to_owned(),
            false,
            ContextMenuOrigin::MenuItem,
            PointerPress { x: 240.0, y: 200.0 },
        );
        let search_ctx = state.context_menu.clone().expect("open search menu");
        if let Some(entry) = snap.launcher.menu_tree.items.get_mut("apps.btop") {
            entry.aliases.clear();
            entry.description.clear();
        }
        snap.slices.bump(ServiceSlice::Launcher);
        assert!(state.apply_context(&make_ctx(&snap, true)));
        assert!(state.launcher.menu_tree.get("apps.btop").is_some());
        assert!(
            state
                .search_rows
                .iter()
                .all(|entry| entry.row.item_id != "apps.btop"),
            "apps.btop must no longer match query 'cpu'"
        );
        assert!(!state.is_context_menu_valid(&search_ctx));
        assert!(
            state.context_menu.is_none(),
            "search result disappearing from search_rows must close its MenuItem context menu"
        );

        // 3. Browse reparenting: item remains in menu_tree with identical label/kind but moves
        //    out of the active Browse route.
        state.open_route("appearance", None);
        assert!(
            state
                .browse_rows
                .iter()
                .any(|row| row.item_id == RELOAD_THEME_ITEM_ID)
        );
        state.open_context_menu(
            RELOAD_THEME_ITEM_ID.to_owned(),
            "Reload Theme".to_owned(),
            false,
            ContextMenuOrigin::MenuItem,
            PointerPress { x: 240.0, y: 240.0 },
        );
        let browse_ctx = state.context_menu.clone().expect("open browse menu");
        assert!(state.is_context_menu_valid(&browse_ctx));
        state
            .launcher
            .menu_tree
            .items
            .entry(RELOAD_THEME_ITEM_ID.to_owned())
            .and_modify(|item| {
                item.parent = "session".to_owned();
            });
        state.rebuild_all();
        assert!(state.launcher.menu_tree.get(RELOAD_THEME_ITEM_ID).is_some());
        assert!(
            state
                .browse_rows
                .iter()
                .all(|row| row.item_id != RELOAD_THEME_ITEM_ID)
        );
        assert!(!state.is_context_menu_valid(&browse_ctx));
        assert!(
            state.context_menu.is_none(),
            "reparenting an item out of the active Browse route must close its context menu"
        );

        // 4. Home root `recent_expanded` shift invalidates Home MenuItem context menu while
        //    preserving PinnedTile and non-expanded Home MenuItem context menus.
        state.return_home(None);
        state.recent_expanded = true;
        state.rebuild_all();
        state.open_context_menu(
            "settings".to_owned(),
            "Settings".to_owned(),
            false,
            ContextMenuOrigin::MenuItem,
            PointerPress { x: 160.0, y: 360.0 },
        );
        snap.launcher.recent_files.push(RecentFile {
            path: PathBuf::from("/home/tester/notes/roadmap.md"),
            name: "roadmap.md".to_owned(),
            parent_display: "~/notes".to_owned(),
            is_dir: false,
            modified_unix: 1_700_000_100,
            relative_time: "just now".to_owned(),
        });
        snap.slices.bump(ServiceSlice::Launcher);
        assert!(state.apply_context(&make_ctx(&snap, true)));
        assert!(
            state.context_menu.is_none(),
            "recent_files change while recent_expanded must close Home MenuItem context menu"
        );

        // With recent_expanded still true, a right-column PinnedTile menu survives a recent_files
        // update because left-column inline rows do not shift the pinned grid.
        state.open_context_menu(
            "apps.foot".to_owned(),
            "Foot Terminal".to_owned(),
            false,
            ContextMenuOrigin::PinnedTile { index: 0 },
            PointerPress { x: 640.0, y: 260.0 },
        );
        snap.launcher.recent_files.push(RecentFile {
            path: PathBuf::from("/home/tester/notes/todo.md"),
            name: "todo.md".to_owned(),
            parent_display: "~/notes".to_owned(),
            is_dir: false,
            modified_unix: 1_700_000_200,
            relative_time: "just now".to_owned(),
        });
        snap.slices.bump(ServiceSlice::Launcher);
        assert!(state.apply_context(&make_ctx(&snap, true)));
        assert!(
            state.context_menu.is_some(),
            "recent_files change must not dismiss an unchanged right-column PinnedTile menu"
        );

        // With recent_expanded == false, a Home root MenuItem menu survives recent_files updates.
        state.recent_expanded = false;
        state.rebuild_all();
        state.open_context_menu(
            "settings".to_owned(),
            "Settings".to_owned(),
            false,
            ContextMenuOrigin::MenuItem,
            PointerPress { x: 160.0, y: 320.0 },
        );
        snap.launcher.recent_files.push(RecentFile {
            path: PathBuf::from("/home/tester/notes/changelog.md"),
            name: "changelog.md".to_owned(),
            parent_display: "~/notes".to_owned(),
            is_dir: false,
            modified_unix: 1_700_000_300,
            relative_time: "just now".to_owned(),
        });
        snap.slices.bump(ServiceSlice::Launcher);
        assert!(state.apply_context(&make_ctx(&snap, true)));
        assert!(
            state.context_menu.is_some(),
            "recent_files update when Recent is collapsed must preserve Home MenuItem context menu"
        );

        // 5. Home root `show_open_windows = false` invalidates `"windows"` MenuItem context menu.
        state.open_context_menu(
            "windows".to_owned(),
            "Open Windows".to_owned(),
            true,
            ContextMenuOrigin::MenuItem,
            PointerPress { x: 160.0, y: 200.0 },
        );
        assert!(
            state
                .context_menu
                .as_ref()
                .is_some_and(|ctx| state.is_context_menu_valid(ctx))
        );
        state.config.show_open_windows = false;
        state.rebuild_all();
        assert!(
            state.context_menu.is_none(),
            "hiding Open Windows from tree_rows must invalidate its MenuItem context menu"
        );

        // 6. Activating RELOAD_THEME_ITEM_ID via `activate_item_by_id` (e.g. pinned Alt+1..9)
        //    must close any open context menu before the early return.
        assert!(state.pin_item(RELOAD_THEME_ITEM_ID));
        let reload_pin_idx = state
            .pinned_tiles
            .iter()
            .position(|tile| tile.item_id == RELOAD_THEME_ITEM_ID)
            .expect("reload theme tile pinned");
        state.open_context_menu(
            "apps.foot".to_owned(),
            "Foot Terminal".to_owned(),
            false,
            ContextMenuOrigin::PinnedTile { index: 0 },
            PointerPress { x: 640.0, y: 260.0 },
        );
        let _ = state.take_actions();
        state.activate_pinned_tile(reload_pin_idx, None);
        assert!(
            state.context_menu.is_none(),
            "activating pinned RELOAD_THEME_ITEM_ID must clear any open context menu"
        );
        assert_eq!(state.take_actions(), vec![ShellAction::ReloadTheme]);
    }

    fn find_rect_instance(
        instances: &[rune::render::Instance],
        rect: [f32; 4],
    ) -> Option<rune::render::Instance> {
        let eps = 1.5;
        instances.iter().copied().rfind(|inst| {
            inst.params[1] == 0.0
                && (inst.rect[0] - rect[0]).abs() <= eps
                && (inst.rect[1] - rect[1]).abs() <= eps
                && (inst.rect[2] - rect[2]).abs() <= eps
                && (inst.rect[3] - rect[3]).abs() <= eps
        })
    }

    fn find_icon_instance_inside(
        instances: &[rune::render::Instance],
        rect: [f32; 4],
    ) -> Option<rune::render::Instance> {
        let [x, y, w, h] = rect;
        instances.iter().copied().rfind(|inst| {
            inst.params[1] != 0.0
                && inst.rect[0] >= x - 1.0
                && inst.rect[1] >= y - 1.0
                && inst.rect[0] + inst.rect[2] <= x + w + 1.0
                && inst.rect[1] + inst.rect[3] <= y + h + 1.0
        })
    }

    fn approx_rgba(a: [f32; 4], b: [f32; 4], tol: f32) -> bool {
        (a[0] - b[0]).abs() <= tol
            && (a[1] - b[1]).abs() <= tol
            && (a[2] - b[2]).abs() <= tol
            && (a[3] - b[3]).abs() <= tol
    }

    fn expected_premul(c: rune::Color, srgb: bool) -> [f32; 4] {
        if srgb {
            c.premul_srgb(1.0)
        } else {
            c.premul(1.0)
        }
    }

    fn component_host_runtime() -> (
        kylver_shell_core::CpuPanelRuntime<ComponentHost>,
        mpsc::Receiver<ShellAction>,
        KylverLook,
    ) {
        use kylver_protocol::shm_ring::PanelGlassSpec;

        let hub = ServiceHub::offline();
        let snap = Arc::new(hub.snapshot());
        let look = crate::look_from_snapshot(&snap);
        let ctx = SurfaceContext::new(START_MENU_ID, snap, None, (1440.0, 900.0), 1.0, true);
        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        let mut comp = StartMenu::new();
        comp.on_context(&ctx);
        let host = ComponentHost::new(Box::new(comp), ctx, dispatcher);
        let mut rt = kylver_shell_core::CpuPanelRuntime::new(
            START_MENU_ID,
            host,
            |host, cx| host.component.view(&host.ctx, cx),
            (1440.0, 900.0),
            1.0,
        )
        .expect("component host runtime");
        let _ = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("initial component frame");
        (rt, rx, look)
    }

    #[test]
    fn footer_settings_button_replaces_duplicate_reload_icon_and_keeps_ctrl_r() {
        use kylver_kit::icons::IconName;
        use kylver_protocol::shm_ring::PanelGlassSpec;

        // 1. Icon mapping uses IconName::Settings for Settings and only Reboot uses Refresh.
        assert_eq!(view::FOOTER_SETTINGS_ICON, IconName::Settings);
        let refresh_actions: Vec<_> = FOOTER_POWER_ACTIONS
            .iter()
            .filter(|a| view::footer_power_icon(a.kind) == IconName::Refresh)
            .map(|a| a.kind)
            .collect();
        assert_eq!(refresh_actions, vec![PowerActionKind::Reboot]);

        // 2. Direct footer_bar: no reload-theme button, Settings button has distinct icon from
        //    Reboot, emits OpenSettings(None) + HideLauncher, and Ctrl+R still emits ReloadTheme.
        let (mut panel, dispatcher, rx) = fixture_panel(LauncherLayout::StartMenu);
        panel.on_keyboard_enter();
        assert!(
            panel
                .cpu_runtime()
                .runtime()
                .find("startmenu-reload-theme-btn")
                .is_none()
        );
        let (settings_rect, _) = panel
            .cpu_runtime()
            .runtime()
            .presented(SETTINGS_BUTTON_KEY)
            .expect("settings button laid out in footer_bar");
        let (reboot_rect, _) = panel
            .cpu_runtime()
            .runtime()
            .presented("startmenu-power-3")
            .expect("reboot button laid out in footer_bar");
        let instances = panel.cpu_runtime().instances();
        let settings_icon = find_icon_instance_inside(instances, settings_rect)
            .expect("settings button renders an icon");
        let reboot_icon =
            find_icon_instance_inside(instances, reboot_rect).expect("reboot renders an icon");
        assert_ne!(
            settings_icon.uv, reboot_icon.uv,
            "Settings gear icon must not reuse Reboot's refresh icon glyph"
        );
        let a11y_json = panel.cpu_runtime().runtime().a11y_json();
        assert!(
            a11y_json.contains("Settings (Ctrl+,)"),
            "footer Settings button accessibility label must identify Settings"
        );
        assert!(
            !a11y_json.contains("Reload Theme (Ctrl+R)"),
            "footer must not contain removed Reload Theme button label"
        );

        // Ctrl+R continues to reload theme even after footer button replacement.
        let ctrl = Mods {
            ctrl: true,
            ..Mods::default()
        };
        send_key(&mut panel, key_text("r", ctrl), &dispatcher);
        assert_eq!(drain_rx(&rx), vec![ShellAction::ReloadTheme]);

        // Clicking Settings in footer_bar opens Settings and dismisses the Start Menu.
        let (sx, sy) = panel
            .cpu_runtime()
            .runtime()
            .find(SETTINGS_BUTTON_KEY)
            .expect("settings center");
        panel.on_pointer_move(sx, sy);
        panel.on_pointer_button(sx, sy, PointerButton::Primary, true);
        panel.on_pointer_button(sx, sy, PointerButton::Primary, false);
        let _ = panel
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("after footer settings click");
        assert_eq!(
            drain_rx(&rx),
            vec![ShellAction::OpenSettings(None), ShellAction::HideLauncher]
        );
        assert!(!panel.cpu_runtime().runtime().state.visible);

        // 3. component_footer_bar: mirrors the same Settings button and omits reload-theme button.
        let (mut comp_rt, comp_rx, _look) = component_host_runtime();
        assert!(
            comp_rt
                .runtime()
                .find("startmenu-reload-theme-btn")
                .is_none()
        );
        let (comp_settings_rect, _) = comp_rt
            .runtime()
            .presented(SETTINGS_BUTTON_KEY)
            .expect("settings button laid out in component_footer_bar");
        let (comp_reboot_rect, _) = comp_rt
            .runtime()
            .presented("startmenu-power-3")
            .expect("reboot button laid out in component_footer_bar");
        let comp_instances = comp_rt.instances();
        let comp_settings_icon = find_icon_instance_inside(comp_instances, comp_settings_rect)
            .expect("component settings button renders an icon");
        let comp_reboot_icon = find_icon_instance_inside(comp_instances, comp_reboot_rect)
            .expect("component reboot button renders an icon");
        assert_ne!(
            comp_settings_icon.uv, comp_reboot_icon.uv,
            "component_footer_bar Settings icon must be distinct from Reboot"
        );
        let (csx, csy) = comp_rt
            .runtime()
            .find(SETTINGS_BUTTON_KEY)
            .expect("component settings center");
        comp_rt.pointer_move(csx, csy);
        comp_rt.pointer_button(csx, csy, PointerButton::Primary, true);
        comp_rt.pointer_button(csx, csy, PointerButton::Primary, false);
        let _ = comp_rt
            .step_frame(1.0 / 60.0, PanelGlassSpec::default())
            .expect("after component settings click");
        assert_eq!(
            drain_rx(&comp_rx),
            vec![ShellAction::OpenSettings(None), ShellAction::HideLauncher]
        );
    }

    #[test]
    fn footer_button_hover_and_press_highlighting_matches_menu_items_and_distinguishes_danger() {
        use kylver_protocol::shm_ring::PanelGlassSpec;
        use kylver_tokens::SemanticTokens;
        use rune_kit::TableStyle;

        // 1. Style helper contract holds on both dark and light themes.
        for tokens in [
            SemanticTokens::dark_default(),
            kylver_tokens::presets::kylver_light(),
        ] {
            let look = KylverLook::from_tokens(&tokens);
            let normal = view::footer_button_style(&look, false);
            let danger = view::footer_button_style(&look, true);
            assert_eq!(normal.hover_fill, TableStyle::from_kit(&look.kit).selected);
            assert_eq!(normal.hover_border, look.kit.c.border_focus);
            assert_eq!(normal.press_fill, look.kit.c.pressed);
            assert_eq!(normal.hover_icon, look.kit.c.icon_accent);
            assert_eq!(danger.hover_border, look.border_danger);
            assert_ne!(
                danger.hover_fill, normal.hover_fill,
                "danger hover fill must remain distinct from normal hover fill"
            );
            assert_ne!(
                danger.hover_border, normal.hover_border,
                "danger hover border must remain distinct from normal hover border"
            );
            assert_ne!(
                danger.press_fill, normal.press_fill,
                "danger press fill must remain distinct from normal press fill"
            );
            assert_ne!(
                danger.hover_icon, normal.hover_icon,
                "danger icon must remain visually distinct on hover"
            );
        }

        // 2. Verify actual rendered hover/press fills and borders on `footer_bar`.
        let (mut panel, dispatcher, _rx) = fixture_panel(LauncherLayout::StartMenu);
        let srgb = panel.cpu_runtime().runtime().srgb_blend();
        let look = panel.cpu_runtime().runtime().state.look.clone();
        let normal_style = view::footer_button_style(&look, false);
        let danger_style = view::footer_button_style(&look, true);

        let verify_button_hover_and_press =
            |panel: &mut kylver_shell_core::RunePanelComponent<StartMenuState>,
             key: &str,
             style: view::FooterButtonStyle| {
                let (rect, _) = panel
                    .cpu_runtime()
                    .runtime()
                    .presented(key)
                    .expect("footer button presented");
                let (cx, cy) = panel
                    .cpu_runtime()
                    .runtime()
                    .find(key)
                    .expect("footer button center");

                // At rest: no hover highlight fill/border rect should be painted.
                assert!(
                    find_rect_instance(panel.cpu_runtime().instances(), rect).is_none(),
                    "{key} must not paint a hover highlight rect at rest"
                );

                // Move pointer onto the button and settle animations.
                panel.on_pointer_move(cx, cy);
                panel.cpu_runtime_mut().runtime_mut().settle_all();
                let _ = panel
                    .step_frame(0.25, &dispatcher)
                    .expect("step hovered footer button");
                panel.cpu_runtime_mut().runtime_mut().settle_all();
                let _ = panel
                    .step_frame(0.25, &dispatcher)
                    .expect("settle hovered footer button");

                let hovered = find_rect_instance(panel.cpu_runtime().instances(), rect)
                    .expect("hovered footer button must paint highlight rect");
                assert!(
                    hovered.params[0] >= 1.0,
                    "{key} hover highlight must paint a visible 1px border"
                );
                assert!(
                    approx_rgba(hovered.fill, expected_premul(style.hover_fill, srgb), 0.02),
                    "{key} hover fill {:?} != expected {:?}",
                    hovered.fill,
                    expected_premul(style.hover_fill, srgb)
                );
                assert!(
                    approx_rgba(
                        hovered.border,
                        expected_premul(style.hover_border, srgb),
                        0.02
                    ),
                    "{key} hover border {:?} != expected {:?}",
                    hovered.border,
                    expected_premul(style.hover_border, srgb)
                );
                let hovered_icon = find_icon_instance_inside(panel.cpu_runtime().instances(), rect)
                    .expect("hovered footer button icon");
                assert!(
                    approx_rgba(
                        hovered_icon.fill,
                        expected_premul(style.hover_icon, srgb),
                        0.02
                    ),
                    "{key} hovered icon color {:?} != expected {:?}",
                    hovered_icon.fill,
                    expected_premul(style.hover_icon, srgb)
                );

                // Press down (without releasing over the button) to inspect press fill feedback.
                panel.on_pointer_button(cx, cy, PointerButton::Primary, true);
                panel.cpu_runtime_mut().runtime_mut().settle_all();
                let _ = panel
                    .step_frame(0.25, &dispatcher)
                    .expect("step pressed footer button");
                panel.cpu_runtime_mut().runtime_mut().settle_all();
                let _ = panel
                    .step_frame(0.25, &dispatcher)
                    .expect("settle pressed footer button");

                let pressed = find_rect_instance(panel.cpu_runtime().instances(), rect)
                    .expect("pressed footer button must paint pressed rect");
                assert!(
                    approx_rgba(pressed.fill, expected_premul(style.press_fill, srgb), 0.02),
                    "{key} press fill {:?} != expected {:?}",
                    pressed.fill,
                    expected_premul(style.press_fill, srgb)
                );
                assert!(
                    approx_rgba(
                        pressed.border,
                        expected_premul(style.press_border, srgb),
                        0.02
                    ),
                    "{key} press border {:?} != expected {:?}",
                    pressed.border,
                    expected_premul(style.press_border, srgb)
                );

                // Release pointer off-target so we do not trigger the button action.
                panel.on_pointer_move(0.0, 0.0);
                panel.on_pointer_button(0.0, 0.0, PointerButton::Primary, false);
                panel.cpu_runtime_mut().runtime_mut().settle_all();
                let _ = panel
                    .step_frame(0.25, &dispatcher)
                    .expect("reset pointer off footer button");
            };

        verify_button_hover_and_press(&mut panel, SETTINGS_BUTTON_KEY, normal_style);
        verify_button_hover_and_press(&mut panel, "startmenu-power-0", normal_style);
        verify_button_hover_and_press(&mut panel, "startmenu-power-4", danger_style);

        // 3. Verify identical rendered hover highlighting on `component_footer_bar`.
        let (mut comp_rt, _comp_rx, comp_look) = component_host_runtime();
        let comp_srgb = comp_rt.runtime().srgb_blend();
        let comp_normal = view::footer_button_style(&comp_look, false);
        let comp_danger = view::footer_button_style(&comp_look, true);

        for (key, style) in [
            (SETTINGS_BUTTON_KEY, comp_normal),
            ("startmenu-power-0", comp_normal),
            ("startmenu-power-4", comp_danger),
        ] {
            let (rect, _) = comp_rt
                .runtime()
                .presented(key)
                .expect("component footer button presented");
            let (cx, cy) = comp_rt
                .runtime()
                .find(key)
                .expect("component footer button center");
            comp_rt.pointer_move(cx, cy);
            comp_rt.runtime_mut().settle_all();
            let _ = comp_rt
                .step_frame(0.25, PanelGlassSpec::default())
                .expect("component hover step");
            comp_rt.runtime_mut().settle_all();
            let _ = comp_rt
                .step_frame(0.25, PanelGlassSpec::default())
                .expect("component hover settle");

            let hovered = find_rect_instance(comp_rt.instances(), rect)
                .expect("component hovered footer button must paint highlight rect");
            assert!(
                hovered.params[0] >= 1.0,
                "component {key} hover highlight must paint a visible 1px border"
            );
            assert!(
                approx_rgba(
                    hovered.fill,
                    expected_premul(style.hover_fill, comp_srgb),
                    0.02
                ),
                "component {key} hover fill {:?} != expected {:?}",
                hovered.fill,
                expected_premul(style.hover_fill, comp_srgb)
            );
            assert!(
                approx_rgba(
                    hovered.border,
                    expected_premul(style.hover_border, comp_srgb),
                    0.02
                ),
                "component {key} hover border {:?} != expected {:?}",
                hovered.border,
                expected_premul(style.hover_border, comp_srgb)
            );
        }
    }

    #[test]
    fn start_menu_themes_display_inline_color_swatches_for_dark_light_and_custom_themes() {
        use std::collections::BTreeMap;

        use kylver_services::launcher::build_kylver_menu_tree;
        use kylver_services::{ServiceHub, ServicePaths, ThemePaletteSummary};

        use crate::luau_renderer::parse_hex_color;

        let dir = tempfile::tempdir().expect("tempdir");
        let paths = ServicePaths::in_dir(dir.path());
        let user_themes = dir.path().join("config/themes");
        std::fs::create_dir_all(&user_themes).expect("mkdir user themes");
        std::fs::write(
            user_themes.join("my-sunset.toml"),
            r##"
name = "My Sunset"
is_light = false

[surface]
base = "#1c1418"
elevated = "#2f2229"
accent = "#e87a5d"

[text]
strong = "#f5e6d3"
danger = "#e05a6d"
warning = "#f2c14e"
success = "#7bc47f"
"##,
        )
        .expect("write custom sunset theme");
        std::fs::write(
            dir.path().join("config/theme.toml"),
            "preset = \"my-sunset\"\n",
        )
        .expect("write user theme.toml");

        let hub = ServiceHub::with_paths(paths);
        let snap = hub.snapshot();
        assert_eq!(snap.theme.active_preset, "my-sunset");
        assert!(snap.launcher.theme_palettes.contains_key("my-sunset"));
        assert!(snap.launcher.theme_palettes.contains_key("tokyo-night"));
        assert!(snap.launcher.theme_palettes.contains_key("kylver-light"));

        let (tx, _rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        let mut panel = StartMenu::from_state(StartMenuState::from_snapshot(&snap))
            .into_rune_panel()
            .expect("create start menu panel from snapshot");
        panel.set_viewport((1280.0, 900.0), 1.0);
        panel.set_visible(true);

        // Verify custom theme active matching uses canonical preset slug even when display name differs.
        assert!(
            panel
                .cpu_runtime()
                .runtime()
                .state
                .is_active_theme("my-sunset")
        );
        assert!(
            !panel
                .cpu_runtime()
                .runtime()
                .state
                .is_active_theme("tokyo-night")
        );

        let ctx = SurfaceContext::new(
            START_MENU_ID,
            Arc::new(snap.clone()),
            None,
            (1280.0, 900.0),
            1.0,
            true,
        );
        panel.on_context(&ctx);

        let verify_palette_rendered =
            |panel: &kylver_shell_core::RunePanelComponent<StartMenuState>,
             slug: &str,
             palette: &ThemePaletteSummary| {
                let srgb = panel.cpu_runtime().runtime().srgb_blend();
                let base_key = state::theme_swatch_key(slug);
                let (pill_rect, _) = panel
                    .cpu_runtime()
                    .runtime()
                    .presented(&base_key)
                    .unwrap_or_else(|| panic!("expected theme swatch pill '{base_key}'"));
                let pill_inst = find_rect_instance(panel.cpu_runtime().instances(), pill_rect)
                    .unwrap_or_else(|| panic!("expected painted rect for '{base_key}'"));
                let exp_bg = parse_hex_color(&palette.background).expect("parse bg hex");
                assert!(
                    approx_rgba(pill_inst.fill, expected_premul(exp_bg, srgb), 0.02),
                    "{base_key} bg fill {:?} != expected {:?}",
                    pill_inst.fill,
                    expected_premul(exp_bg, srgb)
                );

                for (slot, hex) in [
                    ("surface", palette.lighter_background.as_str()),
                    ("fg", palette.foreground.as_str()),
                    ("accent", palette.accent.as_str()),
                    ("red", palette.red.as_str()),
                    ("yellow", palette.yellow.as_str()),
                    ("green", palette.green.as_str()),
                ] {
                    let dot_key = format!("{base_key}-{slot}");
                    let (dot_rect, _) = panel
                        .cpu_runtime()
                        .runtime()
                        .presented(&dot_key)
                        .unwrap_or_else(|| panic!("expected swatch dot '{dot_key}'"));
                    let dot_inst = find_rect_instance(panel.cpu_runtime().instances(), dot_rect)
                        .unwrap_or_else(|| panic!("expected painted rect for '{dot_key}'"));
                    let exp_color = parse_hex_color(hex).expect("parse slot hex");
                    assert!(
                        approx_rgba(dot_inst.fill, expected_premul(exp_color, srgb), 0.02),
                        "{dot_key} fill {:?} != expected {:?}",
                        dot_inst.fill,
                        expected_premul(exp_color, srgb)
                    );
                }
            };

        // 1. Browse view (`appearance.themes`): renders swatches for dark, light, and custom themes.
        let _ = panel
            .on_command("show", &["appearance.themes".to_owned()], &dispatcher)
            .expect("show appearance.themes");
        panel.cpu_runtime_mut().runtime_mut().settle_all();
        let _ = panel
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("render browse themes");

        for slug in ["tokyo-night", "kylver-light", "my-sunset"] {
            let pal = snap
                .launcher
                .theme_palettes
                .get(slug)
                .unwrap_or_else(|| panic!("palette for {slug}"));
            verify_palette_rendered(&panel, slug, pal);
        }

        // 2. Search view: searching for custom theme renders its inline palette swatch.
        panel.cpu_runtime_mut().runtime_mut().state.query.text = "sunset".to_owned();
        panel.cpu_runtime_mut().runtime_mut().state.rebuild_all();
        panel.cpu_runtime_mut().runtime_mut().settle_all();
        let _ = panel
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("render search themes");
        let sunset_pal = snap
            .launcher
            .theme_palettes
            .get("my-sunset")
            .expect("my-sunset palette");
        verify_palette_rendered(&panel, "my-sunset", sunset_pal);

        // 3. Home left-column submenu drilldown (`Appearance -> Themes`): renders TreeRow swatches.
        let mut custom_launcher = fixture_launcher();
        let theme_names = ["tokyo-night", "kylver-light", "my-sunset"];
        custom_launcher.menu_tree = build_kylver_menu_tree(&custom_launcher.apps, &theme_names);
        let mut palettes = BTreeMap::new();
        for slug in theme_names {
            if let Some(pal) = snap.launcher.theme_palettes.get(slug) {
                palettes.insert(slug.to_owned(), pal.clone());
            }
        }
        custom_launcher.theme_palettes = palettes;

        let mut tree_state = StartMenuState::new(
            KylverLook::default(),
            custom_launcher,
            LauncherConfig::default(),
        );
        tree_state.visible = true;
        tree_state.mode = ViewMode::Home;
        tree_state.menu_folder = "appearance.themes".to_owned();
        tree_state.rebuild_all();

        let (tx2, _rx2) = mpsc::channel();
        let disp2 = ShellDispatcher::from_mpsc(tx2);
        let mut tree_panel = StartMenu::from_state(tree_state)
            .into_rune_panel()
            .expect("create home submenu panel");
        tree_panel.set_viewport((1280.0, 900.0), 1.0);
        tree_panel.set_visible(true);
        tree_panel.cpu_runtime_mut().runtime_mut().settle_all();
        let _ = tree_panel
            .step_frame(1.0 / 60.0, &disp2)
            .expect("render home themes submenu");

        for slug in theme_names {
            let pal = snap
                .launcher
                .theme_palettes
                .get(slug)
                .unwrap_or_else(|| panic!("palette for {slug}"));
            verify_palette_rendered(&tree_panel, slug, pal);
        }

        // 4. Malformed / non-ASCII UTF-8 palette fields must fall back cleanly to KylverLook without panicking.
        let mut bad_launcher = fixture_launcher();
        bad_launcher.menu_tree = build_kylver_menu_tree(&bad_launcher.apps, &["broken-theme"]);
        bad_launcher.theme_palettes.insert(
            "broken-theme".to_owned(),
            ThemePaletteSummary {
                background: "#€".to_owned(),
                dark_background: "#éa".to_owned(),
                darker_background: "#😀".to_owned(),
                lighter_background: "#ééé".to_owned(),
                foreground: "#😀😀".to_owned(),
                accent: "not-a-color".to_owned(),
                selection: "   ".to_owned(),
                muted: "#12345".to_owned(),
                red: "#€".to_owned(),
                orange: "#éa".to_owned(),
                yellow: "#😀".to_owned(),
                green: "#ééé".to_owned(),
                cyan: "".to_owned(),
                blue: "#zzzzzz".to_owned(),
                magenta: "#".to_owned(),
            },
        );
        let fallback_look = KylverLook::default();
        let mut bad_state = StartMenuState::new(
            fallback_look.clone(),
            bad_launcher,
            LauncherConfig::default(),
        );
        bad_state.open_route("appearance.themes", None);
        let (tx3, _rx3) = mpsc::channel();
        let disp3 = ShellDispatcher::from_mpsc(tx3);
        let mut bad_panel = StartMenu::from_state(bad_state)
            .into_rune_panel()
            .expect("create panel with malformed palette");
        bad_panel.set_viewport((1280.0, 900.0), 1.0);
        bad_panel.set_visible(true);
        bad_panel.cpu_runtime_mut().runtime_mut().settle_all();
        let _ = bad_panel
            .step_frame(1.0 / 60.0, &disp3)
            .expect("render malformed palette without panicking");

        let bad_srgb = bad_panel.cpu_runtime().runtime().srgb_blend();
        let bad_base = state::theme_swatch_key("broken-theme");
        let (bad_pill_rect, _) = bad_panel
            .cpu_runtime()
            .runtime()
            .presented(&bad_base)
            .expect("malformed theme swatch pill must still render");
        let bad_pill_inst = find_rect_instance(bad_panel.cpu_runtime().instances(), bad_pill_rect)
            .expect("malformed theme swatch pill rect");
        assert!(
            approx_rgba(
                bad_pill_inst.fill,
                expected_premul(fallback_look.bg_base, bad_srgb),
                0.02
            ),
            "malformed background must fall back to look.bg_base"
        );
        let (bad_accent_rect, _) = bad_panel
            .cpu_runtime()
            .runtime()
            .presented(&format!("{bad_base}-accent"))
            .expect("malformed theme accent dot must still render");
        let bad_accent_inst =
            find_rect_instance(bad_panel.cpu_runtime().instances(), bad_accent_rect)
                .expect("malformed theme accent dot rect");
        assert!(
            approx_rgba(
                bad_accent_inst.fill,
                expected_premul(fallback_look.accent, bad_srgb),
                0.02
            ),
            "malformed accent must fall back to look.accent"
        );
    }

    fn find_filled_rect_instance(
        instances: &[rune::render::Instance],
        rect: [f32; 4],
    ) -> Option<rune::render::Instance> {
        let eps = 1.5;
        instances.iter().copied().find(|inst| {
            inst.params[1] == 0.0
                && inst.fill[3] > 0.0
                && (inst.rect[0] - rect[0]).abs() <= eps
                && (inst.rect[1] - rect[1]).abs() <= eps
                && (inst.rect[2] - rect[2]).abs() <= eps
                && (inst.rect[3] - rect[3]).abs() <= eps
        })
    }

    fn render_panel_with_tokens(
        tokens: kylver_tokens::SemanticTokens,
        layout: LauncherLayout,
    ) -> (
        RunePanelComponent<StartMenuState>,
        kylver_protocol::shm_ring::FrameCommitMeta,
        KylverLook,
    ) {
        let look = KylverLook::from_tokens(&tokens);
        let state = StartMenuState::new(
            look.clone(),
            fixture_launcher(),
            LauncherConfig {
                layout,
                max_recent: 8,
                show_open_windows: true,
                ..LauncherConfig::default()
            },
        );
        let mut panel = StartMenu::from_state(state)
            .with_shell_fonts(crate::bar::status_bar::embedded_shell_fonts())
            .into_rune_panel()
            .expect("create start menu rune panel");
        let (tx, _rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        panel.set_viewport((1440.0, 900.0), 1.0);
        panel.set_visible(true);
        panel.cpu_runtime_mut().runtime_mut().settle_all();
        let meta = panel
            .step_frame(0.0, &dispatcher)
            .expect("step frame")
            .expect("commit frame");
        (panel, meta, look)
    }

    #[test]
    fn start_menu_glass_spec_and_panel_fill_reflect_disabled_and_low_medium_high_transparency() {
        use kylver_protocol::shm_ring::PanelGlassSpec;
        use kylver_tokens::SemanticTokens;

        let fallback = StartMenu::surface_spec();
        assert!(fallback.glass_blur_px > 0);
        assert!(fallback.glass_opacity_u8 < u8::MAX);

        // 1. Transparency completely disabled -> opaque 255, blur 0, opaque panel & sub-surfaces.
        let mut disabled_tokens = SemanticTokens::dark_default();
        disabled_tokens.transparency.surface_opacity = 1.0;
        disabled_tokens.transparency.raised_opacity = 1.0;
        disabled_tokens.transparency.frosted_glass = false;
        disabled_tokens.transparency.backdrop_blur = 24.0;

        let (disabled_panel, disabled_meta, disabled_look) =
            render_panel_with_tokens(disabled_tokens.clone(), LauncherLayout::StartMenu);
        assert!(!disabled_look.transparency.enabled);
        assert_eq!(
            disabled_panel
                .cpu_runtime()
                .runtime()
                .state
                .glass_spec(&fallback),
            PanelGlassSpec {
                blur_px: 0,
                opacity_u8: 255,
            }
        );
        assert_eq!(
            disabled_meta.glass,
            PanelGlassSpec {
                blur_px: 0,
                opacity_u8: 255,
            }
        );
        let disabled_srgb = disabled_panel.cpu_runtime().runtime().srgb_blend();
        let (panel_rect, _) = disabled_panel
            .cpu_runtime()
            .runtime()
            .presented("startmenu-panel")
            .expect("panel presented");
        let disabled_panel_inst =
            find_filled_rect_instance(disabled_panel.cpu_runtime().instances(), panel_rect)
                .expect("panel rect instance");
        assert!(
            (disabled_panel_inst.fill[3] - 1.0).abs() < 0.01,
            "disabled transparency must render opaque panel fill, got {:?}",
            disabled_panel_inst.fill
        );
        assert!(approx_rgba(
            disabled_panel_inst.fill,
            expected_premul(
                disabled_look
                    .transparency
                    .panel_fill(disabled_look.bg_overlay),
                disabled_srgb
            ),
            0.02
        ));

        let (disabled_omacast, _, _) =
            render_panel_with_tokens(disabled_tokens, LauncherLayout::Omacast);
        let (footer_rect, _) = disabled_omacast
            .cpu_runtime()
            .runtime()
            .presented("startmenu-footer")
            .expect("omacast footer presented");
        let disabled_footer_inst =
            find_rect_instance(disabled_omacast.cpu_runtime().instances(), footer_rect)
                .expect("disabled omacast footer rect");
        assert!(
            (disabled_footer_inst.fill[3] - 1.0).abs() < 0.01,
            "disabled transparency must keep opaque omacast footer, got {:?}",
            disabled_footer_inst.fill
        );

        // 2. Low, medium, and high opacity with frosted glass blur both ON and OFF.
        for frosted in [false, true] {
            let mut prev_panel_alpha = 0.0_f32;
            for (level, expected_u8) in [(0.25_f32, 64_u8), (0.55_f32, 140_u8), (0.90_f32, 230_u8)]
            {
                let mut tokens = SemanticTokens::dark_default();
                tokens.transparency.surface_opacity = level;
                tokens.transparency.raised_opacity = 0.96;
                tokens.transparency.frosted_glass = frosted;
                tokens.transparency.backdrop_blur = 24.0;

                let (panel, meta, look) =
                    render_panel_with_tokens(tokens, LauncherLayout::StartMenu);
                let expected_blur = if frosted { 24 } else { 0 };
                assert_eq!(
                    meta.glass,
                    PanelGlassSpec {
                        blur_px: expected_blur,
                        opacity_u8: expected_u8,
                    },
                    "frosted={frosted} level={level} glass_spec mismatch"
                );

                let srgb = panel.cpu_runtime().runtime().srgb_blend();
                let (rect, _) = panel
                    .cpu_runtime()
                    .runtime()
                    .presented("startmenu-panel")
                    .expect("panel presented");
                let inst = find_filled_rect_instance(panel.cpu_runtime().instances(), rect)
                    .expect("panel rect instance");
                let expected_fill =
                    expected_premul(look.transparency.panel_fill(look.bg_overlay), srgb);
                assert!(
                    approx_rgba(inst.fill, expected_fill, 0.02),
                    "frosted={frosted} level={level}: panel fill {:?} != expected {:?}",
                    inst.fill,
                    expected_fill
                );
                assert!(
                    inst.fill[3] > prev_panel_alpha,
                    "panel alpha must increase monotonically: level={level}, prev={prev_panel_alpha}, cur={}",
                    inst.fill[3]
                );
                prev_panel_alpha = inst.fill[3];
            }
            assert!(
                prev_panel_alpha < disabled_panel_inst.fill[3],
                "enabled translucent alpha ({prev_panel_alpha}) must stay below disabled opaque alpha ({})",
                disabled_panel_inst.fill[3]
            );
        }
    }

    #[test]
    fn start_menu_subregions_preserve_transparency_without_opaque_fills() {
        use kylver_protocol::shm_ring::PanelGlassSpec;
        use kylver_tokens::SemanticTokens;

        // Low surface_opacity with high raised_opacity verifies no sub-region paints an opaque
        // 0.96 / 1.0 rectangle over a translucent Start Menu card.
        let mut tokens = SemanticTokens::dark_default();
        tokens.transparency.surface_opacity = 0.30;
        tokens.transparency.raised_opacity = 0.96;
        tokens.transparency.frosted_glass = true;
        tokens.transparency.backdrop_blur = 20.0;

        // 1. Classic StartMenu layout: panel, search box, All apps button, pinned tile, context menu.
        let (mut panel, meta, look) =
            render_panel_with_tokens(tokens.clone(), LauncherLayout::StartMenu);
        assert_eq!(meta.glass.blur_px, 20);
        assert_eq!(meta.glass.opacity_u8, 77);
        let srgb = panel.cpu_runtime().runtime().srgb_blend();

        let (panel_rect, _) = panel
            .cpu_runtime()
            .runtime()
            .presented("startmenu-panel")
            .expect("panel rect");
        let panel_inst = find_filled_rect_instance(panel.cpu_runtime().instances(), panel_rect)
            .expect("panel inst");
        assert!(
            panel_inst.fill[3] < 0.35,
            "panel must be translucent at 0.30 opacity, got {}",
            panel_inst.fill[3]
        );

        let (search_rect, _) = panel
            .cpu_runtime()
            .runtime()
            .presented("startmenu-search-box")
            .expect("search box rect");
        let search_inst = find_filled_rect_instance(panel.cpu_runtime().instances(), search_rect)
            .expect("search box inst");
        assert!(
            search_inst.fill[3] < 0.30,
            "search box must not paint an opaque fill over translucent panel, got {}",
            search_inst.fill[3]
        );
        assert!(approx_rgba(
            search_inst.fill,
            expected_premul(view::control_surface_fill(&look), srgb),
            0.02
        ));

        let (all_apps_rect, _) = panel
            .cpu_runtime()
            .runtime()
            .presented("startmenu-all-apps-btn")
            .expect("all apps rect");
        let all_apps_inst =
            find_filled_rect_instance(panel.cpu_runtime().instances(), all_apps_rect)
                .expect("all apps inst");
        assert!(
            all_apps_inst.fill[3] < 0.30,
            "All apps button must stay translucent, got {}",
            all_apps_inst.fill[3]
        );

        let (pin_rect, _) = panel
            .cpu_runtime()
            .runtime()
            .presented(&pinned_tile_key("apps.foot"))
            .expect("pinned tile rect");
        let pin_inst = find_filled_rect_instance(panel.cpu_runtime().instances(), pin_rect)
            .expect("pinned inst");
        assert!(
            pin_inst.fill[3] < 0.30,
            "pinned tile must scale with overlay opacity, got {}",
            pin_inst.fill[3]
        );

        // Open right-click context menu on a pinned tile and verify its popup backdrop stays
        // translucent (capped at overlay_opacity) rather than painting an opaque surface.
        let (tx, _rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        panel.cpu_runtime_mut().update_state(|s, _tx| {
            s.open_context_menu(
                "apps.foot".to_owned(),
                "Foot Terminal".to_owned(),
                false,
                ContextMenuOrigin::PinnedTile { index: 0 },
                PointerPress { x: 860.0, y: 260.0 },
            );
            true
        });
        panel.cpu_runtime_mut().runtime_mut().settle_all();
        let _ = panel
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("step frame with context menu");
        let (ctx_item_rect, _) = panel
            .cpu_runtime()
            .runtime()
            .presented("ctx-launch")
            .expect("context menu item presented");
        // Find the popup card container rect enclosing `ctx-launch` (larger than the item, smaller
        // than the Start Menu panel).
        let ctx_popup_inst = panel
            .cpu_runtime()
            .instances()
            .iter()
            .copied()
            .rfind(|inst| {
                inst.params[1] == 0.0
                    && inst.fill[3] > 0.0
                    && inst.rect[0] <= ctx_item_rect[0] + 1.0
                    && inst.rect[1] <= ctx_item_rect[1] + 1.0
                    && inst.rect[0] + inst.rect[2] >= ctx_item_rect[0] + ctx_item_rect[2] - 1.0
                    && inst.rect[1] + inst.rect[3] >= ctx_item_rect[1] + ctx_item_rect[3] - 1.0
                    && inst.rect[2] < 400.0
                    && inst.rect[3] > ctx_item_rect[3] + 8.0
            })
            .expect("context menu popup surface rect");
        assert!(
            ctx_popup_inst.fill[3] <= 0.35,
            "context menu popup must inherit transparency cap, got {}",
            ctx_popup_inst.fill[3]
        );

        // 2. Omacast layout: footer strip must remain translucent (not opaque `kit.c.layer_01`).
        let (omacast_panel, _, omacast_look) =
            render_panel_with_tokens(tokens.clone(), LauncherLayout::Omacast);
        let omacast_srgb = omacast_panel.cpu_runtime().runtime().srgb_blend();
        let (footer_rect, _) = omacast_panel
            .cpu_runtime()
            .runtime()
            .presented("startmenu-footer")
            .expect("omacast footer rect");
        let footer_inst = find_rect_instance(omacast_panel.cpu_runtime().instances(), footer_rect)
            .expect("omacast footer inst");
        assert!(
            footer_inst.fill[3] < 0.20,
            "Omacast footer must stay softly translucent rather than opaque layer_01, got {}",
            footer_inst.fill[3]
        );
        assert!(approx_rgba(
            footer_inst.fill,
            expected_premul(view::omacast_footer_fill(&omacast_look), omacast_srgb),
            0.02
        ));

        // 3. ShellComponent (`component_view`) adapter mirrors translucent fills identically.
        let hub = ServiceHub::offline();
        let mut snap = hub.snapshot();
        snap.theme.tokens = tokens;
        snap.theme.revision = 5;
        snap.config.launcher.layout = LauncherLayout::Omacast;
        let snap = Arc::new(snap);
        let ctx = SurfaceContext::new(START_MENU_ID, snap, None, (1440.0, 900.0), 1.0, true);
        let (tx_c, _rx_c) = mpsc::channel();
        let disp_c = ShellDispatcher::from_mpsc(tx_c);
        let mut comp = StartMenu::from_state(StartMenuState::new(
            omacast_look.clone(),
            fixture_launcher(),
            LauncherConfig {
                layout: LauncherLayout::Omacast,
                ..LauncherConfig::default()
            },
        ));
        comp.on_context(&ctx);
        let host = ComponentHost::new(Box::new(comp), ctx, disp_c);
        let mut rt = CpuPanelRuntime::new(
            START_MENU_ID,
            host,
            |host, cx| host.component.view(&host.ctx, cx),
            (1440.0, 900.0),
            1.0,
        )
        .expect("component runtime");
        let _ = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("step component_view");
        let (comp_panel_rect, _) = rt
            .runtime()
            .presented("startmenu-panel")
            .expect("component_view panel rect");
        let comp_panel_inst = find_filled_rect_instance(rt.instances(), comp_panel_rect)
            .expect("component panel inst");
        assert!(
            comp_panel_inst.fill[3] < 0.35,
            "component_view panel must be translucent, got {}",
            comp_panel_inst.fill[3]
        );
        let (comp_footer_rect, _) = rt
            .runtime()
            .presented("startmenu-footer")
            .expect("component_view footer rect");
        let comp_footer_inst =
            find_rect_instance(rt.instances(), comp_footer_rect).expect("component footer inst");
        assert!(
            comp_footer_inst.fill[3] < 0.20,
            "component_view omacast footer must stay translucent, got {}",
            comp_footer_inst.fill[3]
        );
    }

    #[test]
    fn start_menu_inherits_fonts_base_size_borders_corner_roundness_and_theme_colors() {
        use kylver_tokens::{SemanticTokens, kylver_light, tokyo_night};

        // 1. Font families apply at init and live-update via `on_context` (`with_on_snapshot_tx`).
        let hub = ServiceHub::offline();
        let mut snap1 = hub.snapshot();
        snap1.theme.tokens = tokyo_night();
        snap1.theme.tokens.typography.sans = "IBM Plex Sans".to_owned();
        snap1.theme.tokens.typography.mono = "FiraCode Nerd Font".to_owned();
        snap1.slices.theme = 1;

        let mut panel = StartMenu::from_snapshot(&snap1)
            .with_shell_fonts(crate::bar::status_bar::embedded_shell_fonts())
            .into_rune_panel()
            .expect("panel with custom fonts");
        let (tx, _rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        panel.set_viewport((1440.0, 900.0), 1.0);
        panel.set_visible(true);
        let (init_sans, init_mono) = panel.cpu_runtime().runtime().state.resolved_font_families();
        assert!(
            init_sans.contains("IBM Plex Sans"),
            "initial sans stack must include configured sans font: {init_sans}"
        );
        assert!(
            init_mono.contains("FiraCode Nerd Font"),
            "initial mono stack must include configured mono font: {init_mono}"
        );

        let mut snap2 = snap1.clone();
        snap2.theme.tokens.typography.sans = "Ubuntu".to_owned();
        snap2.theme.tokens.typography.mono = "DejaVu Sans Mono".to_owned();
        snap2.slices.theme = 2;
        let ctx2 = SurfaceContext::new(
            START_MENU_ID,
            Arc::new(snap2),
            None,
            (1440.0, 900.0),
            1.0,
            true,
        );
        panel.on_context(&ctx2);
        let _ = panel
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("step after font family change");
        let (updated_sans, updated_mono) =
            panel.cpu_runtime().runtime().state.resolved_font_families();
        assert!(
            updated_sans.contains("Ubuntu"),
            "live theme update must propagate sans family: {updated_sans}"
        );
        assert!(
            updated_mono.contains("DejaVu Sans Mono"),
            "live theme update must propagate mono family: {updated_mono}"
        );

        // 2. Base text size (`typography.base_size`) scales typography and row/chrome heights.
        let mut small_tokens = SemanticTokens::dark_default();
        small_tokens.typography.base_size = 12.0;
        let (small_panel, _, _) = render_panel_with_tokens(small_tokens, LauncherLayout::StartMenu);

        let mut large_tokens = SemanticTokens::dark_default();
        large_tokens.typography.base_size = 18.0;
        let (large_panel, _, _) = render_panel_with_tokens(large_tokens, LauncherLayout::StartMenu);

        let (small_search, _) = small_panel
            .cpu_runtime()
            .runtime()
            .presented("startmenu-search-box")
            .expect("small search box");
        let (large_search, _) = large_panel
            .cpu_runtime()
            .runtime()
            .presented("startmenu-search-box")
            .expect("large search box");
        assert!(
            large_search[3] > small_search[3],
            "18pt base_size must grow search box height: 12pt={}, 18pt={}",
            small_search[3],
            large_search[3]
        );
        let (small_footer, _) = small_panel
            .cpu_runtime()
            .runtime()
            .presented("startmenu-footer")
            .expect("small footer");
        let (large_footer, _) = large_panel
            .cpu_runtime()
            .runtime()
            .presented("startmenu-footer")
            .expect("large footer");
        assert!(
            large_footer[3] > small_footer[3],
            "18pt base_size must grow footer height: 12pt={}, 18pt={}",
            small_footer[3],
            large_footer[3]
        );

        // 3. Panel border toggle (`effects.panel_border`).
        let mut bordered_tokens = SemanticTokens::dark_default();
        bordered_tokens.effects.panel_border = true;
        let (bordered_panel, _, _) =
            render_panel_with_tokens(bordered_tokens, LauncherLayout::StartMenu);
        assert!(
            bordered_panel
                .cpu_runtime()
                .runtime()
                .presented("startmenu-panel-border")
                .is_some(),
            "startmenu-panel-border must render when panel_border = true"
        );

        let mut borderless_tokens = SemanticTokens::dark_default();
        borderless_tokens.effects.panel_border = false;
        let (borderless_panel, _, _) =
            render_panel_with_tokens(borderless_tokens, LauncherLayout::StartMenu);
        assert!(
            borderless_panel
                .cpu_runtime()
                .runtime()
                .presented("startmenu-panel-border")
                .is_none(),
            "startmenu-panel-border must be omitted when panel_border = false"
        );

        // 4. Corner roundness (`roundness`) and `base_radius` both scale rendered panel radii.
        for (roundness, base_radius, expected_radius) in [
            (0.0_f32, 4.0_f32, 0.0_f32),
            (1.0_f32, 0.0_f32, 0.0_f32),
            (1.0_f32, 4.0_f32, 12.0_f32),
            (1.5_f32, 4.0_f32, 18.0_f32),
            (1.0_f32, 8.0_f32, 24.0_f32),
        ] {
            let mut tokens = SemanticTokens::dark_default();
            tokens.roundness = roundness;
            tokens.base_radius = base_radius;
            let (p, _, _) = render_panel_with_tokens(tokens, LauncherLayout::StartMenu);
            let (rect, _) = p
                .cpu_runtime()
                .runtime()
                .presented("startmenu-panel")
                .expect("panel presented");
            let inst = find_rect_instance(p.cpu_runtime().instances(), rect).expect("panel inst");
            for corner in inst.radii {
                assert!(
                    (corner - expected_radius).abs() < 0.05,
                    "roundness={roundness} base_radius={base_radius}: expected corner {expected_radius}, got {:?}",
                    inst.radii
                );
            }
        }

        // 5. Theme palette colors (`tokyo_night` vs `kylver_light`) propagate to panel fills.
        for theme in [tokyo_night(), kylver_light()] {
            let (p, _, look) = render_panel_with_tokens(theme, LauncherLayout::StartMenu);
            let srgb = p.cpu_runtime().runtime().srgb_blend();
            let (rect, _) = p
                .cpu_runtime()
                .runtime()
                .presented("startmenu-panel")
                .expect("panel presented");
            let inst =
                find_filled_rect_instance(p.cpu_runtime().instances(), rect).expect("panel inst");
            let expected = expected_premul(look.transparency.panel_fill(look.bg_overlay), srgb);
            assert!(
                approx_rgba(inst.fill, expected, 0.02),
                "theme {} panel fill {:?} != expected {:?}",
                look.name,
                inst.fill,
                expected
            );
        }
    }

    #[test]
    fn start_menu_branded_app_icon_glyphs_stay_opaque_at_zero_surface_opacity() {
        use kylver_tokens::SemanticTokens;

        let mut tokens = SemanticTokens::dark_default();
        tokens.transparency.surface_opacity = 0.0;
        tokens.transparency.raised_opacity = 0.0;
        tokens.transparency.frosted_glass = false;
        let look = KylverLook::from_tokens(&tokens);
        // Sanity check: `kit.c.bg_base` has alpha 0.0 under `surface_opacity = 0.0`, while
        // `look.transparency.opaque(look.bg_base)` stays opaque (`a = 1.0`).
        assert!(look.kit.c.bg_base.a.abs() < 1e-4);
        assert!((look.transparency.opaque(look.bg_base).a - 1.0).abs() < 1e-6);

        let mut launcher = fixture_launcher();
        launcher.apps.push(sample_app(
            "kylver",
            "Kylver Settings",
            "kylver-settings",
            false,
            AppBadge::None,
            &["settings"],
        ));
        launcher.menu_tree =
            build_kylver_menu_tree(&launcher.apps, kylver_services::bundled_preset_names());
        launcher.pins = PinStore::from_ids(["apps.kylver".to_owned()]);

        let state = StartMenuState::new(look.clone(), launcher, LauncherConfig::default());
        let mut panel = StartMenu::from_state(state)
            .with_shell_fonts(crate::bar::status_bar::embedded_shell_fonts())
            .into_rune_panel()
            .expect("create start menu panel");
        let (tx, _rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);
        panel.set_viewport((1440.0, 900.0), 1.0);
        panel.set_visible(true);
        panel.cpu_runtime_mut().runtime_mut().settle_all();
        let meta = panel
            .step_frame(0.0, &dispatcher)
            .expect("render home")
            .expect("commit home");
        assert_eq!(meta.glass.blur_px, 0);
        assert_eq!(meta.glass.opacity_u8, 0);

        // 1. Pinned tile (`pinned_tile_visual` branded_tile branch) glyph must remain opaque.
        let srgb = panel.cpu_runtime().runtime().srgb_blend();
        let expected_glyph = expected_premul(look.transparency.opaque(look.bg_base), srgb);
        let (pin_rect, _) = panel
            .cpu_runtime()
            .runtime()
            .presented(&pinned_tile_key("apps.kylver"))
            .expect("branded pinned tile presented");
        let pin_glyph = panel
            .cpu_runtime()
            .instances()
            .iter()
            .copied()
            .find(|inst| {
                inst.params[1] != 0.0
                    && inst.rect[0] >= pin_rect[0] - 1.0
                    && inst.rect[1] >= pin_rect[1] - 1.0
                    && inst.rect[0] + inst.rect[2] <= pin_rect[0] + pin_rect[2] + 1.0
                    && inst.rect[1] + inst.rect[3] <= pin_rect[1] + pin_rect[3] + 1.0
                    && approx_rgba(inst.fill, expected_glyph, 0.02)
            })
            .expect("branded pinned tile icon glyph must render with opaque bg_base fill");
        assert!(
            (pin_glyph.fill[3] - 1.0).abs() < 0.02,
            "branded pinned tile glyph alpha must stay opaque at surface_opacity=0.0, got {:?}",
            pin_glyph.fill
        );

        // 2. Browse Apps row (`app_icon_tile` branded_tile branch) glyph must remain opaque.
        panel.cpu_runtime_mut().update_state(|s, _tx| {
            s.open_all_apps(None);
            true
        });
        panel.cpu_runtime_mut().runtime_mut().settle_all();
        let _ = panel
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("render browse apps");
        let row_idx = panel
            .cpu_runtime()
            .runtime()
            .state
            .browse_rows
            .iter()
            .position(|r| r.item_id == "apps.kylver")
            .expect("apps.kylver row in browse apps");
        let (row_rect, _) = panel
            .cpu_runtime()
            .runtime()
            .presented(&row_element_key(row_idx))
            .expect("apps.kylver browse row presented");
        let row_glyph = panel
            .cpu_runtime()
            .instances()
            .iter()
            .copied()
            .find(|inst| {
                inst.params[1] != 0.0
                    && inst.rect[0] >= row_rect[0] - 1.0
                    && inst.rect[1] >= row_rect[1] - 1.0
                    && inst.rect[0] + inst.rect[2] <= row_rect[0] + row_rect[2] + 1.0
                    && inst.rect[1] + inst.rect[3] <= row_rect[1] + row_rect[3] + 1.0
                    && approx_rgba(inst.fill, expected_glyph, 0.02)
            })
            .expect("branded app_icon_tile glyph must render with opaque bg_base fill");
        assert!(
            (row_glyph.fill[3] - 1.0).abs() < 0.02,
            "branded app_icon_tile glyph alpha must stay opaque at surface_opacity=0.0, got {:?}",
            row_glyph.fill
        );
    }
}
