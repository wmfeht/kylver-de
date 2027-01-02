// SPDX-License-Identifier: MIT

use std::sync::Arc;

use kylver_core::ChromeMode;
use kylver_kit::panel_ui::scale_text_style;
use kylver_kit::{IconName, KylverLook, icon_el};
use kylver_services::BarBackgroundMode;
use kylver_shell_core::{
    ComponentHost, KeyboardMode, PanelRole, ShellComponent, ShellDispatcher, SurfaceContext,
    SurfaceLayer, SurfacePlacement, SurfaceSpec, parse_bar_edge,
};
use kylver_ssd::{SsdHitZone, build_ssd_preview_el};
use rune::{Color, Cx, El, KeyEvent, TextStyle, Tx, col, el, row, spacer, text};
use serde_json::{Value, json};

use crate::chrome::{ChromePreviewSnapshot, effective_hovered_zone};
use crate::desktop::{
    desktop_stage_view, desktop_toolbar_controls, handle_desktop_command, parse_desktop_action,
};
use crate::detect::DetectedKind;
use crate::extension::ExtensionPreviewHost;
use crate::host::{PreviewApp, PreviewBackend};
use crate::state::{DiagnosticReport, PreviewAction};

const CONTROL_HEIGHT_PX: f32 = 28.0;
const CONTROL_PAD_X: f32 = 8.0;
const DIVIDER_HEIGHT_PX: f32 = 16.0;
const DIAGNOSTICS_MAX_HEIGHT_PX: f32 = 120.0;
const DIAGNOSTICS_MAX_MESSAGE_CHARS: usize = 240;
const DIAGNOSTICS_MAX_DETAIL_CHARS: usize = 480;
const DIAGNOSTICS_MAX_DETAIL_LINES: usize = 6;

pub struct PreviewShellComponent {
    pub app: PreviewApp,
    telemetry: Arc<std::sync::Mutex<Value>>,
}

impl PreviewShellComponent {
    #[must_use]
    pub fn new(app: PreviewApp) -> (Self, Arc<std::sync::Mutex<Value>>) {
        let initial = app.telemetry_json();
        let telemetry = Arc::new(std::sync::Mutex::new(initial));
        (
            Self {
                app,
                telemetry: Arc::clone(&telemetry),
            },
            telemetry,
        )
    }

    pub fn refresh_telemetry(&self) {
        let next = self.app.telemetry_json();
        *self
            .telemetry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = next;
    }

    fn apply_named_action(&mut self, args: &[String]) -> Result<Value, String> {
        let name = args
            .first()
            .map(String::as_str)
            .ok_or_else(|| "missing preview action name".to_owned())?;
        let param = args.get(1).map(String::as_str);
        let action = parse_named_action(name, param)?;
        self.app.dispatch(action);
        self.refresh_telemetry();
        Ok(json!({ "ok": true, "action": name }))
    }
}

pub fn build_component_host(app: PreviewApp) -> (ComponentHost, Arc<std::sync::Mutex<Value>>) {
    let viewport = app.viewport_size;
    let scale = app.ui.scale;
    let (snap, dispatcher) = match &app.backend {
        PreviewBackend::Extension(ext) => (Arc::new(ext.hub.snapshot()), ext.dispatcher.clone()),
        PreviewBackend::Chrome(_) | PreviewBackend::Desktop(_) => {
            let hub = kylver_services::ServiceHub::offline();
            let (tx, _rx) = std::sync::mpsc::channel();
            (Arc::new(hub.snapshot()), ShellDispatcher::from_mpsc(tx))
        }
    };
    let (component, telemetry) = PreviewShellComponent::new(app);
    let ctx = SurfaceContext::new("plugin-preview", snap, None, viewport, scale, true);
    let host = ComponentHost::new(Box::new(component), ctx, dispatcher);
    (host, telemetry)
}

pub fn preview_view(host: &ComponentHost, cx: &mut Cx<ComponentHost>) -> El {
    host.component.view(&host.ctx, cx)
}

pub fn dispatch_ui_action(host: &mut ComponentHost, name: &'static str, arg: Option<String>) {
    let args = match arg {
        Some(v) => vec![name.to_owned(), v],
        None => vec![name.to_owned()],
    };
    let _ = host.component.on_command("action", &args, &host.dispatcher);
}

impl ShellComponent for PreviewShellComponent {
    fn spec(&self) -> SurfaceSpec {
        SurfaceSpec {
            panel_id: "plugin-preview".to_owned(),
            role: PanelRole::Hud,
            layer: SurfaceLayer::Overlay,
            placement: SurfacePlacement::FullScreen,
            exclusive_zone: None,
            keyboard_mode: KeyboardMode::OnDemand,
            initially_visible: true,
            glass_blur_px: 0,
            glass_opacity_u8: 255,
        }
    }

    fn view(&self, _ctx: &SurfaceContext, cx: &mut Cx<ComponentHost>) -> El {
        let look = &self.app.look;
        let canvas = self.app.canvas_size();

        let stage = el()
            .key("preview-stage")
            .w_full()
            .grow(1.0)
            .min_h(120.0)
            .fill(look.bg_base)
            .clip_rounded(0.0)
            .child(match &self.app.backend {
                PreviewBackend::Extension(ext) => extension_stage_view(ext, look, canvas, cx),
                PreviewBackend::Chrome(chrome) => {
                    let snap = chrome.build_snapshot(&self.app.ui, &self.app.tokens, canvas);
                    chrome_stage_view(&self.app, &snap, chrome.rule_count(), chrome.last_eval_us())
                }
                PreviewBackend::Desktop(desktop) => desktop_stage_view(&self.app, desktop, look),
            });

        let mut root = col()
            .key("plugin-preview-root")
            .w_full()
            .h_full()
            .fill(look.bg_base)
            .child(stage);

        if let Some(diag) = self.app.ui.diagnostic.as_ref() {
            root = root.child(diagnostics_banner(diag, look));
        }
        root.child(developer_toolbar(&self.app, look))
    }

    fn on_key(
        &mut self,
        _ctx: &SurfaceContext,
        key: &KeyEvent,
        tx: &mut Tx,
        _dispatcher: &ShellDispatcher,
    ) -> bool {
        self.app.on_key(key, tx)
    }

    fn on_command(
        &mut self,
        action: &str,
        args: &[String],
        _dispatcher: &ShellDispatcher,
    ) -> Result<Value, String> {
        match action {
            "action" => self.apply_named_action(args),
            "poll" => {
                let t = args
                    .first()
                    .and_then(|s| s.parse::<f64>().ok())
                    .unwrap_or(0.0);
                let changed = self.app.poll_tick(t);
                if changed {
                    self.refresh_telemetry();
                }
                Ok(json!({ "changed": changed }))
            }
            "reload" => {
                self.app.reload_all();
                self.refresh_telemetry();
                Ok(json!({
                    "reloaded": true,
                    "count": self.app.ui.reload_count,
                    "overlay_path": self.app.overlay_path.as_ref().map(|p| p.to_string_lossy().into_owned()),
                }))
            }
            "layout_bounds" => {
                let (mock_rect, toolbar_h, banner_h) = parse_layout_bounds_args(args);
                self.app
                    .update_layout_bounds(mock_rect, toolbar_h, banner_h);
                Ok(json!({ "ok": true }))
            }
            "viewport" => {
                let w = args
                    .first()
                    .and_then(|s| s.parse::<f32>().ok())
                    .unwrap_or(1280.0);
                let h = args
                    .get(1)
                    .and_then(|s| s.parse::<f32>().ok())
                    .unwrap_or(800.0);
                let scale = args
                    .get(2)
                    .and_then(|s| s.parse::<f32>().ok())
                    .unwrap_or(self.app.ui.scale);
                self.app.set_viewport((w, h), scale);
                self.refresh_telemetry();
                Ok(json!({ "ok": true }))
            }
            "pointer_move" => {
                let x = args
                    .first()
                    .and_then(|s| s.parse::<f32>().ok())
                    .unwrap_or(0.0);
                let y = args
                    .get(1)
                    .and_then(|s| s.parse::<f32>().ok())
                    .unwrap_or(0.0);
                let changed = self.app.on_pointer_move(x, y);
                if changed {
                    self.refresh_telemetry();
                }
                Ok(json!({ "changed": changed }))
            }
            "pointer_leave" => {
                let changed = self.app.on_pointer_leave();
                if changed {
                    self.refresh_telemetry();
                }
                Ok(json!({ "changed": changed }))
            }
            "telemetry" => Ok(self.app.telemetry_json()),
            other => {
                let res = handle_desktop_command(&mut self.app, other, args)
                    .unwrap_or_else(|| Err(format!("unknown preview command `{other}`")));
                if res.is_ok() {
                    self.refresh_telemetry();
                }
                res
            }
        }
    }
}

fn parse_layout_bounds_args(args: &[String]) -> (Option<kylver_core::Rect>, f32, f32) {
    let parse_f = |i: usize| args.get(i).and_then(|s| s.parse::<f32>().ok());
    let mock_rect = match (parse_f(0), parse_f(1), parse_f(2), parse_f(3)) {
        (Some(x), Some(y), Some(w), Some(h)) if w > 0.0 && h > 0.0 => {
            Some(kylver_core::Rect::new(x, y, w, h))
        }
        _ => None,
    };
    (
        mock_rect,
        parse_f(4).unwrap_or(0.0),
        parse_f(5).unwrap_or(0.0),
    )
}

fn extension_stage_view(
    ext: &ExtensionPreviewHost,
    look: &KylverLook,
    canvas: (f32, f32),
    cx: &mut Cx<ComponentHost>,
) -> El {
    let ctx = ext.effective_surface_ctx(canvas);
    let floating = ctx.snapshot.config.bar.floating;
    let bar_rect = ext
        .status_bar
        .desired_geometry(&ctx, canvas, floating)
        .unwrap_or_else(|| ext.status_bar.spec().resolve_geometry(canvas, floating));
    let mut bar_ctx = ctx.clone();
    bar_ctx.logical_size = (bar_rect.width, bar_rect.height);

    let bar_el = el()
        .key("preview-bar-layer")
        .absolute(bar_rect.x, bar_rect.y)
        .size(bar_rect.width, bar_rect.height)
        .child(ext.status_bar.view(&bar_ctx, cx));

    let backdrop = el()
        .key("preview-extension-backdrop")
        .w_full()
        .h_full()
        .fill(look.bg_base)
        .child(
            col()
                .w_full()
                .h_full()
                .center()
                .gap(look.space.xs)
                .child(
                    text(format!("Previewing extension: {}", ext.ext_id()))
                        .font(label_font(look, 13.0, 600.0))
                        .color(look.text_base),
                )
                .child(
                    text("Use the toolbar below to toggle Panel/Modal, switch fixtures, or change bar edge.")
                        .font(label_font(look, 12.0, 400.0))
                        .color(look.text_base),
                ),
        );

    let mut stage = el()
        .key("preview-extension-stage")
        .w_full()
        .h_full()
        .child(backdrop)
        .child(bar_el);

    let has_popout = ext
        .popups
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .active_popout_owner()
        .is_some();
    if has_popout {
        stage = stage.child(
            el().key("preview-panel-layer")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .child(ext.luau_panel.view(&ctx, cx)),
        );
    }

    if ext.active_modal.is_open() {
        stage = stage.child(
            el().key("preview-modal-layer")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .child(ext.luau_modal.view(&ctx, cx)),
        );
    }

    stage.child(
        el().key("preview-hud-layer")
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .child(ext.luau_hud.view(&ctx, cx)),
    )
}

fn chrome_stage_view(
    app: &PreviewApp,
    snap: &ChromePreviewSnapshot,
    rule_count: usize,
    eval_us: u64,
) -> El {
    let look = &app.look;
    let width = snap.spec.pose.rect.width;
    let height = snap.spec.pose.rect.height;
    let header_h = match snap.spec.chrome_mode {
        ChromeMode::Titlebar => snap.metrics.titlebar_height,
        ChromeMode::TabStrip => snap.metrics.tab_strip_height,
        ChromeMode::None => 0.0,
    };
    let bw = snap.metrics.border_width(snap.spec.state);
    let client_y = header_h + bw;
    let client_h = (height - client_y - bw).max(40.0);
    let client_w = (width - bw * 2.0).max(40.0);

    let client_body = col()
        .key("preview-chrome-client-body")
        .absolute(bw, client_y)
        .size(client_w, client_h)
        .fill(look.bg_raised)
        .padding(look.space.lg)
        .gap(look.space.sm)
        .child(
            text(format!("{} — {}", app.plugin.name, app.plugin.id))
                .font(label_font(look, 14.0, 600.0))
                .color(look.text_strong),
        )
        .child(
            text("Client surface area rendered beneath Kylver's Server-Side Decoration chrome.")
                .font(label_font(look, 12.0, 400.0))
                .color(look.text_base)
                .wrap(),
        );

    let ssd_chrome = build_ssd_preview_el(&snap.spec, &app.tokens, true);
    let mut mockup = el()
        .key("preview-chrome-window")
        .size(width, height)
        .radius(snap.metrics.outer_radius)
        .clip_rounded(snap.metrics.outer_radius)
        .child(client_body)
        .child(ssd_chrome);

    if app.ui.show_hit_overlay {
        mockup = add_hit_zone_overlays(mockup, snap, look);
    }

    let metrics_strip = chrome_metrics_strip(app, snap, rule_count, eval_us, look);

    col()
        .key("preview-chrome-stage")
        .w_full()
        .h_full()
        .fill(look.bg_base)
        .child(
            el().key("preview-chrome-canvas")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .center()
                .child(mockup),
        )
        .child(
            row()
                .key("preview-chrome-metrics-row")
                .w_full()
                .px(look.space.md)
                .pb(look.space.md)
                .justify_center()
                .child(metrics_strip),
        )
}

fn add_hit_zone_overlays(mut mockup: El, snap: &ChromePreviewSnapshot, look: &KylverLook) -> El {
    let overlay_box = |key: String, x: f32, y: f32, w: f32, h: f32, color: Color| {
        el().key(key)
            .absolute(x, y)
            .size(w.max(1.0), h.max(1.0))
            .fill(look.kit.alpha(color, 0.14))
            .border(1.0, color)
    };

    match snap.spec.chrome_mode {
        ChromeMode::Titlebar => {
            let tr = snap.titlebar_layout.title_rect;
            if tr.width > 0.0 && tr.height > 0.0 {
                mockup = mockup.child(overlay_box(
                    "hit-zone-titlebar-drag".to_owned(),
                    tr.x,
                    tr.y,
                    tr.width,
                    tr.height,
                    look.accent,
                ));
            }
            for slot in &snap.titlebar_layout.buttons {
                let color = if slot.kind == kylver_core::TitlebarButton::Close {
                    look.border_danger
                } else {
                    look.text_success
                };
                mockup = mockup.child(overlay_box(
                    format!("hit-zone-btn-{:?}", slot.kind),
                    slot.rect.x,
                    slot.rect.y,
                    slot.rect.width,
                    slot.rect.height,
                    color,
                ));
            }
        }
        ChromeMode::TabStrip => {
            for slot in &snap.tab_slots {
                mockup = mockup.child(overlay_box(
                    format!("hit-zone-tab-{}", slot.index),
                    slot.rect.x,
                    slot.rect.y,
                    slot.rect.width,
                    slot.rect.height,
                    look.accent,
                ));
                if let Some(close) = slot.close_button {
                    mockup = mockup.child(overlay_box(
                        format!("hit-zone-tab-close-{}", slot.index),
                        close.x,
                        close.y,
                        close.width,
                        close.height,
                        look.border_danger,
                    ));
                }
            }
        }
        ChromeMode::None => {}
    }

    mockup
}

fn chrome_metrics_strip(
    app: &PreviewApp,
    snap: &ChromePreviewSnapshot,
    rule_count: usize,
    eval_us: u64,
    look: &KylverLook,
) -> El {
    let hover = effective_hovered_zone(&app.ui).map_or_else(|| "none".to_owned(), format_hit_zone);

    let items = [
        ("State", app.ui.chrome_state.label().to_owned()),
        ("Titlebar", format!("{:.0}px", snap.metrics.titlebar_height)),
        (
            "Tab Strip",
            format!("{:.0}px", snap.metrics.tab_strip_height),
        ),
        (
            "Border",
            format!(
                "{:.0}/{:.0}px",
                snap.metrics.border_width_unfocused, snap.metrics.border_width_focused
            ),
        ),
        ("Radius", format!("{:.1}px", snap.metrics.outer_radius)),
        ("Side", format!("{:?}", snap.metrics.button_side)),
        ("Tabs", format!("{:?}", snap.metrics.tab_style)),
        ("Rules", format!("{rule_count}")),
        ("Eval", format!("{eval_us}us")),
        ("Hit", hover),
    ];

    let mut strip = row()
        .key("preview-chrome-metrics")
        .px(look.space.md)
        .py(look.space.sm)
        .gap(look.space.md)
        .flex_wrap()
        .items_center()
        .radius(look.kit.radius.md)
        .fill(look.bg_raised)
        .border(1.0, look.border_subtle);

    for (label, value) in items {
        strip = strip.child(
            row()
                .gap(look.space.xs)
                .items_center()
                .child(
                    text(label)
                        .font(label_font(look, 11.0, 600.0))
                        .color(look.text_base),
                )
                .child(
                    text(value)
                        .font(mono_font(look, 11.0))
                        .color(look.text_strong),
                ),
        );
    }
    strip
}

fn truncate_diagnostic_text(raw: &str, max_lines: usize, max_chars: usize) -> String {
    let mut lines: Vec<&str> = raw.lines().take(max_lines).collect();
    let line_truncated = raw.lines().count() > max_lines;
    let joined = lines.join("\n");
    lines.clear();
    let char_truncated = joined.chars().count() > max_chars;
    let mut out = if char_truncated {
        joined.chars().take(max_chars).collect::<String>()
    } else {
        joined
    };
    if line_truncated || char_truncated {
        out.push('…');
    }
    out
}

fn diagnostics_banner(diag: &DiagnosticReport, look: &KylverLook) -> El {
    let summary = truncate_diagnostic_text(&diag.message, 2, DIAGNOSTICS_MAX_MESSAGE_CHARS);
    let mut details = col().grow(1.0).min_w(0.0).gap(look.space.xxs).child(
        row()
            .gap(look.space.xs)
            .items_center()
            .child(icon_el(IconName::Warning, 14.0, look.text_danger))
            .child(
                text(diag.kind)
                    .font(label_font(look, 12.0, 700.0))
                    .color(look.text_strong),
            )
            .child(
                text(summary)
                    .font(mono_font(look, 12.0))
                    .color(look.text_strong)
                    .wrap(),
            ),
    );
    if let Some(ref extra) = diag.detail {
        let bounded = truncate_diagnostic_text(
            extra,
            DIAGNOSTICS_MAX_DETAIL_LINES,
            DIAGNOSTICS_MAX_DETAIL_CHARS,
        );
        details = details.child(
            text(bounded)
                .font(mono_font(look, 11.0))
                .color(look.text_base)
                .wrap(),
        );
    }

    row()
        .key("preview-diagnostics-banner")
        .w_full()
        .max_h(DIAGNOSTICS_MAX_HEIGHT_PX)
        .clip_rounded(0.0)
        .px(look.space.md)
        .py(look.space.sm)
        .gap(look.space.sm)
        .items_center()
        .fill(look.kit.alpha(look.border_danger, 0.14))
        .border_sides([1.0, 0.0, 0.0, 0.0], look.border_danger)
        .child(details)
        .child(toolbar_btn(
            "preview-diag-reload",
            "Reload",
            Some(IconName::Refresh),
            false,
            look,
            |host| dispatch_ui_action(host, "reload", None),
        ))
}

fn developer_toolbar(app: &PreviewApp, look: &KylverLook) -> El {
    let ui = &app.ui;
    let mut bar = row()
        .key("preview-toolbar")
        .w_full()
        .px(look.space.md)
        .py(look.space.sm)
        .gap(look.space.xs)
        .flex_wrap()
        .items_center()
        .fill(look.bg_raised)
        .border_sides([1.0, 0.0, 0.0, 0.0], look.border_subtle);

    bar = bar
        .child(kind_badge(app.plugin.kind, &app.plugin.id, look))
        .child(toolbar_divider(look))
        .child(toolbar_btn(
            "toolbar-fixture",
            &format!("Fixture: {}", ui.fixture.as_str()),
            None,
            false,
            look,
            |host| dispatch_ui_action(host, "cycle_fixture", None),
        ))
        .child(toolbar_btn(
            "toolbar-preset",
            ui.active_preset(),
            None,
            false,
            look,
            |host| dispatch_ui_action(host, "cycle_preset", None),
        ))
        .child(toolbar_btn(
            "toolbar-polarity",
            if app.tokens.is_light { "Light" } else { "Dark" },
            Some(if app.tokens.is_light {
                IconName::Sun
            } else {
                IconName::Moon
            }),
            app.tokens.is_light,
            look,
            |host| dispatch_ui_action(host, "toggle_light_dark", None),
        ))
        .child(toolbar_btn(
            "toolbar-tone",
            &format!("Tone: {}", ui.tone.as_str()),
            None,
            ui.tone != kylver_tokens::ThemeTone::Default,
            look,
            |host| dispatch_ui_action(host, "cycle_tone", None),
        ))
        .child(toolbar_btn(
            "toolbar-scale",
            &format!("{:.2}x", ui.scale),
            None,
            (ui.scale - 1.0).abs() > 0.01,
            look,
            |host| dispatch_ui_action(host, "cycle_scale", None),
        ))
        .child(toolbar_divider(look));

    bar = kind_toolbar_controls(bar, app, look);

    bar.child(spacer()).child(toolbar_btn(
        "toolbar-reload",
        "Reload",
        Some(IconName::Refresh),
        false,
        look,
        |host| dispatch_ui_action(host, "reload", None),
    ))
}

fn kind_toolbar_controls(bar: El, app: &PreviewApp, look: &KylverLook) -> El {
    match app.plugin.kind {
        DetectedKind::ShellExtension => extension_toolbar_controls(bar, app, look),
        DetectedKind::ChromeDecoration => chrome_toolbar_controls(bar, app, look),
        DetectedKind::DesktopWidget => desktop_toolbar_controls(bar, app, look),
    }
}

fn extension_toolbar_controls(mut bar: El, app: &PreviewApp, look: &KylverLook) -> El {
    let ui = &app.ui;
    bar = bar
        .child(toolbar_btn(
            "toolbar-edge",
            &format!("Edge: {:?}", ui.edge),
            None,
            false,
            look,
            |host| dispatch_ui_action(host, "cycle_edge", None),
        ))
        .child(toolbar_btn(
            "toolbar-floating",
            "Floating",
            None,
            ui.floating,
            look,
            |host| dispatch_ui_action(host, "toggle_floating", None),
        ))
        .child(toolbar_btn(
            "toolbar-bar-bg",
            &format!("Bg: {:?}", ui.bar_background),
            None,
            false,
            look,
            |host| dispatch_ui_action(host, "cycle_bar_bg", None),
        ))
        .child(toolbar_btn(
            "toolbar-bar-scale",
            &format!("Bar {:.2}x", ui.bar_scale),
            None,
            (ui.bar_scale - 1.0).abs() > 0.01,
            look,
            |host| dispatch_ui_action(host, "cycle_bar_scale", None),
        ))
        .child(toolbar_btn(
            "toolbar-panel",
            "Panel",
            None,
            ui.panel_open,
            look,
            |host| dispatch_ui_action(host, "toggle_panel", None),
        ))
        .child(toolbar_btn(
            "toolbar-modal",
            "Modal",
            None,
            ui.modal_open,
            look,
            |host| dispatch_ui_action(host, "toggle_modal", None),
        ));

    if !ui.synthetic_events.is_empty() {
        bar = bar.child(toolbar_divider(look));
        for (idx, ev) in ui.synthetic_events.iter().enumerate() {
            let label = ev.name.clone();
            bar = bar.child(toolbar_btn(
                format!("toolbar-event-{idx}"),
                &label,
                Some(IconName::Code),
                false,
                look,
                move |host| dispatch_ui_action(host, "trigger_event", Some(idx.to_string())),
            ));
        }
    }
    bar
}

fn chrome_toolbar_controls(bar: El, app: &PreviewApp, look: &KylverLook) -> El {
    let ui = &app.ui;
    let mode_label = match ui.chrome_mode {
        ChromeMode::Titlebar => "Titlebar",
        ChromeMode::TabStrip => "Tab Strip",
        ChromeMode::None => "Border Only",
    };
    bar.child(toolbar_btn(
        "toolbar-chrome-mode",
        mode_label,
        Some(IconName::AppWindow),
        false,
        look,
        |host| dispatch_ui_action(host, "cycle_chrome_mode", None),
    ))
    .child(toolbar_btn(
        "toolbar-chrome-state",
        ui.chrome_state.label(),
        None,
        ui.chrome_state != crate::state::PreviewChromeState::Focused,
        look,
        |host| dispatch_ui_action(host, "cycle_chrome_state", None),
    ))
    .child(toolbar_btn(
        "toolbar-tabs",
        &format!("{} tabs", ui.tab_count),
        None,
        false,
        look,
        |host| dispatch_ui_action(host, "cycle_tabs", None),
    ))
    .child(toolbar_btn(
        "toolbar-hit-overlay",
        "Hit Zones",
        Some(if ui.show_hit_overlay {
            IconName::Eye
        } else {
            IconName::EyeOff
        }),
        ui.show_hit_overlay,
        look,
        |host| dispatch_ui_action(host, "toggle_hit_overlay", None),
    ))
}

fn kind_badge(kind: DetectedKind, plugin_id: &str, look: &KylverLook) -> El {
    let (icon, tag) = match kind {
        DetectedKind::ShellExtension => (IconName::FileCode, "EXT"),
        DetectedKind::ChromeDecoration => (IconName::AppWindow, "CHROME"),
        DetectedKind::DesktopWidget => (IconName::AppWindow, "DESKTOP"),
    };
    row()
        .key("toolbar-plugin-badge")
        .h(CONTROL_HEIGHT_PX)
        .px(look.space.sm)
        .gap(look.space.xs)
        .items_center()
        .radius(look.kit.radius.sm)
        .fill(look.bg_elevated)
        .border(1.0, look.border_subtle)
        .child(icon_el(icon, 13.0, look.text_accent))
        .child(
            text(tag)
                .font(label_font(look, 10.0, 700.0))
                .color(look.text_strong),
        )
        .child(
            text(plugin_id)
                .font(mono_font(look, 11.0))
                .color(look.text_base),
        )
}

fn toolbar_divider(look: &KylverLook) -> El {
    el().w(1.0)
        .h(DIVIDER_HEIGHT_PX)
        .mx(look.space.xxs)
        .fill(look.border_subtle)
}

pub(crate) fn toolbar_btn(
    key: impl Into<String>,
    label: &str,
    icon: Option<IconName>,
    active: bool,
    look: &KylverLook,
    on_press: impl Fn(&mut ComponentHost) + 'static,
) -> El {
    let bg = if active {
        look.kit.alpha(look.accent, 0.16)
    } else {
        look.bg_elevated
    };
    let border = if active {
        look.border_accent
    } else {
        look.border_base
    };
    let fg = if active {
        look.text_strong
    } else {
        look.text_base
    };
    let weight = if active { 600.0 } else { 500.0 };

    let mut btn = row()
        .key(key.into())
        .role("button")
        .label(label)
        .focusable(true)
        .h(CONTROL_HEIGHT_PX)
        .px(CONTROL_PAD_X)
        .gap(look.space.xs)
        .items_center()
        .radius(look.kit.radius.md)
        .fill(bg)
        .hover_fill(look.kit.c.hover)
        .border(1.0, border)
        .focus_ring(2.0, 1.0, look.border_accent)
        .on_press(on_press);
    if let Some(name) = icon {
        btn = btn.child(icon_el(name, 13.0, fg));
    }
    btn.child(text(label).font(label_font(look, 12.0, weight)).color(fg))
}

fn label_font(look: &KylverLook, size: f32, weight: f32) -> TextStyle {
    scale_text_style(
        TextStyle {
            size,
            weight,
            ..look.kit.ty.ui
        }
        .lh((size + 5.0).round()),
        look.font_scale(),
    )
}

fn mono_font(look: &KylverLook, size: f32) -> TextStyle {
    scale_text_style(
        TextStyle {
            size,
            weight: 400.0,
            ..look.kit.ty.mono
        }
        .lh((size + 5.0).round()),
        look.font_scale(),
    )
}

fn format_hit_zone(zone: SsdHitZone) -> String {
    match zone {
        SsdHitZone::BorderResize(edge) => format!("Resize({edge:?})"),
        SsdHitZone::TitlebarDrag => "TitlebarDrag".to_owned(),
        SsdHitZone::ButtonClose => "Close".to_owned(),
        SsdHitZone::ButtonMinimize => "Minimize".to_owned(),
        SsdHitZone::ButtonFloat => "Pin".to_owned(),
        SsdHitZone::ButtonMaximize => "Maximize".to_owned(),
        SsdHitZone::TabSelect(idx) => format!("Tab({idx})"),
        SsdHitZone::TabClose(idx) => format!("TabClose({idx})"),
        SsdHitZone::ClientArea => "ClientArea".to_owned(),
    }
}

fn parse_named_action(name: &str, param: Option<&str>) -> Result<PreviewAction, String> {
    match name {
        "cycle_fixture" => Ok(PreviewAction::CycleFixture),
        "cycle_preset" => Ok(PreviewAction::CyclePreset(1)),
        "toggle_light_dark" => Ok(PreviewAction::ToggleLightDark),
        "cycle_tone" => Ok(PreviewAction::CycleTone),
        "cycle_scale" => Ok(PreviewAction::CycleScale),
        "cycle_edge" => Ok(PreviewAction::CycleEdge),
        "set_edge" => {
            let raw = param.ok_or_else(|| "set_edge requires an edge argument".to_owned())?;
            let edge = parse_bar_edge(raw).ok_or_else(|| format!("unknown edge `{raw}`"))?;
            Ok(PreviewAction::SetEdge(edge))
        }
        "toggle_floating" => Ok(PreviewAction::ToggleFloating),
        "cycle_bar_bg" => Ok(PreviewAction::CycleBarBackground),
        "set_bar_bg" => {
            let raw = param.ok_or_else(|| "set_bar_bg requires a mode".to_owned())?;
            let mode = match raw {
                "opaque" => BarBackgroundMode::Opaque,
                "glassy" => BarBackgroundMode::Glassy,
                "transparent" => BarBackgroundMode::Transparent,
                _ => return Err(format!("unknown bar bg `{raw}`")),
            };
            Ok(PreviewAction::SetBarBackground(mode))
        }
        "cycle_bar_scale" => Ok(PreviewAction::CycleBarScale),
        "toggle_panel" => Ok(PreviewAction::TogglePanel),
        "toggle_modal" => Ok(PreviewAction::ToggleModal),
        "trigger_event" => {
            let idx = param
                .ok_or_else(|| "trigger_event requires an index".to_owned())?
                .parse::<usize>()
                .map_err(|_| "invalid event index".to_owned())?;
            Ok(PreviewAction::TriggerSyntheticEvent(idx))
        }
        "cycle_chrome_mode" => Ok(PreviewAction::CycleChromeMode),
        "cycle_chrome_state" => Ok(PreviewAction::CycleChromeState),
        "cycle_tabs" => Ok(PreviewAction::CycleTabCount),
        "toggle_hit_overlay" => Ok(PreviewAction::ToggleHitOverlay),
        "reload" => Ok(PreviewAction::ReloadRequested),
        _ => parse_desktop_action(name, param)
            .unwrap_or_else(|| Err(format!("unknown preview action `{name}`"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_text_is_bounded_by_lines_and_chars() {
        let long_msg = "x".repeat(400);
        let truncated_msg = truncate_diagnostic_text(&long_msg, 2, DIAGNOSTICS_MAX_MESSAGE_CHARS);
        assert!(truncated_msg.ends_with('…'));
        assert!(truncated_msg.chars().count() <= DIAGNOSTICS_MAX_MESSAGE_CHARS + 1);

        let many_lines = (0..20)
            .map(|i| format!("line {i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let truncated_detail = truncate_diagnostic_text(
            &many_lines,
            DIAGNOSTICS_MAX_DETAIL_LINES,
            DIAGNOSTICS_MAX_DETAIL_CHARS,
        );
        assert!(truncated_detail.ends_with('…'));
        assert_eq!(
            truncated_detail.lines().count(),
            DIAGNOSTICS_MAX_DETAIL_LINES
        );
    }

    #[test]
    fn diagnostics_text_does_not_truncate_trailing_newlines() {
        assert_eq!(
            truncate_diagnostic_text("single line\n", 2, DIAGNOSTICS_MAX_MESSAGE_CHARS),
            "single line"
        );
        assert_eq!(
            truncate_diagnostic_text("first\r\nsecond\r\n", 2, DIAGNOSTICS_MAX_MESSAGE_CHARS),
            "first\nsecond"
        );
    }
}
