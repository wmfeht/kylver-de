//! Frozen-frame screenshot capture backdrop management, rendering, and readback.

use std::collections::HashMap;

use kylver_core::{OutputId, Rect};
use kylver_gpu::{
    BlurPassStats, CaptureCropRect, CaptureReadbackF16Result, CaptureReadbackResult,
    DRM_FORMAT_ABGR8888, ExternalTextureRef, GpuError, MemfdPanelHost, OutputTargetEncoding,
    OutputTransform, QuadColorUniforms, SceneFrame, SceneItem, SceneLoadOp, SceneQuad,
    SceneResources, SceneTextureKey, fourcc_to_client_format, logical_rect_to_physical_transformed,
};
use smithay::input::pointer::{CursorIcon, CursorImageStatus};

use crate::{capture::CAPTURE_OVERLAY_PANEL_KEY, state::KylverState};

use super::{
    FrameRenderTarget, StageBSceneHost,
    cursor::{push_software_cursor_item, scale_to_scale_120},
    hdr_resolve::{
        OutputHdrFrameState, compute_output_capture_tonemap_params, output_uses_hdr_scene,
    },
    lock_render::SpecialFrameTarget,
    output_viewport::{
        IntermediateResolveTarget, OutputSceneViewport, encode_intermediate_to_target_pass,
    },
    panels::{panel_belongs_to_output, panel_geometry_rect},
    quads::screen_pose,
    targets::{
        FrozenOutputFrame, PooledRenderTarget, RenderTargetDesc, submit_stage_b_commands,
        take_or_create_intermediate_target_fields,
    },
    types::{
        FROZEN_CAPTURE_VIEW_ID, OutputRenderTargetSpec, StageBFrameReport, StageBRenderOptions,
    },
};

const FROZEN_CLEAR_COLOR: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

/// A crop in logical coordinates, before applying the snapshot's freeze-time scale.
pub(crate) struct FrozenScreenshot {
    pub output_id: OutputId,
    pub logical_output_dims: (u32, u32),
    pub crop: CaptureCropRect,
    pub include_cursor: bool,
}

fn collect_frozen_capture_specs(state: &KylverState, max_dim: u32) -> Vec<OutputRenderTargetSpec> {
    let mut specs: Vec<OutputRenderTargetSpec> = state
        .outputs
        .iter()
        .filter(|out| out.enabled && out.mirror_of.is_none())
        .map(|out| {
            let scale =
                f32::from(u16::try_from(out.info.scale_120.clamp(60, 480)).unwrap_or(120)) / 120.0;
            let log_w = out.logical_rect.width.round().max(1.0);
            let log_h = out.logical_rect.height.round().max(1.0);
            let phys_w = (log_w * scale).round().clamp(1.0, max_dim as f32) as u32;
            let phys_h = (log_h * scale).round().clamp(1.0, max_dim as f32) as u32;
            OutputRenderTargetSpec {
                output_id: out.id,
                logical_rect: out.logical_rect,
                physical_size: (phys_w, phys_h),
                scale,
                transform: OutputTransform::Normal,
                mirror_source: None,
                color_matrix: None,
                target_encoding: kylver_gpu::OutputTargetEncoding::SdrSrgb,
                hdr_swap_rb: false,
            }
        })
        .collect();

    if specs.is_empty() {
        let focused_id = state.core.focused_output();
        let out_size = state.core.output_size();
        let w = u32::try_from(out_size.width.max(1)).unwrap_or(1);
        let h = u32::try_from(out_size.height.max(1)).unwrap_or(1);
        specs.push(OutputRenderTargetSpec::unscaled(focused_id, (w, h)));
    }
    specs
}

fn pointer_near_spec(
    pointer_loc: smithay::utils::Point<f64, smithay::utils::Logical>,
    logical_rect: Rect,
    multi_output: bool,
) -> bool {
    if !multi_output {
        return true;
    }
    let local_px = pointer_loc.x - f64::from(logical_rect.x);
    let local_py = pointer_loc.y - f64::from(logical_rect.y);
    let in_x = local_px >= -64.0 && local_px <= f64::from(logical_rect.width) + 64.0;
    let in_y = local_py >= -64.0 && local_py <= f64::from(logical_rect.height) + 64.0;
    in_x && in_y
}

fn push_live_capture_panels(
    items: &mut Vec<SceneItem<'_>>,
    state: &KylverState,
    panel_host: &MemfdPanelHost,
    viewport: &OutputSceneViewport,
) {
    let mut panels_btf = state.shell.visible_panels_front_to_back();
    panels_btf.reverse();
    for panel in panels_btf {
        // Foreground panels are baked into the frozen image. Only the selector
        // belongs above them; the recording HUD resumes with the live scene.
        if panel.panel_key != CAPTURE_OVERLAY_PANEL_KEY {
            continue;
        }
        if !panel_belongs_to_output(
            panel,
            state,
            viewport.scene_output_id,
            viewport.core_output_snap.as_ref(),
        ) {
            continue;
        }
        let has_view = panel_host
            .panel(panel.id)
            .and_then(|s| s.texture_view())
            .is_some();
        if !has_view {
            continue;
        }
        items.push(SceneItem::TexturedQuad {
            texture: SceneTextureKey::ShellPanel(panel.id),
            quad: SceneQuad::new(screen_pose(panel_geometry_rect(panel), 1.0)),
        });
    }
}

fn scale_frozen_crop(
    crop: CaptureCropRect,
    logical_output_dims: (u32, u32),
    target_dims: (u32, u32),
    scale: f32,
) -> CaptureCropRect {
    if target_dims == logical_output_dims {
        return crop;
    }
    let scaled = logical_rect_to_physical_transformed(
        Rect::new(
            crop.x as f32,
            crop.y as f32,
            crop.width as f32,
            crop.height as f32,
        ),
        [logical_output_dims.0 as f32, logical_output_dims.1 as f32],
        target_dims,
        scale,
        OutputTransform::Normal,
    );
    let x = (scaled.x.round().max(0.0) as u32).min(target_dims.0.saturating_sub(1));
    let y = (scaled.y.round().max(0.0) as u32).min(target_dims.1.saturating_sub(1));
    let max_w = target_dims.0.saturating_sub(x).max(1);
    let max_h = target_dims.1.saturating_sub(y).max(1);
    let w = (scaled.width.round().max(1.0) as u32).min(max_w);
    let h = (scaled.height.round().max(1.0) as u32).min(max_h);
    CaptureCropRect::new(x, y, w, h)
}

impl StageBSceneHost {
    fn render_frozen_target_variant(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        variant: (
            OutputRenderTargetSpec,
            wgpu::TextureFormat,
            &'static str,
            bool,
        ),
    ) -> Result<PooledRenderTarget, GpuError> {
        let (target_spec, format, label, include_cursor) = variant;
        let (phys_w, phys_h) = target_spec.physical_size;
        let generation = self.allocate_target_generation();
        let target = PooledRenderTarget::new(
            panel_host.context().device(),
            RenderTargetDesc {
                label,
                width: phys_w,
                height: phys_h,
                format,
                generation,
            },
        );
        let request = FrameRenderTarget::from(&target)
            .output(
                target_spec,
                StageBRenderOptions {
                    include_cursor,
                    exclude_capture_ui: true,
                    only_window: None,
                    target_source_key: None,
                },
            )
            .with_offscreen_capture(true);
        self.render_frame(state, panel_host, request)?;
        Ok(target)
    }

    fn tonemap_frozen_hdr_to_sdr(
        &mut self,
        panel_host: &MemfdPanelHost,
        src: &PooledRenderTarget,
        tonemap: Option<kylver_gpu::HdrCaptureTonemapParams>,
        label: &'static str,
    ) -> Result<PooledRenderTarget, GpuError> {
        let dst_format = fourcc_to_client_format(DRM_FORMAT_ABGR8888)
            .ok_or_else(|| GpuError::DmabufImport("AB24 missing from format table".to_owned()))?;
        let generation = self.allocate_target_generation();
        let dst = PooledRenderTarget::new(
            panel_host.context().device(),
            RenderTargetDesc {
                label,
                width: src.width,
                height: src.height,
                format: dst_format.wgpu_format,
                generation,
            },
        );
        self.dmabuf_capture_blitter.blit_to_texture(
            panel_host.context(),
            &src.texture,
            src.format,
            (src.width, src.height),
            CaptureCropRect::full(src.width, src.height),
            &dst.texture,
            dst_format,
            tonemap,
        )?;
        Ok(dst)
    }

    fn encode_frozen_scene_pass(
        &mut self,
        panel_host_ref: &MemfdPanelHost,
        encoder: &mut wgpu::CommandEncoder,
        pass_args: (
            &OutputSceneViewport,
            &OutputHdrFrameState,
            &wgpu::TextureView,
            wgpu::TextureFormat,
            &[SceneItem<'_>],
        ),
    ) -> Result<(), GpuError> {
        let (viewport, hdr_ctx, active_view, scene_format, pending_items) = pass_args;
        let (out_w, out_h) = viewport.spec.physical_size;
        let frozen_src = if hdr_ctx.uses_hdr_scene {
            self.frozen_hdr_outputs
                .get(&viewport.scene_output_id)
                .or_else(|| self.frozen_outputs.get(&viewport.scene_output_id))
        } else {
            self.frozen_outputs.get(&viewport.scene_output_id)
        };
        let Some(frozen) = frozen_src else {
            return Err(GpuError::InvalidDimensions {
                width: out_w,
                height: out_h,
            });
        };
        let frozen_external = [(
            FROZEN_CAPTURE_VIEW_ID,
            ExternalTextureRef {
                view: &frozen.base.view,
                generation: frozen.base.generation,
            },
        )];
        let frame = SceneFrame {
            output_width: viewport.scene_phys_size.0,
            output_height: viewport.scene_phys_size.1,
            logical_size: viewport.src_logical_size,
            output_scale: viewport.scene_scale,
            output_transform: viewport.scene_transform,
            color_matrix: None,
            clear_color: FROZEN_CLEAR_COLOR,
            hdr_chrome: hdr_ctx.frame_hdr_chrome(),
            items: pending_items,
        };
        let mut resources = SceneResources {
            dmabufs: None,
            shm: Some(&self.shm_cache),
            single_pixel: None,
            panels: Some(panel_host_ref),
            external_views: &frozen_external,
            backdrop_blur: None,
            ssd_atlas: None,
        };
        self.compositor.encode_pass(
            panel_host_ref.context(),
            encoder,
            active_view,
            scene_format,
            &frame,
            &mut resources,
            SceneLoadOp::Clear,
        )
    }

    fn encode_frozen_passes(
        &mut self,
        panel_host_ref: &MemfdPanelHost,
        encoder: &mut wgpu::CommandEncoder,
        pass_ctx: (
            &OutputSceneViewport,
            &OutputHdrFrameState,
            &mut SpecialFrameTarget<'_>,
            &[SceneItem<'_>],
        ),
    ) -> Result<(usize, bool), GpuError> {
        let (viewport, hdr_ctx, target, pending_items) = pass_ctx;
        let ctx = panel_host_ref.context();
        let (scene_format, use_intermediate, use_slot_hdr, taken_intermediate) =
            if hdr_ctx.uses_hdr_scene {
                let direct_linear = viewport.spec.target_encoding
                    == OutputTargetEncoding::HdrLinearBt2020
                    && viewport.mirror_letterbox.is_none()
                    && target.format == wgpu::TextureFormat::Rgba16Float;
                if direct_linear {
                    (wgpu::TextureFormat::Rgba16Float, false, false, None)
                } else if viewport.mirror_letterbox.is_none()
                    && let Some(slot_opt) = target.hdr_scene_target.as_deref_mut()
                {
                    let taken = take_or_create_intermediate_target_fields(
                        slot_opt,
                        &mut self.next_target_generation,
                        ctx,
                        (
                            viewport.scene_phys_size.0,
                            viewport.scene_phys_size.1,
                            wgpu::TextureFormat::Rgba16Float,
                        ),
                    );
                    (wgpu::TextureFormat::Rgba16Float, false, true, Some(taken))
                } else {
                    let taken = take_or_create_intermediate_target_fields(
                        &mut self.intermediate_target,
                        &mut self.next_target_generation,
                        ctx,
                        (
                            viewport.scene_phys_size.0,
                            viewport.scene_phys_size.1,
                            wgpu::TextureFormat::Rgba16Float,
                        ),
                    );
                    (wgpu::TextureFormat::Rgba16Float, true, false, Some(taken))
                }
            } else {
                let use_inter =
                    viewport.mirror_letterbox.is_some() || viewport.active_color_matrix.is_some();
                let taken = use_inter.then(|| {
                    self.take_or_create_intermediate_target(
                        ctx,
                        viewport.scene_phys_size,
                        target.format,
                    )
                });
                (target.format, use_inter, false, taken)
            };
        let active_view = taken_intermediate.as_ref().map_or(target.view, |i| &i.view);

        let pass_res = self.encode_frozen_scene_pass(
            panel_host_ref,
            encoder,
            (viewport, hdr_ctx, active_view, scene_format, pending_items),
        );
        if let Err(err) = pass_res {
            if let Some(inter) = taken_intermediate {
                if use_slot_hdr && let Some(slot_opt) = target.hdr_scene_target.as_deref_mut() {
                    *slot_opt = Some(inter);
                } else {
                    self.intermediate_target = Some(inter);
                }
            }
            return Err(err);
        }

        let mut scene_passes_encoded = 1_usize;
        if let Some(inter) = taken_intermediate {
            let resolve_res = if hdr_ctx.uses_hdr_scene {
                self.encode_special_hdr_resolve(
                    (ctx, encoder),
                    (hdr_ctx, viewport, hdr_ctx.capture_sdr_white_nits),
                    &inter,
                    target,
                )
            } else {
                let resolve_target = IntermediateResolveTarget {
                    view: target.view,
                    format: target.format,
                    clear_color: FROZEN_CLEAR_COLOR,
                };
                encode_intermediate_to_target_pass(
                    &mut self.compositor,
                    (ctx, encoder),
                    viewport,
                    (&inter, &resolve_target),
                )
                .map(|()| 1)
            };
            if use_slot_hdr && let Some(slot_opt) = target.hdr_scene_target.as_deref_mut() {
                *slot_opt = Some(inter);
            } else {
                self.intermediate_target = Some(inter);
            }
            scene_passes_encoded += resolve_res?;
        }
        Ok((scene_passes_encoded, use_intermediate))
    }

    fn build_frozen_scene_items<'a>(
        state: &'a KylverState,
        panel_host_ref: &MemfdPanelHost,
        viewport: &OutputSceneViewport,
        hdr_ctx: &OutputHdrFrameState,
        backdrop_color_uniforms: Option<QuadColorUniforms>,
        software_cursor_metrics: Option<(u32, u32, i32, i32)>,
    ) -> Vec<SceneItem<'a>> {
        let mut pending_items: Vec<SceneItem<'a>> = Vec::with_capacity(4);
        let backdrop_rect = Rect::new(
            0.0,
            0.0,
            viewport.src_logical_size[0],
            viewport.src_logical_size[1],
        );
        let mut backdrop_quad = SceneQuad::new(screen_pose(backdrop_rect, 1.0));
        backdrop_quad.color_uniforms = backdrop_color_uniforms;
        pending_items.push(SceneItem::TexturedQuad {
            texture: SceneTextureKey::ExternalView(FROZEN_CAPTURE_VIEW_ID),
            quad: backdrop_quad,
        });
        let _ = hdr_ctx;
        push_live_capture_panels(&mut pending_items, state, panel_host_ref, viewport);

        let local_pointer = viewport.local_pointer(state.pointer_location);
        if viewport.pointer_on_output(local_pointer)
            && let Some((w, h, hx, hy)) = software_cursor_metrics
        {
            push_software_cursor_item(&mut pending_items, local_pointer, (w, h), (hx, hy));
        }
        pending_items
    }

    pub(super) fn render_frozen_output_frame_into_view_inner(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        mut target: SpecialFrameTarget<'_>,
    ) -> Result<StageBFrameReport, GpuError> {
        let max_tex_dim = panel_host
            .context()
            .device()
            .limits()
            .max_texture_dimension_2d
            .max(1);
        let viewport = OutputSceneViewport::resolve(state, target.spec, max_tex_dim);
        let hdr_ctx = OutputHdrFrameState::resolve(state, target.spec, target.is_offscreen_capture);

        self.compositor.begin_frame();
        self.backdrop_blur.begin_frame();

        let mut encoder =
            panel_host
                .context()
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("kylver-stage-b-frozen-frame-encoder"),
                });
        let dirty_panels_encoded =
            self.sync_and_encode_shell_panels(state, panel_host, &mut encoder)?;

        let panel_host_ref: &MemfdPanelHost = &*panel_host;
        let ctx = panel_host_ref.context();
        let software_cursor_metrics = if target.options.include_cursor {
            let icon = match state.cursor_status {
                CursorImageStatus::Named(named) => named,
                _ => CursorIcon::Default,
            };
            let scale_120 = scale_to_scale_120(viewport.scene_scale);
            Some(self.ensure_software_cursor_uploaded(ctx, state, (icon, scale_120))?)
        } else {
            None
        };

        let backdrop_uniforms = if hdr_ctx.uses_hdr_scene {
            if self
                .frozen_hdr_outputs
                .contains_key(&viewport.scene_output_id)
            {
                Some(QuadColorUniforms::linear_bt2020_passthrough())
            } else {
                Some(hdr_ctx.chrome_premul)
            }
        } else {
            None
        };
        let pending_items = Self::build_frozen_scene_items(
            state,
            panel_host_ref,
            &viewport,
            &hdr_ctx,
            backdrop_uniforms,
            software_cursor_metrics,
        );
        let (scene_passes_encoded, used_intermediate_blur_target) = self.encode_frozen_passes(
            panel_host_ref,
            &mut encoder,
            (&viewport, &hdr_ctx, &mut target, &pending_items),
        )?;
        let submitted_command_buffers =
            submit_stage_b_commands(ctx, encoder.finish(), &[], target.hooks)?;

        Ok(StageBFrameReport {
            dirty_panels_encoded,
            scene_passes_encoded,
            blur_stats: BlurPassStats {
                output_pixels: u64::from(viewport.scene_phys_size.0)
                    * u64::from(viewport.scene_phys_size.1),
                ..BlurPassStats::default()
            },
            compositor_stats: self.compositor.stats(),
            active_dmabuf_count: 0,
            used_intermediate_blur_target,
            submitted_command_buffers,
        })
    }

    /// Returns `true` if at least one output currently has a frozen screenshot texture cached.
    #[must_use]
    pub(crate) fn has_frozen_frames(&self) -> bool {
        !self.frozen_outputs.is_empty() || !self.frozen_hdr_outputs.is_empty()
    }

    /// Releases all frozen screenshot GPU textures and evicts any cached external bind group.
    /// Returns `true` if any frozen textures were present and cleared.
    pub(crate) fn clear_frozen_frames(&mut self) -> bool {
        if self.frozen_outputs.is_empty() && self.frozen_hdr_outputs.is_empty() {
            return false;
        }
        self.frozen_outputs.clear();
        self.frozen_hdr_outputs.clear();
        let _ = self
            .compositor
            .evict_texture(SceneTextureKey::ExternalView(FROZEN_CAPTURE_VIEW_ID));
        true
    }

    /// Snapshots all enabled non-mirrored outputs (or the focused output fallback) into dedicated
    /// GPU textures (`Rgba16Float` linear BT.2020 + tone-mapped `Rgba8Unorm` on HDR outputs,
    /// `Rgba8Unorm` on SDR outputs) with `exclude_capture_ui: true` before `capture-overlay` takes
    /// focus. Also captures a freeze-time cursor variant for any output under the pointer so
    /// toggling "Include cursor" captures the exact pre-overlay cursor.
    ///
    /// # Errors
    /// Returns [`GpuError`] if rendering any output snapshot fails.
    pub(crate) fn capture_frozen_frames_for_state(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
    ) -> Result<(), GpuError> {
        if panel_host.gpu_lost() {
            return Err(GpuError::DeviceLost);
        }
        let max_dim = panel_host
            .context()
            .device()
            .limits()
            .max_texture_dimension_2d
            .max(1);
        let specs = collect_frozen_capture_specs(state, max_dim);
        let multi_output = state.core.outputs().len() > 1;
        let pointer_loc = state.pointer_location;
        let mut captured_sdr: HashMap<OutputId, FrozenOutputFrame> =
            HashMap::with_capacity(specs.len());
        let mut captured_hdr: HashMap<OutputId, FrozenOutputFrame> = HashMap::new();

        for mut target_spec in specs {
            let is_hdr = output_uses_hdr_scene(state, target_spec);
            let want_cursor =
                pointer_near_spec(pointer_loc, target_spec.logical_rect, multi_output);
            if is_hdr {
                target_spec.target_encoding = OutputTargetEncoding::HdrLinearBt2020;
                let tonemap =
                    compute_output_capture_tonemap_params(state, target_spec.output_id, None);
                let hdr_base = self.render_frozen_target_variant(
                    state,
                    panel_host,
                    (
                        target_spec,
                        wgpu::TextureFormat::Rgba16Float,
                        "kylver-stage-b-frozen-hdr-base",
                        false,
                    ),
                )?;
                let hdr_with_cursor = if want_cursor {
                    Some(self.render_frozen_target_variant(
                        state,
                        panel_host,
                        (
                            target_spec,
                            wgpu::TextureFormat::Rgba16Float,
                            "kylver-stage-b-frozen-hdr-cursor",
                            true,
                        ),
                    )?)
                } else {
                    None
                };
                let sdr_base = self.tonemap_frozen_hdr_to_sdr(
                    panel_host,
                    &hdr_base,
                    tonemap,
                    "kylver-stage-b-frozen-base",
                )?;
                let sdr_with_cursor = match hdr_with_cursor.as_ref() {
                    Some(cur) => Some(self.tonemap_frozen_hdr_to_sdr(
                        panel_host,
                        cur,
                        tonemap,
                        "kylver-stage-b-frozen-cursor",
                    )?),
                    None => None,
                };
                captured_hdr.insert(
                    target_spec.output_id,
                    FrozenOutputFrame {
                        base: hdr_base,
                        with_cursor: hdr_with_cursor,
                        scale: target_spec.scale,
                    },
                );
                captured_sdr.insert(
                    target_spec.output_id,
                    FrozenOutputFrame {
                        base: sdr_base,
                        with_cursor: sdr_with_cursor,
                        scale: target_spec.scale,
                    },
                );
            } else {
                let base = self.render_frozen_target_variant(
                    state,
                    panel_host,
                    (
                        target_spec,
                        wgpu::TextureFormat::Rgba8Unorm,
                        "kylver-stage-b-frozen-base",
                        false,
                    ),
                )?;
                let with_cursor = if want_cursor {
                    Some(self.render_frozen_target_variant(
                        state,
                        panel_host,
                        (
                            target_spec,
                            wgpu::TextureFormat::Rgba8Unorm,
                            "kylver-stage-b-frozen-cursor",
                            true,
                        ),
                    )?)
                } else {
                    None
                };
                captured_sdr.insert(
                    target_spec.output_id,
                    FrozenOutputFrame {
                        base,
                        with_cursor,
                        scale: target_spec.scale,
                    },
                );
            }
        }

        let _ = self
            .compositor
            .evict_texture(SceneTextureKey::ExternalView(FROZEN_CAPTURE_VIEW_ID));
        self.frozen_outputs = captured_sdr;
        self.frozen_hdr_outputs = captured_hdr;
        Ok(())
    }

    /// Reads a screenshot crop directly from the focused output's frozen snapshot texture (with
    /// optional freeze-time cursor) when frozen screenshot mode is active.
    pub(crate) fn read_frozen_screenshot_sync(
        &mut self,
        panel_host: &MemfdPanelHost,
        request: FrozenScreenshot,
    ) -> Option<Result<CaptureReadbackResult, GpuError>> {
        let frozen = self.frozen_outputs.get(&request.output_id)?;
        let target = if request.include_cursor {
            frozen.with_cursor.as_ref().unwrap_or(&frozen.base)
        } else {
            &frozen.base
        };
        let phys_crop = scale_frozen_crop(
            request.crop,
            request.logical_output_dims,
            (target.width, target.height),
            frozen.scale,
        );
        Some(self.capture_readback.read_region_sync(
            panel_host.context(),
            &target.texture,
            target.format,
            (target.width, target.height),
            phys_crop,
        ))
    }

    /// Reads a linear optical BT.2020 FP16 screenshot crop directly from the output's frozen HDR
    /// snapshot texture when frozen HDR screenshot mode is active.
    pub(crate) fn read_frozen_screenshot_f16_sync(
        &mut self,
        panel_host: &MemfdPanelHost,
        request: FrozenScreenshot,
    ) -> Option<Result<CaptureReadbackF16Result, GpuError>> {
        let frozen = self.frozen_hdr_outputs.get(&request.output_id)?;
        let target = if request.include_cursor {
            frozen.with_cursor.as_ref().unwrap_or(&frozen.base)
        } else {
            &frozen.base
        };
        let phys_crop = scale_frozen_crop(
            request.crop,
            request.logical_output_dims,
            (target.width, target.height),
            frozen.scale,
        );
        Some(self.capture_readback.read_region_f16_sync(
            panel_host.context(),
            &target.texture,
            target.format,
            (target.width, target.height),
            phys_crop,
        ))
    }
}
