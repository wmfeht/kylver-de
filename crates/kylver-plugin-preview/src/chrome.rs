// SPDX-License-Identifier: MIT

use std::path::PathBuf;
use std::time::Instant;

use kylver_core::{
    ChromeMode, ChromeSpec, CompiledChromeSet, Rect, TabEntrySpec, TabPosition, TabStripSpec,
    WindowDecorationContext, WindowId, WindowPose,
};
use kylver_luau::LuauDecorationPlugin;
use kylver_ssd::{
    SsdHitZone, SsdMetrics, SsdTabItem, SsdWindowSpec, SsdWindowState, TabSlotLayout,
    TabStripHitState, TitlebarLayout, compute_tab_strip_layout_for_state, compute_titlebar_layout,
    hit_test_window_local,
};
use kylver_tokens::SemanticTokens;
use serde_json::{Value, json};

use crate::overlay::ChromeOverlay;
use crate::state::{DiagnosticReport, PreviewChromeState, PreviewUiState};

const DEFAULT_MOCK_WIDTH: f32 = 760.0;
const DEFAULT_MOCK_HEIGHT: f32 = 340.0;
const PREVIEW_WINDOW_ID: WindowId = WindowId(1);

const SAMPLE_TABS: [(&str, &str); 6] = [
    ("kylver-shell — init.luau", "dev.zed.Zed"),
    ("Kylver Docs", "firefox"),
    ("Terminal", "foot"),
    ("Audio Mixer", "org.pulseaudio.pavucontrol"),
    ("Files — ~/src", "org.gnome.Nautilus"),
    ("System Monitor", "btop"),
];

pub struct ChromePreviewSnapshot {
    pub spec: SsdWindowSpec,
    pub metrics: SsdMetrics,
    pub titlebar_layout: TitlebarLayout,
    pub tab_slots: Vec<TabSlotLayout>,
    pub mock_origin: (f32, f32),
}

pub struct ChromePreviewHost {
    plugin_dir: PathBuf,
    overlay: Option<ChromeOverlay>,
    plugin: Option<LuauDecorationPlugin>,
    last_good: CompiledChromeSet,
    reloads: u64,
    last_eval_us: u64,
    diagnostic: Option<DiagnosticReport>,
    rendered_mock_rect: Option<Rect>,
}

impl ChromePreviewHost {
    #[must_use]
    pub fn new(plugin_dir: PathBuf, overlay: Option<ChromeOverlay>) -> Self {
        let mut host = Self {
            plugin_dir,
            overlay,
            plugin: None,
            last_good: CompiledChromeSet::builtin_default(),
            reloads: 0,
            last_eval_us: 0,
            diagnostic: None,
            rendered_mock_rect: None,
        };
        let _ = host.reload(false);
        host
    }

    pub fn set_overlay(&mut self, overlay: Option<ChromeOverlay>) {
        self.overlay = overlay;
    }

    pub fn set_rendered_mock_rect(&mut self, rect: Option<Rect>) {
        self.rendered_mock_rect = rect;
    }

    pub fn reload(&mut self, is_reload: bool) -> (Option<DiagnosticReport>, String) {
        if is_reload {
            self.reloads = self.reloads.saturating_add(1);
        }
        let started = Instant::now();
        match LuauDecorationPlugin::load_dir(&self.plugin_dir) {
            Ok(plugin) => {
                self.last_eval_us = started.elapsed().as_micros() as u64;
                let rule_count = plugin.compiled_set().rules.len();
                let id = plugin.manifest().id.clone();
                self.last_good = plugin.compiled_set().clone();
                self.plugin = Some(plugin);
                self.diagnostic = None;
                let label = if is_reload {
                    format!(
                        "Reloaded {id} ({rule_count} rules, {}us)",
                        self.last_eval_us
                    )
                } else {
                    format!("Loaded {id} ({rule_count} rules)")
                };
                (None, label)
            }
            Err(err) => {
                self.last_eval_us = started.elapsed().as_micros() as u64;
                let diag = DiagnosticReport {
                    kind: classify_luau_error(&err.to_string()),
                    message: err.to_string(),
                    detail: Some(
                        "Keeping last valid chrome rules while displaying this error.".to_owned(),
                    ),
                    last_render_us: Some(self.last_eval_us),
                    reloads: self.reloads,
                    timeouts: u64::from(err.to_string().to_ascii_lowercase().contains("budget")),
                    stale: self.plugin.is_some(),
                };
                self.diagnostic = Some(diag.clone());
                let msg = format!("Decoration reload error: {}", diag.kind);
                (Some(diag), msg)
            }
        }
    }

    #[must_use]
    pub fn diagnostic(&self) -> Option<&DiagnosticReport> {
        self.diagnostic.as_ref()
    }

    #[must_use]
    pub fn rule_count(&self) -> usize {
        self.last_good.rules.len()
    }

    #[must_use]
    pub fn last_eval_us(&self) -> u64 {
        self.last_eval_us
    }

    #[must_use]
    pub fn build_snapshot(
        &self,
        ui: &PreviewUiState,
        tokens: &SemanticTokens,
        canvas_size: (f32, f32),
    ) -> ChromePreviewSnapshot {
        let ov = self.overlay.as_ref();
        let requested_w = ov.and_then(|o| o.width).unwrap_or(DEFAULT_MOCK_WIDTH);
        let requested_h = ov.and_then(|o| o.height).unwrap_or(DEFAULT_MOCK_HEIGHT);
        let max_w = (canvas_size.0 - 64.0).max(240.0);
        let max_h = (canvas_size.1 - 120.0).max(160.0);
        let width = requested_w.clamp(240.0, max_w.max(240.0));
        let height = requested_h.clamp(160.0, max_h.max(160.0));

        let (origin_x, origin_y) = self.rendered_mock_rect.map_or_else(
            || {
                (
                    ((canvas_size.0 - width) * 0.5).max(0.0),
                    ((canvas_size.1 - height) * 0.5).max(0.0),
                )
            },
            |rect| (rect.x, rect.y),
        );

        let title = ov
            .and_then(|o| o.title.as_deref())
            .unwrap_or("Kylver Plugin Preview — Chrome Window");
        let app_id = ov
            .and_then(|o| o.app_id.as_deref())
            .unwrap_or("org.kylver.preview");
        let is_floating = ov.and_then(|o| o.is_floating).unwrap_or(true);
        let is_maximized = ov.and_then(|o| o.is_maximized).unwrap_or(false);

        let ssd_state = match ui.chrome_state {
            PreviewChromeState::Rest => SsdWindowState::Normal,
            PreviewChromeState::Focused
            | PreviewChromeState::Urgent
            | PreviewChromeState::HoverClose
            | PreviewChromeState::HoverMinimize
            | PreviewChromeState::HoverMaximize
            | PreviewChromeState::HoverTab => SsdWindowState::Focused,
        };
        let urgent = ui.chrome_state == PreviewChromeState::Urgent;
        let hovered_zone = effective_hovered_zone(ui);

        let tabs = build_tabs(ui.tab_count, ssd_state.is_active(), urgent, ov);
        let tab_strip_spec = (ui.chrome_mode == ChromeMode::TabStrip).then(|| TabStripSpec {
            position: TabPosition::Top,
            place_within_column: true,
            tabs: tabs
                .iter()
                .map(|t| TabEntrySpec {
                    id: t.window_id,
                    active: t.active,
                    urgent: t.urgent,
                })
                .collect(),
        });

        let ctx = WindowDecorationContext {
            window_id: PREVIEW_WINDOW_ID,
            focused: ssd_state.is_active(),
            moving: false,
            grabbed: false,
            drop_target: false,
            floating: is_floating,
            fullscreen: false,
            urgent,
            xwayland: false,
            is_light: tokens.is_light,
            chrome_mode: ui.chrome_mode,
            layout_id: if is_floating { "floating" } else { "dwindle" },
            workspace: 1,
            window_count: tabs.len().max(1),
            app_id,
            title,
            in_overview: false,
            overview_selected: false,
            overview_hovered: false,
            scale: ui.scale,
            tab_strip: tab_strip_spec.as_ref(),
        };

        let chrome: ChromeSpec = self.last_good.evaluate(&ctx);
        let metrics = SsdMetrics::from_tokens_and_chrome(tokens, &chrome);

        let pose = WindowPose {
            rect: Rect::new(0.0, 0.0, width, height),
            ..WindowPose::default()
        };
        let spec = SsdWindowSpec {
            window_id: PREVIEW_WINDOW_ID,
            title: title.to_owned(),
            app_id: app_id.to_owned(),
            chrome_mode: ui.chrome_mode,
            chrome,
            state: ssd_state,
            is_floating,
            is_maximized,
            pose,
            tabs,
            hovered_zone,
        };

        let titlebar_layout = compute_titlebar_layout(width, ssd_state, &metrics);
        let tab_hit_state = TabStripHitState::from_spec(&spec);
        let tab_slots =
            compute_tab_strip_layout_for_state(width, ssd_state, tab_hit_state, &metrics);

        ChromePreviewSnapshot {
            spec,
            metrics,
            titlebar_layout,
            tab_slots,
            mock_origin: (origin_x, origin_y),
        }
    }

    #[must_use]
    pub fn hit_test_canvas_point(
        &self,
        ui: &PreviewUiState,
        tokens: &SemanticTokens,
        canvas_size: (f32, f32),
        x: f32,
        y: f32,
    ) -> Option<SsdHitZone> {
        let snap = self.build_snapshot(ui, tokens, canvas_size);
        let (origin_x, origin_y, width, height) = self.rendered_mock_rect.map_or(
            (
                snap.mock_origin.0,
                snap.mock_origin.1,
                snap.spec.pose.rect.width,
                snap.spec.pose.rect.height,
            ),
            |r| (r.x, r.y, r.width, r.height),
        );
        let local_x = x - origin_x;
        let local_y = y - origin_y;
        if local_x < 0.0 || local_y < 0.0 || local_x > width || local_y > height {
            return None;
        }
        hit_test_window_local(&snap.spec, &snap.metrics, local_x, local_y)
    }

    #[must_use]
    pub fn telemetry_json(
        &self,
        ui: &PreviewUiState,
        tokens: &SemanticTokens,
        canvas_size: (f32, f32),
    ) -> Value {
        let snap = self.build_snapshot(ui, tokens, canvas_size);
        let hit_zones: Vec<Value> = if ui.chrome_mode == ChromeMode::TabStrip {
            snap.tab_slots
                .iter()
                .map(|slot| {
                    json!({
                        "zone": format!("TabSelect({})", slot.index),
                        "x": slot.rect.x,
                        "y": slot.rect.y,
                        "width": slot.rect.width,
                        "height": slot.rect.height,
                        "close": slot.close_button.map(|r| json!({
                            "x": r.x, "y": r.y, "width": r.width, "height": r.height
                        })),
                    })
                })
                .collect()
        } else {
            snap.titlebar_layout
                .buttons
                .iter()
                .map(|btn| {
                    json!({
                        "zone": format!("{:?}", btn.kind),
                        "x": btn.rect.x,
                        "y": btn.rect.y,
                        "width": btn.rect.width,
                        "height": btn.rect.height,
                    })
                })
                .collect()
        };

        json!({
            "chrome_mode": format!("{:?}", ui.chrome_mode),
            "chrome_state": ui.chrome_state.as_str(),
            "rule_count": self.rule_count(),
            "eval_us": self.last_eval_us,
            "reloads": self.reloads,
            "metrics": {
                "titlebar_height": snap.metrics.titlebar_height,
                "tab_strip_height": snap.metrics.tab_strip_height,
                "border_focused": snap.metrics.border_width_focused,
                "border_unfocused": snap.metrics.border_width_unfocused,
                "outer_radius": snap.metrics.outer_radius,
                "button_size": snap.metrics.button_size,
                "button_side": format!("{:?}", snap.metrics.button_side),
                "tab_style": format!("{:?}", snap.metrics.tab_style),
            },
            "hit_zones": hit_zones,
            "hovered_zone": effective_hovered_zone(ui).map(|z| format!("{z:?}")),
            "diagnostic": self.diagnostic.as_ref().map(|d| json!({
                "kind": d.kind,
                "message": d.message,
                "stale": d.stale,
            })),
        })
    }
}

fn build_tabs(
    count: usize,
    focused: bool,
    urgent: bool,
    overlay: Option<&ChromeOverlay>,
) -> Vec<SsdTabItem> {
    if let Some(ov_tabs) = overlay.and_then(|o| o.tabs.as_ref())
        && !ov_tabs.is_empty()
    {
        return ov_tabs
            .iter()
            .enumerate()
            .map(|(i, tab)| {
                let active = tab.active || (i == 0 && !ov_tabs.iter().any(|t| t.active));
                SsdTabItem {
                    window_id: WindowId((i + 1) as u64),
                    title: tab.title.clone(),
                    app_id: tab.app_id.clone(),
                    active,
                    focused: tab.focused || (focused && active),
                    urgent: tab.urgent || (urgent && i == 1.min(ov_tabs.len() - 1)),
                }
            })
            .collect();
    }

    let safe_count = count.clamp(1, SAMPLE_TABS.len());
    (0..safe_count)
        .map(|idx| {
            let (title, app_id) = SAMPLE_TABS[idx];
            let active = idx == 0;
            let tab_urgent = urgent && idx == 1.min(safe_count - 1);
            SsdTabItem {
                window_id: WindowId((idx + 1) as u64),
                title: title.to_owned(),
                app_id: app_id.to_owned(),
                active,
                focused: active && focused,
                urgent: tab_urgent,
            }
        })
        .collect()
}

pub(crate) fn effective_hovered_zone(ui: &PreviewUiState) -> Option<SsdHitZone> {
    match ui.pointer_hit_zone {
        Some(SsdHitZone::ClientArea) | None => ui.chrome_state.hovered_zone(),
        Some(zone) => Some(zone),
    }
}

pub(crate) fn classify_luau_error(message: &str) -> &'static str {
    let lower = message.to_ascii_lowercase();
    if lower.contains("budget") || lower.contains("timeout") || lower.contains("interrupted") {
        "Budget exceeded"
    } else if lower.contains("syntax") || lower.contains("parse") {
        "Syntax error"
    } else if lower.contains("manifest") {
        "Manifest error"
    } else if lower.contains("expected") || lower.contains("type") {
        "Type error"
    } else {
        "Runtime error"
    }
}
