// SPDX-License-Identifier: MIT

use kylver_gpu::wgpu;
use std::{
    collections::{HashMap, HashSet},
    time::Instant,
};

use kylver_core::{ChromeMode, WindowId};
use kylver_gpu::{BackdropCacheKey, ClientBufferId, GpuError, MemfdPanelHost, VulkanHostContext};
use kylver_ssd::{SsdMetrics, SsdWindowSpec};
use rune::render::Instance;
use smithay::{
    desktop::PopupManager,
    input::pointer::{CursorIcon, CursorImageStatus},
    reexports::wayland_server::protocol::wl_surface::WlSurface,
    utils::IsAlive,
};

use crate::{
    cursor_theme::ssd_cursor_to_cursor_icon,
    ssd_input::{SsdCursorIcon, build_ssd_window_spec_with_policy},
    state::KylverState,
    xwayland::ManagedWindow,
};

use super::{
    StageBSceneHost,
    backdrop::panel_needs_backdrop,
    cursor::scale_to_scale_120,
    hdr_helpers::compute_scene_hdr_peak_nits_for_output,
    hdr_resolve::{OutputHdrFrameState, compute_scene_hdr_peak_nits},
    output_viewport::OutputSceneViewport,
    output_wallpapers::WallpaperDrawLayer,
    panels::{PanelDrawSpec, PanelOutputFilter, collect_visible_panel_draws_for_output},
    types::{
        ActiveCrossfadeDraw, DROP_PREVIEW_ALPHA, OutputRenderTargetSpec, PendingSsdDraw,
        StageBRenderOptions, SyncedSurfaceBuffers,
    },
    window_layout::{
        OrderedVisibleWindow, VisibleWindowQuery, collect_visible_windows_for_output_into,
    },
};

pub(super) struct ThemeFrameColors {
    pub(super) clear_color: [f32; 4],
    pub(super) drop_preview_color: [f32; 4],
    pub(super) pad_color: [f32; 4],
    pub(super) ssd_metrics: SsdMetrics,
}

struct SyncedFrameStyle {
    window_ssd_specs: HashMap<WindowId, (SsdWindowSpec, Option<PendingSsdDraw>)>,
    ssd_instances: Vec<Instance>,
    colors: ThemeFrameColors,
    panel_specs: Vec<PanelDrawSpec>,
}

struct SyncedFrameAssets {
    software_cursor_metrics: Option<(u32, u32, i32, i32)>,
    deco_updated: bool,
    wallpaper_draws: Vec<WallpaperDrawLayer>,
    synced: SyncedSurfaceBuffers,
}

pub(super) struct PreparedFrameScene {
    pub(super) now: Instant,
    pub(super) theme_revision: u64,
    pub(super) viewport: OutputSceneViewport,
    pub(super) hdr_ctx: OutputHdrFrameState,
    pub(super) scene_hdr_peak_nits: f32,
    pub(super) dirty_panels_encoded: usize,
    pub(super) deco_updated: bool,
    pub(super) software_cursor_metrics: Option<(u32, u32, i32, i32)>,
    pub(super) wallpaper_draws: Vec<WallpaperDrawLayer>,
    pub(super) synced: SyncedSurfaceBuffers,
    pub(super) target_workspace: u32,
    pub(super) has_fullscreen: bool,
    pub(super) overview_active: bool,
    pub(super) colors: ThemeFrameColors,
    pub(super) panel_specs: Vec<PanelDrawSpec>,
    pub(super) ordered_windows: Vec<OrderedVisibleWindow>,
    pub(super) window_ssd_specs: HashMap<WindowId, (SsdWindowSpec, Option<PendingSsdDraw>)>,
    pub(super) ssd_instances: Vec<Instance>,
    pub(super) active_fades: HashMap<WindowId, ActiveCrossfadeDraw>,
}

fn update_desktop_planes_for_output(state: &mut KylverState, viewport: &OutputSceneViewport) {
    let out_name = viewport
        .core_output_snap
        .as_ref()
        .map(|o| o.name.clone())
        .or_else(|| {
            state
                .outputs
                .get(viewport.scene_output_id)
                .map(|o| o.info.name.clone())
        });
    let Some(ref out_name) = out_name else {
        return;
    };
    let has_fullscreen = state
        .core
        .has_fullscreen_on_output(viewport.scene_output_id);
    let suppressed = has_fullscreen || state.core.is_locked();
    let now_ms = state.start_time.elapsed().as_millis() as u64;
    let reports = collect_desktop_visibility_reports(state, out_name, suppressed);
    for report in reports {
        state
            .shell
            .emit_desktop_visibility(crate::shell_protocol::DesktopVisibilityReport {
                panel_id: report.0,
                output_name: out_name,
                generation: report.1,
                visible_mask: report.2,
                fully_occluded: suppressed,
            });
    }
    let sample =
        state
            .shell
            .sample_desktop_tracks_for_output(crate::shell_protocol::DesktopSampleRequest {
                output_name: out_name,
                now_ms,
                suppressed,
                reduced_motion: false,
            });
    if sample.needs_redraw {
        state.needs_redraw = true;
    }
}

fn collect_desktop_visibility_reports(
    state: &KylverState,
    out_name: &str,
    suppressed: bool,
) -> Vec<(kylver_gpu::PanelId, u64, u64)> {
    use kylver_protocol::wayland::server::kylver_shell_manager_v1::PanelRole;
    state
        .shell
        .panels()
        .filter(|p| p.role == PanelRole::Desktop && p.output_name.as_deref() == Some(out_name))
        .filter_map(|p| {
            let plane = p.desktop.as_ref()?.retained.as_ref()?;
            let visible_mask = if suppressed {
                0
            } else {
                plane.visible_widget_mask()
            };
            Some((p.id, plane.header().generation, visible_mask))
        })
        .collect()
}

pub(super) fn resolve_frame_software_cursor_icon(
    state: &KylverState,
    ssd_icon: SsdCursorIcon,
) -> CursorIcon {
    let force_default =
        state.shell.has_visible_overlay_or_launcher() || state.core.is_overview_active();
    if force_default {
        CursorIcon::Default
    } else if ssd_icon != SsdCursorIcon::Default {
        ssd_cursor_to_cursor_icon(ssd_icon)
    } else if let CursorImageStatus::Named(named) = state.cursor_status {
        named
    } else {
        CursorIcon::Default
    }
}

fn theme_colors_from_tokens(
    tokens: &kylver_tokens::SemanticTokens,
    ssd_metrics: SsdMetrics,
) -> ThemeFrameColors {
    ThemeFrameColors {
        clear_color: [
            tokens.surface.base.r,
            tokens.surface.base.g,
            tokens.surface.base.b,
            1.0,
        ],
        drop_preview_color: [
            tokens.border.accent.r,
            tokens.border.accent.g,
            tokens.border.accent.b,
            DROP_PREVIEW_ALPHA,
        ],
        pad_color: [
            tokens.surface.base.r,
            tokens.surface.base.g,
            tokens.surface.base.b,
            tokens.surface.base.a,
        ],
        ssd_metrics,
    }
}

impl StageBSceneHost {
    fn refresh_cached_theme(&mut self, state: &KylverState) -> u64 {
        let theme_snapshot = state.theme_store.snapshot();
        let theme_revision = theme_snapshot.revision;
        let needs_refresh = self
            .cached_theme
            .as_ref()
            .is_none_or(|(rev, _, _)| *rev != theme_revision);
        if needs_refresh {
            let normalized = theme_snapshot.tokens.clone().normalized();
            let metrics = SsdMetrics::from_tokens(&normalized);
            self.cached_theme = Some((theme_revision, normalized, metrics));
        }
        theme_revision
    }

    fn prune_live_windows_scratch(&mut self, state: &KylverState) {
        let mut live_ids = std::mem::take(&mut self.backdrop_prune_scratch.live_ids);
        live_ids.clear();
        live_ids.extend(
            state
                .windows
                .keys()
                .copied()
                .chain(state.core.window_order().iter().copied())
                .chain(state.core.minimized_window_order().iter().copied())
                .chain(state.core.stashed_window_order().iter().copied()),
        );
        self.prune_closed_windows(&live_ids);
        self.backdrop_prune_scratch.live_ids = live_ids;
        self.backdrop_prune_scratch.live_ids_fresh = true;
    }

    pub(super) fn sync_window_ssd_spec_entry(
        &mut self,
        state_and_rev: (&KylverState, u64),
        item: &OrderedVisibleWindow,
        out_specs: &mut HashMap<WindowId, (SsdWindowSpec, Option<PendingSsdDraw>)>,
    ) {
        let (state, theme_revision) = state_and_rev;
        let win_id = item.id;
        let hovered = self.ssd_hover.hovered_zone_for(win_id);
        let Some(spec) =
            build_ssd_window_spec_with_policy(state, win_id, hovered, self.ssd_negotiation)
        else {
            return;
        };
        let decoration_owns_border = self.window_decorations.contains_key(&win_id);
        let draw_border = !decoration_owns_border;
        let use_ssd_builder = match spec.chrome_mode {
            ChromeMode::Titlebar | ChromeMode::TabStrip => !item.in_overview,
            ChromeMode::None => draw_border && !item.in_overview,
        };
        let Some((_, ref tokens, _)) = self.cached_theme else {
            unreachable!("cached_theme was populated before sync_window_ssd_spec_entry");
        };
        let pending_draw = if use_ssd_builder {
            let options = kylver_ssd::SsdSyncOptions {
                theme_revision,
                draw_border,
            };
            let (instances, content_revision) = self
                .ssd_builder
                .sync_window_with_options(&spec, tokens, options);
            if instances.is_empty() {
                None
            } else {
                let start = self.ssd_instance_scratch.len();
                self.ssd_instance_scratch.extend_from_slice(instances);
                Some(PendingSsdDraw {
                    window_id: win_id,
                    start,
                    end: self.ssd_instance_scratch.len(),
                    content_revision,
                    draw_border,
                })
            }
        } else {
            None
        };
        out_specs.insert(win_id, (spec, pending_draw));
    }

    fn build_ssd_specs_and_panels(
        &mut self,
        state: &KylverState,
        panel_host_ref: &MemfdPanelHost,
        scene_meta: (
            &[OrderedVisibleWindow],
            &OutputSceneViewport,
            u64,
            bool,
            StageBRenderOptions,
        ),
    ) -> SyncedFrameStyle {
        let (ordered_windows, viewport, theme_revision, has_fullscreen, options) = scene_meta;
        self.ssd_instance_scratch.clear();
        let mut window_ssd_specs = std::mem::take(&mut self.window_ssd_specs_scratch);
        window_ssd_specs.clear();
        for item in ordered_windows {
            self.sync_window_ssd_spec_entry((state, theme_revision), item, &mut window_ssd_specs);
        }
        let ssd_instances = std::mem::take(&mut self.ssd_instance_scratch);

        let Some((_, ref tokens, ssd_metrics)) = self.cached_theme else {
            unreachable!("cached_theme was populated before build_ssd_specs_and_panels");
        };
        let panel_specs = collect_visible_panel_draws_for_output(
            state,
            panel_host_ref,
            tokens,
            &PanelOutputFilter {
                output_id: viewport.scene_output_id,
                core_output: viewport.core_output_snap.as_ref(),
                multi_output: viewport.multi_output,
                logical_output_size: (
                    viewport.src_logical_size[0].round().max(1.0) as u32,
                    viewport.src_logical_size[1].round().max(1.0) as u32,
                ),
                isolating_window: options.only_window.is_some(),
                has_fullscreen,
                exclude_capture_ui: options.exclude_capture_ui,
            },
        );
        let colors = theme_colors_from_tokens(tokens, ssd_metrics);
        SyncedFrameStyle {
            window_ssd_specs,
            ssd_instances,
            colors,
            panel_specs,
        }
    }

    fn prune_stale_output_backdrops(
        &mut self,
        output_id_raw: u32,
        panel_specs: &[PanelDrawSpec],
        has_layer_underlay: bool,
        options: StageBRenderOptions,
        client_query: &super::client_blur::ActiveClientBlurQuery<'_>,
    ) {
        if options.only_window.is_some() {
            return;
        }
        let mut active_keys = std::mem::take(&mut self.backdrop_prune_scratch.active_keys);
        fill_active_backdrop_keys(
            &mut active_keys,
            output_id_raw,
            panel_specs,
            client_query.ordered_windows,
            has_layer_underlay,
        );
        super::client_blur::fill_active_client_backdrop_keys(&mut active_keys, client_query);
        let offscreen_output_id =
            output_id_raw | super::render_backdrop::OFFSCREEN_BACKDROP_OUTPUT_BIT;
        let evicted = self.backdrop_blur.retain_cached_panels(|key| {
            let applies = if options.exclude_capture_ui {
                key.output_id == offscreen_output_id
            } else {
                key.base_output_id() == output_id_raw
            };
            if !applies {
                return true;
            }
            let scanout_key =
                BackdropCacheKey::with_region(output_id_raw, key.panel_id, key.region_index);
            active_keys.contains(&scanout_key)
        });
        for key in evicted {
            let _ = self
                .compositor
                .evict_texture(kylver_gpu::SceneTextureKey::CachedBackdrop(key));
        }
        self.backdrop_prune_scratch.active_keys = active_keys;
        self.backdrop_prune_scratch.active_keys_output =
            (!options.exclude_capture_ui).then_some(output_id_raw);
    }

    fn collect_active_fades(
        &mut self,
        ordered_windows: &[OrderedVisibleWindow],
        now: Instant,
    ) -> HashMap<WindowId, ActiveCrossfadeDraw> {
        let mut active_fades = std::mem::take(&mut self.active_fades_scratch);
        active_fades.clear();
        if !self.crossfades.is_empty() {
            for item in ordered_windows {
                if let Some(fade) = self.active_crossfade(item.id, now) {
                    active_fades.insert(item.id, fade);
                }
            }
        }
        active_fades
    }

    fn upload_frame_software_cursor(
        &mut self,
        ctx: &VulkanHostContext,
        state: &KylverState,
        include_and_scale: (bool, f32),
    ) -> Result<Option<(u32, u32, i32, i32)>, GpuError> {
        let (include_cursor, scene_scale) = include_and_scale;
        if !include_cursor {
            return Ok(None);
        }
        let icon = resolve_frame_software_cursor_icon(state, self.ssd_hover.cursor_icon());
        self.ensure_software_cursor_uploaded(ctx, state, (icon, scale_to_scale_120(scene_scale)))
            .map(Some)
    }

    fn sync_frame_assets(
        &mut self,
        ctx: &VulkanHostContext,
        state_and_enc: (&mut KylverState, wgpu::CommandEncoder),
        asset_args: (
            u64,
            f32,
            StageBRenderOptions,
            Instant,
            kylver_core::OutputId,
        ),
    ) -> Result<(SyncedFrameAssets, wgpu::CommandEncoder), GpuError> {
        let (state, encoder) = state_and_enc;
        let (ctx_gen, scene_scale, options, now, output) = asset_args;
        let software_cursor_metrics =
            self.upload_frame_software_cursor(ctx, state, (options.include_cursor, scene_scale))?;
        self.ssd_builder.set_scale(scene_scale);
        let (deco_updated, encoder) =
            self.sync_window_decorations_into_encoder((ctx, ctx_gen), state, encoder);
        let wallpaper_draws = if options.only_window.is_none() {
            self.upload_active_wallpaper_layers(ctx, state, output)
        } else {
            Vec::new()
        };
        let synced = self.sync_surface_buffers_with_extra(ctx, state, options.only_window);
        self.update_window_snapshots(state, &synced, now);
        self.prune_expired_crossfades(now);
        Ok((
            SyncedFrameAssets {
                software_cursor_metrics,
                deco_updated,
                wallpaper_draws,
                synced,
            },
            encoder,
        ))
    }

    fn collect_prepared_windows(
        &mut self,
        state: &KylverState,
        viewport: &OutputSceneViewport,
        only_window: Option<WindowId>,
    ) -> (u32, bool, Vec<OrderedVisibleWindow>) {
        let target_workspace = viewport
            .core_output_snap
            .as_ref()
            .map_or_else(|| state.core.active_workspace(), |o| o.active_workspace);
        collect_visible_windows_for_output_into(
            state,
            VisibleWindowQuery {
                output_id: viewport.scene_output_id,
                target_workspace,
                logical_origin: viewport.src_origin,
                only_window,
            },
            &mut self.ordered_windows_scratch,
            &mut self.seen_windows_scratch,
        );
        let ordered_windows = std::mem::take(&mut self.ordered_windows_scratch);
        let has_fullscreen = if viewport.core_output_snap.is_some() {
            state
                .core
                .has_fullscreen_on_output(viewport.scene_output_id)
        } else {
            state.core.has_active_fullscreen()
        };
        (target_workspace, has_fullscreen, ordered_windows)
    }

    fn sync_frame_icc(
        &mut self,
        ctx: &VulkanHostContext,
        state: &KylverState,
        frame_ctx: (
            &[OrderedVisibleWindow],
            &OutputSceneViewport,
            Option<WindowId>,
        ),
    ) {
        if !state.color_management.has_icc_profiles() {
            return;
        }
        let (ordered_windows, viewport, only_window) = frame_ctx;
        let query = VisibleIccQuery {
            ordered_windows,
            output_id: viewport.scene_output_id,
            multi_output: viewport.multi_output,
            src_origin: viewport.src_origin,
            src_logical_size: viewport.src_logical_size,
            only_window,
        };
        sync_icc_digests(
            &mut self.compositor,
            ctx,
            state,
            visible_icc_digests(state, query),
        );
    }

    fn build_prepared_scene_tail(
        &mut self,
        ctx_and_state: (&VulkanHostContext, &KylverState),
        panel_host_ref: &MemfdPanelHost,
        synced: &SyncedSurfaceBuffers,
        meta: (
            OutputRenderTargetSpec,
            &OutputSceneViewport,
            u64,
            StageBRenderOptions,
            Instant,
        ),
    ) -> (
        u32,
        bool,
        bool,
        Vec<OrderedVisibleWindow>,
        SyncedFrameStyle,
        HashMap<WindowId, ActiveCrossfadeDraw>,
    ) {
        let (ctx, state) = ctx_and_state;
        let (spec, viewport, theme_revision, options, now) = meta;
        let (target_workspace, has_fullscreen, ordered_windows) =
            self.collect_prepared_windows(state, viewport, options.only_window);
        self.sync_frame_icc(
            ctx,
            state,
            (&ordered_windows, viewport, options.only_window),
        );
        let overview_active = state.core.is_overview_active()
            && viewport.scene_output_id == state.core.focused_output();
        let style = self.build_ssd_specs_and_panels(
            state,
            panel_host_ref,
            (
                &ordered_windows,
                viewport,
                theme_revision,
                has_fullscreen,
                options,
            ),
        );
        let has_layer_underlay = state
            .layer_shell
            .has_mapped_underlay_on_output(viewport.scene_output_id);
        self.prune_stale_output_backdrops(
            spec.output_id.0,
            &style.panel_specs,
            has_layer_underlay,
            options,
            &super::client_blur::ActiveClientBlurQuery {
                state,
                synced,
                ordered_windows: &ordered_windows,
                output_id_raw: spec.output_id.0,
                scene_output_id: viewport.scene_output_id,
                has_fullscreen,
                overview_active,
            },
        );
        let active_fades = self.collect_active_fades(&ordered_windows, now);
        (
            target_workspace,
            has_fullscreen,
            overview_active,
            ordered_windows,
            style,
            active_fades,
        )
    }

    fn resolve_scene_hdr_peak_nits(
        &self,
        state: &KylverState,
        hdr_ctx: &OutputHdrFrameState,
        (output_id, only_window): (kylver_core::OutputId, Option<WindowId>),
    ) -> f32 {
        if !hdr_ctx.uses_hdr_scene {
            return hdr_ctx.capture_sdr_white_nits;
        }
        let mut peak = if output_id == hdr_ctx.output_id {
            compute_scene_hdr_peak_nits(state, hdr_ctx, only_window)
        } else {
            compute_scene_hdr_peak_nits_for_output(state, hdr_ctx, output_id, only_window)
        };
        if only_window.is_none()
            && let Some(wp_peak) = self.wallpapers.peak_luminance_nits(output_id)
        {
            peak = peak.max(wp_peak.min(hdr_ctx.effective_peak_nits));
        }
        peak
    }

    fn sync_viewport_and_panels(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        args: (&mut wgpu::CommandEncoder, OutputRenderTargetSpec, bool),
    ) -> Result<(OutputSceneViewport, usize), GpuError> {
        let (encoder, spec, is_offscreen) = args;
        let max_tex_dim = panel_host
            .context()
            .device()
            .limits()
            .max_texture_dimension_2d
            .max(1);
        let viewport = OutputSceneViewport::resolve(state, spec, max_tex_dim);
        if !is_offscreen {
            update_desktop_planes_for_output(state, &viewport);
        }
        let desktop_output = (!is_offscreen).then_some(viewport.scene_output_id);
        let dirty =
            self.sync_and_encode_shell_panels(state, panel_host, (encoder, desktop_output))?;
        Ok((viewport, dirty))
    }

    pub(super) fn prepare_frame_scene(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        encoder_and_req: (
            wgpu::CommandEncoder,
            OutputRenderTargetSpec,
            StageBRenderOptions,
            bool,
        ),
    ) -> Result<(PreparedFrameScene, wgpu::CommandEncoder), GpuError> {
        let (mut encoder, spec, options, is_offscreen_capture) = encoder_and_req;
        let now = Instant::now();
        let theme_revision = self.refresh_cached_theme(state);
        let hdr_ctx = OutputHdrFrameState::resolve(
            state,
            spec,
            is_offscreen_capture || options.exclude_capture_ui,
        );
        self.begin_frame_scene_prep(state, &hdr_ctx, spec.target_encoding);

        let is_offscreen = is_offscreen_capture || options.exclude_capture_ui;
        let (viewport, dirty_panels_encoded) =
            self.sync_viewport_and_panels(state, panel_host, (&mut encoder, spec, is_offscreen))?;
        let panel_host_ref: &MemfdPanelHost = &*panel_host;
        let ctx = panel_host_ref.context();

        let (assets, encoder) = self.sync_frame_assets(
            ctx,
            (state, encoder),
            (
                panel_host_ref.context_generation(),
                viewport.scene_scale,
                options,
                now,
                viewport.scene_output_id,
            ),
        )?;
        let tail = self.build_prepared_scene_tail(
            (ctx, state),
            panel_host_ref,
            &assets.synced,
            (spec, &viewport, theme_revision, options, now),
        );
        let scene_hdr_peak_nits = self.resolve_scene_hdr_peak_nits(
            state,
            &hdr_ctx,
            (viewport.scene_output_id, options.only_window),
        );
        let prepared = assemble_prepared_frame_scene(
            (
                now,
                theme_revision,
                dirty_panels_encoded,
                scene_hdr_peak_nits,
            ),
            (viewport, hdr_ctx),
            assets,
            tail,
        );
        Ok((prepared, encoder))
    }

    fn begin_frame_scene_prep(
        &mut self,
        state: &KylverState,
        hdr_ctx: &OutputHdrFrameState,
        target_encoding: kylver_gpu::OutputTargetEncoding,
    ) {
        self.compositor.begin_frame();
        self.backdrop_blur.begin_frame();
        self.backdrop_blur
            .set_color_target(hdr_ctx.blur_color_target());
        if !hdr_ctx.uses_hdr_scene {
            if let Some(pass) = self.hdr_output_pass.as_mut() {
                pass.tick_source_bind_group_gc();
            }
            if !hdr_ctx.is_offscreen_capture
                && target_encoding != kylver_gpu::OutputTargetEncoding::SdrDirectBypass
            {
                self.evict_output_hdr_lut(hdr_ctx.output_id.0);
            }
        }
        self.prune_live_windows_scratch(state);
    }

    pub(super) fn sync_window_decorations_into_encoder(
        &mut self,
        ctx_and_gen: (&VulkanHostContext, u64),
        state: &mut KylverState,
        encoder: wgpu::CommandEncoder,
    ) -> (bool, wgpu::CommandEncoder) {
        let (ctx, ctx_gen) = ctx_and_gen;
        let renders_before = self.decoration_host.render_count();
        self.decoration_host.install_batch_encoder(encoder);
        let updated = self.sync_window_decorations(ctx, ctx_gen, state);
        let encoded_any = self.decoration_host.render_count() != renders_before;
        let encoder = self
            .decoration_host
            .take_batch_encoder()
            .unwrap_or_else(|| {
                ctx.device()
                    .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                        label: Some("kylver-stage-b-frame-encoder"),
                    })
            });
        (updated || encoded_any, encoder)
    }

    pub(super) fn restore_prepared_scratch(
        &mut self,
        prepared: PreparedFrameScene,
        mut drawn_dmabuf_set: HashSet<ClientBufferId>,
    ) {
        drawn_dmabuf_set.clear();
        self.active_dmabuf_set_scratch = drawn_dmabuf_set;
        self.ordered_windows_scratch = prepared.ordered_windows;
        self.window_ssd_specs_scratch = prepared.window_ssd_specs;
        self.ssd_instance_scratch = prepared.ssd_instances;
        self.active_fades_scratch = prepared.active_fades;
    }
}

type PreparedSceneTail = (
    u32,
    bool,
    bool,
    Vec<OrderedVisibleWindow>,
    SyncedFrameStyle,
    HashMap<WindowId, ActiveCrossfadeDraw>,
);

fn assemble_prepared_frame_scene(
    meta: (Instant, u64, usize, f32),
    view: (OutputSceneViewport, OutputHdrFrameState),
    assets: SyncedFrameAssets,
    tail: PreparedSceneTail,
) -> PreparedFrameScene {
    let (now, theme_revision, dirty_panels_encoded, scene_hdr_peak_nits) = meta;
    let (viewport, hdr_ctx) = view;
    let (target_workspace, has_fullscreen, overview_active, ordered_windows, style, active_fades) =
        tail;
    PreparedFrameScene {
        now,
        theme_revision,
        viewport,
        hdr_ctx,
        scene_hdr_peak_nits,
        dirty_panels_encoded,
        deco_updated: assets.deco_updated,
        software_cursor_metrics: assets.software_cursor_metrics,
        wallpaper_draws: assets.wallpaper_draws,
        synced: assets.synced,
        target_workspace,
        has_fullscreen,
        overview_active,
        colors: style.colors,
        panel_specs: style.panel_specs,
        ordered_windows,
        window_ssd_specs: style.window_ssd_specs,
        ssd_instances: style.ssd_instances,
        active_fades,
    }
}

#[derive(Clone, Copy)]
struct VisibleIccQuery<'a> {
    ordered_windows: &'a [OrderedVisibleWindow],
    output_id: kylver_core::OutputId,
    multi_output: bool,
    src_origin: (f32, f32),
    src_logical_size: [f32; 2],
    only_window: Option<WindowId>,
}

fn or_rect_outside_output(rect: kylver_core::Rect, logical_size: [f32; 2]) -> bool {
    rect.x >= logical_size[0]
        || rect.x + rect.width <= 0.0
        || rect.y >= logical_size[1]
        || rect.y + rect.height <= 0.0
}

fn collect_window_and_popup_icc_digests(
    state: &KylverState,
    ordered_windows: &[OrderedVisibleWindow],
    out: &mut Vec<[u8; 32]>,
) {
    for vis in ordered_windows {
        let Some(managed) = state.windows.get(&vis.id) else {
            continue;
        };
        if let Some(wl) = managed.wl_surface() {
            collect_surface_tree_icc_digests(&wl, out);
        }
        if let ManagedWindow::Wayland(toplevel) = managed {
            for (popup, _) in PopupManager::popups_for_surface(toplevel.wl_surface()) {
                collect_surface_tree_icc_digests(popup.wl_surface(), out);
            }
        }
    }
}

fn collect_or_icc_digests(
    state: &KylverState,
    query: VisibleIccQuery<'_>,
    out: &mut Vec<[u8; 32]>,
) {
    for or_win in &state.override_redirect_windows {
        if !or_win.alive() {
            continue;
        }
        let geo = state.x11_surface_logical_rect(or_win);
        let local_rect = kylver_core::Rect::new(
            geo.x - query.src_origin.0,
            geo.y - query.src_origin.1,
            geo.width.max(1.0),
            geo.height.max(1.0),
        );
        if query.multi_output && or_rect_outside_output(local_rect, query.src_logical_size) {
            continue;
        }
        if let Some(wl) = or_win.wl_surface() {
            collect_surface_tree_icc_digests(&wl, out);
        }
    }
}

fn collect_ime_icc_digests(
    state: &KylverState,
    query: VisibleIccQuery<'_>,
    out: &mut Vec<[u8; 32]>,
) {
    if state.core.is_locked() {
        return;
    }
    let ime_popups = if query.multi_output {
        state.ime.visible_popups_for_output(query.output_id)
    } else {
        state.ime.visible_popups()
    };
    for popup in ime_popups {
        collect_surface_tree_icc_digests(popup.surface.wl_surface(), out);
    }
}

fn collect_layer_icc_digests(
    state: &KylverState,
    output_id: kylver_core::OutputId,
    out: &mut Vec<[u8; 32]>,
) {
    if state.core.is_locked() {
        return;
    }
    let has_fullscreen = state.core.has_fullscreen_on_output(output_id);
    for record in state.layer_shell.mapped_surfaces_for_output(output_id) {
        if !record.is_visible(has_fullscreen) || !record.wl_surface.alive() {
            continue;
        }
        collect_surface_tree_icc_digests(&record.wl_surface, out);
        for (popup, _) in PopupManager::popups_for_surface(&record.wl_surface) {
            let popup_wl = popup.wl_surface();
            if popup_wl.alive() {
                collect_surface_tree_icc_digests(popup_wl, out);
            }
        }
    }
}

fn collect_auxiliary_icc_digests(
    state: &KylverState,
    query: VisibleIccQuery<'_>,
    out: &mut Vec<[u8; 32]>,
) {
    if query.only_window.is_none() {
        collect_layer_icc_digests(state, query.output_id, out);
        collect_or_icc_digests(state, query, out);
        collect_ime_icc_digests(state, query, out);
        if let Some(ref dnd_icon) = state.dnd_icon
            && dnd_icon.surface.alive()
        {
            collect_surface_tree_icc_digests(&dnd_icon.surface, out);
        }
    }
    if let CursorImageStatus::Surface(ref cursor_surface) = state.cursor_status
        && cursor_surface.alive()
    {
        collect_surface_tree_icc_digests(cursor_surface, out);
    }
}

fn visible_icc_digests(state: &KylverState, query: VisibleIccQuery<'_>) -> Vec<[u8; 32]> {
    let mut digests = Vec::new();
    collect_window_and_popup_icc_digests(state, query.ordered_windows, &mut digests);
    collect_auxiliary_icc_digests(state, query, &mut digests);
    digests
}

pub(super) fn sync_icc_digests(
    compositor: &mut kylver_gpu::SceneCompositor,
    ctx: &VulkanHostContext,
    state: &KylverState,
    digests: impl IntoIterator<Item = [u8; 32]>,
) {
    for digest in digests {
        if !compositor.has_icc_profile(digest)
            && let Some(compiled) = state.color_management.icc_profile_ref(digest)
        {
            upload_compiled_icc_profile(compositor, ctx, digest, &compiled);
        }
    }
}

pub(super) fn collect_surface_tree_icc_digests(root: &WlSurface, out: &mut Vec<[u8; 32]>) {
    use smithay::wayland::compositor::{TraversalAction, with_surface_tree_downward};
    with_surface_tree_downward(
        root,
        (),
        |_, _, ()| TraversalAction::DoChildren(()),
        |_, states, ()| {
            if let Some(meta) =
                crate::color_management::surface_color_description_from_states(states)
                    .and_then(|d| d.icc)
                && !out.contains(&meta.digest)
            {
                out.push(meta.digest);
            }
        },
        |_, _, ()| true,
    );
}

#[cfg(test)]
pub(crate) fn visible_surface_icc_digests(
    state: &KylverState,
    output_id: kylver_core::OutputId,
    only_window: Option<WindowId>,
) -> Vec<[u8; 32]> {
    let mut ordered_windows = Vec::new();
    let mut seen = HashSet::new();
    let logical = state.outputs.get(output_id).map_or_else(
        || {
            let sz = state.core.output_size();
            kylver_core::Rect::new(0.0, 0.0, sz.width.max(1) as f32, sz.height.max(1) as f32)
        },
        |o| o.logical_rect,
    );
    let target_workspace = state
        .core
        .output(output_id)
        .map_or_else(|| state.core.active_workspace(), |o| o.active_workspace);
    collect_visible_windows_for_output_into(
        state,
        VisibleWindowQuery {
            output_id,
            target_workspace,
            logical_origin: (logical.x, logical.y),
            only_window,
        },
        &mut ordered_windows,
        &mut seen,
    );
    visible_icc_digests(
        state,
        VisibleIccQuery {
            ordered_windows: &ordered_windows,
            output_id,
            multi_output: state.outputs.len() > 1,
            src_origin: (logical.x, logical.y),
            src_logical_size: [logical.width, logical.height],
            only_window,
        },
    )
}

fn upload_compiled_icc_profile(
    compositor: &mut kylver_gpu::SceneCompositor,
    ctx: &VulkanHostContext,
    digest: [u8; 32],
    compiled: &kylver_core::hdr::icc::CompiledIccProfile,
) {
    use kylver_core::hdr::icc::IccTransform;
    use kylver_gpu::{IccProfilePayload, IccProfileUpload};
    let result = match compiled.transform() {
        IccTransform::MatrixTrc(mt) => {
            let bytes = mt.pack_trc_rgba16f_bytes();
            compositor.upload_icc_profile(
                ctx,
                IccProfileUpload {
                    digest,
                    payload: IccProfilePayload::MatrixTrc {
                        trc_len: kylver_gpu::ICC_TRC_TABLE_LEN,
                        trc_rgba16f_bytes: &bytes,
                    },
                },
            )
        }
        IccTransform::Lut3d(lut) => {
            let bytes = lut.pack_3d_rgba16f_bytes();
            compositor.upload_icc_profile(
                ctx,
                IccProfileUpload {
                    digest,
                    payload: IccProfilePayload::Lut3d {
                        lut_size: lut.size() as u32,
                        lut_rgba16f_bytes: &bytes,
                    },
                },
            )
        }
    };
    if let Err(err) = result {
        tracing::warn!(%err, "failed to upload client ICC profile to GPU cache");
    }
}

fn fill_active_backdrop_keys(
    active_keys: &mut HashSet<BackdropCacheKey>,
    output_id_raw: u32,
    panel_specs: &[PanelDrawSpec],
    ordered_windows: &[OrderedVisibleWindow],
    has_layer_underlay: bool,
) {
    active_keys.clear();
    active_keys.extend(panel_specs.iter().flat_map(|p| {
        p.blur_regions
            .iter()
            .enumerate()
            .filter(|(_, br)| panel_needs_backdrop(br))
            .map(move |(idx, _)| {
                BackdropCacheKey::with_region(output_id_raw, p.panel_id.0, idx as u32)
            })
    }));
    for win in ordered_windows {
        if super::layer_surfaces::uses_tier2_window_backdrop(win.floating, has_layer_underlay)
            && !win.in_overview
            && win.transparency.blur_enabled
            && win.transparency.blur_px > 0
        {
            active_keys.insert(BackdropCacheKey::with_region(
                output_id_raw,
                super::types::window_backdrop_panel_id(win.id),
                0,
            ));
        }
    }
}

#[cfg(test)]
mod layer_shell_backdrop_tests {
    use super::*;
    use kylver_core::{Rect, Size, WindowPose};

    #[test]
    fn fill_active_backdrop_keys_routes_tiled_blurred_window_when_underlay_mapped() {
        let win = OrderedVisibleWindow {
            id: WindowId(11),
            pose: WindowPose {
                rect: Rect::new(0.0, 0.0, 800.0, 600.0),
                ..WindowPose::default()
            },
            committed_size: Size::new(800, 600),
            floating: false,
            fullscreen: false,
            in_overview: false,
            outgoing: false,
            transparency: kylver_core::rules::EffectiveWindowTransparency {
                ruled: true,
                opacity_multiplier: 0.8,
                blur_enabled: true,
                blur_px: 12,
                native_source: kylver_core::rules::NativeTransparencySource::None,
                fullscreen_exempted: false,
            },
            compositor_blur_overrides_client: true,
        };
        let mut keys = HashSet::new();
        fill_active_backdrop_keys(&mut keys, 1, &[], std::slice::from_ref(&win), false);
        assert!(keys.is_empty());

        fill_active_backdrop_keys(&mut keys, 1, &[], std::slice::from_ref(&win), true);
        let expected = BackdropCacheKey::with_region(
            1,
            super::super::types::window_backdrop_panel_id(WindowId(11)),
            0,
        );
        assert!(keys.contains(&expected));
    }
}
