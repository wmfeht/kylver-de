// SPDX-License-Identifier: MIT

use kylver_gpu::{
    IsolatedGroupTargetPool, MAX_ISOLATED_TARGET_BYTES_PER_OUTPUT, VulkanHostContext,
    compute_group_scissor, isolated_target_byte_size,
};
use kylver_protocol::desktop_widgets::{DrawRangeKind, WireRect};

pub fn check_pool_budget_and_scissor() -> Result<(), (String, String)> {
    let pool = IsolatedGroupTargetPool::new();
    if pool.budget_bytes() != MAX_ISOLATED_TARGET_BYTES_PER_OUTPUT {
        return Err((
            "pool-budget-16mib".to_owned(),
            format!("expected 16 MiB, got {}", pool.budget_bytes()),
        ));
    }
    let fits_exact = pool.can_allocate(2048, 2048);
    let rejects_over = !pool.can_allocate(2049, 2048);
    if !fits_exact || !rejects_over {
        return Err((
            "pool-16mib-boundary".to_owned(),
            "2048x2048 RGBA8 must fit 16 MiB and 2049x2048 must exceed".to_owned(),
        ));
    }
    if isolated_target_byte_size(2048, 2048) != Some(MAX_ISOLATED_TARGET_BYTES_PER_OUTPUT) {
        return Err((
            "pool-byte-size-math".to_owned(),
            "2048x2048x4 must equal 16 MiB".to_owned(),
        ));
    }
    check_scissor_clamping()
}

fn check_scissor_clamping() -> Result<(), (String, String)> {
    let clamped = compute_group_scissor(WireRect::new(-10.0, 5.2, 50.3, 40.4), (100, 100));
    let outside = compute_group_scissor(WireRect::new(200.0, 0.0, 10.0, 10.0), (100, 100));
    if clamped.is_some() && outside.is_none() {
        return Ok(());
    }
    Err((
        "pool-scissor-clamp".to_owned(),
        format!("unexpected scissor clamped={clamped:?} outside={outside:?}"),
    ))
}

pub fn check_pool_gpu_lifecycle(gpu: Option<&VulkanHostContext>) -> Result<(), (String, String)> {
    let Some(ctx) = gpu else {
        return Ok(());
    };
    let dev = ctx.device();
    check_pool_reuse_and_aliasing(dev)?;
    check_pool_cap_eviction(dev)
}

fn acquire_checked(
    pool: &mut IsolatedGroupTargetPool,
    dev: &kylver_gpu::wgpu::Device,
    size: (u32, u32),
    tag: &str,
) -> Result<usize, (String, String)> {
    pool.acquire_slot(dev, size.0, size.1)
        .ok_or_else(|| (tag.to_owned(), format!("failed to acquire {size:?}")))
}

fn check_pool_reuse_and_aliasing(dev: &kylver_gpu::wgpu::Device) -> Result<(), (String, String)> {
    let mut pool = IsolatedGroupTargetPool::new();
    let s1 = acquire_checked(&mut pool, dev, (128, 128), "pool-acq-1")?;
    let s2 = acquire_checked(&mut pool, dev, (128, 128), "pool-acq-2")?;
    if s1 == s2 {
        return Err((
            "pool-no-in-use-aliasing".to_owned(),
            format!("in-use slot {s1} aliased on second acquire"),
        ));
    }
    pool.release_slot(s1);
    let reused = acquire_checked(&mut pool, dev, (128, 128), "pool-reuse")?;
    if reused != s1 {
        return Err((
            "pool-exact-size-reuse".to_owned(),
            format!("expected exact-size reuse of slot {s1}, got {reused}"),
        ));
    }
    let diff = acquire_checked(&mut pool, dev, (128, 129), "pool-diff")?;
    if diff == s1 || diff == s2 {
        return Err((
            "pool-no-wrong-size-alias".to_owned(),
            format!("different size aliased in-use slot {diff}"),
        ));
    }
    Ok(())
}

fn check_pool_cap_eviction(dev: &kylver_gpu::wgpu::Device) -> Result<(), (String, String)> {
    let mut pool = IsolatedGroupTargetPool::new();
    let big1 = pool.acquire_slot(dev, 2048, 2048);
    let big2 = pool.acquire_slot(dev, 64, 64);
    if big1.is_none() || big2.is_some() {
        return Err((
            "pool-16mib-cap-enforced".to_owned(),
            format!("16 MiB cap violated: big1={big1:?} big2={big2:?}"),
        ));
    }
    pool.begin_frame();
    if pool.acquire_slot(dev, 64, 64).is_none() {
        return Err((
            "pool-evicts-unused-after-begin-frame".to_owned(),
            "begin_frame must allow evicting unused 16 MiB slot".to_owned(),
        ));
    }
    Ok(())
}

fn build_nested_ops(pushes: &[bool], emit_inner: bool) -> Vec<(DrawRangeKind, bool)> {
    let mut ops = Vec::with_capacity(pushes.len() * 3);
    for &should_skip in pushes {
        ops.push((DrawRangeKind::GroupPush, should_skip));
        if emit_inner {
            ops.push((DrawRangeKind::Mesh, false));
        }
    }
    for _ in pushes {
        ops.push((DrawRangeKind::GroupPop, false));
    }
    ops
}

fn step_oracle(stack: &mut Vec<bool>, kind: DrawRangeKind, skip: bool) -> bool {
    match kind {
        DrawRangeKind::GroupPush => {
            let parent = stack.last().copied().unwrap_or(false);
            stack.push(parent || skip);
            false
        }
        DrawRangeKind::GroupPop => {
            let _ = stack.pop();
            false
        }
        DrawRangeKind::Mesh | DrawRangeKind::RuneRange => !stack.last().copied().unwrap_or(false),
    }
}

fn consume_skip_step(skipped: &mut usize, kind: DrawRangeKind) {
    match kind {
        DrawRangeKind::GroupPush => *skipped += 1,
        DrawRangeKind::GroupPop => *skipped -= 1,
        DrawRangeKind::Mesh | DrawRangeKind::RuneRange => {}
    }
}

fn step_dispatch(depths: &mut (usize, usize), kind: DrawRangeKind, skip: bool) -> bool {
    let (active, skipped) = depths;
    if *skipped > 0 {
        consume_skip_step(skipped, kind);
        return false;
    }
    match kind {
        DrawRangeKind::GroupPush if skip => *skipped += 1,
        DrawRangeKind::GroupPush => *active += 1,
        DrawRangeKind::GroupPop => *active = active.saturating_sub(1),
        DrawRangeKind::Mesh | DrawRangeKind::RuneRange => return true,
    }
    false
}

pub fn check_group_skip_stack(pushes: &[bool], emit_inner: bool) -> Result<(), (String, String)> {
    let ops = build_nested_ops(pushes, emit_inner);
    let mut oracle = Vec::new();
    let mut depths = (0_usize, 0_usize);
    let (mut emitted, mut expected) = (0_usize, 0_usize);

    for (kind, skip) in ops {
        expected += usize::from(step_oracle(&mut oracle, kind, skip));
        emitted += usize::from(step_dispatch(&mut depths, kind, skip));
    }
    if depths == (0, 0) && emitted == expected {
        return Ok(());
    }
    Err((
        "group-skip-stack-preserved".to_owned(),
        format!("stack mismatch: depths={depths:?} emitted={emitted} expected={expected}"),
    ))
}
