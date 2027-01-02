// SPDX-License-Identifier: MIT

use std::{
    collections::BTreeMap,
    fmt,
    sync::Arc,
    time::{Duration, Instant},
};

use tracing::debug;

use super::{CommandOutput, CommandRunner};

// systemd --user refuses bus connections while it re-executes, e.g. on package upgrades.
pub(super) const WATCH_GRACE_WINDOW: Duration = Duration::from_secs(10);

const RETRY_WINDOW: Duration = Duration::from_secs(5);

const RETRY_DELAY: Duration = Duration::from_millis(250);

const TRANSIENT_BUS_ERRORS: &[&str] = &[
    "connection refused",
    "connection reset",
    "connection aborted",
    "connection abort",
    "connection timed out",
    "connection terminated",
    "connection closed",
    "connection disconnected",
    "transport endpoint is not connected",
    "broken pipe",
    "resource temporarily unavailable",
    "peer disconnected",
    "disconnected from message bus",
];

const MISSING_BUS_SOCKET: &str = "no such file or directory";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OutageStatus {
    Started,
    Ongoing,
    Expired,
}

#[derive(Debug, Default)]
pub(super) struct OutageWindow {
    since: Option<Instant>,
}

impl OutageWindow {
    pub(super) fn record_failure(&mut self, now: Instant, window: Duration) -> OutageStatus {
        let Some(since) = self.since else {
            self.since = Some(now);
            return OutageStatus::Started;
        };
        if now.saturating_duration_since(since) >= window {
            OutageStatus::Expired
        } else {
            OutageStatus::Ongoing
        }
    }

    pub(super) fn clear(&mut self) -> bool {
        self.since.take().is_some()
    }
}

pub(super) trait Clock: fmt::Debug + Send + Sync {
    fn now(&self) -> Instant;
    fn sleep(&self, duration: Duration);
}

#[derive(Debug, Clone, Default)]
pub(super) struct SessionClock(Option<Arc<dyn Clock>>);

impl SessionClock {
    pub(super) const fn system() -> Self {
        Self(None)
    }

    #[cfg(test)]
    fn custom(clock: Arc<dyn Clock>) -> Self {
        Self(Some(clock))
    }

    pub(super) fn now(&self) -> Instant {
        self.0.as_ref().map_or_else(Instant::now, |c| c.now())
    }

    fn sleep(&self, duration: Duration) {
        match &self.0 {
            Some(clock) => clock.sleep(duration),
            None => std::thread::sleep(duration),
        }
    }

    pub(super) fn wait_or<T>(
        &self,
        duration: Duration,
        system_wait: impl FnOnce(Duration) -> Option<T>,
    ) -> Option<T> {
        match &self.0 {
            Some(clock) => {
                clock.sleep(duration);
                None
            }
            None => system_wait(duration),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RetryScope {
    // Before first contact a missing bus socket usually means there is no user manager.
    Probe,
    Established,
    Never,
}

pub(super) struct Systemctl<'a, R> {
    pub(super) runner: &'a R,
    pub(super) clock: &'a SessionClock,
    pub(super) scope: RetryScope,
}

impl<R: CommandRunner> Systemctl<'_, R> {
    pub(super) fn run(&self, args: &[&str], timeout: Duration) -> std::io::Result<CommandOutput> {
        // Transient failures are recognized by their untranslated strerror text.
        let envs = BTreeMap::from([("LC_ALL".to_owned(), "C".to_owned())]);
        let mut outage = OutageWindow::default();
        loop {
            let result = self
                .runner
                .run_with_timeout("systemctl", args, &envs, timeout);
            if !is_transient_failure(&result, self.scope) {
                return result;
            }
            if outage.record_failure(self.clock.now(), RETRY_WINDOW) == OutageStatus::Expired {
                return result;
            }
            debug!(
                target: "kylver_compositor::session",
                verb = args.get(1).copied().unwrap_or_default(),
                "systemd --user temporarily unreachable; retrying"
            );
            self.clock.sleep(RETRY_DELAY);
        }
    }
}

pub(super) fn is_transient_failure(
    result: &std::io::Result<CommandOutput>,
    scope: RetryScope,
) -> bool {
    match result {
        Ok(out) if scope != RetryScope::Never && !out.timed_out && !out.success() => {
            is_transient_bus_error(&out.stderr.to_ascii_lowercase(), scope)
        }
        _ => false,
    }
}

fn is_transient_bus_error(stderr: &str, scope: RetryScope) -> bool {
    if TRANSIENT_BUS_ERRORS.iter().any(|e| stderr.contains(e)) {
        return true;
    }
    scope == RetryScope::Established
        && stderr.contains("failed to connect to")
        && stderr.contains(MISSING_BUS_SOCKET)
}

#[cfg(test)]
mod tests;
