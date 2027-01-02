// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, VecDeque};

use super::instance_types::{MAX_QUEUE_CAPACITY, QueuedEvent, ReconciledSubscription};
use super::subscription::{DesktopSubscription, MAX_FRAME_DT_MS, NORMAL_FRAME_HZ_CAP};

pub(super) fn enqueue_bounded(
    queue: &mut VecDeque<QueuedEvent>,
    event: QueuedEvent,
) -> Result<Option<QueuedEvent>, String> {
    if try_coalesce_replaceable(queue, &event) {
        return Ok(None);
    }
    if queue.len() < MAX_QUEUE_CAPACITY {
        queue.push_back(event);
        return Ok(None);
    }
    evict_and_push(queue, event)
}

fn try_coalesce_replaceable(queue: &mut VecDeque<QueuedEvent>, event: &QueuedEvent) -> bool {
    let Some(rkey) = event.replaceable_key() else {
        return false;
    };
    let Some(idx) = queue
        .iter()
        .rposition(|existing| existing.replaceable_key().as_deref() == Some(rkey.as_str()))
    else {
        return false;
    };
    let uninterrupted = queue
        .iter()
        .skip(idx + 1)
        .all(|later| later.replaceable_key().is_some());
    if !uninterrupted {
        return false;
    }
    queue[idx] = event.clone();
    true
}

fn evict_and_push(
    queue: &mut VecDeque<QueuedEvent>,
    event: QueuedEvent,
) -> Result<Option<QueuedEvent>, String> {
    if let Some(drop_idx) = queue
        .iter()
        .position(|existing| existing.replaceable_key().is_some())
    {
        let evicted = queue.remove(drop_idx);
        queue.push_back(event);
        return Ok(evicted);
    }
    if event.is_discrete_release()
        && let Some(drop_idx) = queue.iter().position(|e| !e.is_discrete_release())
    {
        let evicted = queue.remove(drop_idx);
        queue.push_back(event);
        return Ok(evicted);
    }
    Err("desktop widget message queue overflow (capacity 32)".to_owned())
}

pub(super) fn reconcile_subscriptions(
    existing: &BTreeMap<String, ReconciledSubscription>,
    next_list: Vec<DesktopSubscription>,
    now_ms: u64,
    alloc_revision: &mut impl FnMut() -> u64,
) -> BTreeMap<String, ReconciledSubscription> {
    let mut reconciled = BTreeMap::new();
    for sub in next_list {
        let key = sub.key().to_owned();
        if let Some(prev) = existing.get(&key)
            && prev.subscription == sub
        {
            reconciled.insert(key, prev.clone());
            continue;
        }
        let next_due_ms = match &sub {
            DesktopSubscription::WallClock { step_ms, .. } => now_ms.saturating_add(*step_ms),
            DesktopSubscription::Every { interval_ms, .. } => now_ms.saturating_add(*interval_ms),
            _ => now_ms,
        };
        reconciled.insert(
            key,
            ReconciledSubscription {
                subscription: sub,
                revision: alloc_revision(),
                anchor_ms: now_ms,
                next_due_ms,
                tick_index: 0,
                last_frame_ms: None,
            },
        );
    }
    reconciled
}

pub(super) fn compute_every_delivery(
    entry: &mut ReconciledSubscription,
    interval_ms: u64,
    now_ms: u64,
) -> Option<(u64, u64, u64)> {
    if now_ms < entry.next_due_ms {
        return None;
    }
    let elapsed_from_anchor = now_ms.saturating_sub(entry.anchor_ms);
    let due_step = elapsed_from_anchor / interval_ms;
    let current_step = entry.tick_index.saturating_add(1);
    let missed = due_step.saturating_sub(current_step);
    let elapsed_ms = due_step.saturating_mul(interval_ms);
    entry.tick_index = due_step;
    entry.next_due_ms = entry
        .anchor_ms
        .saturating_add(due_step.saturating_add(1).saturating_mul(interval_ms));
    Some((elapsed_ms, missed, now_ms))
}

pub(super) fn compute_frame_dt(
    entry: &mut ReconciledSubscription,
    max_hz: u32,
    now_ms: u64,
) -> Option<(u64, u64)> {
    let effective_hz = max_hz.clamp(1, NORMAL_FRAME_HZ_CAP);
    let min_period_ms = (1_000 / u64::from(effective_hz)).max(1);
    if let Some(last) = entry.last_frame_ms {
        let raw_elapsed = now_ms.saturating_sub(last);
        if raw_elapsed < min_period_ms {
            return None;
        }
        entry.last_frame_ms = Some(now_ms);
        Some((raw_elapsed.min(MAX_FRAME_DT_MS), raw_elapsed))
    } else {
        entry.last_frame_ms = Some(now_ms);
        Some((0, 0))
    }
}
