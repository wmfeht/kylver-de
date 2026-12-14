//! Built-in launcher, focused window, clock and capture controls.

use kylver_kit::icons::{IconName, icon_el};
use kylver_services::KylverCompositorSnapshot;
use kylver_shell_core::{DEFAULT_LAUNCHER_PANEL_ID, ShellAction};
use rune::{Cursor, El, Family, TextStyle, col, el, row, text};

use super::{StatusBarActionSink, render::BarRenderCtx};
use crate::bar::chrome::{BarGlyph, BarIconButtonSpec, BarSlotKind, active_indicator_sides};

/// Returns the display title of the focused window (falling back to `app_id`), if any.
#[must_use]
pub fn focused_window_title(compositor: &KylverCompositorSnapshot) -> Option<&str> {
    let win = compositor.focused_window()?;
    let title = win.title.trim();
    if !title.is_empty() {
        return Some(title);
    }
    let app_id = win.app_id.trim();
    if !app_id.is_empty() {
        Some(app_id)
    } else {
        None
    }
}

enum CaptureButton {
    Screenshot,
    Video,
}

impl BarRenderCtx<'_> {
    pub(super) fn brand_launcher_button<S: StatusBarActionSink>(&self) -> El {
        let (ctx, look, edge, metrics) =
            (self.ctx, self.look, self.params.edge, self.params.metrics);
        let launcher_open =
            ctx.is_popout_owner(DEFAULT_LAUNCHER_PANEL_ID) || ctx.is_popout_owner("launcher");

        let btn = crate::bar::chrome::bar_icon_button_el(
            BarIconButtonSpec {
                key: "bar-launcher-btn",
                a11y_label: "Toggle Kylver Start Menu",
                glyph: BarGlyph::Lucide(IconName::KylverLogo),
                slot: BarSlotKind::Icon,
                bar_edge: edge,
                active: launcher_open,
                icon_color: Some(look.text_accent),
                accent_color: Some(look.accent),
                metrics,
            },
            look,
        )
        .on_press(|sink: &mut S| {
            sink.emit_action(ShellAction::ToggleLauncher(None));
        });

        self.anchor::<S>(
            btn,
            "bar-launcher-btn",
            Some("Start Menu (Mod+Space)".to_owned()),
        )
    }

    pub(super) fn active_window_chip<S: StatusBarActionSink>(&self, compact: bool) -> Option<El> {
        let (ctx, look, metrics) = (self.ctx, self.look, self.params.metrics);
        let title = focused_window_title(&ctx.snapshot.compositor)?;
        let font_title = TextStyle::new(11.0 * metrics.font_scale, 400.0);
        let max_width = if compact {
            140.0 * metrics.font_scale
        } else {
            240.0 * metrics.font_scale
        };

        let chip = row()
            .key("bar-active-window")
            .h(metrics.size_horizontal)
            .max_w(max_width)
            .shrink()
            .min_w(0.0)
            .px(6.0 * metrics.font_scale)
            .items_center()
            .child(
                text(title)
                    .font(font_title)
                    .color(look.text_muted)
                    .shrink()
                    .min_w(0.0)
                    .truncate(),
            );

        Some(self.anchor::<S>(chip, "bar-active-window", None))
    }

    pub(super) fn clock_chip<S: StatusBarActionSink>(&self) -> El {
        let (ctx, look, edge, metrics) =
            (self.ctx, self.look, self.params.edge, self.params.metrics);
        let kit = &look.kit;
        let clock = &ctx.snapshot.clock;
        let active = ctx.is_popout_owner("clock");
        let font_date = TextStyle::new(11.0 * metrics.font_scale, 400.0);
        // Use monospace digits so per-second clock updates never jitter horizontally and trigger
        // Rune layout spring animations across the 5-zone bar.
        let font_time = TextStyle::new(11.5 * metrics.font_scale, 600.0).family(Family::Mono);

        let mut chip = if edge.is_horizontal() {
            row()
                .key("bar-clock")
                .role("status")
                .label(format!("{} {}", clock.date_short, clock.time_seconds))
                .h(metrics.size_horizontal)
                .px(8.0 * metrics.font_scale)
                .gap(6.0 * metrics.font_scale)
                .items_center()
                .radius(metrics.corner_radius)
                .hover_fill(kit.alpha(look.text_strong, 0.08))
                .press_fill(kit.alpha(look.text_strong, 0.18))
                .instant_changes()
                .child(
                    text(&clock.date_short)
                        .font(font_date)
                        .color(look.text_muted),
                )
                .child(
                    text(&clock.time_seconds)
                        .font(font_time)
                        .color(look.text_strong),
                )
        } else {
            let mut parts = clock.time_short.split(':');
            let hh = parts.next().unwrap_or(&clock.time_short);
            let mm = parts.next().unwrap_or("");
            col()
                .key("bar-clock")
                .role("status")
                .label(format!("{} {}", clock.date_short, clock.time_short))
                .w(metrics.size_vertical)
                .py(4.0 * metrics.font_scale)
                .gap(1.0)
                .items_center()
                .radius(metrics.corner_radius)
                .hover_fill(kit.alpha(look.text_strong, 0.08))
                .child(text(hh).font(font_time).color(look.text_strong))
                .child(text(mm).font(font_date).color(look.text_muted))
        };

        if active {
            chip = chip.border_sides(
                active_indicator_sides(edge, metrics.active_indicator_thickness),
                look.accent,
            );
        }

        self.anchor::<S>(chip, "bar-clock", None)
    }

    pub(super) fn floating_indicator_badge<S: StatusBarActionSink>(&self) -> Option<El> {
        let (ctx, look, edge, metrics) =
            (self.ctx, self.look, self.params.edge, self.params.metrics);
        let focused = ctx.snapshot.compositor.focused_window()?;
        if !focused.floating {
            return None;
        }
        let win_id = focused.id;
        let kit = &look.kit;
        let font_badge = TextStyle::new(10.5 * metrics.font_scale, 600.0);

        let badge = if edge.is_horizontal() {
            row()
                .key("bar-floating-indicator")
                .role("button")
                .label("Focused window is floating — click to tile")
                .h((metrics.size_horizontal - 6.0).max(18.0))
                .px(6.0 * metrics.font_scale)
                .gap(4.0 * metrics.font_scale)
                .items_center()
                .radius(metrics.corner_radius)
                .fill(kit.alpha(look.text_warning, 0.18))
                .hover_fill(kit.alpha(look.text_warning, 0.28))
                .press_fill(kit.alpha(look.text_warning, 0.36))
                .cursor(Cursor::Pointer)
                .child(icon_el(
                    IconName::LayoutFloating,
                    12.0 * metrics.font_scale,
                    look.text_warning,
                ))
                .child(text("FLT").font(font_badge).color(look.text_warning))
        } else {
            el().key("bar-floating-indicator")
                .role("button")
                .label("Focused window is floating — click to tile")
                .w(metrics.size_vertical)
                .h(metrics.status_slot)
                .center()
                .radius(metrics.corner_radius)
                .fill(kit.alpha(look.text_warning, 0.18))
                .cursor(Cursor::Pointer)
                .child(icon_el(
                    IconName::LayoutFloating,
                    12.5 * metrics.font_scale,
                    look.text_warning,
                ))
        }
        .on_press(move |sink: &mut S| {
            sink.emit_action(ShellAction::ToggleFloat(win_id));
        });

        Some(self.anchor::<S>(
            badge,
            "bar-floating-indicator",
            Some("Focused window is floating — Click to tile".to_owned()),
        ))
    }

    pub(super) fn fallback_capture_controls<S: StatusBarActionSink>(&self) -> El {
        let shot_btn = self.capture_button::<S>(CaptureButton::Screenshot);
        let rec_el = if self.ctx.snapshot.capture.status.recording {
            self.recording_badge::<S>()
        } else {
            self.capture_button::<S>(CaptureButton::Video)
        };
        if self.params.edge.is_horizontal() {
            row()
        } else {
            col()
        }
        .key("bar-capture-controls")
        .gap(2.0)
        .items_center()
        .instant_changes()
        .child(shot_btn)
        .child(rec_el)
    }

    fn capture_button<S: StatusBarActionSink>(&self, button: CaptureButton) -> El {
        let (look, metrics) = (self.look, self.params.metrics);
        let kit = &look.kit;
        let (key, label, mode, icon) = match button {
            CaptureButton::Screenshot => (
                "bar-capture-screenshot",
                "Open screenshot capture overlay",
                "screenshot",
                IconName::Camera,
            ),
            CaptureButton::Video => (
                "bar-capture-record",
                "Open video recording capture overlay",
                "video",
                IconName::Video,
            ),
        };
        let btn_h = (metrics.size_horizontal - 4.0).max(20.0);
        let icon_sz = 13.0 * metrics.font_scale;

        el().key(key)
            .role("button")
            .label(label)
            .size(btn_h, btn_h)
            .items_center()
            .justify_center()
            .radius(metrics.corner_radius)
            .hover_fill(kit.alpha(look.text_strong, 0.10))
            .press_fill(kit.alpha(look.text_strong, 0.20))
            .cursor(Cursor::Pointer)
            .instant_changes()
            .on_press(move |sink: &mut S| {
                sink.emit_action(ShellAction::OpenCaptureOverlay(Some(mode.to_owned())))
            })
            .child(icon_el(icon, icon_sz, look.text_base))
    }

    fn recording_badge<S: StatusBarActionSink>(&self) -> El {
        let (ctx, look, metrics) = (self.ctx, self.look, self.params.metrics);
        let kit = &look.kit;
        let status = &ctx.snapshot.capture.status;
        let btn_h = (metrics.size_horizontal - 4.0).max(20.0);
        let secs = status.elapsed_ms / 1000;
        let label = format!("REC {:02}:{:02}", secs / 60, secs % 60);
        row()
            .key("bar-capture-recording")
            .role("button")
            .label("Stop screen recording")
            .h(btn_h)
            .px(7.0 * metrics.font_scale)
            .gap(4.0 * metrics.font_scale)
            .items_center()
            .radius(999.0)
            .fill(kit.alpha(look.border_danger, 0.20))
            .border(1.0, look.border_danger)
            .hover_fill(kit.alpha(look.border_danger, 0.30))
            .cursor(Cursor::Pointer)
            .instant_changes()
            .on_press(|sink: &mut S| {
                if let Ok(args_json) =
                    serde_json::to_string(&kylver_protocol::ipc::CaptureAction::RecordStop)
                {
                    sink.emit_action(ShellAction::CaptureRequest {
                        action: "record-stop".to_owned(),
                        args_json,
                    });
                }
            })
            .child(icon_el(
                IconName::Square,
                10.0 * metrics.font_scale,
                look.border_danger,
            ))
            .child(
                text(label)
                    .font(TextStyle::new(11.0 * metrics.font_scale, 600.0).family(Family::Mono))
                    .color(look.border_danger),
            )
    }
}
