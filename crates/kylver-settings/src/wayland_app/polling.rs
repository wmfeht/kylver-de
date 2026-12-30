// SPDX-License-Identifier: MIT

use std::time::{Duration, Instant};

use calloop::timer::{TimeoutAction, Timer};

use super::{LoopData, SettingsPage, adaptive_poll_interval};

impl LoopData {
    fn hardware_schedule(&mut self) -> Option<(SettingsPage, Duration)> {
        self.runtime.inspect_state(|s| {
            if let Some(interval) = diagnostics_poll_interval(s) {
                return Some((s.page, interval));
            }
            let discovering = s.bluetooth.default_adapter().is_some_and(|a| a.discovering);
            let interval = adaptive_poll_interval(
                s.page,
                s.window_active,
                discovering,
                s.display_revert_pending.is_some(),
            )?;
            Some((s.page, interval))
        })
    }

    fn disarm_hardware_poll_timer(&mut self) {
        if let Some(token) = self.hardware_poll_token.take() {
            self.loop_handle.remove(token);
        }
        self.hardware_poll_cadence = None;
        self.last_hardware_poll = None;
        self.last_hdr_revert_poll = None;
        self.last_polled_page = None;
    }

    pub(super) fn sync_hardware_poll_timer(&mut self) {
        let Some((page, cadence)) = self.hardware_schedule() else {
            self.disarm_hardware_poll_timer();
            return;
        };

        let page_changed = self.last_polled_page != Some(page);
        let cadence_changed = self.hardware_poll_cadence != Some(cadence);
        let schedule_changed = page_changed || cadence_changed;
        if self.hardware_poll_token.is_some() && !schedule_changed {
            return;
        }

        if let Some(token) = self.hardware_poll_token.take() {
            self.loop_handle.remove(token);
        }
        if page_changed {
            self.last_hardware_poll = None;
        }
        self.hardware_poll_cadence = Some(cadence);
        self.last_polled_page = Some(page);

        let timer = if page_changed {
            Timer::immediate()
        } else {
            Timer::from_duration(cadence)
        };

        self.arm_hardware_poll_timer(timer);
    }

    fn arm_hardware_poll_timer(&mut self, timer: Timer) {
        match self
            .loop_handle
            .insert_source(timer, |_, _, data: &mut Self| data.on_hardware_timeout())
        {
            Ok(token) => {
                self.hardware_poll_token = Some(token);
            }
            Err(err) => {
                tracing::warn!(error = %err, "failed to arm adaptive hardware poll timer");
                self.hardware_poll_cadence = None;
                self.last_polled_page = None;
            }
        }
    }

    fn on_hardware_timeout(&mut self) -> TimeoutAction {
        match self.tick_hardware_poll() {
            Some(next) => TimeoutAction::ToDuration(next),
            None => {
                self.hardware_poll_token = None;
                self.hardware_poll_cadence = None;
                self.last_hardware_poll = None;
                self.last_hdr_revert_poll = None;
                self.last_polled_page = None;
                TimeoutAction::Drop
            }
        }
    }

    fn tick_hardware_poll(&mut self) -> Option<Duration> {
        let (page, interval) = self.hardware_schedule()?;
        let now = Instant::now();
        if let Some(last) = self.last_hardware_poll {
            let elapsed = now.saturating_duration_since(last);
            if elapsed < interval {
                return Some(interval.saturating_sub(elapsed));
            }
        }
        self.last_hardware_poll = Some(now);
        self.last_polled_page = Some(page);

        let (has_pending, has_compositor_hdr) = self.runtime.inspect_state(|s| {
            let pending = s.display_revert_pending.as_ref();
            (
                pending.is_some(),
                pending.is_some_and(|p| !p.compositor_hdr_outputs.is_empty()),
            )
        });
        if !has_pending {
            self.last_hdr_revert_poll = None;
        }
        let poll_hdr_now =
            should_poll_hdr_revert(has_compositor_hdr, self.last_hdr_revert_poll, now);
        if poll_hdr_now {
            self.last_hdr_revert_poll = Some(now);
        }

        let _ = self.runtime.update_state(|state, _| {
            let mut changed = false;
            if poll_hdr_now {
                changed |= state.poll_displays();
            }
            changed |= state.tick_display_revert_countdown(now);
            let skip_displays_refresh = poll_hdr_now && state.page == SettingsPage::Displays;
            if state.window_active && !skip_displays_refresh {
                changed |= state.refresh_active_hardware_page();
            }
            changed
        });
        self.poll_and_render();

        let (next_page, next_interval) = self.hardware_schedule()?;
        self.hardware_poll_cadence = Some(next_interval);
        self.last_polled_page = Some(next_page);
        Some(next_interval)
    }
}

pub(crate) fn should_poll_hdr_revert(
    has_compositor_hdr: bool,
    last_poll: Option<Instant>,
    now: Instant,
) -> bool {
    has_compositor_hdr
        && last_poll.is_none_or(|t| now.saturating_duration_since(t) >= Duration::from_secs(1))
}

fn diagnostics_poll_interval(state: &crate::state::SettingsState) -> Option<Duration> {
    if state.has_pending_diagnostics_run() || state.is_checking_for_updates() {
        return Some(Duration::from_millis(100));
    }
    if (state.page == SettingsPage::System && state.is_system_diagnostics_report_copied())
        || (state.page == SettingsPage::Updates && state.is_update_command_copied())
    {
        return Some(Duration::from_millis(250));
    }
    None
}
