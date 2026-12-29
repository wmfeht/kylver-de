// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use kylver_protocol::shm_ring::PanelGlassSpec;
use kylver_services::ServiceSlice;
use kylver_shell_core::{
    ComponentHost, LogicalRect, OSD_HUD_SURFACE_ID, PanelBlurRect, ShellComponent, ShellDispatcher,
    SurfaceContext, SurfaceSpec,
};
use rune::{Cx, El};
use serde_json::{Value, json};

use super::state::{OsdAction, OsdIdentify, OsdPayload, OsdState};
use super::view::render_osd_overlay;

pub const OSD_HUD_SLICES: [ServiceSlice; 6] = [
    ServiceSlice::PipeWire,
    ServiceSlice::Monitor,
    ServiceSlice::Compositor,
    ServiceSlice::Power,
    ServiceSlice::Theme,
    ServiceSlice::Config,
];

#[derive(Debug)]
pub struct OsdHudSurface {
    state: OsdState,
    clock_origin: Instant,
    virtual_clock: bool,
    virtual_now_ms: u64,
}

impl Default for OsdHudSurface {
    fn default() -> Self {
        Self::new()
    }
}

impl OsdHudSurface {
    #[must_use]
    pub fn new() -> Self {
        Self {
            state: OsdState::new(),
            clock_origin: Instant::now(),
            virtual_clock: false,
            virtual_now_ms: 0,
        }
    }

    #[must_use]
    pub fn new_virtual() -> Self {
        Self {
            state: OsdState::new(),
            clock_origin: Instant::now(),
            virtual_clock: true,
            virtual_now_ms: 0,
        }
    }

    #[must_use]
    pub const fn panel_id() -> &'static str {
        OSD_HUD_SURFACE_ID
    }

    #[must_use]
    pub const fn state(&self) -> &OsdState {
        &self.state
    }

    #[must_use]
    pub const fn is_visible(&self) -> bool {
        self.state.is_visible()
    }

    fn now_ms(&self) -> u64 {
        if self.virtual_clock {
            self.virtual_now_ms
        } else {
            self.clock_origin.elapsed().as_millis() as u64
        }
    }

    pub fn advance_virtual_ms(&mut self, elapsed_ms: u64) -> bool {
        if !self.virtual_clock || elapsed_ms < self.virtual_now_ms {
            return false;
        }
        let was_visible = self.state.is_visible();
        self.virtual_now_ms = elapsed_ms;
        let _ = self.state.reduce(OsdAction::Tick { now_ms: elapsed_ms });
        was_visible != self.state.is_visible() || self.state.is_exiting()
    }

    pub fn handle_event(&mut self, topic: &str, payload: &Value) -> bool {
        let now_ms = self.now_ms();
        match topic {
            "osd.show" => {
                let _ = self.state.reduce(OsdAction::Show {
                    payload: OsdPayload::from_json(payload),
                    default_icon: None,
                    now_ms,
                });
                true
            }
            "osd.volume" => {
                let _ = self.state.reduce(OsdAction::Show {
                    payload: OsdPayload::from_json(payload),
                    default_icon: Some("volume"),
                    now_ms,
                });
                true
            }
            "osd.brightness" => {
                let _ = self.state.reduce(OsdAction::Show {
                    payload: OsdPayload::from_json(payload),
                    default_icon: Some("brightness"),
                    now_ms,
                });
                true
            }
            "osd.identify" => {
                let Ok((identify, timeout_ms)) = OsdIdentify::from_json(payload) else {
                    return false;
                };
                let _ = self.state.reduce(OsdAction::Identify {
                    identify,
                    timeout_ms,
                    now_ms,
                });
                true
            }
            "osd.identify-clear" => {
                let _ = self.state.reduce(OsdAction::ClearIdentify { now_ms });
                true
            }
            "osd.close" | "osd.hide" => {
                let _ = self.state.reduce(OsdAction::Hide {
                    now_ms,
                    reduce_motion: self.state.reduce_motion,
                });
                true
            }
            _ => false,
        }
    }

    pub fn reset_hidden(&mut self) {
        let now_ms = self.now_ms();
        let _ = self.state.reduce(OsdAction::Hide {
            now_ms,
            reduce_motion: true,
        });
    }
}

impl ShellComponent for OsdHudSurface {
    fn spec(&self) -> SurfaceSpec {
        SurfaceSpec::osd_hud()
    }

    fn interested_slices(&self) -> &'static [ServiceSlice] {
        &OSD_HUD_SLICES
    }

    fn glass_spec(&self, ctx: &SurfaceContext) -> PanelGlassSpec {
        let look = crate::look_from_snapshot(&ctx.snapshot);
        crate::panel_glass_spec_from_look(&look)
    }

    fn font_families(&self, ctx: &SurfaceContext) -> Option<(String, String)> {
        let look = crate::look_from_snapshot(&ctx.snapshot);
        Some(crate::shell_font_families_for_look(&look, None))
    }

    fn on_context(&mut self, ctx: &SurfaceContext) {
        let reduce_motion = !ctx.snapshot.theme.tokens.motion.animations_enabled;
        let now_ms = self.now_ms();
        let _ = self.state.reduce(OsdAction::SyncSnapshot {
            snapshot: &ctx.snapshot,
            now_ms,
            reduce_motion,
        });
    }

    fn view(&self, ctx: &SurfaceContext, _cx: &mut Cx<ComponentHost>) -> El {
        let look = crate::look_from_snapshot(&ctx.snapshot);
        render_osd_overlay(&self.state, ctx.logical_size, &look)
    }

    fn has_custom_input_region(&self) -> bool {
        true
    }

    fn input_region(
        &self,
        _ctx: &SurfaceContext,
        _elements: &[rune::ElementInfo],
    ) -> Option<Vec<LogicalRect>> {
        // Passive feedback HUD must never steal focus or block pointer input.
        Some(Vec::new())
    }

    fn has_custom_blur_rect(&self) -> bool {
        true
    }

    fn blur_rect(
        &self,
        ctx: &SurfaceContext,
        elements: &[rune::ElementInfo],
    ) -> Option<PanelBlurRect> {
        if !ctx.visible || !self.state.is_showing() {
            return None;
        }
        let look = crate::look_from_snapshot(&ctx.snapshot);
        let radius = if self.state.has_progress && self.state.muted {
            look.round(14.0)
        } else {
            look.round(16.0)
        };
        crate::blur_rect_from_element(elements, |key| key == "osd-pill", radius)
    }

    fn next_deadline(&self) -> Option<Instant> {
        if self.virtual_clock {
            return None;
        }
        let ms = self.state.next_deadline_ms()?;
        Some(self.clock_origin + Duration::from_millis(ms))
    }

    fn on_timer(&mut self, now: Instant, _dispatcher: &ShellDispatcher) -> bool {
        let now_ms = if self.virtual_clock {
            self.virtual_now_ms
        } else {
            now.saturating_duration_since(self.clock_origin).as_millis() as u64
        };
        !self.state.reduce(OsdAction::Tick { now_ms }).is_empty()
    }

    fn preferred_visibility(&self) -> Option<bool> {
        Some(self.state.is_visible())
    }

    fn preferred_output_name(&self) -> Option<&str> {
        self.state
            .is_visible()
            .then_some(self.state.output.as_deref())
            .flatten()
    }

    fn on_command(
        &mut self,
        action: &str,
        args: &[String],
        _dispatcher: &ShellDispatcher,
    ) -> Result<Value, String> {
        let now_ms = self.now_ms();
        let payload = args
            .first()
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
            .unwrap_or_else(|| {
                args.first()
                    .map_or(Value::Null, |s| Value::String(s.clone()))
            });
        match action {
            "ping" => Ok(json!({ "ok": true, "pong": true })),
            "show" => {
                let _ = self.state.reduce(OsdAction::Show {
                    payload: OsdPayload::from_json(&payload),
                    default_icon: None,
                    now_ms,
                });
                Ok(json!({ "ok": true, "visible": self.state.is_visible() }))
            }
            "volume" => {
                let _ = self.state.reduce(OsdAction::Show {
                    payload: OsdPayload::from_json(&payload),
                    default_icon: Some("volume"),
                    now_ms,
                });
                Ok(json!({ "ok": true, "visible": self.state.is_visible() }))
            }
            "brightness" => {
                let _ = self.state.reduce(OsdAction::Show {
                    payload: OsdPayload::from_json(&payload),
                    default_icon: Some("brightness"),
                    now_ms,
                });
                Ok(json!({ "ok": true, "visible": self.state.is_visible() }))
            }
            "identify" => {
                let (identify, timeout_ms) = OsdIdentify::from_json(&payload)?;
                let _ = self.state.reduce(OsdAction::Identify {
                    identify,
                    timeout_ms,
                    now_ms,
                });
                Ok(json!({ "ok": true, "visible": self.state.is_visible() }))
            }
            "identify-clear" => {
                let _ = self.state.reduce(OsdAction::ClearIdentify { now_ms });
                Ok(json!({ "ok": true, "visible": self.state.is_visible() }))
            }
            "close" | "hide" => {
                let _ = self.state.reduce(OsdAction::Hide {
                    now_ms,
                    reduce_motion: self.state.reduce_motion,
                });
                Ok(json!({ "ok": true, "visible": self.state.is_visible() }))
            }
            "state" => Ok(self.state.to_ipc_state_json()),
            other => Err(format!("unknown osd action `{other}`")),
        }
    }
}
