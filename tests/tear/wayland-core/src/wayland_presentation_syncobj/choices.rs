// SPDX-License-Identifier: MIT

use tear_host::Choice;

use super::{
    PresSyncAction,
    drm_policies::{
        CrossGpuArgs, CrossGpuModeArg, DamageArgs, DpmsLidArgs, PatchArgs, SchedulerArgs,
    },
    sync_pool::SyncobjWireArgs,
    wayland_pres::{ContentTypeArg, FrameSpec},
};

pub(super) fn all() -> Vec<Choice<PresSyncAction>> {
    let mut out = Vec::new();
    append_presentation_choices(&mut out);
    append_syncobj_choices(&mut out);
    append_cross_gpu_choices(&mut out);
    append_damage_choices(&mut out);
    append_sched_and_cal_choices(&mut out);
    out
}

fn append_presentation_choices(out: &mut Vec<Choice<PresSyncAction>>) {
    out.push(Choice::exact(PresSyncAction::QueueFeedback).weight(4));
    for (direct_scanout, async_flip, has_hw_meta, vrr) in [
        (true, false, true, false),
        (true, true, true, false),
        (false, false, false, true),
        (false, false, true, false),
    ] {
        out.push(
            Choice::exact(PresSyncAction::CompleteFrame(FrameSpec {
                direct_scanout,
                async_flip,
                has_hw_meta,
                vrr,
            }))
            .weight(3),
        );
    }
    out.push(Choice::exact(PresSyncAction::DiscardFrame).weight(2));
    out.push(Choice::exact(PresSyncAction::SetMapped(false)));
    out.push(Choice::exact(PresSyncAction::SetMapped(true)).weight(2));
    out.push(Choice::exact(PresSyncAction::DestroySurface));

    for wants_async in [true, false] {
        for commit in [false, true] {
            out.push(Choice::exact(PresSyncAction::SetTearingHint {
                wants_async,
                commit,
            }));
        }
    }
    out.push(Choice::exact(PresSyncAction::DestroyTearing));
    out.push(Choice::exact(PresSyncAction::ProbeDuplicateTearing));

    for ct in [
        ContentTypeArg::None,
        ContentTypeArg::Photo,
        ContentTypeArg::Video,
        ContentTypeArg::Game,
    ] {
        out.push(Choice::exact(PresSyncAction::SetContentType {
            ct,
            commit: true,
        }));
        out.push(Choice::exact(PresSyncAction::SetContentType {
            ct,
            commit: false,
        }));
    }
    out.push(Choice::exact(PresSyncAction::ToggleFullscreen));
}

fn append_syncobj_choices(out: &mut Vec<Choice<PresSyncAction>>) {
    out.push(
        Choice::exact(PresSyncAction::EnqueueRelease {
            pre_signaled: false,
        })
        .weight(3),
    );
    out.push(Choice::exact(PresSyncAction::EnqueueRelease {
        pre_signaled: true,
    }));
    for which in [0u8, 1, 2] {
        out.push(Choice::exact(PresSyncAction::SignalReleasePipe(which)).weight(2));
    }
    out.push(Choice::exact(PresSyncAction::PollReleaseQueue).weight(3));
    out.push(Choice::exact(PresSyncAction::FlushReleaseQueue {
        drop_queue: false,
    }));
    out.push(Choice::exact(PresSyncAction::FlushReleaseQueue {
        drop_queue: true,
    }));
    out.push(Choice::exact(PresSyncAction::ExerciseSyncPool { gpu_lost: false }).weight(2));
    out.push(Choice::exact(PresSyncAction::ExerciseSyncPool {
        gpu_lost: true,
    }));
    out.push(Choice::exact(PresSyncAction::CheckSyncobjCommitRules).weight(2));
    for (hi, lo, same_timeline, delta, has_buf, is_dmabuf) in [
        (0, 10, true, 1, true, true),
        (1, u32::MAX, true, 0, true, true),
        (2, 5, true, -1, true, true),
        (2, 5, false, -5, true, true),
        (0, 1, true, 1, false, true),
        (0, 1, true, 1, true, false),
    ] {
        out.push(Choice::exact(PresSyncAction::CheckSyncobjWire(
            SyncobjWireArgs {
                hi,
                lo,
                same_timeline,
                delta,
                has_buf,
                is_dmabuf,
            },
        )));
    }
}

fn append_cross_gpu_choices(out: &mut Vec<Choice<PresSyncAction>>) {
    for (mode, dmabuf_export, dumb_only, zc_display, zc_render, blit, hdr) in [
        (CrossGpuModeArg::Auto, true, false, true, true, true, false),
        (CrossGpuModeArg::Auto, true, false, false, true, true, true),
        (
            CrossGpuModeArg::Auto,
            true,
            false,
            false,
            false,
            true,
            false,
        ),
        (
            CrossGpuModeArg::ZeroCopy,
            true,
            false,
            false,
            false,
            true,
            true,
        ),
        (
            CrossGpuModeArg::GpuBlit,
            true,
            false,
            true,
            true,
            true,
            false,
        ),
        (CrossGpuModeArg::Cpu, true, false, true, true, true, false),
        (CrossGpuModeArg::Auto, true, true, true, true, true, false),
        (CrossGpuModeArg::Auto, false, false, true, true, true, false),
    ] {
        out.push(Choice::exact(PresSyncAction::CheckCrossGpu(CrossGpuArgs {
            mode,
            dmabuf_export,
            dumb_only,
            zc_display,
            zc_render,
            blit,
            hdr,
        })));
    }
}

fn append_damage_choices(out: &mut Vec<Choice<PresSyncAction>>) {
    for slot in [0u8, 1, 2] {
        out.push(Choice::exact(PresSyncAction::StepDamage(DamageArgs {
            slot,
            invalidate: false,
            full: false,
            x: u32::from(slot) * 500,
            y: 100,
        })));
        out.push(Choice::exact(PresSyncAction::StepDamage(DamageArgs {
            slot,
            invalidate: true,
            full: false,
            x: 0,
            y: 0,
        })));
    }
    out.push(Choice::exact(PresSyncAction::StepDamage(DamageArgs {
        slot: 0,
        invalidate: false,
        full: true,
        x: 1850,
        y: 1000,
    })));
    for case in 0u8..4 {
        out.push(Choice::exact(PresSyncAction::CheckStagingReuse(case)));
    }
}

fn append_sched_and_cal_choices(out: &mut Vec<Choice<PresSyncAction>>) {
    for (advance_us, render_us, adaptive, vrr, direct_scanout, reset_phase) in [
        (4_000, 1_200, true, false, false, false),
        (1_000, 4_500, true, false, false, false),
        (6_944, 400, true, true, true, false),
        (6_944, 800, false, false, false, false),
        (0, 0, true, false, false, true),
    ] {
        out.push(Choice::exact(PresSyncAction::StepScheduler(
            SchedulerArgs {
                advance_us,
                render_us,
                adaptive,
                vrr,
                direct_scanout,
                reset_phase,
            },
        )));
    }
    for (session_id, area_frac, ttl_secs, advance_secs, force_clear) in [
        (1, 0.1, 10, 0, false),
        (2, 0.25, 10, 1, false),
        (1, 0.001, 10, 0, false),
        (2, 0.5, 5, 15, false),
        (1, 0.1, 0, 0, false),
        (1, 0.1, 10, 0, true),
    ] {
        out.push(Choice::exact(PresSyncAction::StepCalibrationPatch(
            PatchArgs {
                session_id,
                area_frac,
                ttl_secs,
                advance_secs,
                force_clear,
            },
        )));
    }
    for has_external in [true, false] {
        out.push(Choice::exact(PresSyncAction::CheckDpmsLid(DpmsLidArgs {
            lid_closed: true,
            has_external,
        })));
    }
}
