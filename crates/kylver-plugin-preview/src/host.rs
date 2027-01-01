// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use anyhow::Result;
use kylver_kit::KylverLook;
use kylver_tokens::{SemanticTokens, ThemeTone, preset_by_name};
use rune::{KeyEvent, Tx};
use serde_json::{Value, json};

use crate::chrome::ChromePreviewHost;
use crate::cli::{CliConfig, parse_trigger_spec};
use crate::detect::{DetectedKind, DetectedPlugin, detect_plugin};
use crate::extension::ExtensionPreviewHost;
use crate::overlay::load_overlay;
use crate::state::{DiagnosticReport, PreviewAction, PreviewEffect, PreviewUiState, update};

pub const TOOLBAR_HEIGHT_PX: f32 = 44.0;

pub enum PreviewBackend {
    Extension(Box<ExtensionPreviewHost>),
    Chrome(Box<ChromePreviewHost>),
}

pub struct PreviewApp {
    pub plugin: DetectedPlugin,
    pub ui: PreviewUiState,
    pub backend: PreviewBackend,
    pub tokens: SemanticTokens,
    pub look: KylverLook,
    pub overlay_path: Option<PathBuf>,
    pub explicit_data_path: Option<PathBuf>,
    pub viewport_size: (f32, f32),
    pub toolbar_height: f32,
}

impl PreviewApp {
    pub fn from_cli(cli: &CliConfig) -> Result<Self> {
        let plugin = detect_plugin(&cli.plugin_path)?;
        let mut initial_diag: Option<DiagnosticReport> = None;
        let overlay = match load_overlay(&plugin.dir, cli.data_path.as_deref()) {
            Ok(ov) => ov,
            Err(err) => {
                if cli.data_path.is_some() {
                    return Err(err);
                }
                initial_diag = Some(DiagnosticReport {
                    kind: "Overlay error",
                    message: err.to_string(),
                    detail: None,
                    last_render_us: None,
                    reloads: 0,
                    timeouts: 0,
                    stale: false,
                });
                None
            }
        };

        let mut ui = PreviewUiState::new(plugin.kind, plugin.id.clone(), plugin.name.clone());
        ui.scale = cli.scale;
        ui.show_hit_overlay = cli.hit_overlay;
        if let Some(ref ov) = overlay {
            if let Some(profile) = ov.fixture
                && !cli.fixture_explicit
            {
                ui.fixture = profile;
            }
            ui.synthetic_events = ov.events.clone();
            if let Some(ref chrome_ov) = ov.chrome
                && let Some(mode) = chrome_ov.parsed_chrome_mode()
            {
                ui.chrome_mode = mode;
            }
        }
        if cli.fixture_explicit {
            ui.fixture = cli.fixture;
        }
        if cli.light {
            let _ = update(&mut ui, PreviewAction::SetPreset("kylver-light".to_owned()));
        }
        if let Some(preset) = cli.preset.as_deref() {
            let _ = update(&mut ui, PreviewAction::SetPreset(preset.to_owned()));
        }
        if let Some(tone) = cli.tone {
            ui.tone = tone;
        }
        if let Some(edge) = cli.edge {
            ui.edge = edge;
        }
        if cli.floating {
            ui.floating = true;
        }
        if let Some(bg) = cli.bar_background {
            ui.bar_background = bg;
        }
        if let Some(scale) = cli.bar_scale {
            ui.bar_scale = scale;
        }
        if let Some(mode) = cli.chrome_mode {
            ui.chrome_mode = mode;
        }
        if let Some(state) = cli.chrome_state {
            ui.chrome_state = state;
        }
        if let Some(tabs) = cli.tab_count {
            ui.tab_count = tabs;
        }

        let tokens = resolve_tokens(ui.active_preset(), ui.tone);
        let look = KylverLook::from_tokens(&tokens);
        let overlay_path = overlay.as_ref().and_then(|o| o.source_path.clone());
        let canvas_size = preview_canvas_size(cli.viewport_size, TOOLBAR_HEIGHT_PX);

        let backend = match plugin.kind {
            DetectedKind::ShellExtension => {
                let mut ext_host = ExtensionPreviewHost::new(
                    plugin.dir.clone(),
                    plugin.id.clone(),
                    &ui,
                    canvas_size,
                    overlay,
                );
                if let Some(ref parse_diag) = initial_diag {
                    ext_host.set_overlay_parse_diagnostic(Some(parse_diag.clone()));
                }
                initial_diag = ext_host.diagnostic().cloned();
                if cli.open_modal {
                    ui.modal_open = true;
                    ui.panel_open = false;
                    let _ = ext_host.set_modal_open(true);
                } else if cli.open_panel {
                    ui.panel_open = true;
                    ui.modal_open = false;
                    ext_host.set_panel_open(true, &ui);
                }
                PreviewBackend::Extension(Box::new(ext_host))
            }
            DetectedKind::ChromeDecoration => {
                let chrome_ov = overlay.and_then(|o| o.chrome);
                let chrome_host = ChromePreviewHost::new(plugin.dir.clone(), chrome_ov);
                if initial_diag.is_none() {
                    initial_diag = chrome_host.diagnostic().cloned();
                }
                PreviewBackend::Chrome(Box::new(chrome_host))
            }
        };

        ui.diagnostic = initial_diag;
        let mut app = Self {
            plugin,
            ui,
            backend,
            tokens,
            look,
            overlay_path,
            explicit_data_path: cli.data_path.clone(),
            viewport_size: cli.viewport_size,
            toolbar_height: TOOLBAR_HEIGHT_PX,
        };

        for raw_ev in &cli.trigger_events {
            app.trigger_cli_event(raw_ev)?;
        }
        Ok(app)
    }

    pub fn canvas_size(&self) -> (f32, f32) {
        preview_canvas_size(self.viewport_size, self.toolbar_height)
    }

    pub fn set_viewport(&mut self, viewport_size: (f32, f32), scale: f32) {
        self.viewport_size = viewport_size;
        self.ui.scale = scale;
        let canvas = self.canvas_size();
        if let PreviewBackend::Extension(ext) = &mut self.backend {
            ext.set_viewport(canvas, scale);
        }
    }

    pub fn dispatch(&mut self, action: PreviewAction) -> bool {
        let effects = update(&mut self.ui, action);
        for effect in effects {
            self.execute_effect(effect);
        }
        true
    }

    fn execute_effect(&mut self, effect: PreviewEffect) {
        match effect {
            PreviewEffect::ApplyFixture(profile) => {
                if let PreviewBackend::Extension(ext) = &mut self.backend {
                    let diag = ext.apply_fixture_and_overlay(profile, &self.ui);
                    self.ui.diagnostic = diag;
                }
            }
            PreviewEffect::ApplyTheme { preset, tone } => {
                self.tokens = resolve_tokens(preset, tone);
                self.look = KylverLook::from_tokens(&self.tokens);
                if let PreviewBackend::Extension(ext) = &mut self.backend {
                    ext.apply_theme(preset, tone);
                }
            }
            PreviewEffect::ApplyScale(scale) => {
                let canvas = self.canvas_size();
                if let PreviewBackend::Extension(ext) = &mut self.backend {
                    ext.set_viewport(canvas, scale);
                }
            }
            PreviewEffect::ApplyBarConfig {
                edge,
                floating,
                background,
                bar_scale,
            } => {
                if let PreviewBackend::Extension(ext) = &mut self.backend {
                    ext.apply_bar_config(edge, floating, background, bar_scale);
                }
            }
            PreviewEffect::SyncPanelOpen(open) => {
                if let PreviewBackend::Extension(ext) = &mut self.backend {
                    ext.set_panel_open(open, &self.ui);
                }
            }
            PreviewEffect::SyncModalOpen(open) => {
                if let PreviewBackend::Extension(ext) = &mut self.backend {
                    let _ = ext.set_modal_open(open);
                }
            }
            PreviewEffect::DeliverEvent(ev) => {
                if let PreviewBackend::Extension(ext) = &mut self.backend {
                    let _ = ext.deliver_event(&ev.topic, ev.payload);
                    if let Some(d) = ext.diagnostic().cloned() {
                        self.ui.diagnostic = Some(d);
                    }
                }
            }
            PreviewEffect::SyncChromePreview => {}
            PreviewEffect::ReloadPlugin => self.reload_all(),
        }
    }

    pub fn reload_all(&mut self) {
        let overlay_res = load_overlay(&self.plugin.dir, self.explicit_data_path.as_deref());
        let mut overlay_err: Option<DiagnosticReport> = None;
        let updated_overlay = match overlay_res {
            Ok(ov) => Some(ov),
            Err(err) => {
                overlay_err = Some(DiagnosticReport {
                    kind: "Overlay error",
                    message: err.to_string(),
                    detail: Some("Keeping previous overlay values until fixed.".to_owned()),
                    last_render_us: None,
                    reloads: self.ui.reload_count.saturating_add(1),
                    timeouts: 0,
                    stale: true,
                });
                None
            }
        };

        if let Some(ref maybe_ov) = updated_overlay {
            self.overlay_path = maybe_ov.as_ref().and_then(|o| o.source_path.clone());
            self.ui.synthetic_events = maybe_ov
                .as_ref()
                .map_or_else(Vec::new, |o| o.events.clone());
            if let Some(mode) = maybe_ov
                .as_ref()
                .and_then(|o| o.chrome.as_ref())
                .and_then(crate::overlay::ChromeOverlay::parsed_chrome_mode)
            {
                self.ui.chrome_mode = mode;
            }
        }

        let (plugin_diag, status) = match &mut self.backend {
            PreviewBackend::Extension(ext) => {
                ext.set_overlay_parse_diagnostic(overlay_err.clone());
                if let Some(ov) = updated_overlay {
                    ext.set_overlay(ov);
                    let _ = ext.apply_fixture_and_overlay(self.ui.fixture, &self.ui);
                }
                let res = ext.reload_extension(true);
                if self.ui.modal_open {
                    let _ = ext.set_modal_open(true);
                } else if self.ui.panel_open {
                    ext.set_panel_open(true, &self.ui);
                }
                res
            }
            PreviewBackend::Chrome(chrome) => {
                if let Some(ov) = updated_overlay {
                    chrome.set_overlay(ov.and_then(|o| o.chrome));
                }
                chrome.reload(true)
            }
        };

        let diagnostic = plugin_diag.or(overlay_err);
        let _ = update(
            &mut self.ui,
            PreviewAction::ReloadCompleted { diagnostic, status },
        );
    }

    pub fn trigger_cli_event(&mut self, raw: &str) -> Result<()> {
        if let Some(named) = self
            .ui
            .synthetic_events
            .iter()
            .position(|ev| ev.name == raw.trim())
        {
            self.dispatch(PreviewAction::TriggerSyntheticEvent(named));
            return Ok(());
        }
        let (topic, payload) = parse_trigger_spec(raw)?;
        if let PreviewBackend::Extension(ext) = &mut self.backend {
            let _ = ext.deliver_event(&topic, payload);
            self.ui.status_line = Some(format!("Triggered event: {topic}"));
        }
        Ok(())
    }

    pub fn poll_tick(&mut self, t_secs: f64) -> bool {
        match &mut self.backend {
            PreviewBackend::Extension(ext) => {
                let (changed, diag) = ext.poll_tick(t_secs, &self.ui);
                if diag != self.ui.diagnostic {
                    self.ui.diagnostic = diag;
                }
                changed
            }
            PreviewBackend::Chrome(_) => false,
        }
    }

    pub fn update_layout_bounds(
        &mut self,
        mock_rect: Option<kylver_core::Rect>,
        toolbar_height: f32,
        banner_height: f32,
    ) {
        let reserved = (toolbar_height.max(0.0) + banner_height.max(0.0)).max(TOOLBAR_HEIGHT_PX);
        self.toolbar_height = reserved;
        let canvas = self.canvas_size();
        match &mut self.backend {
            PreviewBackend::Extension(ext) => ext.set_viewport(canvas, self.ui.scale),
            PreviewBackend::Chrome(chrome) => chrome.set_rendered_mock_rect(mock_rect),
        }
    }

    pub fn on_pointer_move(&mut self, x: f32, y: f32) -> bool {
        let canvas = self.canvas_size();
        let next_zone = if y >= canvas.1 {
            None
        } else if let PreviewBackend::Chrome(chrome) = &self.backend {
            chrome.hit_test_canvas_point(&self.ui, &self.tokens, canvas, x, y)
        } else {
            return false;
        };
        if next_zone != self.ui.pointer_hit_zone {
            self.dispatch(PreviewAction::SetPointerHitZone(next_zone));
            return true;
        }
        false
    }

    pub fn on_pointer_leave(&mut self) -> bool {
        if self.ui.pointer_hit_zone.is_some() {
            self.dispatch(PreviewAction::SetPointerHitZone(None));
            return true;
        }
        false
    }

    pub fn on_key(&mut self, key: &KeyEvent, tx: &mut Tx) -> bool {
        if let PreviewBackend::Extension(ext) = &mut self.backend {
            return ext.on_key(key, tx);
        }
        false
    }

    #[must_use]
    pub fn telemetry_json(&self) -> Value {
        let canvas = self.canvas_size();
        let mode_detail = match &self.backend {
            PreviewBackend::Extension(ext) => ext.telemetry_json(),
            PreviewBackend::Chrome(chrome) => chrome.telemetry_json(&self.ui, &self.tokens, canvas),
        };
        json!({
            "plugin": {
                "kind": self.plugin.kind.as_str(),
                "id": self.plugin.id,
                "name": self.plugin.name,
                "version": self.plugin.version,
                "dir": self.plugin.dir,
            },
            "state": {
                "fixture": self.ui.fixture.as_str(),
                "preset": self.ui.active_preset(),
                "is_light": self.tokens.is_light,
                "tone": self.ui.tone.as_str(),
                "scale": self.ui.scale,
                "reload_count": self.ui.reload_count,
                "synthetic_events": self.ui.synthetic_events.iter().map(|e| &e.name).collect::<Vec<_>>(),
                "show_hit_overlay": self.ui.show_hit_overlay,
                "status_line": self.ui.status_line,
            },
            "diagnostic": self.ui.diagnostic.as_ref().map(|d| json!({
                "kind": d.kind,
                "message": d.message,
                "detail": d.detail,
                "last_render_us": d.last_render_us,
                "reloads": d.reloads,
                "timeouts": d.timeouts,
                "stale": d.stale,
            })),
            "mode": mode_detail,
        })
    }
}

#[must_use]
pub fn preview_canvas_size(viewport: (f32, f32), toolbar_height: f32) -> (f32, f32) {
    (
        viewport.0.max(320.0),
        (viewport.1 - toolbar_height).max(200.0),
    )
}

#[must_use]
pub fn resolve_tokens(preset: &str, tone: ThemeTone) -> SemanticTokens {
    let base = preset_by_name(preset).unwrap_or_else(SemanticTokens::dark_default);
    if tone == ThemeTone::Default {
        base
    } else {
        base.with_tone(tone)
    }
}
