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
    RELOAD_THEME_ITEM_ID, START_MENU_HEIGHT, START_MENU_ID, START_MENU_SLICES, START_MENU_WIDTH,
    SearchRow, SearchSection, StartMenuState, TreeRow, TreeRowKind, ViewMode,
    alt_digit_to_pin_index, monogram_for, panel_size, physical_digit_to_pin_index, pinned_tile_key,
    row_element_key, tree_row_key,
};
pub use view::{component_view, view};

/// Kylver Start Menu [`ShellComponent`] and [`PanelDriver`] factory.
///
/// Mount directly onto [`kylver_shell_core::ShellHost`] via [`Self::into_panel_driver`] (or
/// [`Self::panel_driver`]) for full native Rune `text_input`, `context_menu`, and `ScrollBar`
/// interactivity, or use as a [`ShellComponent`] trait object.
pub struct StartMenu {
    state: StartMenuState,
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
        }
    }

    /// Creates a [`StartMenu`] initialized from an explicit [`StartMenuState`].
    #[must_use]
    pub const fn from_state(state: StartMenuState) -> Self {
        Self { state }
    }

    /// Creates a [`StartMenu`] pre-populated from a live [`ShellSnapshot`].
    #[must_use]
    pub fn from_snapshot(snapshot: &ShellSnapshot) -> Self {
        Self {
            state: StartMenuState::from_snapshot(snapshot),
        }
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
    pub fn into_rune_panel(self) -> Result<RunePanelComponent<StartMenuState>, PanelRuntimeError> {
        let spec = Self::surface_spec();
        let component = RunePanelComponent::new(spec, self.state, view::view)?
            .with_interested_slices(START_MENU_SLICES)
            .with_on_snapshot(StartMenuState::apply_context)
            .with_on_key(StartMenuState::handle_fallback_key)
            .with_on_command(StartMenuState::handle_command)
            .with_on_action_drain(StartMenuState::drain_actions)
            .with_on_show(StartMenuState::on_show)
            .with_on_hide(StartMenuState::on_hide)
            .with_glass_fn(StartMenuState::glass_spec)
            .with_keyboard_mode_fn(|state, _spec| state.keyboard_mode());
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
        AppBadge, DesktopApp, LauncherSnapshot, OpenWindowEntry, PinStore, RecentFile,
        build_kylver_menu_tree,
    };
    use kylver_services::{LauncherConfig, LauncherLayout, ServiceHub, ServiceSlice};
    use kylver_shell_core::{
        ComponentPanelDriver, CpuPanelRuntime, KeyboardMode, PanelDriver, PanelRole, ShellAction,
        ShellComponent, ShellDispatcher, SurfaceContext, SurfaceLayer,
    };
    use rune::{FontSmoothing, Key, KeyEvent, Mods, PointerButton, PointerPress};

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

        // Power route & Logout action dispatches Quit.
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
            vec![ShellAction::HideLauncher, ShellAction::Quit]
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
        let (rx_btn_x, rx_btn_y) = panel
            .cpu_runtime()
            .runtime()
            .find("startmenu-reload-theme-btn")
            .expect("reload theme button laid out");
        panel.on_pointer_move(rx_btn_x, rx_btn_y);
        panel.on_pointer_button(rx_btn_x, rx_btn_y, PointerButton::Primary, true);
        panel.on_pointer_button(rx_btn_x, rx_btn_y, PointerButton::Primary, false);
        let _ = panel
            .step_frame(1.0 / 60.0, &dispatcher)
            .expect("after reload button click");
        assert_eq!(drain_rx(&rx), vec![ShellAction::ReloadTheme]);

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
}
