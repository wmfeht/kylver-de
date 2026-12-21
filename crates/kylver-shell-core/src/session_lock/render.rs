// SPDX-License-Identifier: MIT

//! Prepare a lock frame and publish it through the configured output backend.

use chrono::Local;
use kylver_protocol::shm_ring::PanelGlassSpec;

use super::raster::{AuthCard, render_shm_fallback_xrgb8888};
use super::recovery::RuneRecoveryTrigger;
use super::*;

struct LockFrame {
    size: (u32, u32),
    now_inst: Instant,
    shake_x: f32,
    shake_active: bool,
    pending_confirm: Option<LockPowerAction>,
    is_primary: bool,
    dot_count: usize,
    caps_lock: bool,
    verifying: bool,
    error_message: Option<String>,
    failed_attempts: u32,
    time_text: String,
    date_text: String,
    wallpaper: Option<Arc<RgbaImageBuffer>>,
    scale_120: u32,
    xkb_layout: String,
    media: Option<LockMediaInfo>,
}

impl LockFrame {
    fn update_rune(
        self,
        runtime: &mut CpuPanelRuntime<LockSurfaceState>,
        wallpaper_disabled: bool,
    ) {
        let (width, height) = self.size;
        let rune_wallpaper = if wallpaper_disabled {
            None
        } else {
            self.wallpaper
        };
        runtime.set_viewport((width as f32, height as f32), self.scale_120 as f32 / 120.0);
        runtime.update_state(|st, _tx| {
            st.width = width;
            st.height = height;
            st.is_primary = self.is_primary;
            st.time_text = self.time_text;
            st.date_text = self.date_text;
            st.password_dot_count = self.dot_count;
            st.caps_lock = self.caps_lock;
            st.verifying = self.verifying;
            st.error_message = self.error_message;
            st.failed_attempts = self.failed_attempts;
            st.shake_offset_x = if self.is_primary { self.shake_x } else { 0.0 };
            st.xkb_layout = self.xkb_layout;
            st.media = self.media;
            st.pending_power_confirm = self.pending_confirm;
            st.set_wallpaper(rune_wallpaper);
            true
        });
    }

    fn rasterize(&self, tokens: &SemanticTokens) -> Vec<u8> {
        let card = self.is_primary.then(|| AuthCard {
            dot_count: self.dot_count.min(MAX_DISPLAYED_PASSWORD_DOTS),
            verifying: self.verifying,
            has_error: self.error_message.is_some(),
            shake_x: self.shake_x,
        });
        render_shm_fallback_xrgb8888(self.size, self.wallpaper.as_deref(), tokens, card)
    }
}

impl WaylandLockState {
    fn prepare_frame(&mut self, output_id: u32, (width, height): (u32, u32)) -> LockFrame {
        let now_inst = Instant::now();
        let shake_x = self.shake.offset_at(now_inst);
        let shake_active = self.shake.is_active(now_inst);
        let pending_confirm = self.power_confirm.armed_action(now_inst);

        let (is_primary, dot_count, caps_lock, verifying, error_message, failed_attempts) = {
            let sm = self.machine();
            (
                sm.primary_output_id() == Some(output_id),
                sm.password_char_count(),
                sm.caps_lock(),
                sm.is_authenticating(),
                sm.error_message().map(str::to_owned),
                sm.failed_attempts(),
            )
        };

        let now = Local::now();
        let time_text = now.format("%H:%M").to_string();
        let date_text = now.format("%A, %B %-d").to_string();
        let output_name = self.outputs.get(&output_id).map(|o| o.name.as_str());
        let blur = self.config.lock_config.blur_wallpaper;
        let wallpaper = if let Some(name) =
            output_name.filter(|name| self.output_wallpapers.has_output(name))
        {
            self.output_wallpapers
                .prepare_for_output(name, width, height, blur)
        } else {
            self.backdrop.get_or_prepare_with_spec(
                width,
                height,
                blur,
                self.config.wallpaper_fit,
                None,
                None,
            )
        };
        let int_scale = self.outputs.get(&output_id).map_or(1, |o| o.scale);
        let frac_scale = self
            .surfaces
            .get(&output_id)
            .and_then(|s| s.fractional_scale_120);
        let scale_120 = effective_scale_120(frac_scale, int_scale);
        let xkb_layout = self.xkb_layout_name.clone();
        let media = self.current_media();
        LockFrame {
            size: (width, height),
            now_inst,
            shake_x,
            shake_active,
            pending_confirm,
            is_primary,
            dot_count,
            caps_lock,
            verifying,
            error_message,
            failed_attempts,
            time_text,
            date_text,
            wallpaper,
            scale_120,
            xkb_layout,
            media,
        }
    }

    pub(super) fn render_and_commit_surface(&mut self, output_id: u32, qh: &QueueHandle<Self>) {
        let Some((width, height)) = self
            .surfaces
            .get(&output_id)
            .and_then(|s| s.configured_size)
        else {
            return;
        };

        let frame = self.prepare_frame(output_id, (width, height));
        let Some(slot) = self.surfaces.get_mut(&output_id) else {
            return;
        };
        let actions = match slot.backend {
            LockSurfaceBackend::Rune { .. } => {
                match slot.commit_rune(frame, &mut self.last_frame_at) {
                    Ok(Some(actions)) => {
                        self.ensure_frame_ack_timer(qh);
                        actions
                    }
                    Ok(None) => return,
                    Err(err) => {
                        tracing::error!(
                            output_id,
                            error = %err,
                            "failed to step Rune lock frame; initiating recovery"
                        );
                        self.recover_stalled_rune_surface(
                            output_id,
                            qh,
                            RuneRecoveryTrigger::StepError,
                        );
                        return;
                    }
                }
            }
            LockSurfaceBackend::Shm { .. } => {
                if !self.commit_shm(output_id, &frame, qh) {
                    return;
                }
                Vec::new()
            }
        };
        // Flush BEFORE marking output committed so readiness checks never observe
        // `is_secure() == true` while the commit is still buffered in userspace.
        let _ = self.conn.flush();
        self.machine().on_surface_committed(output_id);
        self.handle_ui_actions(actions, qh);
    }

    fn commit_shm(&mut self, output_id: u32, frame: &LockFrame, qh: &QueueHandle<Self>) -> bool {
        let Some(slot) = self.surfaces.get_mut(&output_id) else {
            return false;
        };
        let Some(shm) = self.shm.clone() else {
            return false;
        };
        let Some(buf_idx) = slot.acquire_free_shm_buffer(&shm, qh, frame.size) else {
            return false;
        };
        let LockSurfaceBackend::Shm { buffers, .. } = &mut slot.backend else {
            return false;
        };
        let pixels = frame.rasterize(&self.config.tokens);
        let buf = &mut buffers[buf_idx];
        if !buf.write_pixels(&pixels) {
            return false;
        }
        let (width, height) = frame.size;
        buf.mark_busy();
        slot.surface.attach(Some(&buf.buffer), 0, 0);
        slot.surface
            .damage_buffer(0, 0, width as i32, height as i32);
        slot.surface.commit();
        true
    }

    pub(super) fn repaint_all_surfaces(&mut self, qh: &QueueHandle<Self>) {
        let ids: Vec<u32> = self.surfaces.keys().copied().collect();
        for id in ids {
            self.render_and_commit_surface(id, qh);
        }
    }

    pub(super) fn repaint_primary_surface(&mut self, qh: &QueueHandle<Self>) {
        let primary = self.machine().primary_output_id();
        if let Some(id) = primary {
            self.render_and_commit_surface(id, qh);
        }
    }
}

impl LockSurfaceSlot {
    fn commit_rune(
        &mut self,
        frame: LockFrame,
        last_frame_at: &mut Instant,
    ) -> Result<Option<Vec<LockUiAction>>, PanelRuntimeError> {
        let LockSurfaceBackend::Rune {
            rune_surface,
            runtime,
            in_flight_since,
            wallpaper_disabled,
        } = &mut self.backend
        else {
            return Ok(None);
        };
        let (width, height) = frame.size;
        let now_inst = frame.now_inst;
        let is_primary = frame.is_primary;
        let shake_active = frame.shake_active;
        let render_scale_120 = frame.scale_120;
        frame.update_rune(runtime, *wallpaper_disabled);
        // Respect `kylver_rune_surface_v1.frame_done` backpressure (matching
        // `ShellHost` and `kylver-settings`): stepping a second frame before the
        // compositor ingests the first consumes Rune's incremental `atlas.dirty` band
        // and risks overwriting the in-flight ring slot or dropping newly rasterized
        // glyph rows. Leaving `runtime.dirty == true` causes `Event::FrameDone` to
        // step and commit the updated state immediately on acknowledgement.
        if runtime.has_frame_in_flight() {
            return Ok(None);
        }
        let dt = now_inst.duration_since(*last_frame_at).as_secs_f64();
        *last_frame_at = now_inst;
        let Some(meta) = runtime.step_frame(dt, PanelGlassSpec::default())? else {
            return Ok(None);
        };
        let drained_actions = runtime.inspect_state(LockSurfaceState::drain_actions);
        if runtime.take_ring_reattach() {
            rune_surface.attach_ring(runtime.ring_fd(), runtime.ring_byte_size());
        }
        let wants_next = meta.wants_next_frame || (is_primary && shake_active);
        if wayland_client::Proxy::version(rune_surface) >= 2 {
            rune_surface.set_render_scale(render_scale_120);
        }
        rune_surface.commit_frame(
            meta.slot_idx,
            meta.frame_seq,
            meta.instance_count,
            meta.atlas_dirty_y_start,
            meta.atlas_dirty_y_end,
            meta.atlas_width,
            meta.atlas_height,
            width.max(1),
            height.max(1),
            meta.glass.blur_px,
            u32::from(meta.glass.opacity_u8),
            u32::from(wants_next),
        );
        self.surface.commit();
        *in_flight_since = Some(now_inst);
        Ok(Some(drained_actions))
    }
}
