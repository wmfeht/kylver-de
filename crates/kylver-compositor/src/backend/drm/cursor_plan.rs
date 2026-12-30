// SPDX-License-Identifier: MIT

use kylver_core::{OutputId, Rect};
use kylver_gpu::{
    HardwareCursorCandidate, HardwareCursorCaps, OutputTransform, evaluate_hardware_cursor,
};
use smithay::{
    backend::drm::{DrmError, PlaneConfig, PlaneState},
    input::pointer::CursorImageStatus,
    reexports::drm::control::{
        AtomicCommitFlags, Device as ControlDevice, atomic::AtomicModeReq, framebuffer, plane,
        property,
    },
    utils::{Logical, Point, Rectangle, Transform},
};

use super::transforms::map_smithay_transform;
use crate::{
    backend::scene::{CURSOR_HEIGHT, CURSOR_WIDTH},
    cursor_theme::CursorThemeCache,
};

pub(super) fn select_cursor_owner_output_iter(
    outputs: impl IntoIterator<Item = (OutputId, Rect, bool, bool)>,
    pointer_location: Point<f64, Logical>,
) -> Option<OutputId> {
    outputs
        .into_iter()
        .find(|(_, rect, enabled, is_mirror)| {
            *enabled && !*is_mirror && rect_contains_point(*rect, pointer_location)
        })
        .map(|(id, _, _, _)| id)
}

fn rect_contains_point(rect: Rect, point: Point<f64, Logical>) -> bool {
    let within_x =
        point.x >= f64::from(rect.x) && point.x < f64::from(rect.x + rect.width.max(1.0));
    let within_y =
        point.y >= f64::from(rect.y) && point.y < f64::from(rect.y + rect.height.max(1.0));
    within_x && within_y
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HardwareCursorSource {
    DefaultOrNamed {
        width: u32,
        height: u32,
        hotspot_x: i32,
        hotspot_y: i32,
    },
    Hidden,
    Surface {
        width: u32,
        height: u32,
        hotspot_x: i32,
        hotspot_y: i32,
        is_argb8888: bool,
        can_upload_to_dumb: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HardwareCursorPlan {
    UseHardware {
        x: i32,
        y: i32,
        hotspot_x: i32,
        hotspot_y: i32,
    },
    HideHardware,
    FallbackSoftware,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct AtomicCursorPlaneTracker {
    pub(super) available: bool,
    pub(super) active: bool,
    pub(super) plane_attached: bool,
}

impl AtomicCursorPlaneTracker {
    pub(super) const fn is_active(self) -> bool {
        self.available && self.active
    }

    pub(super) fn mark_ready(&mut self) {
        self.available = true;
        self.active = false;
    }

    pub(super) fn set_active(&mut self, active: bool) {
        self.active = self.available && active;
    }

    pub(super) fn disable_after_atomic_error(&mut self) {
        // Keep `plane_attached` intact so the next atomic commit emits `PlaneState { config: None }`
        // and clears the hardware cursor plane cleanly, preventing double cursors.
        self.available = false;
        self.active = false;
    }

    pub(super) fn mark_atomic_commit_applied(&mut self) {
        self.plane_attached = self.is_active();
    }

    pub(super) fn reset_after_pause(&mut self) {
        self.active = false;
        self.plane_attached = false;
    }
}

#[derive(Debug, Clone, Copy)]
pub(super) struct AtomicCursorPlaneSpec {
    pub(super) tracker: AtomicCursorPlaneTracker,
    pub(super) handle: plane::Handle,
    pub(super) fb_and_size: Option<(framebuffer::Handle, u32, u32)>,
    pub(super) target_pos: (i32, i32),
    pub(super) target_hotspot: (i32, i32),
    pub(super) transform: Transform,
}

pub(super) fn build_atomic_cursor_plane_state(
    spec: AtomicCursorPlaneSpec,
) -> Option<PlaneState<'static>> {
    if spec.tracker.is_active() {
        let (fb, width, height) = spec.fb_and_size?;
        let w_i32 = i32::try_from(width).unwrap_or(64);
        let h_i32 = i32::try_from(height).unwrap_or(64);
        let dst_size = if map_smithay_transform(spec.transform).swaps_axes() {
            (h_i32, w_i32)
        } else {
            (w_i32, h_i32)
        };
        let origin = cursor_plane_origin(spec.target_pos, spec.target_hotspot);
        return Some(PlaneState {
            handle: spec.handle,
            config: Some(PlaneConfig {
                src: Rectangle::from_size((f64::from(width), f64::from(height)).into()),
                dst: Rectangle::new(origin.into(), dst_size.into()),
                transform: spec.transform,
                alpha: 1.0,
                damage_clips: None,
                fb,
                fence: None,
            }),
        });
    }
    if spec.tracker.plane_attached {
        return Some(PlaneState {
            handle: spec.handle,
            config: None,
        });
    }
    None
}

pub(super) fn downgrade_cursor_transform_support(
    supported_transforms: &mut Vec<OutputTransform>,
    target_transform: Transform,
) -> bool {
    if target_transform == Transform::Normal {
        return false;
    }
    *supported_transforms = vec![OutputTransform::Normal];
    true
}

pub(super) const fn cursor_plane_origin(pos: (i32, i32), hotspot: (i32, i32)) -> (i32, i32) {
    (
        pos.0.saturating_sub(hotspot.0),
        pos.1.saturating_sub(hotspot.1),
    )
}

pub(super) type AtomicCursorAppliedState = (framebuffer::Handle, (i32, i32), (i32, i32), Transform);

#[must_use]
pub(super) fn atomic_cursor_has_pending_update(
    is_legacy: bool,
    tracker: AtomicCursorPlaneTracker,
    current_state: Option<AtomicCursorAppliedState>,
    last_applied: Option<AtomicCursorAppliedState>,
) -> bool {
    if is_legacy {
        return false;
    }
    if tracker.plane_attached != tracker.is_active() {
        return true;
    }
    tracker.is_active() && current_state != last_applied
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct DrmCursorPlaneAtomicProps {
    pub(super) crtc_x: Option<property::Handle>,
    pub(super) crtc_y: Option<property::Handle>,
}

impl DrmCursorPlaneAtomicProps {
    pub(super) fn probe(drm: &impl ControlDevice, plane: plane::Handle) -> Self {
        let Ok(props) = drm.get_properties(plane) else {
            return Self::default();
        };
        let mut out = Self::default();
        for (&handle, _) in props.iter() {
            let Ok(info) = drm.get_property(handle) else {
                continue;
            };
            match info.name().to_bytes() {
                b"CRTC_X" => out.crtc_x = Some(handle),
                b"CRTC_Y" => out.crtc_y = Some(handle),
                _ => {}
            }
        }
        out
    }

    pub(super) const fn is_supported(self) -> bool {
        self.crtc_x.is_some() && self.crtc_y.is_some()
    }
}

pub(super) fn is_io_error_busy(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::ResourceBusy || err.raw_os_error() == Some(16)
}

pub(super) fn is_io_error_inactive(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::PermissionDenied || err.raw_os_error() == Some(13)
}

pub(super) fn is_drm_error_busy(err: &DrmError) -> bool {
    matches!(
        err,
        DrmError::Access(access) if is_io_error_busy(&access.source)
    )
}

pub(super) fn is_drm_error_inactive(err: &DrmError) -> bool {
    matches!(err, DrmError::DeviceInactive)
        || matches!(err, DrmError::Access(access) if is_io_error_inactive(&access.source))
}

pub(super) fn submit_drm_cursor_plane_move(
    drm: &impl ControlDevice,
    cursor_plane: plane::Handle,
    props: DrmCursorPlaneAtomicProps,
    origin: (i32, i32),
) -> std::io::Result<()> {
    let (Some(crtc_x_prop), Some(crtc_y_prop)) = (props.crtc_x, props.crtc_y) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "DRM cursor plane is missing CRTC_X/CRTC_Y property handles for cursor-only atomic commit",
        ));
    };
    let mut req = AtomicModeReq::new();
    req.add_property(
        cursor_plane,
        crtc_x_prop,
        property::Value::SignedRange(i64::from(origin.0)),
    );
    req.add_property(
        cursor_plane,
        crtc_y_prop,
        property::Value::SignedRange(i64::from(origin.1)),
    );
    drm.atomic_commit(AtomicCommitFlags::NONBLOCK, req)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PointerMotionCommitContext {
    pub(super) is_pointer_motion: bool,
    pub(super) woke_dpms: bool,
    pub(super) ssd_hover_changed: bool,
    pub(super) active_grab: bool,
    pub(super) overview_active: bool,
    pub(super) dnd_active: bool,
    pub(super) pointer_constraint_active: bool,
    pub(super) state_needs_redraw: bool,
    pub(super) focused_window_changed: bool,
    pub(super) focused_output_changed: bool,
    pub(super) cursor_owner_output_changed: bool,
    pub(super) vt_switch_pending: bool,
}

impl PointerMotionCommitContext {
    const fn has_interactive_overlay_blocker(self) -> bool {
        self.woke_dpms
            || self.ssd_hover_changed
            || self.active_grab
            || self.overview_active
            || self.dnd_active
            || self.pointer_constraint_active
    }

    const fn has_non_cursor_redraw_change(self) -> bool {
        self.state_needs_redraw
            || self.focused_window_changed
            || self.focused_output_changed
            || self.vt_switch_pending
    }

    const fn has_focus_or_redraw_change(self) -> bool {
        self.has_non_cursor_redraw_change() || self.cursor_owner_output_changed
    }
}

#[must_use]
pub(super) const fn should_use_cursor_plane_only_commit(ctx: PointerMotionCommitContext) -> bool {
    ctx.is_pointer_motion
        && !ctx.has_interactive_overlay_blocker()
        && !ctx.has_focus_or_redraw_change()
}

#[must_use]
pub(super) const fn should_skip_non_motion_input_redraw(
    is_client_forwarded_input: bool,
    ctx: PointerMotionCommitContext,
    extra_redraw_needed: bool,
) -> bool {
    if !is_client_forwarded_input || ctx.is_pointer_motion {
        return false;
    }
    if extra_redraw_needed || ctx.has_interactive_overlay_blocker() {
        return false;
    }
    !ctx.has_non_cursor_redraw_change()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct OutputCursorMotionSnapshot {
    pub(super) is_active_output: bool,
    pub(super) is_mirror: bool,
    pub(super) is_legacy: bool,
    pub(super) pointer_on_this_output: bool,
    pub(super) was_hw_cursor_active: bool,
    pub(super) is_hw_cursor_active: bool,
    pub(super) needs_modeset_or_first_frame: bool,
    pub(super) vblank_pending: bool,
    pub(super) already_needs_redraw: bool,
    pub(super) atomic_cursor_move_supported: bool,
    pub(super) tracker: AtomicCursorPlaneTracker,
    pub(super) current_atomic: Option<AtomicCursorAppliedState>,
    pub(super) last_applied_atomic: Option<AtomicCursorAppliedState>,
}

impl OutputCursorMotionSnapshot {
    const fn is_atomic_idle_unowned(self) -> bool {
        !self.was_hw_cursor_active && !self.is_hw_cursor_active && !self.tracker.plane_attached
    }

    const fn is_atomic_plane_ready_for_move(self) -> bool {
        self.was_hw_cursor_active
            && self.is_hw_cursor_active
            && self.tracker.plane_attached
            && !self.needs_modeset_or_first_frame
            && self.atomic_cursor_move_supported
    }

    const fn plan_legacy(self) -> PointerMotionCommitPlan {
        // On legacy KMS, `sync_all_hw_cursors` already executed `set_cursor2`/`move_cursor` (on
        // the owner output) or `clear_cursor` (on non-owner outputs). Fall back to redraw only if
        // software cursor compositing is active or transitioning to/from hardware cursor so a
        // baked software cursor is never left stale on the primary plane.
        if !self.pointer_on_this_output {
            return PointerMotionCommitPlan::NoOp;
        }
        if self.was_hw_cursor_active && self.is_hw_cursor_active {
            PointerMotionCommitPlan::NoOp
        } else {
            PointerMotionCommitPlan::FallbackNeedsRedraw
        }
    }

    fn plan_atomic(self) -> PointerMotionCommitPlan {
        if !self.pointer_on_this_output {
            return if self.is_atomic_idle_unowned() {
                PointerMotionCommitPlan::NoOp
            } else {
                PointerMotionCommitPlan::FallbackNeedsRedraw
            };
        }
        if !self.is_atomic_plane_ready_for_move() {
            return PointerMotionCommitPlan::FallbackNeedsRedraw;
        }
        self.plan_atomic_position_delta()
    }

    fn plan_atomic_position_delta(self) -> PointerMotionCommitPlan {
        let (
            Some((cur_fb, cur_pos, cur_hotspot, cur_transform)),
            Some((prev_fb, prev_pos, prev_hotspot, prev_transform)),
        ) = (self.current_atomic, self.last_applied_atomic)
        else {
            return PointerMotionCommitPlan::FallbackNeedsRedraw;
        };

        // Sprite double-buffer `FB_ID` swap or plane rotation change requires a full synchronized
        // atomic commit rather than a position-only `CRTC_X`/`CRTC_Y` commit.
        if cur_fb != prev_fb || cur_transform != prev_transform {
            return PointerMotionCommitPlan::FallbackNeedsRedraw;
        }

        let cur_origin = cursor_plane_origin(cur_pos, cur_hotspot);
        let prev_origin = cursor_plane_origin(prev_pos, prev_hotspot);
        if cur_origin == prev_origin {
            return PointerMotionCommitPlan::NoOp;
        }

        // If a full redraw is already queued for this turn, the upcoming primary commit carries
        // the updated cursor plane coordinates automatically. If a primary-plane flip is in flight,
        // defer the cursor-only atomic move until VBlank completes instead of triggering a GPU redraw.
        if self.already_needs_redraw {
            return PointerMotionCommitPlan::NoOp;
        }
        if self.vblank_pending {
            return PointerMotionCommitPlan::DeferCursorPlaneMove;
        }

        PointerMotionCommitPlan::AtomicCursorPlaneMove { origin: cur_origin }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PointerMotionCommitPlan {
    NoOp,
    AtomicCursorPlaneMove { origin: (i32, i32) },
    DeferCursorPlaneMove,
    FallbackNeedsRedraw,
}

#[must_use]
pub(super) fn plan_output_cursor_motion_commit(
    snap: OutputCursorMotionSnapshot,
) -> PointerMotionCommitPlan {
    if !snap.is_active_output {
        return PointerMotionCommitPlan::NoOp;
    }

    // Mirrored outputs draw the cursor in software onto the mirrored framebuffer; only outputs
    // mirroring the pointer's current output need to redraw.
    if snap.is_mirror {
        return if snap.pointer_on_this_output {
            PointerMotionCommitPlan::FallbackNeedsRedraw
        } else {
            PointerMotionCommitPlan::NoOp
        };
    }

    if snap.is_legacy {
        return snap.plan_legacy();
    }

    snap.plan_atomic()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NamedCursorUpload {
    Uploaded {
        width: u32,
        height: u32,
        hotspot_x: i32,
        hotspot_y: i32,
    },
    Oversized {
        width: u32,
        height: u32,
        hotspot_x: i32,
        hotspot_y: i32,
    },
    Unavailable,
}

pub(super) fn sync_cursor_theme_for_generation(
    cursor_theme: &mut CursorThemeCache,
    current_generation: &mut u64,
    state_generation: u64,
    effective_config: (String, u32),
) -> bool {
    if *current_generation == state_generation {
        return false;
    }
    let was_initialized = *current_generation != u64::MAX;
    let reloaded = cursor_theme.reload(effective_config.0, effective_config.1);
    *current_generation = state_generation;
    reloaded || was_initialized
}

#[derive(Debug, Clone, Copy)]
pub(super) struct CursorStatusClassifyInput {
    pub(super) force_default_cursor: bool,
    pub(super) pointer_locked: bool,
    pub(super) named_spec: Option<(u32, u32, i32, i32)>,
    pub(super) surface_info: Option<(u32, u32, i32, i32, bool, bool)>,
}

pub(super) fn classify_cursor_status(
    status: &CursorImageStatus,
    input: CursorStatusClassifyInput,
) -> HardwareCursorSource {
    let default_dims = (
        u32::try_from(CURSOR_WIDTH.max(1)).unwrap_or(16),
        u32::try_from(CURSOR_HEIGHT.max(1)).unwrap_or(22),
        0,
        0,
    );
    if input.force_default_cursor {
        return named_source_from_dims(input.named_spec.unwrap_or(default_dims));
    }
    if input.pointer_locked {
        return HardwareCursorSource::Hidden;
    }
    match status {
        CursorImageStatus::Hidden => HardwareCursorSource::Hidden,
        CursorImageStatus::Named(_) => {
            named_source_from_dims(input.named_spec.unwrap_or(default_dims))
        }
        CursorImageStatus::Surface(_) => surface_source_from_info(input.surface_info),
    }
}

const fn named_source_from_dims(dims: (u32, u32, i32, i32)) -> HardwareCursorSource {
    HardwareCursorSource::DefaultOrNamed {
        width: dims.0,
        height: dims.1,
        hotspot_x: dims.2,
        hotspot_y: dims.3,
    }
}

const fn surface_source_from_info(
    surface_info: Option<(u32, u32, i32, i32, bool, bool)>,
) -> HardwareCursorSource {
    match surface_info {
        Some((width, height, hotspot_x, hotspot_y, is_argb8888, can_upload_to_dumb)) => {
            HardwareCursorSource::Surface {
                width,
                height,
                hotspot_x,
                hotspot_y,
                is_argb8888,
                can_upload_to_dumb,
            }
        }
        None => HardwareCursorSource::Surface {
            width: 0,
            height: 0,
            hotspot_x: 0,
            hotspot_y: 0,
            is_argb8888: false,
            can_upload_to_dumb: false,
        },
    }
}

pub(super) fn plan_hardware_cursor(
    caps: &HardwareCursorCaps,
    available: bool,
    source: HardwareCursorSource,
    pointer_pos: (i32, i32),
) -> HardwareCursorPlan {
    let (candidate, uploadable) = match source {
        HardwareCursorSource::Hidden => return HardwareCursorPlan::HideHardware,
        HardwareCursorSource::DefaultOrNamed {
            width,
            height,
            hotspot_x,
            hotspot_y,
        } => (
            HardwareCursorCandidate {
                width,
                height,
                hotspot_x,
                hotspot_y,
                x: pointer_pos.0,
                y: pointer_pos.1,
                visible: true,
                is_argb8888: true,
            },
            true,
        ),
        HardwareCursorSource::Surface {
            width,
            height,
            hotspot_x,
            hotspot_y,
            is_argb8888,
            can_upload_to_dumb,
        } => (
            HardwareCursorCandidate {
                width,
                height,
                hotspot_x,
                hotspot_y,
                x: pointer_pos.0,
                y: pointer_pos.1,
                visible: true,
                is_argb8888,
            },
            can_upload_to_dumb,
        ),
    };

    if !available || !uploadable {
        return HardwareCursorPlan::FallbackSoftware;
    }
    if !evaluate_hardware_cursor(caps, &candidate) {
        return HardwareCursorPlan::FallbackSoftware;
    }

    HardwareCursorPlan::UseHardware {
        x: pointer_pos.0,
        y: pointer_pos.1,
        hotspot_x: candidate.hotspot_x,
        hotspot_y: candidate.hotspot_y,
    }
}
