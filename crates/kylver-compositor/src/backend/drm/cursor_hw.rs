// SPDX-License-Identifier: MIT

use kylver_core::Rect;
use kylver_gpu::{
    HardwareCursorCandidate, HardwareCursorCaps, OutputTransform, evaluate_hardware_cursor,
};
use smithay::{
    backend::{
        allocator::Fourcc,
        drm::{DrmDeviceFd, PlaneInfo, PlaneState},
    },
    input::pointer::{CursorIcon, CursorImageStatus},
    reexports::{
        drm::{
            buffer::Buffer as DrmBuffer,
            control::{Device as ControlDevice, crtc, dumbbuffer::DumbBuffer, framebuffer, plane},
        },
        wayland_server::Resource,
    },
    utils::{Buffer as BufferCoords, Size as SmithaySize, Transform},
};
use tracing::{debug, warn};

use super::{
    cursor_plan::{
        AtomicCursorAppliedState, AtomicCursorPlaneSpec, AtomicCursorPlaneTracker,
        CursorStatusClassifyInput, DrmCursorPlaneAtomicProps, HardwareCursorPlan,
        NamedCursorUpload, atomic_cursor_has_pending_update, build_atomic_cursor_plane_state,
        classify_cursor_status, cursor_plane_origin, downgrade_cursor_transform_support,
        plan_hardware_cursor, submit_drm_cursor_plane_move, sync_cursor_theme_for_generation,
    },
    cursor_sync::{
        CursorHdrEncoding, CursorHdrUploadKey, CursorPackSpec, inspect_cursor_surface_spec,
        pack_argb8888_premul_cursor_hdr, pointer_obstructed_above_windows,
    },
    transforms::{
        BufferHotspotTransform, LogicalPointTransform, PlaneTransformPlan,
        map_buffer_hotspot_for_transform, map_point_logical_to_physical,
        resolve_plane_transform_for_buffer,
    },
};
use crate::{
    backend::scene::{
        CURSOR_HEIGHT, CURSOR_WIDTH, ShmCursorSurfaceKey, inspect_shm_cursor_surface,
        read_shm_cursor_argb8888_premul,
    },
    cursor_theme::{CursorSprite, CursorThemeCache, ssd_cursor_to_cursor_icon},
    ssd_input::SsdCursorIcon,
    state::KylverState,
};

struct CursorDumbBuffer {
    buffer: DumbBuffer,
    fb: framebuffer::Handle,
    width: u32,
    height: u32,
    drm_fd: DrmDeviceFd,
}

impl Drop for CursorDumbBuffer {
    fn drop(&mut self) {
        if let Err(err) = self.drm_fd.destroy_framebuffer(self.fb) {
            warn!(fb = ?self.fb, error = %err, "failed to destroy hardware cursor DRM framebuffer");
        }
        if let Err(err) = self.drm_fd.destroy_dumb_buffer(self.buffer) {
            warn!(error = %err, "failed to destroy hardware cursor DRM dumb buffer");
        }
    }
}

pub(super) struct DrmHardwareCursorConfig<'a> {
    pub(super) drm_fd: DrmDeviceFd,
    pub(super) crtc: crtc::Handle,
    pub(super) cursor_size: SmithaySize<u32, BufferCoords>,
    pub(super) cursor_plane_info: Option<&'a PlaneInfo>,
    pub(super) atomic_move_props: DrmCursorPlaneAtomicProps,
    pub(super) supported_transforms: Vec<OutputTransform>,
    pub(super) is_legacy: bool,
}

#[derive(Debug, Clone)]
pub(super) struct OutputCursorSyncSpec {
    pub(super) ssd_cursor: SsdCursorIcon,
    pub(super) pointer_on_this_output: bool,
    pub(super) logical_rect: Rect,
    pub(super) physical_size: (u32, u32),
    pub(super) scale_120: u32,
    pub(super) output_transform: OutputTransform,
    pub(super) hdr_encoding: CursorHdrEncoding,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum CursorUploadSource {
    Named(CursorIcon),
    ClientShm(ShmCursorSurfaceKey),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct CursorUploadKey {
    source: CursorUploadSource,
    scale_120: u32,
    pre_rotate: OutputTransform,
    hdr: CursorHdrUploadKey,
}

#[derive(Clone, Copy)]
struct CursorUploadParams<'a> {
    scale_120: u32,
    pre_rotate: OutputTransform,
    hdr_encoding: &'a CursorHdrEncoding,
}

const CURSOR_SLOT_COUNT: usize = 3;

pub(super) struct DrmHardwareCursor {
    drm_fd: DrmDeviceFd,
    crtc: crtc::Handle,
    cursor_plane: Option<plane::Handle>,
    atomic_move_props: DrmCursorPlaneAtomicProps,
    supported_transforms: Vec<OutputTransform>,
    is_legacy: bool,
    caps: HardwareCursorCaps,
    storage: [Option<CursorDumbBuffer>; CURSOR_SLOT_COUNT],
    active_slot: usize,
    cursor_theme: CursorThemeCache,
    cursor_generation: u64,
    uploaded_scale_120: u32,
    uploaded_key: Option<CursorUploadKey>,
    uploaded_size: (u32, u32),
    uploaded_hotspot: (i32, i32),
    pub(super) tracker: AtomicCursorPlaneTracker,
    pub(super) move_pending: bool,
    applied_legacy_hotspot: Option<(i32, i32)>,
    pub(super) last_applied_atomic: Option<AtomicCursorAppliedState>,
    presented_atomic_fb: Option<framebuffer::Handle>,
    queued_atomic_fb: Option<framebuffer::Handle>,
    target_pos: (i32, i32),
    target_hotspot: (i32, i32),
    target_transform: Transform,
}

impl DrmHardwareCursor {
    pub(super) fn new(cfg: DrmHardwareCursorConfig<'_>) -> Self {
        let supports_argb8888 =
            cursor_plane_supports_argb8888(cfg.cursor_plane_info, cfg.cursor_size);
        let caps = HardwareCursorCaps {
            max_width: cfg.cursor_size.w,
            max_height: cfg.cursor_size.h,
            supports_argb8888,
        };
        let mut cursor = Self {
            drm_fd: cfg.drm_fd,
            crtc: cfg.crtc,
            cursor_plane: cfg.cursor_plane_info.map(|info| info.handle),
            atomic_move_props: cfg.atomic_move_props,
            supported_transforms: cfg.supported_transforms,
            is_legacy: cfg.is_legacy,
            caps,
            storage: [None, None, None],
            active_slot: 0,
            cursor_theme: CursorThemeCache::from_env(),
            cursor_generation: u64::MAX,
            uploaded_scale_120: 0,
            uploaded_key: None,
            uploaded_size: (
                u32::try_from(CURSOR_WIDTH.max(1)).unwrap_or(16),
                u32::try_from(CURSOR_HEIGHT.max(1)).unwrap_or(22),
            ),
            uploaded_hotspot: (0, 0),
            tracker: AtomicCursorPlaneTracker::default(),
            move_pending: false,
            applied_legacy_hotspot: None,
            last_applied_atomic: None,
            presented_atomic_fb: None,
            queued_atomic_fb: None,
            target_pos: (0, 0),
            target_hotspot: (0, 0),
            target_transform: Transform::Normal,
        };
        cursor.reinitialize();
        cursor
    }

    fn allocate_cursor_slot(&self, size: (u32, u32)) -> Option<CursorDumbBuffer> {
        let buffer = match self.drm_fd.create_dumb_buffer(size, Fourcc::Argb8888, 32) {
            Ok(buf) => buf,
            Err(err) => {
                warn!(
                    width = size.0,
                    height = size.1,
                    error = %err,
                    "failed to create DRM hardware cursor dumb buffer"
                );
                return None;
            }
        };
        let fb = match ControlDevice::add_framebuffer(&self.drm_fd, &buffer, 32, 32) {
            Ok(fb) => fb,
            Err(err) => {
                warn!(
                    error = %err,
                    "failed to register ARGB8888 DRM framebuffer for hardware cursor"
                );
                let _ = self.drm_fd.destroy_dumb_buffer(buffer);
                return None;
            }
        };
        Some(CursorDumbBuffer {
            buffer,
            fb,
            width: size.0,
            height: size.1,
            drm_fd: self.drm_fd.clone(),
        })
    }

    fn upload_named_icon(
        &mut self,
        icon: CursorIcon,
        params: CursorUploadParams<'_>,
    ) -> NamedCursorUpload {
        let key = CursorUploadKey {
            source: CursorUploadSource::Named(icon),
            scale_120: params.scale_120,
            pre_rotate: params.pre_rotate,
            hdr: params.hdr_encoding.upload_key(),
        };
        if self.is_cached_upload(&key) {
            return NamedCursorUpload::Uploaded {
                width: self.uploaded_size.0,
                height: self.uploaded_size.1,
                hotspot_x: self.uploaded_hotspot.0,
                hotspot_y: self.uploaded_hotspot.1,
            };
        }

        let sprite = self.load_transformed_sprite(icon, params.scale_120, params.pre_rotate);
        self.commit_uploaded_sprite(&sprite, key, params.hdr_encoding)
    }

    fn build_client_shm_sprite(
        surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
        shm_key: &ShmCursorSurfaceKey,
        pre_rotate: OutputTransform,
    ) -> Option<CursorSprite> {
        let (w, h, pixels) = read_shm_cursor_argb8888_premul(surface)?;
        let mut sprite = CursorSprite::from_argb8888_premul((w, h), shm_key.hotspot, pixels);
        if shm_key.scale_factor > 1 {
            let scaled_w = shm_key.width.saturating_mul(shm_key.scale_factor);
            let scaled_h = shm_key.height.saturating_mul(shm_key.scale_factor);
            sprite = sprite.scaled_nearest_integer(shm_key.scale_factor);
            if sprite.width != scaled_w || sprite.height != scaled_h {
                return None;
            }
        }
        if pre_rotate != OutputTransform::Normal {
            sprite = sprite.transformed(pre_rotate);
        }
        Some(sprite)
    }

    fn upload_client_shm_surface(
        &mut self,
        surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
        shm_key: ShmCursorSurfaceKey,
        params: CursorUploadParams<'_>,
    ) -> Option<(u32, u32, i32, i32, bool, bool)> {
        let key = CursorUploadKey {
            source: CursorUploadSource::ClientShm(shm_key.clone()),
            scale_120: params.scale_120,
            pre_rotate: params.pre_rotate,
            hdr: params.hdr_encoding.upload_key(),
        };
        if self.is_cached_upload(&key) {
            return Some((
                self.uploaded_size.0,
                self.uploaded_size.1,
                self.uploaded_hotspot.0,
                self.uploaded_hotspot.1,
                true,
                true,
            ));
        }

        let scaled_w = shm_key.width.saturating_mul(shm_key.scale_factor);
        let scaled_h = shm_key.height.saturating_mul(shm_key.scale_factor);
        let (final_w, final_h) = if params.pre_rotate.swaps_axes() {
            (scaled_h, scaled_w)
        } else {
            (scaled_w, scaled_h)
        };
        if final_w > self.caps.max_width || final_h > self.caps.max_height {
            return None;
        }

        let sprite = Self::build_client_shm_sprite(surface, &shm_key, params.pre_rotate)?;
        match self.commit_uploaded_sprite(&sprite, key, params.hdr_encoding) {
            NamedCursorUpload::Uploaded {
                width,
                height,
                hotspot_x,
                hotspot_y,
            } => Some((width, height, hotspot_x, hotspot_y, true, true)),
            NamedCursorUpload::Oversized { .. } | NamedCursorUpload::Unavailable => None,
        }
    }

    fn commit_uploaded_sprite(
        &mut self,
        sprite: &CursorSprite,
        key: CursorUploadKey,
        hdr_encoding: &CursorHdrEncoding,
    ) -> NamedCursorUpload {
        if sprite.width > self.caps.max_width || sprite.height > self.caps.max_height {
            return NamedCursorUpload::Oversized {
                width: sprite.width,
                height: sprite.height,
                hotspot_x: sprite.hotspot_x,
                hotspot_y: sprite.hotspot_y,
            };
        }

        let Some(target_slot) = self.select_upload_slot() else {
            return NamedCursorUpload::Unavailable;
        };
        if !self.pack_sprite_into_slot(target_slot, sprite, &key, hdr_encoding) {
            return NamedCursorUpload::Unavailable;
        }

        self.active_slot = target_slot;
        self.uploaded_scale_120 = key.scale_120;
        self.uploaded_key = Some(key);
        self.uploaded_size = (sprite.width, sprite.height);
        self.uploaded_hotspot = (sprite.hotspot_x, sprite.hotspot_y);
        self.applied_legacy_hotspot = None;
        NamedCursorUpload::Uploaded {
            width: sprite.width,
            height: sprite.height,
            hotspot_x: sprite.hotspot_x,
            hotspot_y: sprite.hotspot_y,
        }
    }

    fn is_cached_upload(&self, key: &CursorUploadKey) -> bool {
        self.uploaded_key.as_ref() == Some(key)
            && self.uploaded_scale_120 == key.scale_120
            && self.storage[self.active_slot].is_some()
    }

    fn load_transformed_sprite(
        &mut self,
        icon: CursorIcon,
        scale_120: u32,
        pre_rotate: OutputTransform,
    ) -> CursorSprite {
        let base_sprite = self.cursor_theme.get_for_scale(icon, scale_120).clone();
        if pre_rotate == OutputTransform::Normal {
            base_sprite
        } else {
            base_sprite.transformed(pre_rotate)
        }
    }

    fn select_upload_slot(&self) -> Option<usize> {
        select_cursor_upload_slot(
            self.active_slot,
            std::array::from_fn(|idx| self.storage[idx].as_ref().map(|s| s.fb)),
            self.protected_atomic_fbs(),
            self.uploaded_key.is_some() || self.tracker.plane_attached,
        )
    }

    fn protected_atomic_fbs(&self) -> (Option<framebuffer::Handle>, Option<framebuffer::Handle>) {
        if self.is_legacy {
            return (None, None);
        }
        (self.presented_atomic_fb, self.queued_atomic_fb)
    }

    fn pack_sprite_into_slot(
        &mut self,
        target_slot: usize,
        sprite: &CursorSprite,
        key: &CursorUploadKey,
        hdr_encoding: &CursorHdrEncoding,
    ) -> bool {
        let Some(slot) = self.storage[target_slot].as_mut() else {
            return false;
        };
        let pack_spec = CursorPackSpec {
            src_w: sprite.width,
            src_h: sprite.height,
            dst_w: slot.width,
            dst_h: slot.height,
            dst_pitch: slot.buffer.pitch(),
        };
        let pack_res = match self.drm_fd.map_dumb_buffer(&mut slot.buffer) {
            Ok(mut mapping) => pack_argb8888_premul_cursor_hdr(
                &sprite.argb8888_premul,
                &mut mapping,
                pack_spec,
                hdr_encoding,
            ),
            Err(err) => Err(format!("map_dumb_buffer failed: {err}")),
        };
        if let Err(err) = pack_res {
            warn!(
                source = ?key.source,
                scale_120 = key.scale_120,
                pre_rotate = ?key.pre_rotate,
                error = %err,
                "failed to upload cursor sprite into ARGB8888 dumb buffer"
            );
            return false;
        }
        true
    }

    pub(super) fn invalidate_for_live_modeset(&mut self) {
        if self.storage.iter().all(Option::is_none) {
            self.reinitialize();
            return;
        }
        self.uploaded_key = None;
        self.uploaded_scale_120 = 0;
        self.applied_legacy_hotspot = None;
        self.last_applied_atomic = None;
    }

    pub(super) fn reinitialize(&mut self) {
        let prev_atomic_attached = !self.is_legacy && self.tracker.plane_attached;
        self.release();
        self.tracker.plane_attached = prev_atomic_attached;

        if !self.check_default_cursor_caps() {
            self.tracker.available = false;
            return;
        }

        let size = (self.caps.max_width, self.caps.max_height);
        let Some(slot0) = self.allocate_cursor_slot(size) else {
            self.tracker.available = false;
            return;
        };
        let slot1 = self.allocate_cursor_slot(size);
        let slot2 = slot1.as_ref().and_then(|_| self.allocate_cursor_slot(size));
        self.storage = [Some(slot0), slot1, slot2];
        self.active_slot = 0;

        let default_hdr = CursorHdrEncoding::default();
        let default_params = CursorUploadParams {
            scale_120: 120,
            pre_rotate: OutputTransform::Normal,
            hdr_encoding: &default_hdr,
        };
        if !matches!(
            self.upload_named_icon(CursorIcon::Default, default_params),
            NamedCursorUpload::Uploaded { .. }
        ) {
            self.storage = [None, None, None];
            self.tracker.available = false;
            return;
        }
        self.tracker.mark_ready();
        self.applied_legacy_hotspot = None;
    }

    fn check_default_cursor_caps(&mut self) -> bool {
        let default_sprite = self.cursor_theme.get(CursorIcon::Default).clone();
        let default_probe = HardwareCursorCandidate {
            width: default_sprite.width,
            height: default_sprite.height,
            hotspot_x: default_sprite.hotspot_x,
            hotspot_y: default_sprite.hotspot_y,
            x: 0,
            y: 0,
            visible: true,
            is_argb8888: true,
        };
        if !evaluate_hardware_cursor(&self.caps, &default_probe) {
            debug!(
                caps = ?self.caps,
                "DRM hardware cursor plane unavailable or incompatible with default sprite; using software cursor"
            );
            return false;
        }
        if !self.is_legacy && self.cursor_plane.is_none() {
            debug!(
                "atomic DRM surface exposes no DRM_PLANE_TYPE_CURSOR plane; using software cursor"
            );
            return false;
        }
        true
    }

    pub(super) fn release(&mut self) {
        if self.is_legacy && self.tracker.plane_attached {
            let _ = legacy_clear_cursor(&self.drm_fd, self.crtc);
        }
        self.storage = [None, None, None];
        self.active_slot = 0;
        self.cursor_generation = u64::MAX;
        self.uploaded_scale_120 = 0;
        self.uploaded_key = None;
        self.applied_legacy_hotspot = None;
        self.last_applied_atomic = None;
        self.presented_atomic_fb = None;
        self.queued_atomic_fb = None;
        self.target_transform = Transform::Normal;
        self.move_pending = false;
        self.tracker.reset_after_pause();
    }

    pub(super) fn is_available(&self) -> bool {
        self.tracker.available
            && self.storage[self.active_slot].is_some()
            && self.uploaded_key.is_some()
    }

    pub(super) fn is_active(&self) -> bool {
        self.is_available() && self.tracker.is_active()
    }

    pub(super) fn hide(&mut self) {
        self.tracker.set_active(false);
        self.move_pending = false;
        self.target_transform = Transform::Normal;
        if self.is_legacy && self.tracker.plane_attached {
            if let Err(err) = legacy_clear_cursor(&self.drm_fd, self.crtc) {
                debug!(error = %err, "failed to clear legacy DRM hardware cursor");
            }
            self.tracker.plane_attached = false;
            self.applied_legacy_hotspot = None;
        }
    }

    pub(super) fn sync_for_output(&mut self, state: &KylverState, spec: OutputCursorSyncSpec) {
        self.sync_theme_generation(state);
        if !spec.pointer_on_this_output {
            self.hide();
            return;
        }

        let transform_plan = self.resolve_transform_plan(spec.output_transform);
        let ctx = resolve_cursor_policy(state, spec.ssd_cursor);
        let upload_params = CursorUploadParams {
            scale_120: spec.scale_120,
            pre_rotate: transform_plan.pre_rotate,
            hdr_encoding: &spec.hdr_encoding,
        };
        let (named_spec, named_upload_ok) = self.upload_named_if_needed(&ctx, upload_params);
        let surface_info = self.upload_client_surface_if_needed(&ctx, upload_params);

        let source = classify_cursor_status(
            &ctx.effective_status,
            CursorStatusClassifyInput {
                force_default_cursor: ctx.force_default_cursor,
                pointer_locked: ctx.pointer_locked,
                named_spec,
                surface_info,
            },
        );
        let pointer_pos = map_pointer_for_output(state, &spec);
        let plan = plan_hardware_cursor(
            &self.caps,
            self.is_available() && named_upload_ok,
            source,
            pointer_pos,
        );
        self.apply_cursor_plan(plan, transform_plan.kms_transform);
    }

    fn sync_theme_generation(&mut self, state: &KylverState) {
        if sync_cursor_theme_for_generation(
            &mut self.cursor_theme,
            &mut self.cursor_generation,
            state.cursor_generation(),
            state.effective_cursor_config(),
        ) {
            self.uploaded_key = None;
            self.uploaded_scale_120 = 0;
            self.applied_legacy_hotspot = None;
        }
    }

    fn resolve_transform_plan(&self, output_transform: OutputTransform) -> PlaneTransformPlan {
        if self.is_legacy {
            PlaneTransformPlan {
                kms_transform: Transform::Normal,
                pre_rotate: output_transform,
            }
        } else {
            resolve_plane_transform_for_buffer(
                OutputTransform::Normal,
                output_transform,
                &self.supported_transforms,
            )
        }
    }

    fn upload_named_if_needed(
        &mut self,
        ctx: &ResolvedCursorPolicy,
        params: CursorUploadParams<'_>,
    ) -> (Option<(u32, u32, i32, i32)>, bool) {
        let Some(icon) = ctx.named_icon_to_upload() else {
            return (None, true);
        };
        unpack_named_cursor_upload(self.upload_named_icon(icon, params))
    }

    fn try_upload_shm_cursor_surface(
        &mut self,
        surface: &smithay::reexports::wayland_server::protocol::wl_surface::WlSurface,
        params: CursorUploadParams<'_>,
    ) -> Option<(u32, u32, i32, i32, bool, bool)> {
        let shm_key = inspect_shm_cursor_surface(surface, params.scale_120)?;
        self.upload_client_shm_surface(surface, shm_key, params)
    }

    fn upload_client_surface_if_needed(
        &mut self,
        ctx: &ResolvedCursorPolicy,
        params: CursorUploadParams<'_>,
    ) -> Option<(u32, u32, i32, i32, bool, bool)> {
        let CursorImageStatus::Surface(ref surface) = ctx.effective_status else {
            return None;
        };
        if ctx.force_default_cursor {
            return None;
        }
        if !ctx.pointer_locked
            && let Some(uploaded) = self.try_upload_shm_cursor_surface(surface, params)
        {
            return Some(uploaded);
        }
        inspect_cursor_surface_spec(surface)
    }

    fn apply_cursor_plan(&mut self, plan: HardwareCursorPlan, kms_transform: Transform) {
        match plan {
            HardwareCursorPlan::UseHardware {
                x,
                y,
                hotspot_x,
                hotspot_y,
            } => {
                let effective_hotspot =
                    self.resolve_effective_hotspot((hotspot_x, hotspot_y), kms_transform);
                self.target_pos = (x, y);
                self.target_hotspot = effective_hotspot;
                self.target_transform = kms_transform;
                self.tracker.set_active(true);
                if self.is_legacy {
                    self.apply_legacy_cursor_position((x, y), effective_hotspot);
                }
            }
            HardwareCursorPlan::HideHardware | HardwareCursorPlan::FallbackSoftware => {
                self.hide();
            }
        }
    }

    fn resolve_effective_hotspot(
        &self,
        hotspot: (i32, i32),
        kms_transform: Transform,
    ) -> (i32, i32) {
        if kms_transform == Transform::Normal {
            return hotspot;
        }
        let buffer_size = self.storage[self.active_slot]
            .as_ref()
            .map_or((self.caps.max_width, self.caps.max_height), |s| {
                (s.width, s.height)
            });
        map_buffer_hotspot_for_transform(BufferHotspotTransform {
            hotspot,
            buffer_size,
            kms_transform,
        })
    }

    fn apply_legacy_cursor_position(&mut self, pos: (i32, i32), hotspot: (i32, i32)) {
        let Some(ref storage) = self.storage[self.active_slot] else {
            self.tracker.set_active(false);
            return;
        };
        let needs_set_cursor =
            !self.tracker.plane_attached || self.applied_legacy_hotspot != Some(hotspot);
        let set_res = if needs_set_cursor {
            legacy_set_cursor2(&self.drm_fd, self.crtc, &storage.buffer, hotspot)
        } else {
            Ok(())
        };
        let move_pos = cursor_plane_origin(pos, hotspot);
        let move_res = set_res.and_then(|()| legacy_move_cursor(&self.drm_fd, self.crtc, move_pos));
        if let Err(err) = move_res {
            warn!(
                error = %err,
                "legacy DRM set_cursor/move_cursor failed; falling back to software cursor"
            );
            self.disable_after_error();
        } else {
            self.tracker.plane_attached = true;
            self.applied_legacy_hotspot = Some(hotspot);
        }
    }

    pub(super) fn atomic_plane_state(&self) -> Option<PlaneState<'static>> {
        if self.is_legacy {
            return None;
        }
        let handle = self.cursor_plane?;
        let fb_and_size = self.storage[self.active_slot]
            .as_ref()
            .map(|s| (s.fb, s.width, s.height));
        build_atomic_cursor_plane_state(AtomicCursorPlaneSpec {
            tracker: self.tracker,
            handle,
            fb_and_size,
            target_pos: self.target_pos,
            target_hotspot: self.target_hotspot,
            transform: self.target_transform,
        })
    }

    pub(super) fn current_atomic_state(&self) -> Option<AtomicCursorAppliedState> {
        self.storage[self.active_slot].as_ref().map(|s| {
            (
                s.fb,
                self.target_pos,
                self.target_hotspot,
                self.target_transform,
            )
        })
    }

    pub(super) fn mark_atomic_commit_applied(&mut self) {
        self.move_pending = false;
        if !self.is_legacy {
            self.tracker.mark_atomic_commit_applied();
            self.last_applied_atomic = if self.tracker.is_active() {
                self.current_atomic_state()
            } else {
                None
            };
            self.queued_atomic_fb = self.last_applied_atomic.map(|(fb, ..)| fb);
        }
    }

    pub(super) fn on_vblank_completed(&mut self) {
        if !self.is_legacy {
            self.presented_atomic_fb = self.queued_atomic_fb;
        }
    }

    pub(super) fn mark_atomic_cursor_detached(&mut self) {
        if !self.is_legacy {
            self.tracker.plane_attached = false;
            self.last_applied_atomic = None;
            self.presented_atomic_fb = None;
            self.queued_atomic_fb = None;
        }
    }

    pub(super) fn has_pending_atomic_update(&self) -> bool {
        atomic_cursor_has_pending_update(
            self.is_legacy,
            self.tracker,
            self.current_atomic_state(),
            self.last_applied_atomic,
        )
    }

    pub(super) const fn cursor_plane(&self) -> Option<plane::Handle> {
        self.cursor_plane
    }

    pub(super) const fn atomic_move_props(&self) -> DrmCursorPlaneAtomicProps {
        self.atomic_move_props
    }

    pub(super) fn apply_atomic_cursor_plane_move(
        &mut self,
        drm: &impl ControlDevice,
        origin: (i32, i32),
    ) -> std::io::Result<()> {
        let Some(plane) = self.cursor_plane else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "atomic DRM hardware cursor has no cursor plane handle",
            ));
        };
        submit_drm_cursor_plane_move(drm, plane, self.atomic_move_props, origin)?;
        self.mark_atomic_commit_applied();
        Ok(())
    }

    pub(super) fn handle_atomic_commit_error(&mut self) -> bool {
        if !self.is_legacy
            && downgrade_cursor_transform_support(
                &mut self.supported_transforms,
                self.target_transform,
            )
        {
            self.uploaded_key = None;
            self.uploaded_scale_120 = 0;
            self.target_transform = Transform::Normal;
            // Temporarily deactivate cursor on this immediate retry commit while keeping
            // `tracker.available = true` so the next `sync_for_output` re-uploads a pre-rotated
            // sprite and presents with `Transform::Normal`.
            self.tracker.set_active(false);
            return true;
        }
        self.disable_after_error();
        false
    }

    pub(super) fn disable_after_error(&mut self) {
        self.move_pending = false;
        if self.is_legacy {
            if self.tracker.plane_attached {
                let _ = legacy_clear_cursor(&self.drm_fd, self.crtc);
            }
            self.tracker.available = false;
            self.tracker.active = false;
            self.tracker.plane_attached = false;
            self.applied_legacy_hotspot = None;
        } else {
            // Preserve `plane_attached` so the next atomic commit explicitly disables the cursor
            // plane on the CRTC before `mark_atomic_commit_applied()` clears it.
            self.tracker.disable_after_atomic_error();
        }
    }
}

struct ResolvedCursorPolicy {
    force_default_cursor: bool,
    pointer_locked: bool,
    effective_status: CursorImageStatus,
}

impl ResolvedCursorPolicy {
    const fn named_icon_to_upload(&self) -> Option<CursorIcon> {
        if self.force_default_cursor {
            return Some(CursorIcon::Default);
        }
        if !self.pointer_locked
            && let CursorImageStatus::Named(icon) = self.effective_status
        {
            return Some(icon);
        }
        None
    }
}

fn resolve_cursor_policy(state: &KylverState, ssd_cursor: SsdCursorIcon) -> ResolvedCursorPolicy {
    let session_locked = state.core.is_locked();
    let active_lock_client = session_locked
        .then(|| state.session_lock.active_client_id())
        .flatten();
    let force_default_cursor = if session_locked {
        active_lock_client.is_none()
    } else {
        state.shell.has_visible_overlay_or_launcher() || state.core.is_overview_active()
    };
    let pointer_locked = !session_locked && state.is_pointer_locked();
    let lock_state = LockCursorState {
        session_locked,
        force_default_cursor,
        active_lock_client,
    };
    let effective_status = resolve_effective_cursor_status(state, ssd_cursor, lock_state);
    ResolvedCursorPolicy {
        force_default_cursor,
        pointer_locked,
        effective_status,
    }
}

struct LockCursorState {
    session_locked: bool,
    force_default_cursor: bool,
    active_lock_client: Option<smithay::reexports::wayland_server::backend::ClientId>,
}

fn resolve_effective_cursor_status(
    state: &KylverState,
    ssd_cursor: SsdCursorIcon,
    lock_state: LockCursorState,
) -> CursorImageStatus {
    let can_override_ssd = !lock_state.session_locked
        && !lock_state.force_default_cursor
        && ssd_cursor != SsdCursorIcon::Default;
    if can_override_ssd && !pointer_obstructed_above_windows(state) {
        return CursorImageStatus::Named(ssd_cursor_to_cursor_icon(ssd_cursor));
    }
    if !lock_state.session_locked {
        return state.cursor_status.clone();
    }
    filter_locked_cursor_status(&state.cursor_status, lock_state.active_lock_client.as_ref())
}

fn filter_locked_cursor_status(
    status: &CursorImageStatus,
    active_lock_client: Option<&smithay::reexports::wayland_server::backend::ClientId>,
) -> CursorImageStatus {
    match status {
        CursorImageStatus::Surface(surface) => {
            let owned_by_locker = active_lock_client.is_some_and(|lock_client| {
                surface.client().is_some_and(|c| c.id() == *lock_client)
            });
            if owned_by_locker {
                status.clone()
            } else {
                CursorImageStatus::default_named()
            }
        }
        other => other.clone(),
    }
}

fn map_pointer_for_output(state: &KylverState, spec: &OutputCursorSyncSpec) -> (i32, i32) {
    let local_x = state.pointer_location.x - f64::from(spec.logical_rect.x);
    let local_y = state.pointer_location.y - f64::from(spec.logical_rect.y);
    let scale = f64::from(spec.scale_120.clamp(60, 480)) / 120.0;
    map_point_logical_to_physical(LogicalPointTransform {
        local_x,
        local_y,
        scale,
        physical_size: spec.physical_size,
        output_transform: spec.output_transform,
    })
}

const fn unpack_named_cursor_upload(
    upload: NamedCursorUpload,
) -> (Option<(u32, u32, i32, i32)>, bool) {
    match upload {
        NamedCursorUpload::Uploaded {
            width,
            height,
            hotspot_x,
            hotspot_y,
        } => (Some((width, height, hotspot_x, hotspot_y)), true),
        NamedCursorUpload::Oversized {
            width,
            height,
            hotspot_x,
            hotspot_y,
        } => (Some((width, height, hotspot_x, hotspot_y)), false),
        NamedCursorUpload::Unavailable => (None, false),
    }
}

fn cursor_plane_supports_argb8888(
    cursor_plane_info: Option<&PlaneInfo>,
    cursor_size: SmithaySize<u32, BufferCoords>,
) -> bool {
    match cursor_plane_info {
        Some(info) => {
            info.formats.iter().next().is_none()
                || info.formats.iter().any(|fmt| fmt.code == Fourcc::Argb8888)
        }
        None => cursor_size.w > 0 && cursor_size.h > 0,
    }
}

#[expect(
    deprecated,
    reason = "legacy non-atomic KMS fallback when the DRM driver does not expose atomic cursor planes"
)]
fn legacy_set_cursor2(
    drm_fd: &DrmDeviceFd,
    crtc: crtc::Handle,
    buffer: &DumbBuffer,
    hotspot: (i32, i32),
) -> std::io::Result<()> {
    ControlDevice::set_cursor2(drm_fd, crtc, Some(buffer), hotspot)
}

#[expect(
    deprecated,
    reason = "legacy non-atomic KMS fallback when the DRM driver does not expose atomic cursor planes"
)]
fn legacy_move_cursor(
    drm_fd: &DrmDeviceFd,
    crtc: crtc::Handle,
    pos: (i32, i32),
) -> std::io::Result<()> {
    ControlDevice::move_cursor(drm_fd, crtc, pos)
}

#[expect(
    deprecated,
    reason = "legacy non-atomic KMS fallback when the DRM driver does not expose atomic cursor planes"
)]
fn legacy_clear_cursor(drm_fd: &DrmDeviceFd, crtc: crtc::Handle) -> std::io::Result<()> {
    ControlDevice::set_cursor2(drm_fd, crtc, Option::<&DumbBuffer>::None, (0, 0))
}

fn select_cursor_upload_slot(
    active_slot: usize,
    slot_fbs: [Option<framebuffer::Handle>; CURSOR_SLOT_COUNT],
    protected_fbs: (Option<framebuffer::Handle>, Option<framebuffer::Handle>),
    want_alt: bool,
) -> Option<usize> {
    let (presented_fb, queued_fb) = protected_fbs;
    if let Some(idx) = find_unprotected_cursor_slot(slot_fbs, presented_fb, queued_fb) {
        return Some(idx);
    }
    let preferred = if want_alt {
        (active_slot + 1) % CURSOR_SLOT_COUNT
    } else {
        active_slot
    };
    (0..CURSOR_SLOT_COUNT)
        .map(|offset| (preferred + offset) % CURSOR_SLOT_COUNT)
        .find(|&idx| slot_fbs[idx].is_some())
}

fn find_unprotected_cursor_slot(
    slot_fbs: [Option<framebuffer::Handle>; CURSOR_SLOT_COUNT],
    presented_fb: Option<framebuffer::Handle>,
    queued_fb: Option<framebuffer::Handle>,
) -> Option<usize> {
    if presented_fb.is_none() && queued_fb.is_none() {
        return None;
    }
    slot_fbs
        .iter()
        .position(|&fb| fb.is_some() && fb != presented_fb && fb != queued_fb)
        .or_else(|| {
            slot_fbs
                .iter()
                .position(|&fb| fb.is_some() && fb != presented_fb)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fb_handle(id: u32) -> framebuffer::Handle {
        framebuffer::Handle::from(std::num::NonZeroU32::new(id).expect("non-zero handle"))
    }

    #[test]
    fn select_cursor_upload_slot_protects_presented_and_queued_atomic_fbs() {
        let fb0 = fb_handle(10);
        let fb1 = fb_handle(11);
        let fb2 = fb_handle(12);
        let slots = [Some(fb0), Some(fb1), Some(fb2)];

        // Steady state: fb0 scanning out (presented == queued == fb0); upload picks slot 1.
        assert_eq!(
            select_cursor_upload_slot(0, slots, (Some(fb0), Some(fb0)), true),
            Some(1)
        );

        // Page flip queued for fb1 while fb0 is still scanning out until VBlank:
        // upload must pick slot 2 (neither live fb0 nor queued fb1).
        assert_eq!(
            select_cursor_upload_slot(1, slots, (Some(fb0), Some(fb1)), true),
            Some(2)
        );

        // Second upload before VBlank still reuses slot 2 instead of touching live fb0 or queued fb1.
        assert_eq!(
            select_cursor_upload_slot(2, slots, (Some(fb0), Some(fb1)), true),
            Some(2)
        );

        // After VBlank completes (presented advances to fb1), slot 0 (fb0) is free again.
        assert_eq!(
            select_cursor_upload_slot(1, slots, (Some(fb1), Some(fb1)), true),
            Some(0)
        );

        // 2-slot fallback still protects live presented fb0 even when queued fb1 occupies slot 1.
        assert_eq!(
            select_cursor_upload_slot(
                1,
                [Some(fb0), Some(fb1), None],
                (Some(fb0), Some(fb1)),
                true
            ),
            Some(1)
        );

        // 1-slot fallback returns the only allocated slot.
        assert_eq!(
            select_cursor_upload_slot(0, [Some(fb0), None, None], (Some(fb0), Some(fb0)), true),
            Some(0)
        );
    }
}
