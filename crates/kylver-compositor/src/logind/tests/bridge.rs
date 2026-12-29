// SPDX-License-Identifier: MIT

use kylver_core::SessionLockPhase;

use super::*;
use kylver_core::DpmsMode;

pub(super) struct MockBridge {
    control_rx: tokio_mpsc::UnboundedReceiver<LogindControl>,
    event_tx: mpsc::Sender<LogindEvent>,
    bridge: LogindBridge,
}

impl MockBridge {
    pub(super) fn armed() -> Self {
        let (bridge, event_tx, control_rx) = LogindBridge::with_mock_channels_for_test(
            LogindConfig::default(),
            SleepInhibitState::Armed,
        );
        Self {
            bridge,
            event_tx,
            control_rx,
        }
    }

    pub(super) fn assert_power_commands(&mut self) {
        // Power RPCs queue control messages non-blockingly.
        assert!(self.bridge.suspend());
        assert!(self.bridge.reboot());
        assert!(self.bridge.power_off());
        self.assert_power_queue();
    }

    fn assert_power_queue(&mut self) {
        assert_eq!(
            self.control_rx.try_recv().ok(),
            Some(LogindControl::Suspend)
        );
        assert_eq!(self.control_rx.try_recv().ok(), Some(LogindControl::Reboot));
        assert_eq!(
            self.control_rx.try_recv().ok(),
            Some(LogindControl::PowerOff)
        );
    }

    pub(super) fn prepare_unlocked(&mut self, state: &mut KylverState, t0: Instant) {
        // PrepareForSleep(true) while unlocked locks session and holds inhibitor until BOTH
        //    `is_session_lock_secure()` AND `frame_submitted_while_locked` are true.
        self.event_tx
            .send(LogindEvent::PrepareForSleep(true))
            .expect("send PrepareForSleep(true)");
        let out = self.bridge.poll(state, false, t0);
        assert!(out.handled_any);
        assert!(out.locked_session);
        assert!(!out.released_sleep_inhibitor);
        self.assert_waiting(state);
    }

    fn assert_waiting(&mut self, state: &KylverState) {
        assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locking);
        assert!(matches!(
            self.bridge.sleep_state(),
            SleepInhibitState::WaitingForLock { .. }
        ));
        assert!(self.control_rx.try_recv().is_err());
    }

    pub(super) fn present_frame(&mut self, state: &mut KylverState, t0: Instant) {
        // Lock surface committed, but DRM has NOT yet submitted a locked frame -> still waits!
        let t1 = t0 + Duration::from_millis(100);
        let out_pre_frame = self.bridge.poll(state, false, t1);
        assert!(!out_pre_frame.released_sleep_inhibitor);
        assert!(self.control_rx.try_recv().is_err());

        // Locked DRM frame submitted -> releases sleep inhibitor FD immediately!
        let t2 = t0 + Duration::from_millis(120);
        let out_post_frame = self.bridge.poll(state, true, t2);
        assert!(out_post_frame.released_sleep_inhibitor);
        assert_eq!(self.bridge.sleep_state(), SleepInhibitState::Suspended);
        self.assert_release_queued();
    }

    pub(super) fn resume(&mut self, state: &mut KylverState, t0: Instant) -> Instant {
        // System resume (`PrepareForSleep(false)`) -> wakes DPMS and reacquires sleep inhibitor.
        state.dispatch(Action::SetDpms(DpmsMode::Off));
        assert!(!state.core.is_dpms_on());
        let t3 = t0 + Duration::from_secs(60);
        self.event_tx
            .send(LogindEvent::PrepareForSleep(false))
            .expect("send PrepareForSleep(false)");
        let out_resume = self.bridge.poll(state, true, t3);
        assert!(out_resume.resumed_from_sleep);
        assert!(state.core.is_dpms_on());
        self.assert_rearmed();
        t3
    }

    fn assert_rearmed(&mut self) {
        assert_eq!(self.bridge.sleep_state(), SleepInhibitState::Armed);
        assert_eq!(
            self.control_rx.try_recv().ok(),
            Some(LogindControl::ReacquireSleepInhibitor)
        );
    }

    pub(super) fn admin_unlock(&mut self, state: &mut KylverState, t3: Instant) {
        // Trusted `LogindEvent::Unlock` (`loginctl unlock-session`) sends `finished()` to the
        //    active `ExtSessionLockV1` and unlocks cleanly.
        self.event_tx
            .send(LogindEvent::Unlock)
            .expect("send LogindEvent::Unlock");
        let out_unlock = self.bridge.poll(state, true, t3);
        assert!(out_unlock.admin_unlocked);
        assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Unlocked);
    }

    pub(super) fn relock_and_timeout(&mut self, state: &mut KylverState, t3: Instant) {
        // `LogindEvent::Lock` locks again, and 4 s timeout releases sleep inhibitor while
        //    keeping the compositor censored if no locker commits in time.
        self.event_tx
            .send(LogindEvent::Lock)
            .expect("send LogindEvent::Lock");
        let out_lock = self.bridge.poll(state, false, t3);
        assert!(out_lock.locked_session);
        assert_eq!(state.core.session_lock_phase(), SessionLockPhase::Locking);

        self.event_tx
            .send(LogindEvent::PrepareForSleep(true))
            .expect("send second PrepareForSleep(true)");
        let _ = self.bridge.poll(state, false, t3);
        assert!(matches!(
            self.bridge.sleep_state(),
            SleepInhibitState::WaitingForLock { .. }
        ));
        let out_timeout = self
            .bridge
            .poll(state, false, t3 + DEFAULT_SLEEP_LOCK_TIMEOUT);
        assert!(out_timeout.released_sleep_inhibitor);
        assert_eq!(self.bridge.sleep_state(), SleepInhibitState::Suspended);
        assert_eq!(
            state.core.session_lock_phase(),
            SessionLockPhase::Locking,
            "timeout must release sleep inhibitor while keeping compositor locked & censored"
        );
        self.assert_release_queued();
    }

    fn assert_release_queued(&mut self) {
        assert_eq!(
            self.control_rx.try_recv().ok(),
            Some(LogindControl::ReleaseSleepInhibitor)
        );
    }

    pub(super) fn disconnect(&mut self, state: &mut KylverState, t3: Instant) {
        // Disconnected clears cached session_path and transitions coordinator to Offline.
        assert_eq!(self.bridge.session_path(), Some(LOGIND_SESSION_AUTO_PATH));
        self.event_tx
            .send(LogindEvent::Disconnected)
            .expect("send Disconnected");
        let out_disc = self
            .bridge
            .poll(state, false, t3 + DEFAULT_SLEEP_LOCK_TIMEOUT);
        assert!(out_disc.handled_any);
        assert_eq!(self.bridge.session_path(), None);
        assert_eq!(self.bridge.sleep_state(), SleepInhibitState::Offline);
    }

    pub(super) fn request_refresh(&mut self) {
        assert_eq!(self.bridge.lid_closed(), None);

        // On-demand VT refresh queues `QueryLidClosed`.
        assert!(self.bridge.request_lid_state_refresh());
        assert_eq!(
            self.control_rx.try_recv().ok(),
            Some(LogindControl::QueryLidClosed)
        );
    }

    pub(super) fn sync_lid(&mut self, state: &mut KylverState, t0: Instant) {
        // Startup initial sync (`LidClosed = true`).
        self.event_tx
            .send(LogindEvent::LidClosedSynced(true))
            .expect("send initial LidClosedSynced(true)");
        let out_init = self.bridge.poll(state, false, t0);
        assert!(out_init.handled_any);
        assert_eq!(out_init.lid_update, Some(LogindLidUpdate::Synced(true)));
        assert_eq!(self.bridge.lid_closed(), Some(true));

        // Live `PropertiesChanged` transition (`LidClosed = false`).
        self.event_tx
            .send(LogindEvent::LidClosedChanged(false))
            .expect("send LidClosedChanged(false)");
        let out_open = self.bridge.poll(state, false, t0 + Duration::from_secs(1));
        assert_eq!(out_open.lid_update, Some(LogindLidUpdate::Changed(false)));
        assert_eq!(self.bridge.lid_closed(), Some(false));

        // Coalescing within one poll: a live close followed by a matching sync retains `Changed`
        // so lid-close policy is not downgraded, while a subsequent `Changed(false)` supersedes
        // an earlier `Changed(true)`.
        self.event_tx
            .send(LogindEvent::LidClosedChanged(true))
            .expect("send LidClosedChanged(true)");
        self.event_tx
            .send(LogindEvent::LidClosedSynced(true))
            .expect("send matching LidClosedSynced(true)");
        let out_coalesce = self.bridge.poll(state, false, t0 + Duration::from_secs(2));
        assert_eq!(
            out_coalesce.lid_update,
            Some(LogindLidUpdate::Changed(true))
        );
        assert_eq!(self.bridge.lid_closed(), Some(true));
    }

    pub(super) fn resume_with_lid_open(&mut self, state: &mut KylverState, t0: Instant) {
        // Resume sequence: `LidClosedSynced(false)` + `PrepareForSleep(false)` delivered together
        // wakes DPMS and exposes the authoritative lid-open sync in the same poll.
        self.event_tx
            .send(LogindEvent::PrepareForSleep(true))
            .expect("send PrepareForSleep(true)");
        let _ = self.bridge.poll(state, false, t0 + Duration::from_secs(3));
        let _ = self.bridge.poll(
            state,
            false,
            t0 + Duration::from_secs(3) + DEFAULT_SLEEP_LOCK_TIMEOUT,
        );
        assert_eq!(self.bridge.sleep_state(), SleepInhibitState::Suspended);
        self.assert_release_queued();
        state.dispatch(Action::SetDpms(DpmsMode::Off));

        self.event_tx
            .send(LogindEvent::LidClosedSynced(false))
            .expect("send resume LidClosedSynced(false)");
        self.event_tx
            .send(LogindEvent::PrepareForSleep(false))
            .expect("send PrepareForSleep(false)");
        let out_resume = self.bridge.poll(state, false, t0 + Duration::from_secs(60));
        assert!(out_resume.resumed_from_sleep);
        assert_eq!(out_resume.lid_update, Some(LogindLidUpdate::Synced(false)));
        assert_eq!(self.bridge.lid_closed(), Some(false));
        self.assert_wake(state);
    }

    fn assert_wake(&mut self, state: &KylverState) {
        assert!(state.core.is_dpms_on());
        assert_eq!(
            self.control_rx.try_recv().ok(),
            Some(LogindControl::ReacquireSleepInhibitor)
        );
    }

    pub(super) fn lose_lid_monitor(&mut self, state: &mut KylverState, t0: Instant) {
        // Losing `PropertiesChanged` monitoring clears cached lid state and notifies caller to
        // fall back to libinput without taking sleep inhibition offline.
        self.event_tx
            .send(LogindEvent::LidMonitoringUnavailable)
            .expect("send LidMonitoringUnavailable");
        let out_unavail = self.bridge.poll(state, false, t0 + Duration::from_secs(61));
        assert_eq!(out_unavail.lid_update, Some(LogindLidUpdate::Unavailable));
        assert_eq!(self.bridge.lid_closed(), None);
        assert_eq!(self.bridge.sleep_state(), SleepInhibitState::Armed);

        // Re-sync then full disconnect also emits `Unavailable` and clears lid state.
        self.event_tx
            .send(LogindEvent::LidClosedSynced(true))
            .expect("send LidClosedSynced(true)");
        let _ = self.bridge.poll(state, false, t0 + Duration::from_secs(62));
        assert_eq!(self.bridge.lid_closed(), Some(true));

        self.event_tx
            .send(LogindEvent::Disconnected)
            .expect("send Disconnected");
        let out_disc = self.bridge.poll(state, false, t0 + Duration::from_secs(63));
        assert_eq!(out_disc.lid_update, Some(LogindLidUpdate::Unavailable));
        assert_eq!(self.bridge.lid_closed(), None);
        assert_eq!(self.bridge.sleep_state(), SleepInhibitState::Offline);
    }
}
