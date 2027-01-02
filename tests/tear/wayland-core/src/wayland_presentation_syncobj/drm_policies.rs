// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use kylver_compositor::{
    dpms::{
        DpmsController, LidCloseOutcome, OutputPowerState, evaluate_lid_close_policy,
        should_keep_internal_clamshell_off,
    },
    frame_scheduling::{
        FrameSchedulingConfig, FrameSchedulingMode, LateLatchBypassContext, MAX_RENDER_MARGIN_US,
        MIN_RENDER_MARGIN_US, MultiOutputSchedulePlan, OutputFrameScheduler,
        RenderScheduleDecision, aggregate_output_schedule, is_direct_scanout_tearing_eligible,
    },
    hdr_store::{
        CalibrationRuntimeState, MAX_PATCH_TTL_SECS, MAX_PATCH_WINDOW_AREA_FRACTION,
        MIN_PATCH_TTL_SECS, MIN_PATCH_WINDOW_AREA_FRACTION, OutputCalibrationPatchState,
        PatchSetRequest,
    },
};
use kylver_core::{LidCloseAction, OutputId};
use kylver_gpu::{
    CrossGpuPresentationTier, CrossGpuProbeCaps, DRM_FORMAT_ABGR2101010, DRM_FORMAT_ARGB8888,
    DRM_FORMAT_XBGR2101010, DRM_FORMAT_XRGB8888, DRM_FORMAT_XRGB2101010, DamageAgeTracker,
    STAGING_ROW_PITCH_ALIGN, StagingAllocationSide, StagingFormatRequest, StagingReuseAction,
    TearingPolicy, TransferRect, ZeroCopyVariant, align_linear_row_pitch,
    build_linear_staging_plane_layout, choose_cross_gpu_tier, choose_staging_allocation_side,
    evaluate_staging_reuse, select_staging_fourcc,
};
use kylver_protocol::ipc::CalibrationPatchEncoding;
use kylver_tokens::SecondaryCopyMode;
use rustix::{io::write as rustix_write, pipe::pipe};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum CrossGpuModeArg {
    Auto,
    ZeroCopy,
    GpuBlit,
    Cpu,
}

impl CrossGpuModeArg {
    fn to_mode(self) -> SecondaryCopyMode {
        match self {
            Self::Auto => SecondaryCopyMode::Auto,
            Self::ZeroCopy => SecondaryCopyMode::ZeroCopy,
            Self::GpuBlit => SecondaryCopyMode::GpuBlit,
            Self::Cpu => SecondaryCopyMode::Cpu,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrossGpuArgs {
    pub mode: CrossGpuModeArg,
    pub dmabuf_export: bool,
    pub dumb_only: bool,
    pub zc_display: bool,
    pub zc_render: bool,
    pub blit: bool,
    pub hdr: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DamageArgs {
    pub slot: u8,
    pub invalidate: bool,
    pub full: bool,
    pub x: u32,
    pub y: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedulerArgs {
    pub advance_us: u64,
    pub render_us: u64,
    pub adaptive: bool,
    pub vrr: bool,
    pub direct_scanout: bool,
    pub reset_phase: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PatchArgs {
    pub session_id: u64,
    pub area_frac: f32,
    pub ttl_secs: u32,
    pub advance_secs: u64,
    pub force_clear: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DpmsLidArgs {
    pub lid_closed: bool,
    pub has_external: bool,
}

pub(super) struct DrmPolicyHarness {
    damage: DamageAgeTracker,
    slot_initialized: [bool; 3],
    scheduler: OutputFrameScheduler,
    base: Instant,
    now_us: u64,
    prev_missed: u64,
    calibration: CalibrationRuntimeState,
    dpms: DpmsController,
}

impl DrmPolicyHarness {
    pub(super) fn new() -> Self {
        let mut dpms = DpmsController::new();
        dpms.register_output("eDP-1", OutputPowerState::On);
        dpms.register_output("DP-1", OutputPowerState::On);
        Self {
            damage: DamageAgeTracker::new(),
            slot_initialized: [false; 3],
            scheduler: OutputFrameScheduler::new(),
            base: Instant::now(),
            now_us: 100_000,
            prev_missed: 0,
            calibration: CalibrationRuntimeState::default(),
            dpms,
        }
    }

    pub(super) fn missed_vblanks(&self) -> u64 {
        self.scheduler.missed_vblanks()
    }

    pub(super) fn check_cross_gpu_policy(
        &self,
        args: CrossGpuArgs,
    ) -> Result<(), (String, String)> {
        let caps = CrossGpuProbeCaps {
            render_supports_dmabuf_export: args.dmabuf_export,
            display_is_dumb_only: args.dumb_only,
            zero_copy_display_allocated: args.zc_display,
            zero_copy_render_allocated: args.zc_render,
            gpu_blit_supported: args.blit,
        };
        let tier = choose_cross_gpu_tier(args.mode.to_mode(), &caps);
        let expected = expected_tier(args.mode, &caps);
        if tier != expected {
            return Err((
                "cross-gpu-tier-spec".to_owned(),
                format!("got {tier:?}, expected {expected:?}"),
            ));
        }
        check_staging_format_policy(args.hdr, args.blit)?;
        check_staging_layout_policy()
    }

    pub(super) fn step_damage_triple_buffer(
        &mut self,
        args: DamageArgs,
    ) -> Result<(), (String, String)> {
        let idx = usize::from(args.slot % 3);
        let key = idx as u64 + 1;
        let extent = (1920u32, 1080u32);
        if args.invalidate {
            self.damage.invalidate_slot(key);
            self.slot_initialized[idx] = false;
            return Ok(());
        }
        let frame_damage = damage_rects_for(&args);
        let was_init = self.slot_initialized[idx];
        let (is_full, rects) = self
            .damage
            .plan_copy_rects((key, was_init), &frame_damage, extent);
        verify_damage_plan(
            DamageExpectation {
                is_full,
                must_be_full: !was_init || args.full,
                extent,
            },
            &rects,
        )?;
        self.damage.record_write(key, &frame_damage, extent);
        self.slot_initialized[idx] = true;
        Ok(())
    }

    pub(super) fn check_staging_reuse(&self, case: u8) -> Result<(), (String, String)> {
        let (read_fd, write_fd) = pipe().map_err(|e| ("reuse-pipe".to_owned(), e.to_string()))?;
        let (actual_ok, label) = match case % 4 {
            0 => (
                matches!(
                    evaluate_staging_reuse(None, false),
                    StagingReuseAction::ReadyToOverwrite
                ),
                "reuse-none-ready",
            ),
            1 => (
                matches!(
                    evaluate_staging_reuse(Some(read_fd), true),
                    StagingReuseAction::InvalidateSlot
                ),
                "reuse-lost-invalidates",
            ),
            2 => {
                let ok = matches!(
                    evaluate_staging_reuse(Some(read_fd), false),
                    StagingReuseAction::WaitInExplicitSync(_)
                );
                drop(write_fd);
                (ok, "reuse-pending-waits")
            }
            _ => {
                let _ = rustix_write(&write_fd, &[1u8]);
                (
                    matches!(
                        evaluate_staging_reuse(Some(read_fd), false),
                        StagingReuseAction::ReadyToOverwrite
                    ),
                    "reuse-signaled-ready",
                )
            }
        };
        if !actual_ok {
            return Err((label.to_owned(), format!("reuse check {label} failed")));
        }
        Ok(())
    }

    pub(super) fn step_frame_scheduler(
        &mut self,
        args: SchedulerArgs,
    ) -> Result<(), (String, String)> {
        if args.reset_phase {
            self.scheduler.reset_vblank_phase();
            return Ok(());
        }
        let interval = Duration::from_micros(6_944);
        let cfg = scheduler_config(args.adaptive);
        let bypass = LateLatchBypassContext {
            first_frame: false,
            vrr_enabled: args.vrr,
            direct_scanout_tearing_active: false,
            session_lock_pending: false,
        };
        self.now_us = self.now_us.saturating_add(args.advance_us);
        let now = self.base + Duration::from_micros(self.now_us);
        let decision =
            self.scheduler
                .plan_render_tracked(now, interval, cfg, bypass.should_bypass());
        verify_schedule_decision(decision, args.adaptive, bypass)?;

        let submitted = now + Duration::from_micros(args.render_us);
        self.scheduler.record_frame_submitted(
            now,
            submitted,
            interval,
            cfg,
            args.vrr,
            args.direct_scanout,
        );
        self.now_us = self
            .now_us
            .saturating_add(args.render_us.saturating_add(2_000));
        let vblank_at = self.base + Duration::from_micros(self.now_us);
        let _ = self.scheduler.on_vblank(vblank_at, interval);

        self.verify_scheduler_post_state(interval, cfg, args.direct_scanout)
    }

    fn verify_scheduler_post_state(
        &mut self,
        interval: Duration,
        cfg: FrameSchedulingConfig,
        direct_scanout: bool,
    ) -> Result<(), (String, String)> {
        let est = self.scheduler.estimated_margin_us(cfg);
        if !(MIN_RENDER_MARGIN_US..=MAX_RENDER_MARGIN_US).contains(&est) {
            return Err(("sched-margin-bounds".to_owned(), format!("est={est}")));
        }
        if self.scheduler.effective_margin(interval, cfg) > interval
            || self.scheduler.safety_headroom_us() > MAX_RENDER_MARGIN_US
        {
            return Err((
                "sched-effective-bounds".to_owned(),
                "effective margin or headroom exceeded bounds".to_owned(),
            ));
        }
        if self.scheduler.missed_vblanks() < self.prev_missed {
            return Err((
                "sched-missed-monotonic".to_owned(),
                "missed_vblanks decreased".to_owned(),
            ));
        }
        self.prev_missed = self.scheduler.missed_vblanks();

        let tearing_ok = is_direct_scanout_tearing_eligible(
            false,
            false,
            true,
            TearingPolicy::Fullscreen,
            direct_scanout,
            true,
            false,
        );
        if tearing_ok != direct_scanout {
            return Err((
                "sched-tearing-eligibility".to_owned(),
                format!("tearing_ok={tearing_ok} != {direct_scanout}"),
            ));
        }
        Ok(())
    }

    pub(super) fn step_calibration_patch(
        &mut self,
        args: PatchArgs,
    ) -> Result<(), (String, String)> {
        let out_id = OutputId(1);
        self.now_us = self
            .now_us
            .saturating_add(args.advance_secs.saturating_mul(1_000_000));
        let now = self.base + Duration::from_micros(self.now_us);
        if args.force_clear {
            let _ = self.calibration.force_clear_patch(out_id);
            return check_patch_cleared(&self.calibration, out_id);
        }
        let _ = self.calibration.prune_expired_patches(now);
        let prev_session = self.calibration.active_patch(out_id).map(|p| p.session_id);
        let res = self
            .calibration
            .set_patch(build_patch_req(out_id, args, now));
        verify_patch_result(res, args, prev_session, now)
    }

    pub(super) fn step_dpms_lid(&mut self, args: DpmsLidArgs) -> Result<(), (String, String)> {
        let keep_off = should_keep_internal_clamshell_off(
            args.lid_closed,
            LidCloseAction::LockAndSuspend,
            args.has_external,
        );
        if keep_off != (args.lid_closed && args.has_external) {
            return Err((
                "dpms-clamshell-spec".to_owned(),
                format!("clamshell keep_off={keep_off}"),
            ));
        }
        let outcome = evaluate_lid_close_policy(LidCloseAction::LockAndSuspend, args.has_external);
        let expected_outcome = if args.has_external {
            LidCloseOutcome::DisableInternalPanel
        } else {
            LidCloseOutcome::LockAndSuspend
        };
        if outcome != expected_outcome {
            return Err((
                "dpms-lid-outcome-spec".to_owned(),
                format!("got {outcome:?}, expected {expected_outcome:?}"),
            ));
        }
        let expected_any = self.dpms.outputs().values().any(|s| s.is_on());
        if self.dpms.any_on() != expected_any {
            return Err((
                "dpms-any-on-sync".to_owned(),
                "dpms.any_on() mismatch".to_owned(),
            ));
        }
        Ok(())
    }
}

fn check_staging_format_policy(hdr: bool, blit: bool) -> Result<(), (String, String)> {
    let render_fmts: &[u32] = if hdr {
        &[DRM_FORMAT_XBGR2101010, DRM_FORMAT_XRGB2101010]
    } else {
        &[DRM_FORMAT_XRGB8888, DRM_FORMAT_ARGB8888]
    };
    let display_fmts: &[u32] = if hdr {
        &[DRM_FORMAT_ABGR2101010, DRM_FORMAT_XBGR2101010]
    } else {
        &[DRM_FORMAT_XRGB8888]
    };
    let req = StagingFormatRequest {
        render_fourccs: render_fmts,
        display_fourccs: display_fmts,
        hdr_enabled: hdr,
        supports_graphics_blit: blit,
    };
    let chosen = select_staging_fourcc(req, |f| f != DRM_FORMAT_XRGB2101010);
    if chosen.is_some_and(|c| c.render_fourcc == DRM_FORMAT_XRGB2101010) {
        return Err((
            "cross-gpu-format-transfer-src".to_owned(),
            "select_staging_fourcc picked format failing has_transfer_src".to_owned(),
        ));
    }
    Ok(())
}

fn check_staging_layout_policy() -> Result<(), (String, String)> {
    let pitch = align_linear_row_pitch(1921, 4);
    let layout = build_linear_staging_plane_layout(pitch);
    let pitch_ok = pitch >= 1921 * 4 && pitch.is_multiple_of(STAGING_ROW_PITCH_ALIGN);
    let layout_ok = layout.size == 0 && layout.row_pitch == pitch;
    let sides_ok = choose_staging_allocation_side(true) == StagingAllocationSide::RenderLinear
        && choose_staging_allocation_side(false) == StagingAllocationSide::DisplayHostVisible;
    let all_valid = pitch_ok && layout_ok && sides_ok;
    if !all_valid {
        return Err((
            "cross-gpu-layout-spec".to_owned(),
            format!("pitch={pitch} layout={layout:?}"),
        ));
    }
    Ok(())
}

fn damage_rects_for(args: &DamageArgs) -> Vec<TransferRect> {
    if args.full {
        Vec::new()
    } else {
        vec![TransferRect {
            x: args.x,
            y: args.y,
            width: 300,
            height: 200,
        }]
    }
}

struct DamageExpectation {
    is_full: bool,
    must_be_full: bool,
    extent: (u32, u32),
}

fn verify_damage_plan(
    exp: DamageExpectation,
    rects: &[TransferRect],
) -> Result<(), (String, String)> {
    if exp.must_be_full && !exp.is_full {
        return Err((
            "damage-uninit-must-full".to_owned(),
            format!("expected full copy, got {rects:?}"),
        ));
    }
    let out_of_bounds = rects.iter().any(|r| {
        r.x.saturating_add(r.width) > exp.extent.0 || r.y.saturating_add(r.height) > exp.extent.1
    });
    if out_of_bounds {
        return Err((
            "damage-rect-clamped".to_owned(),
            format!("planned rects {rects:?} exceed {:?}", exp.extent),
        ));
    }
    Ok(())
}

fn scheduler_config(adaptive: bool) -> FrameSchedulingConfig {
    FrameSchedulingConfig {
        frame_scheduling: if adaptive {
            FrameSchedulingMode::Adaptive
        } else {
            FrameSchedulingMode::Immediate
        },
        render_margin_us: None,
    }
}

fn verify_schedule_decision(
    decision: RenderScheduleDecision,
    adaptive: bool,
    bypass: LateLatchBypassContext,
) -> Result<(), (String, String)> {
    let must_be_immediate = !adaptive || bypass.should_bypass();
    if must_be_immediate && decision != RenderScheduleDecision::Immediate {
        return Err((
            "sched-bypass-immediate".to_owned(),
            format!("expected Immediate, got {decision:?}"),
        ));
    }
    let expected_agg = match decision {
        RenderScheduleDecision::Immediate => MultiOutputSchedulePlan::RenderNow,
        RenderScheduleDecision::WaitUntil(t) => MultiOutputSchedulePlan::WaitUntil(t),
    };
    if aggregate_output_schedule([decision]) != expected_agg {
        return Err((
            "sched-aggregate-spec".to_owned(),
            "aggregate_output_schedule mismatch".to_owned(),
        ));
    }
    Ok(())
}

fn check_patch_cleared(
    cal: &CalibrationRuntimeState,
    out_id: OutputId,
) -> Result<(), (String, String)> {
    if cal.has_active_patch(out_id) {
        return Err((
            "cal-clear-removes-patch".to_owned(),
            "patch still active after force_clear_patch".to_owned(),
        ));
    }
    Ok(())
}

fn build_patch_req(out_id: OutputId, args: PatchArgs, now: Instant) -> PatchSetRequest {
    PatchSetRequest {
        output_id: out_id,
        output_name: "DP-1".to_owned(),
        hdr_enabled: true,
        session_id: args.session_id,
        encoding: CalibrationPatchEncoding::PqBt2020,
        rgb: [0.5, 0.5, 0.5],
        surround_rgb: [0.0, 0.0, 0.0],
        window_area_fraction: args.area_frac,
        apply_calibration_lut: false,
        ttl_secs: args.ttl_secs,
        now,
    }
}

fn verify_patch_result(
    res: Result<OutputCalibrationPatchState, String>,
    args: PatchArgs,
    prev_session: Option<u64>,
    now: Instant,
) -> Result<(), (String, String)> {
    let valid_area = args.area_frac.is_finite();
    let leased_by_other = prev_session.is_some_and(|s| s != args.session_id);
    match res {
        Ok(_) if !valid_area || leased_by_other => Err((
            "cal-patch-validation".to_owned(),
            format!("set_patch succeeded unexpectedly for {args:?}"),
        )),
        Ok(lease) => verify_patch_clamping(&lease, args, now),
        Err(e) if valid_area && !leased_by_other => Err((
            "cal-patch-unexpected-err".to_owned(),
            format!("valid set_patch rejected: {e}"),
        )),
        Err(_) => Ok(()),
    }
}

fn verify_patch_clamping(
    lease: &OutputCalibrationPatchState,
    args: PatchArgs,
    now: Instant,
) -> Result<(), (String, String)> {
    let expected_frac = args.area_frac.clamp(
        MIN_PATCH_WINDOW_AREA_FRACTION,
        MAX_PATCH_WINDOW_AREA_FRACTION,
    );
    let expected_ttl = args.ttl_secs.clamp(MIN_PATCH_TTL_SECS, MAX_PATCH_TTL_SECS);
    let expected_exp = now + Duration::from_secs(u64::from(expected_ttl));
    if (lease.window_area_fraction - expected_frac).abs() > 1e-6 || lease.expires_at != expected_exp
    {
        return Err((
            "cal-patch-clamping".to_owned(),
            format!("clamping mismatch: got frac={}", lease.window_area_fraction),
        ));
    }
    Ok(())
}

fn expected_tier(mode: CrossGpuModeArg, caps: &CrossGpuProbeCaps) -> CrossGpuPresentationTier {
    let cpu_forced = matches!(mode, CrossGpuModeArg::Cpu)
        || !caps.render_supports_dmabuf_export
        || caps.display_is_dumb_only;
    if cpu_forced {
        return CrossGpuPresentationTier::CpuFallback;
    }
    if matches!(mode, CrossGpuModeArg::Auto | CrossGpuModeArg::ZeroCopy)
        && let Some(variant) = expected_zero_copy(caps)
    {
        return CrossGpuPresentationTier::ZeroCopy(variant);
    }
    if matches!(mode, CrossGpuModeArg::Auto | CrossGpuModeArg::GpuBlit) && caps.gpu_blit_supported {
        return CrossGpuPresentationTier::GpuBlit;
    }
    CrossGpuPresentationTier::CpuFallback
}

fn expected_zero_copy(caps: &CrossGpuProbeCaps) -> Option<ZeroCopyVariant> {
    if caps.zero_copy_display_allocated {
        Some(ZeroCopyVariant::DisplayAllocated)
    } else if caps.zero_copy_render_allocated {
        Some(ZeroCopyVariant::RenderAllocated)
    } else {
        None
    }
}
