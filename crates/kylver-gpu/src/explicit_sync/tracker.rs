// SPDX-License-Identifier: MIT

use super::GpuError;
use std::collections::VecDeque;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct SlotToken {
    pub(super) pool_id: u64,
    pub(super) index: usize,
    pub(super) generation: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SlotState {
    Idle,
    Acquired,
    InFlight,
    Vacant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SlotMeta {
    generation: u64,
    state: SlotState,
}
impl SlotMeta {
    fn matches(&self, token: SlotToken, state: SlotState) -> bool {
        self.generation == token.generation && self.state == state
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AcquireOutcome {
    Reused(SlotToken),
    AllocateNew {
        token: SlotToken,
        reused_vacant_index: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct InFlightSlot {
    pub(super) token: SlotToken,
    destroy_on_reclaim: bool,
}

#[derive(Debug)]
pub(super) struct InFlightBatch<C> {
    pub(super) slots: Vec<InFlightSlot>,
    pub(super) completion: C,
}

#[derive(Debug)]
pub(super) struct ReclaimOutcome<C> {
    pub(super) reclaimed_to_idle: usize,
    pub(super) vacated_slot_indices: Vec<usize>,
    pub(super) completions: Vec<C>,
}

#[derive(Debug)]
pub(super) struct SemaphorePoolTracker<C> {
    pool_id: u64,
    max_pool_size: usize,
    slots: Vec<SlotMeta>,
    idle: VecDeque<usize>,
    vacant: VecDeque<usize>,
    pub(super) in_flight_batches: VecDeque<InFlightBatch<C>>,
    in_flight_semaphores: usize,
    total_allocated: usize,
}

impl<C> SemaphorePoolTracker<C> {
    pub(super) fn new(pool_id: u64, max_pool_size: usize) -> Self {
        Self {
            pool_id,
            max_pool_size,
            slots: Vec::new(),
            idle: VecDeque::new(),
            vacant: VecDeque::new(),
            in_flight_batches: VecDeque::new(),
            in_flight_semaphores: 0,
            total_allocated: 0,
        }
    }

    pub(super) const fn max_pool_size(&self) -> usize {
        self.max_pool_size
    }

    pub(super) fn idle_count(&self) -> usize {
        self.idle.len()
    }

    pub(super) const fn in_flight_count(&self) -> usize {
        self.in_flight_semaphores
    }

    pub(super) const fn total_allocated(&self) -> usize {
        self.total_allocated
    }

    pub(super) fn acquire(&mut self) -> Result<AcquireOutcome, GpuError> {
        if let Some(index) = self.idle.pop_front() {
            let meta = &mut self.slots[index];
            debug_assert_eq!(meta.state, SlotState::Idle);
            meta.generation = meta.generation.wrapping_add(1).max(1);
            meta.state = SlotState::Acquired;
            return Ok(AcquireOutcome::Reused(SlotToken {
                pool_id: self.pool_id,
                index,
                generation: meta.generation,
            }));
        }

        if self.total_allocated >= self.max_pool_size {
            return Err(GpuError::SyncObj(format!(
                "explicit sync semaphore pool exhausted (allocated {}/{})",
                self.total_allocated, self.max_pool_size
            )));
        }

        if let Some(index) = self.vacant.pop_front() {
            let meta = &mut self.slots[index];
            debug_assert_eq!(meta.state, SlotState::Vacant);
            meta.generation = meta.generation.wrapping_add(1).max(1);
            meta.state = SlotState::Acquired;
            self.total_allocated += 1;
            return Ok(AcquireOutcome::AllocateNew {
                token: SlotToken {
                    pool_id: self.pool_id,
                    index,
                    generation: meta.generation,
                },
                reused_vacant_index: true,
            });
        }

        let index = self.slots.len();
        self.slots.push(SlotMeta {
            generation: 1,
            state: SlotState::Acquired,
        });
        self.total_allocated += 1;
        Ok(AcquireOutcome::AllocateNew {
            token: SlotToken {
                pool_id: self.pool_id,
                index,
                generation: 1,
            },
            reused_vacant_index: false,
        })
    }

    pub(super) fn rollback_new(&mut self, token: SlotToken, reused_vacant_index: bool) {
        if token.pool_id != self.pool_id {
            return;
        }
        let is_last = token.index + 1 == self.slots.len();
        if let Some(meta) = self
            .slots
            .get_mut(token.index)
            .filter(|meta| meta.matches(token, SlotState::Acquired))
        {
            self.total_allocated = self.total_allocated.saturating_sub(1);
            if !reused_vacant_index && is_last {
                self.slots.pop();
            } else {
                meta.generation = meta.generation.wrapping_add(1).max(1);
                meta.state = SlotState::Vacant;
                self.vacant.push_back(token.index);
            }
        }
    }

    pub(super) fn is_acquired(&self, token: SlotToken) -> bool {
        token.pool_id == self.pool_id
            && self
                .slots
                .get(token.index)
                .is_some_and(|meta| meta.matches(token, SlotState::Acquired))
    }

    fn release_acquired(&mut self, token: SlotToken, next: SlotState) -> bool {
        if !self.is_acquired(token) {
            return false;
        }
        let meta = &mut self.slots[token.index];
        meta.generation = meta.generation.wrapping_add(1).max(1);
        meta.state = next;
        true
    }

    pub(super) fn return_to_idle(&mut self, token: SlotToken) -> bool {
        if !self.release_acquired(token, SlotState::Idle) {
            return false;
        }
        self.idle.push_back(token.index);
        true
    }

    pub(super) fn vacate_acquired(&mut self, token: SlotToken) -> bool {
        if !self.release_acquired(token, SlotState::Vacant) {
            return false;
        }
        self.total_allocated = self.total_allocated.saturating_sub(1);
        self.vacant.push_back(token.index);
        true
    }

    pub(super) fn mark_in_flight(&mut self, tokens: &[SlotToken], completion: C) -> usize {
        let mut accepted = Vec::with_capacity(tokens.len());
        for &token in tokens {
            if token.pool_id != self.pool_id {
                continue;
            }
            let Some(meta) = self.slots.get_mut(token.index) else {
                continue;
            };
            if meta.matches(token, SlotState::Acquired) {
                meta.state = SlotState::InFlight;
                accepted.push(InFlightSlot {
                    token,
                    destroy_on_reclaim: false,
                });
            }
        }
        let count = accepted.len();
        if count == 0 {
            return 0;
        }
        self.in_flight_semaphores += count;
        self.in_flight_batches.push_back(InFlightBatch {
            slots: accepted,
            completion,
        });
        count
    }

    pub(super) fn mark_in_flight_slot_for_destruction(&mut self, target: SlotToken) -> bool {
        if target.pool_id != self.pool_id {
            return false;
        }
        for batch in self.in_flight_batches.iter_mut().rev() {
            for slot in &mut batch.slots {
                if slot.token == target {
                    slot.destroy_on_reclaim = true;
                    return true;
                }
            }
        }
        false
    }

    pub(super) fn push_auxiliary_batch(&mut self, completion: C) {
        self.in_flight_batches.push_back(InFlightBatch {
            slots: Vec::new(),
            completion,
        });
    }

    pub(super) fn reclaim_where(
        &mut self,
        mut is_complete: impl FnMut(&mut C) -> bool,
    ) -> ReclaimOutcome<C> {
        let mut outcome = ReclaimOutcome {
            reclaimed_to_idle: 0,
            vacated_slot_indices: Vec::new(),
            completions: Vec::new(),
        };
        let batch_count = self.in_flight_batches.len();

        for _ in 0..batch_count {
            let Some(mut batch) = self.in_flight_batches.pop_front() else {
                break;
            };
            if is_complete(&mut batch.completion) {
                for entry in batch.slots {
                    self.reclaim_slot(entry, &mut outcome);
                }
                outcome.completions.push(batch.completion);
            } else {
                self.in_flight_batches.push_back(batch);
            }
        }

        outcome
    }

    fn reclaim_slot(&mut self, entry: InFlightSlot, outcome: &mut ReclaimOutcome<C>) {
        let token = entry.token;
        if token.pool_id != self.pool_id {
            return;
        }
        let Some(meta) = self.slots.get_mut(token.index) else {
            return;
        };
        if !meta.matches(token, SlotState::InFlight) {
            return;
        }
        meta.generation = meta.generation.wrapping_add(1).max(1);
        self.in_flight_semaphores = self.in_flight_semaphores.saturating_sub(1);
        if entry.destroy_on_reclaim {
            meta.state = SlotState::Vacant;
            self.total_allocated = self.total_allocated.saturating_sub(1);
            self.vacant.push_back(token.index);
            outcome.vacated_slot_indices.push(token.index);
        } else {
            meta.state = SlotState::Idle;
            self.idle.push_back(token.index);
            outcome.reclaimed_to_idle += 1;
        }
    }

    pub(super) fn drain_for_teardown(&mut self) -> (Vec<usize>, Vec<InFlightBatch<C>>) {
        let non_in_flight_slots: Vec<usize> = self
            .slots
            .iter()
            .enumerate()
            .filter_map(|(idx, meta)| {
                matches!(meta.state, SlotState::Idle | SlotState::Acquired).then_some(idx)
            })
            .collect();
        let batches: Vec<InFlightBatch<C>> = self.in_flight_batches.drain(..).collect();
        self.clear();
        (non_in_flight_slots, batches)
    }

    fn clear(&mut self) {
        self.slots.clear();
        self.idle.clear();
        self.vacant.clear();
        self.in_flight_batches.clear();
        self.in_flight_semaphores = 0;
        self.total_allocated = 0;
    }
}
