// SPDX-License-Identifier: MIT

use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use super::{
    Clock, OutageStatus, OutageWindow, RETRY_DELAY, RETRY_WINDOW, RetryScope, SessionClock,
    Systemctl, WATCH_GRACE_WINDOW, is_transient_failure,
};
use crate::session::{
    CommandOutput, CommandRunner, ServiceExitOutcome, ServiceLifecycleState, ServiceWatchState,
    SessionBootstrapConfig, SessionEntryAction, SessionEnv, SessionEnvSync,
    SessionSupervisorBootstrap,
};

const REFUSED: &str =
    "Failed to connect to user scope bus via local transport: Connection refused\n";
const NO_SOCKET: &str =
    "Failed to connect to user scope bus via local transport: No such file or directory\n";
const POLL: Duration = Duration::from_millis(250);

#[derive(Debug)]
struct FakeClock {
    start: Instant,
    elapsed: Mutex<Duration>,
}

impl FakeClock {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            start: Instant::now(),
            elapsed: Mutex::new(Duration::ZERO),
        })
    }

    fn elapsed(&self) -> Duration {
        *self.elapsed.lock().expect("lock fake clock")
    }

    fn handle(self: &Arc<Self>) -> SessionClock {
        SessionClock::custom(self.clone())
    }
}

impl Clock for FakeClock {
    fn now(&self) -> Instant {
        self.start + self.elapsed()
    }

    fn sleep(&self, duration: Duration) {
        *self.elapsed.lock().expect("lock fake clock") += duration;
    }
}

#[derive(Debug, Clone, Copy)]
enum Reply {
    Ok(&'static str),
    Fail(&'static str),
    Timeout,
    SpawnError,
}

impl Reply {
    fn into_result(self) -> std::io::Result<CommandOutput> {
        let out = |code, stdout: &str, stderr: &str, timed_out| {
            Ok(CommandOutput {
                status_code: code,
                stdout: stdout.to_owned(),
                stderr: stderr.to_owned(),
                timed_out,
            })
        };
        match self {
            Self::Ok(stdout) => out(Some(0), stdout, "", false),
            Self::Fail(stderr) => out(Some(1), "", stderr, false),
            Self::Timeout => out(None, "", "", true),
            Self::SpawnError => Err(std::io::ErrorKind::NotFound.into()),
        }
    }
}

#[derive(Default)]
struct Script {
    queued: VecDeque<Reply>,
    fallback: Option<Reply>,
    calls: usize,
}

#[derive(Default)]
struct FakeRunner {
    scripts: Mutex<BTreeMap<&'static str, Script>>,
    timeout_clock: Option<Arc<FakeClock>>,
}

impl FakeRunner {
    fn script(self, verb: &'static str, replies: &[Reply]) -> Self {
        self.edit(verb, |s| s.queued.extend(replies));
        self
    }

    fn always(self, verb: &'static str, reply: Reply) -> Self {
        self.edit(verb, |s| s.fallback = Some(reply));
        self
    }

    fn edit(&self, verb: &'static str, f: impl FnOnce(&mut Script)) {
        f(self
            .scripts
            .lock()
            .expect("lock scripts")
            .entry(verb)
            .or_default());
    }

    fn calls(&self, verb: &'static str) -> usize {
        let mut calls = 0;
        self.edit(verb, |s| calls = s.calls);
        calls
    }

    fn next_reply(&self, verb: &str) -> Reply {
        let mut scripts = self.scripts.lock().expect("lock scripts");
        let Some(script) = scripts.get_mut(verb) else {
            return Reply::Ok("");
        };
        script.calls += 1;
        script
            .queued
            .pop_front()
            .or(script.fallback)
            .unwrap_or(Reply::Ok(""))
    }
}

impl CommandRunner for FakeRunner {
    fn run_with_timeout(
        &self,
        _program: &str,
        args: &[&str],
        _envs: &BTreeMap<String, String>,
        timeout: Duration,
    ) -> std::io::Result<CommandOutput> {
        let reply = self.next_reply(args.get(1).copied().unwrap_or_default());
        if let (Reply::Timeout, Some(clock)) = (reply, &self.timeout_clock) {
            clock.sleep(timeout);
        }
        reply.into_result()
    }

    fn spawn_detached(
        &self,
        _program: &str,
        _args: &[&str],
        _envs: &BTreeMap<String, String>,
    ) -> std::io::Result<()> {
        Ok(())
    }
}

fn supervisor(
    runner: FakeRunner,
    clock: &Arc<FakeClock>,
) -> SessionSupervisorBootstrap<FakeRunner> {
    let config = SessionBootstrapConfig {
        poll_interval: POLL,
        ..SessionBootstrapConfig::default()
    };
    let mut bootstrap = SessionSupervisorBootstrap::with_runner(config, runner);
    bootstrap.clock = clock.handle();
    bootstrap
}

fn run_session(
    bootstrap: &SessionSupervisorBootstrap<FakeRunner>,
) -> anyhow::Result<SessionEntryAction> {
    bootstrap.run_with_env_and_signals(&BTreeMap::new(), None)
}

fn attempts_within(window: Duration, interval: Duration) -> usize {
    usize::try_from(window.as_millis() / interval.as_millis()).expect("attempt count") + 1
}

fn watch_after(states: &[ServiceLifecycleState]) -> (ServiceWatchState, Instant) {
    let mut watch = ServiceWatchState::default();
    let now = Instant::now();
    for &state in states {
        assert_eq!(watch.step(state, now), None);
    }
    (watch, now)
}

#[test]
fn outage_window_expires_at_the_deadline_and_restarts_after_clear() {
    let t0 = Instant::now();
    let window = Duration::from_secs(4);
    let mut outage = OutageWindow::default();

    assert_eq!(outage.record_failure(t0, window), OutageStatus::Started);
    assert_eq!(
        outage.record_failure(t0 + window - POLL, window),
        OutageStatus::Ongoing
    );
    assert_eq!(
        outage.record_failure(t0 + window, window),
        OutageStatus::Expired
    );
    assert!(outage.clear());
    assert!(!outage.clear());
    assert_eq!(
        outage.record_failure(t0 + window, window),
        OutageStatus::Started
    );
}

#[test]
fn watch_gives_up_only_after_the_grace_window() {
    use ServiceLifecycleState::{Active, Unknown};

    let (mut watch, t0) = watch_after(&[Active, Unknown]);
    assert_eq!(watch.step(Unknown, t0 + WATCH_GRACE_WINDOW - POLL), None);
    assert_eq!(
        watch.step(Unknown, t0 + WATCH_GRACE_WINDOW),
        Some(ServiceExitOutcome::Completed)
    );
}

#[test]
fn watch_resets_the_grace_window_on_any_known_state() {
    use ServiceLifecycleState::{Active, Deactivating, Inactive, Unknown};

    for known in [Active, Deactivating, Inactive] {
        let (mut watch, t0) = watch_after(&[Unknown]);
        let recovered = t0 + WATCH_GRACE_WINDOW - POLL;
        assert_eq!(watch.step(known, recovered), None);
        assert_eq!(watch.step(Unknown, recovered), None);
        assert_eq!(
            watch.step(Unknown, recovered + WATCH_GRACE_WINDOW - POLL),
            None
        );
        assert_eq!(
            watch.step(Unknown, recovered + WATCH_GRACE_WINDOW),
            Some(ServiceExitOutcome::Completed)
        );
    }
}

#[test]
fn watch_ends_promptly_when_the_service_stops_or_fails() {
    use ServiceLifecycleState::{Active, Deactivating, Failed, Inactive, Unknown};

    let cases = [
        (Inactive, ServiceExitOutcome::Completed),
        (Deactivating, ServiceExitOutcome::Completed),
        (Failed, ServiceExitOutcome::Failed),
    ];
    for (state, outcome) in cases {
        for history in [&[Active][..], &[Active, Unknown][..]] {
            let (mut watch, now) = watch_after(history);
            assert_eq!(watch.step(state, now), Some(outcome));
        }
    }
    let (mut watch, now) = watch_after(&[]);
    assert_eq!(watch.step(Failed, now), Some(ServiceExitOutcome::Failed));
}

#[test]
fn session_survives_transient_poll_failures() {
    let clock = FakeClock::new();
    let polls = [
        Reply::Ok("active"),
        Reply::Fail(REFUSED),
        Reply::Timeout,
        Reply::SpawnError,
        Reply::Ok("refreshing"),
        Reply::Fail(REFUSED),
        Reply::Ok("active"),
        Reply::Ok("inactive"),
    ];
    let bootstrap = supervisor(FakeRunner::default().script("show", &polls), &clock);

    assert_eq!(
        run_session(&bootstrap).expect("session"),
        SessionEntryAction::ManagedSessionCompleted
    );
    assert_eq!(bootstrap.runner.calls("show"), polls.len());
}

#[test]
fn session_reports_service_failure_right_after_an_outage() {
    let clock = FakeClock::new();
    let polls = [
        Reply::Ok("active"),
        Reply::Fail(REFUSED),
        Reply::Ok("failed"),
    ];
    let bootstrap = supervisor(FakeRunner::default().script("show", &polls), &clock);

    assert!(run_session(&bootstrap).is_err());
    assert_eq!(bootstrap.runner.calls("show"), polls.len());
    assert_eq!(clock.elapsed(), POLL * 2);
}

#[test]
fn session_ends_when_the_manager_stays_unreachable() {
    let clock = FakeClock::new();
    let runner = FakeRunner::default()
        .script("show", &[Reply::Ok("active")])
        .always("show", Reply::Fail(REFUSED))
        .always("stop", Reply::Fail(REFUSED))
        .always("unset-environment", Reply::Fail(REFUSED));
    let bootstrap = supervisor(runner, &clock);

    assert_eq!(
        bootstrap.wait_for_service_exit(None),
        ServiceExitOutcome::Completed
    );
    assert_eq!(clock.elapsed(), POLL + WATCH_GRACE_WINDOW);

    bootstrap.teardown_systemd_session();
    assert_eq!(
        bootstrap.runner.calls("stop"),
        attempts_within(RETRY_WINDOW, RETRY_DELAY)
    );
    assert_eq!(bootstrap.runner.calls("unset-environment"), 1);
    assert_eq!(clock.elapsed(), POLL + WATCH_GRACE_WINDOW + RETRY_WINDOW);
}

#[test]
fn watch_window_counts_time_spent_in_timed_out_polls() {
    let clock = FakeClock::new();
    let mut runner = FakeRunner::default().always("show", Reply::Timeout);
    runner.timeout_clock = Some(clock.clone());
    let bootstrap = supervisor(runner, &clock);

    assert_eq!(
        bootstrap.wait_for_service_exit(None),
        ServiceExitOutcome::Completed
    );
    let cycle = bootstrap.config.command_timeout + POLL;
    assert!(clock.elapsed() <= WATCH_GRACE_WINDOW + cycle * 2);
    assert!(bootstrap.runner.calls("show") > 1);
}

#[test]
fn teardown_retries_transient_stop_and_unset_failures() {
    let clock = FakeClock::new();
    let runner = FakeRunner::default()
        .script(
            "stop",
            &[
                Reply::Fail(REFUSED),
                Reply::Fail("D-Bus connection terminated while waiting for jobs.\n"),
                Reply::Fail(NO_SOCKET),
            ],
        )
        .script("unset-environment", &[Reply::Fail(REFUSED)]);
    let bootstrap = supervisor(runner, &clock);

    bootstrap.teardown_systemd_session();
    assert_eq!(bootstrap.runner.calls("stop"), 4);
    assert_eq!(bootstrap.runner.calls("unset-environment"), 2);
    assert_eq!(clock.elapsed(), RETRY_DELAY * 4);
}

#[test]
fn teardown_does_not_retry_permanent_failures_or_timeouts() {
    for reply in [
        Reply::Fail("Failed to stop kylver-session.target: Unit kylver-session.target not loaded."),
        Reply::Fail("Job for kylver.service canceled."),
        Reply::Timeout,
        Reply::SpawnError,
    ] {
        let clock = FakeClock::new();
        let bootstrap = supervisor(FakeRunner::default().always("stop", reply), &clock);
        bootstrap.teardown_systemd_session();
        assert_eq!(bootstrap.runner.calls("stop"), 1, "{reply:?}");
        assert_eq!(clock.elapsed(), Duration::ZERO);
    }
}

#[test]
fn bootstrap_commands_retry_transient_failures() {
    let clock = FakeClock::new();
    let verbs = [
        "cat",
        "set-environment",
        "unset-environment",
        "reset-failed",
        "start",
    ];
    let mut runner =
        FakeRunner::default().script("show", &[Reply::Ok("active"), Reply::Ok("inactive")]);
    for verb in verbs {
        runner = runner.script(verb, &[Reply::Fail(REFUSED)]);
    }
    let bootstrap = supervisor(runner, &clock);

    assert_eq!(
        run_session(&bootstrap).expect("session"),
        SessionEntryAction::ManagedSessionCompleted
    );
    assert_eq!(clock.elapsed(), RETRY_DELAY * 5 + POLL);
}

#[test]
fn transient_classification_depends_on_scope() {
    let check = |reply: Reply, scope| is_transient_failure(&reply.into_result(), scope);

    for stderr in [
        REFUSED,
        "Failed to connect to bus: Connection refused",
        "Failed to stop kylver-session.target: Transport endpoint is not connected",
        "Failed to start kylver-session.target: Connection reset by peer",
        "Warning! D-Bus connection terminated.",
        "Failed to stop x.target: Remote peer disconnected",
    ] {
        assert!(check(Reply::Fail(stderr), RetryScope::Probe), "{stderr}");
        assert!(
            check(Reply::Fail(stderr), RetryScope::Established),
            "{stderr}"
        );
        assert!(!check(Reply::Fail(stderr), RetryScope::Never), "{stderr}");
    }
    assert!(!check(Reply::Fail(NO_SOCKET), RetryScope::Probe));
    assert!(check(Reply::Fail(NO_SOCKET), RetryScope::Established));
    assert!(!check(
        Reply::Fail("Failed to cat x.service: No such file or directory"),
        RetryScope::Established
    ));
    assert!(!check(Reply::Ok(""), RetryScope::Established));
}

#[test]
fn probe_falls_back_immediately_without_a_bus_socket() {
    let clock = FakeClock::new();
    let bootstrap = supervisor(
        FakeRunner::default().always("cat", Reply::Fail(NO_SOCKET)),
        &clock,
    );
    assert!(!bootstrap.is_systemd_session_available());
    assert_eq!(bootstrap.runner.calls("cat"), 1);
}

#[test]
fn retry_returns_the_last_failure_once_the_window_expires() {
    let clock = FakeClock::new();
    let runner = FakeRunner::default().always("start", Reply::Fail(REFUSED));
    let handle = clock.handle();
    let out = Systemctl {
        runner: &runner,
        clock: &handle,
        scope: RetryScope::Established,
    }
    .run(&["--user", "start"], Duration::from_secs(3))
    .expect("command output");

    assert_eq!(out.stderr, REFUSED);
    assert_eq!(clock.elapsed(), RETRY_WINDOW);
}

#[test]
fn env_sync_retries_transient_failures() {
    let clock = FakeClock::new();
    let runner = FakeRunner::default()
        .script("set-environment", &[Reply::Fail(REFUSED)])
        .script("unset-environment", &[Reply::Fail(REFUSED)])
        .script("show", &[Reply::Fail(REFUSED), Reply::Ok("active")]);
    let sync = SessionEnvSync::with_runner(runner).with_retry(clock.handle(), RetryScope::Probe);
    let env = SessionEnv::default().with_var("WAYLAND_DISPLAY", "wayland-1");

    assert!(sync.publish_startup(&env).systemd_updated);
    assert!(sync.is_systemd_autostart_active());
    assert!(sync.unset_session_env());
    assert_eq!(clock.elapsed(), RETRY_DELAY * 3);
}
