// SPDX-License-Identifier: MIT

use kylver_services::IdleNotificationKind;
use wayland_protocols::ext::idle_notify::v1::client::ext_idle_notification_v1;

use super::{WaylandEvent, WaylandShellState};

impl WaylandShellState {
    pub(super) fn destroy_idle_notifier(&mut self) {
        self.clear_all_idle_timeouts();
        if let Some(notifier) = self.idle_notifier.take() {
            notifier.destroy();
        }
    }

    #[must_use]
    pub fn has_idle_notifier(&self) -> bool {
        self.idle_notifier.is_some() && self.seat.is_some()
    }

    pub fn register_idle_timeout(&mut self, kind: IdleNotificationKind, timeout_ms: u32) -> bool {
        self.clear_idle_timeout(kind);
        if timeout_ms == 0 {
            return false;
        }
        let (Some(notifier), Some(seat)) = (self.idle_notifier.as_ref(), self.seat.as_ref()) else {
            return false;
        };
        let generation = self.next_idle_generation;
        self.next_idle_generation = self.next_idle_generation.wrapping_add(1).max(1);
        let notification =
            notifier.get_idle_notification(timeout_ms, seat, &self.qh, (kind, generation));
        self.idle_notifications
            .insert(kind, (generation, notification));
        true
    }

    pub fn clear_idle_timeout(&mut self, kind: IdleNotificationKind) {
        if let Some((_, old)) = self.idle_notifications.remove(&kind) {
            old.destroy();
        }
    }

    pub fn clear_all_idle_timeouts(&mut self) {
        for (_, (_, old)) in self.idle_notifications.drain() {
            old.destroy();
        }
    }

    pub(super) fn idle_changed(
        &mut self,
        kind: IdleNotificationKind,
        generation: u64,
        event: ext_idle_notification_v1::Event,
    ) {
        let is_current = self
            .idle_notifications
            .get(&kind)
            .is_some_and(|(active_gen, _)| *active_gen == generation);
        if !is_current {
            return;
        }
        match event {
            ext_idle_notification_v1::Event::Idled => {
                self.events
                    .push_back(WaylandEvent::IdleChanged { kind, idled: true });
            }
            ext_idle_notification_v1::Event::Resumed => {
                self.events
                    .push_back(WaylandEvent::IdleChanged { kind, idled: false });
            }
            _ => {}
        }
    }
}
