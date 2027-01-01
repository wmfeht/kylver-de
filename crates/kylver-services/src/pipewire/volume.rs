// SPDX-License-Identifier: MIT

use super::{PipeWireService, PipeWireSnapshot, clamp_volume, run_wpctl, volume_to_percent};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const VOLUME_SETTLE_DELAY: Duration = Duration::from_millis(150);
const VOLUME_OPTIMISTIC_HOLD: Duration = Duration::from_millis(400);

impl PipeWireService {
    fn apply_optimistic_volume_to_snapshot(snap: &mut PipeWireSnapshot, node_id: u32, vol: f64) {
        let pct = volume_to_percent(vol);
        for device in snap
            .sinks
            .iter_mut()
            .chain(&mut snap.sources)
            .filter(|d| d.id == node_id)
        {
            device.volume = vol;
            device.volume_pct = pct;
        }
        for stream in snap.streams.iter_mut().filter(|s| s.id == node_id) {
            stream.volume = vol;
            stream.volume_pct = pct;
        }
    }

    pub(super) fn preserve_active_volume_holds(&self, snap: &mut PipeWireSnapshot) {
        let now = Instant::now();
        let active_holds: Vec<(u32, f64)> = {
            let mut holds = self
                .inner
                .volume_holds
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            holds.retain(|_, (_, at)| now.saturating_duration_since(*at) < VOLUME_OPTIMISTIC_HOLD);
            holds.iter().map(|(&id, &(vol, _))| (id, vol)).collect()
        };
        for (id, vol) in active_holds {
            Self::apply_optimistic_volume_to_snapshot(snap, id, vol);
        }
        let pending: Vec<(u32, f64)> = {
            let pending = self
                .inner
                .pending_volumes
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            pending.iter().map(|(&id, &vol)| (id, vol)).collect()
        };
        for (id, vol) in pending {
            Self::apply_optimistic_volume_to_snapshot(snap, id, vol);
        }
    }

    pub fn set_volume_optimistic(
        &self,
        rt: &tokio::runtime::Handle,
        node_id: u32,
        volume: f64,
    ) -> PipeWireSnapshot {
        let clamped = clamp_volume(volume);
        let now = Instant::now();
        self.inner
            .volume_holds
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(node_id, (clamped, now));
        self.inner
            .pending_volumes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(node_id, clamped);

        let updated_snap = {
            let mut guard = self
                .inner
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            Self::apply_optimistic_volume_to_snapshot(&mut guard, node_id, clamped);
            guard.clone()
        };

        if !self.inner.volume_writer_active.swap(true, Ordering::AcqRel) {
            rt.spawn(self.clone().write_pending_volumes());
        }
        updated_snap
    }

    fn has_pending_volumes(&self) -> bool {
        !self
            .inner
            .pending_volumes
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_empty()
    }

    async fn retain_volume_writer(&self) -> bool {
        tokio::time::sleep(VOLUME_SETTLE_DELAY).await;
        if self.has_pending_volumes() {
            return true;
        }
        self.inner
            .volume_writer_active
            .store(false, Ordering::Release);
        // Reclaim the writer only if an update raced with its release.
        self.has_pending_volumes() && !self.inner.volume_writer_active.swap(true, Ordering::AcqRel)
    }

    async fn write_pending_volumes(self) {
        let mut had_write_error = false;
        loop {
            let batch: Vec<(u32, f64)> = {
                let mut pending = self
                    .inner
                    .pending_volumes
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                pending.drain().collect()
            };

            if batch.is_empty() {
                if self.retain_volume_writer().await {
                    continue;
                }
                self.inner
                    .volume_holds
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clear();
                if !self.is_monitor_active() || had_write_error {
                    let _ = self.refresh_after_mutation().await;
                }
                break;
            }

            had_write_error |= self.write_volume_batch(batch).await;
        }
    }

    async fn write_volume_batch(&self, batch: Vec<(u32, f64)>) -> bool {
        let mut had_error = false;
        for (id, vol) in batch {
            let id_str = id.to_string();
            let vol_str = format!("{vol:.4}");
            if let Err(err) = run_wpctl(
                &self.inner.wpctl_program,
                &["set-volume", "-l", "1.5", &id_str, &vol_str],
            )
            .await
            {
                had_error = true;
                tracing::debug!(node_id = id, error = %err, "coalesced wpctl set-volume failed");
            }
        }
        had_error
    }
}
