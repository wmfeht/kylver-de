// SPDX-License-Identifier: MIT

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use kylver_tokens::XdgEnv;
use kylver_tokens::updates::{
    AvailableReleaseInfo, BuildInfo, DetectionReport, InstallSource, UpdateCheckStatus,
    UpdateSnapshot, UpdateState, UpdatesConfig, detect_install_source,
};
use tokio::sync::Notify;

use super::cache::{UpdatePaths, read_check_cache, read_update_state, write_update_state};
use super::probe::{
    ProbeEndpoints, ProbeOutcome, check_for_updates_blocking, is_canonical_tag, outcome_from_cache,
};
use crate::notifications::{IncomingNotification, NotificationService, NotificationUrgency};

pub const UPDATE_OPEN_ACTION_KEY: &str = "kylver-update-open";
pub const UPDATE_SKIP_ACTION_PREFIX: &str = "kylver-update-skip:";
pub const UPDATE_AVAILABLE_SYNC_TAG: &str = "kylver-update-available";
pub const UPDATE_RESTART_SYNC_TAG: &str = "kylver-update-restart";
pub const UPDATE_CHECK_DISABLE_ENV: &str = "KYLVER_DISABLE_UPDATE_CHECK";

pub const STARTUP_CHECK_DELAY: Duration = Duration::from_secs(30);
pub const DAILY_CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

#[must_use]
pub fn update_skip_action_key(tag: &str) -> String {
    format!("{UPDATE_SKIP_ACTION_PREFIX}{tag}")
}

#[must_use]
pub fn parse_update_skip_action_key(key: Option<&str>) -> Option<&str> {
    let raw = key?.strip_prefix(UPDATE_SKIP_ACTION_PREFIX)?;
    let trimmed = raw.trim();
    is_canonical_tag(trimmed).then_some(trimmed)
}

#[must_use]
pub fn update_checks_disabled_by_env() -> bool {
    std::env::var(UPDATE_CHECK_DISABLE_ENV)
        .ok()
        .is_some_and(|val| matches!(val.trim(), "1" | "true" | "TRUE" | "yes"))
}

type Subscriber = Arc<dyn Fn(&UpdateSnapshot) + Send + Sync>;

struct UpdateServiceInner {
    snapshot: Mutex<UpdateSnapshot>,
    config: Mutex<UpdatesConfig>,
    state: Mutex<UpdateState>,
    paths: UpdatePaths,
    endpoints: ProbeEndpoints,
    notifications: Option<NotificationService>,
    subscribers: Mutex<Vec<Subscriber>>,
    generation: AtomicU64,
    next_claim_token: AtomicU64,
    in_flight_token: AtomicU64,
    restart_notified: AtomicBool,
    wakeup: Arc<Notify>,
    env_disabled: bool,
}

struct InFlightGuard {
    inner: Arc<UpdateServiceInner>,
    token: u64,
}

impl InFlightGuard {
    fn clear(&mut self) {
        if self.token != 0 {
            let _ = self.inner.in_flight_token.compare_exchange(
                self.token,
                0,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
            self.token = 0;
        }
    }
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.clear();
    }
}

#[derive(Clone)]
pub struct UpdateService {
    inner: Arc<UpdateServiceInner>,
}

impl UpdateService {
    #[must_use]
    pub fn new(
        config: UpdatesConfig,
        xdg: &XdgEnv,
        notifications: Option<NotificationService>,
    ) -> Self {
        let paths = UpdatePaths::from_xdg(xdg);
        let build = BuildInfo::current();
        let detection = detect_install_source();
        Self::from_parts(
            config,
            build,
            detection,
            paths,
            ProbeEndpoints::default(),
            notifications,
            update_checks_disabled_by_env(),
        )
    }

    #[must_use]
    pub fn offline(config: UpdatesConfig, root: &std::path::Path) -> Self {
        Self::from_parts(
            config,
            BuildInfo::current(),
            DetectionReport {
                executable: None,
                source: InstallSource::DevCheckout,
            },
            UpdatePaths::from_root(root),
            ProbeEndpoints::default(),
            None,
            true,
        )
    }

    #[must_use]
    pub fn offline_ephemeral(config: UpdatesConfig) -> Self {
        Self::from_parts(
            config,
            BuildInfo::current(),
            DetectionReport {
                executable: None,
                source: InstallSource::DevCheckout,
            },
            UpdatePaths::none(),
            ProbeEndpoints::default(),
            None,
            true,
        )
    }

    #[must_use]
    pub fn from_parts(
        config: UpdatesConfig,
        build_info: BuildInfo,
        detection: DetectionReport,
        paths: UpdatePaths,
        endpoints: ProbeEndpoints,
        notifications: Option<NotificationService>,
        env_disabled: bool,
    ) -> Self {
        let state = paths
            .state_file
            .as_deref()
            .map(read_update_state)
            .unwrap_or_default();
        let binary_replaced = build_info.updater_enabled
            && detection
                .executable
                .as_ref()
                .is_some_and(|exe| exe.replaced_on_disk);
        let effective_channel = detection.source.pinned_channel().unwrap_or(config.channel);
        let mut status = if build_info.updater_enabled {
            UpdateCheckStatus::Idle
        } else {
            UpdateCheckStatus::Disabled
        };
        let mut last_checked_unix_secs = None;
        let mut last_succeeded_unix_secs = None;

        if build_info.updater_enabled
            && let Some(cached) = paths.check_cache.as_deref().and_then(read_check_cache)
            && cached.channel == effective_channel.as_str()
            && cached.failure.is_none()
        {
            match outcome_from_cache(
                &detection.source,
                &cached,
                effective_channel,
                &build_info.installed_version(),
                &endpoints.releases_url,
            ) {
                ProbeOutcome::Available {
                    release,
                    checked_at,
                } => {
                    status = UpdateCheckStatus::Available { release };
                    last_checked_unix_secs = Some(checked_at);
                    last_succeeded_unix_secs = Some(checked_at);
                }
                ProbeOutcome::UpToDate { checked_at } => {
                    status = UpdateCheckStatus::UpToDate;
                    last_checked_unix_secs = Some(checked_at);
                    last_succeeded_unix_secs = Some(checked_at);
                }
                ProbeOutcome::Failed { .. } => {}
            }
        }

        let snapshot = UpdateSnapshot {
            build_info,
            install_source: detection.source,
            binary_replaced_on_disk: binary_replaced,
            effective_channel,
            status,
            last_checked_unix_secs,
            last_succeeded_unix_secs,
            skipped_tag: state.skipped_tag.clone(),
            current_release_notes: None,
        };
        Self {
            inner: Arc::new(UpdateServiceInner {
                snapshot: Mutex::new(snapshot),
                config: Mutex::new(config),
                state: Mutex::new(state),
                paths,
                endpoints,
                notifications,
                subscribers: Mutex::new(Vec::new()),
                generation: AtomicU64::new(0),
                next_claim_token: AtomicU64::new(1),
                in_flight_token: AtomicU64::new(0),
                restart_notified: AtomicBool::new(false),
                wakeup: Arc::new(Notify::new()),
                env_disabled,
            }),
        }
    }

    pub fn subscribe(&self, cb: Subscriber) {
        self.inner
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(cb);
    }

    #[must_use]
    pub fn wakeup_notifier(&self) -> Arc<Notify> {
        Arc::clone(&self.inner.wakeup)
    }

    pub fn notify_wakeup(&self) {
        self.inner.wakeup.notify_one();
    }

    #[must_use]
    pub fn snapshot(&self) -> UpdateSnapshot {
        self.inner
            .snapshot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    #[must_use]
    pub fn config(&self) -> UpdatesConfig {
        *self
            .inner
            .config
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn refresh_from_disk(&self) -> UpdateSnapshot {
        let disk_state = self
            .inner
            .paths
            .state_file
            .as_deref()
            .map(read_update_state);
        if let Some(ref latest_state) = disk_state {
            let mut st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *st = latest_state.clone();
        }
        let disk_cache = self
            .inner
            .paths
            .check_cache
            .as_deref()
            .and_then(read_check_cache);

        let (changed, snapshot) = {
            let mut snap = self
                .inner
                .snapshot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let before = snap.clone();
            if let Some(latest_state) = disk_state {
                snap.skipped_tag = latest_state.skipped_tag;
            }
            if snap.build_info.updater_enabled
                && !matches!(snap.status, UpdateCheckStatus::Checking)
                && let Some(cached) = disk_cache
                && cached.channel == snap.effective_channel.as_str()
                && cached.failure.is_none()
                && snap
                    .last_checked_unix_secs
                    .is_none_or(|ts| cached.checked_at >= ts)
            {
                match outcome_from_cache(
                    &snap.install_source,
                    &cached,
                    snap.effective_channel,
                    &snap.build_info.installed_version(),
                    &self.inner.endpoints.releases_url,
                ) {
                    ProbeOutcome::Available {
                        release,
                        checked_at,
                    } => {
                        snap.status = UpdateCheckStatus::Available { release };
                        snap.last_checked_unix_secs = Some(checked_at);
                        snap.last_succeeded_unix_secs = Some(checked_at);
                    }
                    ProbeOutcome::UpToDate { checked_at } => {
                        snap.status = UpdateCheckStatus::UpToDate;
                        snap.last_checked_unix_secs = Some(checked_at);
                        snap.last_succeeded_unix_secs = Some(checked_at);
                    }
                    ProbeOutcome::Failed { .. } => {}
                }
            }
            let changed = *snap != before;
            (changed, snap.clone())
        };
        if changed {
            self.emit(&snapshot);
        }
        snapshot
    }

    pub fn apply_config(&self, next: UpdatesConfig) {
        let prev = {
            let mut cfg = self
                .inner
                .config
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let prev = *cfg;
            *cfg = next;
            prev
        };

        let mut changed = false;
        let mut channel_changed = false;
        let snapshot = {
            let mut snap = self
                .inner
                .snapshot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let effective = snap.install_source.pinned_channel().unwrap_or(next.channel);
            if snap.effective_channel != effective {
                snap.effective_channel = effective;
                snap.last_checked_unix_secs = None;
                snap.last_succeeded_unix_secs = None;
                if snap.build_info.updater_enabled {
                    snap.status = UpdateCheckStatus::Idle;
                }
                self.inner.generation.fetch_add(1, Ordering::AcqRel);
                self.inner.in_flight_token.store(0, Ordering::Release);
                changed = true;
                channel_changed = true;
            }
            if prev.auto_check && !next.auto_check && snap.build_info.updater_enabled {
                self.inner.generation.fetch_add(1, Ordering::AcqRel);
                self.inner.in_flight_token.store(0, Ordering::Release);
                if matches!(snap.status, UpdateCheckStatus::Checking) {
                    snap.status = UpdateCheckStatus::Idle;
                }
                changed = true;
            }
            snap.clone()
        };

        if changed {
            self.emit(&snapshot);
        }
        if (!prev.auto_check && next.auto_check) || (next.auto_check && channel_changed) {
            self.notify_wakeup();
        }
    }

    #[must_use]
    pub fn should_run_automatic_check(&self) -> bool {
        if self.inner.env_disabled {
            return false;
        }
        let cfg = self.config();
        if !cfg.auto_check {
            return false;
        }
        let snap = self.snapshot();
        snap.build_info.updater_enabled && !snap.install_source.suppresses_auto_checks()
    }

    pub fn check_now_blocking(&self, force: bool) -> UpdateSnapshot {
        if self.inner.env_disabled {
            return self.snapshot();
        }
        let token = self.allocate_claim_token();
        self.inner.in_flight_token.store(token, Ordering::Release);
        let guard = InFlightGuard {
            inner: Arc::clone(&self.inner),
            token,
        };
        self.check_now_blocking_with_guard(force, None, guard)
    }

    fn allocate_claim_token(&self) -> u64 {
        loop {
            let token = self.inner.next_claim_token.fetch_add(1, Ordering::Relaxed);
            if token != 0 {
                return token;
            }
        }
    }

    fn check_now_blocking_with_guard(
        &self,
        force: bool,
        expected_generation: Option<u64>,
        mut guard: InFlightGuard,
    ) -> UpdateSnapshot {
        if self.inner.env_disabled {
            return self.snapshot();
        }
        let (build, source, channel, generation) = {
            let mut snap = self
                .inner
                .snapshot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if !snap.build_info.updater_enabled {
                snap.status = UpdateCheckStatus::Disabled;
                return snap.clone();
            }
            if let Some(expected_gen) = expected_generation {
                let superseded = self.inner.generation.load(Ordering::Acquire) != expected_gen
                    || self.inner.in_flight_token.load(Ordering::Acquire) != guard.token
                    || (!force && !self.config().auto_check);
                if superseded {
                    guard.clear();
                    return snap.clone();
                }
            }
            let generation = self.inner.generation.fetch_add(1, Ordering::AcqRel) + 1;
            snap.status = UpdateCheckStatus::Checking;
            let build = snap.build_info.clone();
            let source = snap.install_source.clone();
            let channel = snap.effective_channel;
            let copy = snap.clone();
            drop(snap);
            self.emit(&copy);
            (build, source, channel, generation)
        };

        let installed = build.installed_version();
        let outcome = check_for_updates_blocking(
            &source,
            channel,
            &installed,
            self.inner.paths.check_cache.as_deref(),
            force,
            &self.inner.endpoints,
        );

        let result = self.apply_outcome(generation, outcome);
        guard.clear();
        result
    }

    pub fn spawn_check(&self, handle: &tokio::runtime::Handle, force: bool) {
        if self.inner.env_disabled {
            return;
        }
        if !self.snapshot().build_info.updater_enabled {
            return;
        }
        let expected_generation = self.inner.generation.load(Ordering::Acquire);
        let claim_token = self.allocate_claim_token();
        if self
            .inner
            .in_flight_token
            .compare_exchange(0, claim_token, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let guard = InFlightGuard {
            inner: Arc::clone(&self.inner),
            token: claim_token,
        };
        let svc = self.clone();
        handle.spawn_blocking(move || {
            let _ = svc.check_now_blocking_with_guard(force, Some(expected_generation), guard);
        });
    }

    pub fn skip_version(&self, tag: &str) -> UpdateSnapshot {
        let trimmed = tag.trim();
        if !is_canonical_tag(trimmed) {
            return self.snapshot();
        }
        self.mutate_state(|st| {
            st.skipped_tag = Some(trimmed.to_owned());
        });
        let snapshot = {
            let mut snap = self
                .inner
                .snapshot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            snap.skipped_tag = Some(trimmed.to_owned());
            snap.clone()
        };
        self.emit(&snapshot);
        snapshot
    }

    pub fn clear_skipped(&self) -> UpdateSnapshot {
        self.mutate_state(|st| {
            st.skipped_tag = None;
        });
        let snapshot = {
            let mut snap = self
                .inner
                .snapshot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            snap.skipped_tag = None;
            snap.clone()
        };
        self.emit(&snapshot);
        snapshot
    }

    pub fn refresh_binary_state(&self) -> bool {
        if !self.snapshot().build_info.updater_enabled {
            return false;
        }
        let replaced = kylver_tokens::updates::installed_executable()
            .map(|info| info.replaced_on_disk)
            .unwrap_or(false);
        let (changed, snapshot) = {
            let mut snap = self
                .inner
                .snapshot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let changed = snap.binary_replaced_on_disk != replaced;
            snap.binary_replaced_on_disk = replaced;
            (changed, snap.clone())
        };
        if changed {
            self.emit(&snapshot);
            if replaced && !self.inner.restart_notified.swap(true, Ordering::AcqRel) {
                self.notify_restart_required(&snapshot);
            }
        }
        replaced
    }

    fn mutate_state(&self, mutate: impl FnOnce(&mut UpdateState)) {
        let mut st = self
            .inner
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(path) = self.inner.paths.state_file.as_deref() {
            *st = read_update_state(path);
        }
        mutate(&mut st);
        if let Some(path) = self.inner.paths.state_file.as_deref() {
            write_update_state(path, &st);
        }
    }

    fn apply_outcome(&self, generation: u64, outcome: ProbeOutcome) -> UpdateSnapshot {
        let disk_state = self
            .inner
            .paths
            .state_file
            .as_deref()
            .map(read_update_state);
        if let Some(ref latest_state) = disk_state {
            let mut st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            *st = latest_state.clone();
        }
        let (snapshot, newly_available) = {
            let mut snap = self
                .inner
                .snapshot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.inner.generation.load(Ordering::Acquire) != generation {
                return snap.clone();
            }
            if let Some(latest_state) = disk_state {
                snap.skipped_tag = latest_state.skipped_tag;
            }
            let mut newly_available: Option<AvailableReleaseInfo> = None;
            match outcome {
                ProbeOutcome::UpToDate { checked_at } => {
                    snap.status = UpdateCheckStatus::UpToDate;
                    snap.last_checked_unix_secs = Some(checked_at);
                    snap.last_succeeded_unix_secs = Some(checked_at);
                }
                ProbeOutcome::Available {
                    release,
                    checked_at,
                } => {
                    newly_available = Some((*release).clone());
                    snap.status = UpdateCheckStatus::Available { release };
                    snap.last_checked_unix_secs = Some(checked_at);
                    snap.last_succeeded_unix_secs = Some(checked_at);
                }
                ProbeOutcome::Failed {
                    message,
                    checked_at,
                } => {
                    snap.status = UpdateCheckStatus::Failed { message };
                    snap.last_checked_unix_secs = Some(checked_at);
                }
            }
            (snap.clone(), newly_available)
        };

        self.emit(&snapshot);
        if let Some(release) = newly_available {
            self.maybe_notify_available(&snapshot, &release);
        }
        snapshot
    }

    fn maybe_notify_available(&self, snapshot: &UpdateSnapshot, release: &AvailableReleaseInfo) {
        if !snapshot.build_info.updater_enabled {
            return;
        }
        let cfg = self.config();
        if !cfg.notify {
            return;
        }
        let Some(notifications) = self.inner.notifications.as_ref() else {
            return;
        };
        let should_notify = {
            let mut st = self
                .inner
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(path) = self.inner.paths.state_file.as_deref() {
                *st = read_update_state(path);
            }
            if st.is_skipped(&release.tag) || st.was_notified(&release.tag) {
                false
            } else {
                st.last_notified_tag = Some(release.tag.clone());
                if let Some(path) = self.inner.paths.state_file.as_deref() {
                    write_update_state(path, &st);
                }
                true
            }
        };
        if !should_notify {
            return;
        }

        let summary = format!("Kylver v{} available", release.version);
        let body = format!(
            "{} · Open Settings → Updates to review release notes and upgrade instructions.",
            snapshot.install_source.display_name(),
        );
        let incoming = IncomingNotification {
            app_name: "Kylver".to_owned(),
            replaces_id: 0,
            app_icon: "system-software-update".to_owned(),
            summary,
            body,
            actions: vec![
                UPDATE_OPEN_ACTION_KEY.to_owned(),
                "View Update".to_owned(),
                update_skip_action_key(&release.tag),
                "Skip Version".to_owned(),
            ],
            urgency: NotificationUrgency::Normal,
            desktop_entry: Some("kylver-settings".to_owned()),
            category: Some("device".to_owned()),
            sync_tag: Some(UPDATE_AVAILABLE_SYNC_TAG.to_owned()),
            ..IncomingNotification::default()
        };
        let _ = notifications.ingest(incoming);
    }

    fn notify_restart_required(&self, snapshot: &UpdateSnapshot) {
        if !snapshot.build_info.updater_enabled {
            return;
        }
        let Some(notifications) = self.inner.notifications.as_ref() else {
            return;
        };
        let incoming = IncomingNotification {
            app_name: "Kylver".to_owned(),
            replaces_id: 0,
            app_icon: "system-reboot".to_owned(),
            summary: "Kylver updated on disk".to_owned(),
            body: format!(
                "Running v{}. Restart kylver-shell or log out and back in to use the new compositor.",
                snapshot.build_info.version
            ),
            actions: vec![UPDATE_OPEN_ACTION_KEY.to_owned(), "View Updates".to_owned()],
            urgency: NotificationUrgency::Normal,
            desktop_entry: Some("kylver-settings".to_owned()),
            category: Some("device".to_owned()),
            sync_tag: Some(UPDATE_RESTART_SYNC_TAG.to_owned()),
            ..IncomingNotification::default()
        };
        let _ = notifications.ingest(incoming);
    }

    fn emit(&self, snapshot: &UpdateSnapshot) {
        let listeners: Vec<Subscriber> = self
            .inner
            .subscribers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        for cb in listeners {
            cb(snapshot);
        }
    }
}
