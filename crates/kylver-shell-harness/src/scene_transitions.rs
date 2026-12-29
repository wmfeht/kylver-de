// SPDX-License-Identifier: MIT

use super::{BarMode, HarnessMode, ShellHarnessComponent};
use crate::fixtures::{FixtureProfile, apply_fixture, build_compositor_snapshot};
use kylver_services::ShellConfig;
use kylver_shell_core::{BarEdge, ComponentHost, NotchSpec, ShellComponent, ShellDispatcher};
use kylver_shell_ui::{LuauBarExtensions, StatusBar};
use serde_json::json;
use std::sync::Arc;

impl ShellHarnessComponent {
    pub(super) fn apply_scene(&mut self, scene_name: &str) {
        let cfg = self.hub.snapshot().config;
        self.reset_overlays();
        match scene_name {
            "bar" | "bar-floating" | "bar-bottom" | "bar-left" | "bar-right" | "bar-notch"
            | "bar-luau-full" => self.bar_scene(scene_name, cfg),
            "panel-audio" => self.queue_open_panel("kylver.audio"),
            "panel-network" => self.queue_open_panel("kylver.network"),
            "panel-power" => self.queue_open_panel("kylver.power"),
            "panel-notifications" => self.queue_open_panel("kylver.notifications"),
            "panel-tray" => self.queue_open_panel("kylver.tray"),
            "panel-capture" => self.queue_open_panel("kylver.capture"),
            "panel-monitor" => self.queue_open_panel("kylver.monitor"),
            "panel-bluetooth" => self.queue_open_panel("kylver.bluetooth"),
            "panel-media" => self.queue_open_panel("kylver.media"),
            "panel-clock" => self.queue_open_panel("kylver.clock"),
            "panel-keyboard-layout" => self.queue_open_panel("kylver.keyboard-layout"),
            "modal-wallpaper" => self.modal_scene("kylver.wallpaper-picker"),
            "modal-clipboard" => self.modal_scene("kylver.clipboard"),
            "modal-theme-picker" => self.modal_scene("kylver.theme-picker"),
            "modal-emojis" => self.modal_scene("kylver.emojis"),
            "hud-osd" => self.volume_osd(),
            "toasts" => {
                self.action_loop.toasts_visible = true;
            }
            "launcher" => {
                self.action_loop.launcher_visible = true;
                self.start_menu.on_show();
            }
            "recording" => self.recording_scene(),
            _ => {}
        }
        self.refresh_telemetry();
    }

    fn reset_overlays(&mut self) {
        // Reset overlays so each scene starts clean.
        let _ = self
            .popups
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .dismiss();
        let _ = self.active_modal.clear();
        self.action_loop.panel_visible = false;
        self.action_loop.modal_visible = false;
        self.action_loop.launcher_visible = false;
        self.action_loop.toasts_visible = false;
        self.action_loop.capture_hud_visible = false;
        self.pending_open_panel = None;
        self.bar_mode = self.config.bar_mode;
    }

    fn bar_scene(&mut self, name: &str, mut cfg: ShellConfig) {
        cfg.bar.position = match name {
            "bar-bottom" => BarEdge::Bottom,
            "bar-left" => BarEdge::Left,
            "bar-right" => BarEdge::Right,
            _ => BarEdge::Top,
        };
        cfg.bar.floating = name == "bar-floating";
        if name == "bar-notch" {
            cfg.bar.display_cutouts_enabled = true;
            cfg.bar.layout = Some(kylver_services::BarLayoutConfig {
                right: kylver_services::BarLayoutConfig::default_bundled().right,
                ..kylver_services::BarLayoutConfig::default()
            });
        }
        self.hub.set_config(cfg);
        match name {
            "bar-notch" => self.install_notched_bar(),
            "bar-luau-full" => self.bar_mode = BarMode::LuauStatusBar,
            _ => {}
        }
    }

    fn install_notched_bar(&mut self) {
        let mut bar = StatusBar::new()
            .with_output_local_layout(true)
            .with_notch(Some(NotchSpec {
                connector: "DP-1".to_owned(),
                width: 220.0,
                height: 32.0,
                edge: BarEdge::Top,
                notch_floor: None,
            }));
        if let Some(ext_mgr) = self.extensions.as_ref() {
            let composer = LuauBarExtensions::new(
                Arc::clone(ext_mgr),
                Arc::clone(&self.bar_anchors),
                ShellDispatcher::noop(),
            )
            .with_output_local_layout();
            bar = bar.with_zone_indicators(composer.zone_indicators_hook_for::<ComponentHost>());
        }
        self.status_bar = bar;
    }

    fn modal_scene(&mut self, id: &str) {
        let _ = self.action_loop.open_extension_modal(
            id,
            self.extensions.as_ref(),
            &self.active_modal,
            &self.popups,
        );
    }

    fn volume_osd(&self) {
        if let Some(ext_mgr) = self.extensions.as_ref() {
            let mut mgr = ext_mgr
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = mgr.deliver_event(
                "osd.volume",
                json!({ "percent": 72, "muted": false, "label": "Volume" }),
            );
        }
    }

    fn recording_scene(&mut self) {
        if !matches!(self.config.mode, HarnessMode::Live) {
            apply_fixture(
                &self.hub,
                FixtureProfile::Recording,
                self.config.viewport_size,
                self.config.scale,
            );
            self.action_loop
                .set_compositor_state(build_compositor_snapshot(
                    FixtureProfile::Recording,
                    self.config.viewport_size,
                    self.config.scale,
                ));
        }
        self.action_loop.capture_hud_visible = true;
    }
}
