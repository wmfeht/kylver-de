// SPDX-License-Identifier: MIT

use std::f32::consts::TAU;
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

pub const SHAKE_ANIMATION_DURATION: Duration = Duration::from_millis(320);

pub const SHAKE_AMPLITUDE_PX: f32 = 14.0;

pub const POWER_CONFIRM_WINDOW: Duration = Duration::from_secs(4);

#[derive(Clone, Copy, Debug, Default)]
pub struct LockShakeAnimation {
    started_at: Option<Instant>,
}

impl LockShakeAnimation {
    #[must_use]
    pub const fn new() -> Self {
        Self { started_at: None }
    }

    pub fn trigger(&mut self, now: Instant) {
        self.started_at = Some(now);
    }

    pub fn clear(&mut self) {
        self.started_at = None;
    }

    #[must_use]
    pub fn is_active(&self, now: Instant) -> bool {
        self.started_at
            .is_some_and(|start| now.saturating_duration_since(start) < SHAKE_ANIMATION_DURATION)
    }

    #[must_use]
    pub fn offset_at(&self, now: Instant) -> f32 {
        let Some(start) = self.started_at else {
            return 0.0;
        };
        let elapsed = now.saturating_duration_since(start);
        if elapsed >= SHAKE_ANIMATION_DURATION {
            return 0.0;
        }
        let t = elapsed.as_secs_f32() / SHAKE_ANIMATION_DURATION.as_secs_f32();
        let envelope = (-3.6_f32 * t).exp() * (1.0 - t);
        let wave = (t * 3.5 * TAU).sin();
        SHAKE_AMPLITUDE_PX * envelope * wave
    }

    pub fn finish_if_elapsed(&mut self, now: Instant) -> bool {
        if let Some(start) = self.started_at
            && now.saturating_duration_since(start) >= SHAKE_ANIMATION_DURATION
        {
            self.started_at = None;
            return true;
        }
        false
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LockPowerAction {
    Suspend,
    Reboot,
    Shutdown,
}

impl LockPowerAction {
    #[must_use]
    pub const fn requires_confirmation(self) -> bool {
        matches!(self, Self::Reboot | Self::Shutdown)
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Suspend => "Suspend",
            Self::Reboot => "Reboot",
            Self::Shutdown => "Shutdown",
        }
    }

    #[must_use]
    pub const fn confirm_label(self) -> &'static str {
        match self {
            Self::Suspend => "Suspend",
            Self::Reboot => "Click again to reboot",
            Self::Shutdown => "Click again to shut down",
        }
    }

    #[must_use]
    pub const fn logind_method(self) -> &'static str {
        match self {
            Self::Suspend => "Suspend",
            Self::Reboot => "Reboot",
            Self::Shutdown => "PowerOff",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PowerTapOutcome {
    Armed(LockPowerAction),
    Execute(LockPowerAction),
}

#[derive(Clone, Copy, Debug, Default)]
pub struct PowerConfirmState {
    pending: Option<(LockPowerAction, Instant)>,
}

impl PowerConfirmState {
    #[must_use]
    pub const fn new() -> Self {
        Self { pending: None }
    }

    pub fn tap(&mut self, action: LockPowerAction, now: Instant) -> PowerTapOutcome {
        if !action.requires_confirmation() {
            self.pending = None;
            return PowerTapOutcome::Execute(action);
        }
        if self.pending.is_some_and(|(armed, armed_at)| {
            armed == action && now.saturating_duration_since(armed_at) <= POWER_CONFIRM_WINDOW
        }) {
            self.pending = None;
            return PowerTapOutcome::Execute(action);
        }
        self.pending = Some((action, now));
        PowerTapOutcome::Armed(action)
    }

    #[must_use]
    pub fn armed_action(&self, now: Instant) -> Option<LockPowerAction> {
        let (action, armed_at) = self.pending?;
        if now.saturating_duration_since(armed_at) <= POWER_CONFIRM_WINDOW {
            Some(action)
        } else {
            None
        }
    }

    pub fn expire_if_needed(&mut self, now: Instant) -> bool {
        if let Some((_, armed_at)) = self.pending
            && now.saturating_duration_since(armed_at) > POWER_CONFIRM_WINDOW
        {
            self.pending = None;
            return true;
        }
        false
    }

    pub fn cancel(&mut self) -> bool {
        self.pending.take().is_some()
    }
}

pub fn dispatch_logind_power_action(action: LockPowerAction) {
    let method = action.logind_method();
    if let Err(err) = thread::Builder::new()
        .name("kylver-lock-power".to_owned())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(err) => {
                    tracing::warn!(error = %err, method, "failed to create tokio runtime for logind power action");
                    return;
                }
            };
            rt.block_on(async move {
                let conn = match zbus::Connection::system().await {
                    Ok(c) => c,
                    Err(err) => {
                        tracing::warn!(error = %err, method, "failed to connect to system D-Bus for logind power action");
                        return;
                    }
                };
                let proxy = match zbus::Proxy::new(
                    &conn,
                    "org.freedesktop.login1",
                    "/org/freedesktop/login1",
                    "org.freedesktop.login1.Manager",
                )
                .await
                {
                    Ok(p) => p,
                    Err(err) => {
                        tracing::warn!(error = %err, method, "failed to create logind Manager proxy");
                        return;
                    }
                };
                if let Err(err) = proxy.call_method(method, &(true,)).await {
                    tracing::warn!(error = %err, method, "logind power action call failed");
                }
            });
        })
    {
        tracing::warn!(error = %err, method, "failed to spawn logind power action thread");
    }
}
