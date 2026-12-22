// SPDX-License-Identifier: MIT

//! Stage 1 frame preparation for Stage B output rendering: theme refresh, asset & surface
//! sync, visible-window collection, SSD spec synthesis, and scratch buffer lifecycle.

use std::{
    collections::{HashMap, HashSet},
    time::Instant,
};

use kylver_core::{DecorationStyle, WindowId};
use kylver_gpu::{BackdropCacheKey, ClientBufferId, GpuError, MemfdPanelHost, VulkanHostContext};
use kylver_ssd::{SsdMetrics, SsdWindowSpec};
use rune::render::Instance;
use smithay::input::pointer::{CursorIcon, CursorImageStatus};

use crate::{
    cursor_theme::ssd_cursor_to_cursor_icon,
    ssd_input::{SsdCursorIcon, build_ssd_window_spec_with_policy},
    state::KylverState,
};

use super::{
    StageBSceneHost,
    backdrop::panel_needs_backdrop,
    cursor::scale_to_scale_120,
    hdr_resolve::{OutputHdrFrameState, compute_scene_hdr_peak_nits},
    output_viewport::OutputSceneViewport,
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
    wallpaper_draws: Vec<(ClientBufferId, f32)>,
    synced: SyncedSurfaceBuffers,
}

pub(super) struct PreparedFrameScene {
    pub(super) now: Instant,
    pub(super) theme_revision: u64,
    pub(super) viewport: OutputSceneViewport,
    pub(super) hdr_ctx: OutputHdrFrameState,
    pub(super) scene_hdr_peak_nits: f32,
    pub(super) dirty_panels_encoded: usize,
    pub(super) software_cursor_metrics: Option<(u32, u32, i32, i32)>,
    pub(super) wallpaper_draws: Vec<(ClientBufferId, f32)>,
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
        let mut live_ids = std::mem::take(&mut self.live_ids_scratch);
        live_ids.clear();
        live_ids.extend(
            state
                .windows
                .keys()
                .copied()
                .chain(state.core.window_order().iter().copied())
                .chain(state.core.stashed_window_order().iter().copied()),
        );
        self.prune_closed_windows(&live_ids);
        live_ids.clear();
        self.live_ids_scratch = live_ids;
    }

    fn sync_window_ssd_spec_entry(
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
        let has_luau_overlay = self
            .window_decorations
            .get(&win_id)
            .and_then(|p| p.overlay)
            .is_some();
        let use_ssd_builder = match spec.style {
            DecorationStyle::FloatingTitlebar | DecorationStyle::TabStrip => !item.in_overview,
            DecorationStyle::TilingBorder => !has_luau_overlay && !item.in_overview,
            DecorationStyle::None => false,
        };
        let Some((_, ref tokens, _)) = self.cached_theme else {
            unreachable!("cached_theme was populated before sync_window_ssd_spec_entry");
        };
        let pending_draw = if use_ssd_builder {
            let (instances, content_revision) =
                self.ssd_builder
                    .sync_window_with_revision(&spec, tokens, theme_revision);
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
        ordered_windows: &[OrderedVisibleWindow],
        options: StageBRenderOptions,
    ) {
        if options.only_window.is_some() || options.exclude_capture_ui {
            return;
        }
        let mut active_keys: HashSet<BackdropCacheKey> = panel_specs
            .iter()
            .flat_map(|p| {
                p.blur_regions
                    .iter()
                    .enumerate()
                    .filter(|(_, br)| panel_needs_backdrop(br))
                    .map(move |(idx, _)| {
                        BackdropCacheKey::with_region(output_id_raw, p.panel_id.0, idx as u32)
                    })
            })
            .collect();
        for win in ordered_windows {
            if win.floating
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
        let evicted = self.backdrop_blur.retain_cached_panels(|key| {
            key.output_id != output_id_raw || active_keys.contains(&key)
        });
        for key in evicted {
            let _ = self
                .compositor
                .evict_texture(kylver_gpu::SceneTextureKey::CachedBackdrop(key));
        }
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
        state: &mut KylverState,
        asset_args: (
            u64,
            f32,
            StageBRenderOptions,
            Instant,
            kylver_core::OutputId,
        ),
    ) -> Result<SyncedFrameAssets, GpuError> {
        let (ctx_gen, scene_scale, options, now, output) = asset_args;
        let software_cursor_metrics =
            self.upload_frame_software_cursor(ctx, state, (options.include_cursor, scene_scale))?;
        self.ssd_builder.set_scale(scene_scale);
        let _ = self.sync_window_decorations(ctx, ctx_gen, state);
        let wallpaper_draws = if options.only_window.is_none() {
            self.upload_active_wallpaper_layers(ctx, state, output)
        } else {
            Vec::new()
        };
        let synced = self.sync_surface_buffers_with_extra(ctx, state, options.only_window);
        self.update_window_snapshots(state, &synced, now);
        self.prune_expired_crossfades(now);
        Ok(SyncedFrameAssets {
            software_cursor_metrics,
            wallpaper_draws,
            synced,
        })
    }

    fn collect_prepared_windows_and_icc(
        &mut self,
        ctx: &VulkanHostContext,
        state: &KylverState,
        viewport: &OutputSceneViewport,
        only_window: Option<WindowId>,
    ) -> (u32, bool, Vec<OrderedVisibleWindow>) {
        let collected = self.collect_prepared_windows(state, viewport, only_window);
        self.sync_visible_icc_profiles(ctx, state, &collected.2);
        collected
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

    fn sync_visible_icc_profiles(
        &mut self,
        ctx: &VulkanHostContext,
        state: &KylverState,
        ordered_windows: &[OrderedVisibleWindow],
    ) {
        if !state.color_management.has_icc_profiles() {
            return;
        }
        for digest in visible_icc_digests(state, ordered_windows) {
            if !self.compositor.has_icc_profile(digest)
                && let Some(compiled) = state.color_management.icc_profile_ref(digest)
            {
                upload_compiled_icc_profile(&mut self.compositor, ctx, digest, &compiled);
            }
        }
    }

    pub(super) fn prepare_frame_scene(
        &mut self,
        state: &mut KylverState,
        panel_host: &mut MemfdPanelHost,
        encoder_and_req: (
            &mut wgpu::CommandEncoder,
            OutputRenderTargetSpec,
            StageBRenderOptions,
            bool,
        ),
    ) -> Result<PreparedFrameScene, GpuError> {
        let (encoder, spec, options, is_offscreen_capture) = encoder_and_req;
        let now = Instant::now();
        let theme_revision = self.refresh_cached_theme(state);
        let hdr_ctx = OutputHdrFrameState::resolve(
            state,
            spec,
            is_offscreen_capture || options.exclude_capture_ui,
        );
        self.compositor.begin_frame();
        self.backdrop_blur.begin_frame();
        self.backdrop_blur
            .set_color_target(hdr_ctx.blur_color_target());
        self.prune_live_windows_scratch(state);

        let dirty_panels_encoded = self.sync_and_encode_shell_panels(state, panel_host, encoder)?;
        let panel_host_ref: &MemfdPanelHost = &*panel_host;
        let ctx = panel_host_ref.context();
        let max_tex_dim = ctx.device().limits().max_texture_dimension_2d.max(1);
        let viewport = OutputSceneViewport::resolve(state, spec, max_tex_dim);

        let assets = self.sync_frame_assets(
            ctx,
            state,
            (
                panel_host_ref.context_generation(),
                viewport.scene_scale,
                options,
                now,
                viewport.scene_output_id,
            ),
        )?;

        let (target_workspace, has_fullscreen, ordered_windows) =
            self.collect_prepared_windows_and_icc(ctx, state, &viewport, options.only_window);
        let overview_active = state.core.is_overview_active()
            && viewport.scene_output_id == state.core.focused_output();
        let style = self.build_ssd_specs_and_panels(
            state,
            panel_host_ref,
            (
                &ordered_windows,
                &viewport,
                theme_revision,
                has_fullscreen,
                options,
            ),
        );
        self.prune_stale_output_backdrops(
            spec.output_id.0,
            &style.panel_specs,
            &ordered_windows,
            options,
        );
        let active_fades = self.collect_active_fades(&ordered_windows, now);
        let scene_hdr_peak_nits = if hdr_ctx.uses_hdr_scene {
            compute_scene_hdr_peak_nits(state, &hdr_ctx, options.only_window)
        } else {
            hdr_ctx.capture_sdr_white_nits
        };

        Ok(PreparedFrameScene {
            now,
            theme_revision,
            viewport,
            hdr_ctx,
            scene_hdr_peak_nits,
            dirty_panels_encoded,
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
        })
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

fn visible_icc_digests(
    state: &KylverState,
    ordered_windows: &[OrderedVisibleWindow],
) -> Vec<[u8; 32]> {
    let mut digests = Vec::new();
    for vis in ordered_windows {
        if let Some(wl) = state.windows.get(&vis.id).and_then(|m| m.wl_surface()) {
            collect_surface_tree_icc_digests(&wl, &mut digests);
        }
    }
    digests
}

fn collect_surface_tree_icc_digests(
    root: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
    out: &mut Vec<[u8; 32]>,
) {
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
