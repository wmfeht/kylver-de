// SPDX-License-Identifier: MIT

mod choices;

use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use kylver_services::notifications::{
    IncomingNotification, MAX_LIVE_TOASTS, NotificationImageResolver, NotificationPaths,
    NotificationSnapshot, NotificationStore, NotificationUrgency, NotificationsConfig,
    NotifyOutcome,
};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use tempfile::TempDir;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum NotifAction {
    Ingest {
        app: String,
        summary: String,
        replaces_id: u32,
        sync_tag: Option<String>,
        transient: bool,
        resident: bool,
        urgency: u8,
        expire_timeout: i32,
        has_default_action: bool,
        has_reply_action: bool,
    },
    AdvanceMs(u64),
    ExpireDue,
    PauseTimers,
    ResumeTimers,
    ToggleDnd,
    SetFullscreen(bool),
    MuteApp {
        app: String,
        muted: bool,
    },
    RemoveActive(u32),
    DismissNewest,
    DismissAll,
    DismissBySummary(String),
    Invoke(Option<u32>),
    InvokeAction {
        id: u32,
        key: String,
    },
    RemoveHistory(u32),
    MarkAllRead,
    ClearHistory,
    UpdateConfig {
        history_limit: usize,
        pause_on_hover: bool,
        quiet_on_fullscreen: bool,
        critical_bypasses_dnd: bool,
        persist_history: bool,
    },
    BurstIngest(u32),
    FlushAndReloadCheck,
}

pub struct NotifApp {
    pub _tmp: TempDir,
    pub paths: NotificationPaths,
    pub store: NotificationStore,
    pub resolver: NotificationImageResolver,
    pub now: Instant,
    pub last_ingest: Option<(u32, bool, bool, NotifyOutcome)>, // (replaces_id, transient, had_prev_active, outcome)
    pub reload_mismatch: Option<String>,
    pub last_expired: bool,
    pub last_resumed_by_config: bool,
}

#[derive(Clone, Debug, Serialize)]
pub struct NotifSnap {
    pub dnd: bool,
    pub timers_paused: bool,
    pub active_ids: Vec<u32>,
    pub history_ids: Vec<u32>,
    pub unread_count: usize,
    pub history_limit: usize,
}

pub struct NotifHost;

impl Host for NotifHost {
    type App = NotifApp;
    type Action = NotifAction;
    type Reply = ();
    type Snap = NotifSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<NotifApp, Failure> {
        let tmp = tempfile::tempdir()
            .map_err(|e| Failure::assert("tempdir", format!("tempdir failed: {e}")))?;
        let paths = NotificationPaths::from_dir(tmp.path());
        let cfg = NotificationsConfig {
            history_limit: 20, // minimum clamped value
            ..NotificationsConfig::default()
        };
        let store = NotificationStore::new(cfg, paths.clone());
        Ok(NotifApp {
            _tmp: tmp,
            paths,
            store,
            resolver: NotificationImageResolver::default(),
            now: Instant::now(),
            last_ingest: None,
            reload_mismatch: None,
            last_expired: false,
            last_resumed_by_config: false,
        })
    }

    fn act(&self, app: &mut NotifApp, action: NotifAction, _ctx: &HostCtx) -> Result<(), Failure> {
        app.reset_postconditions();

        match action {
            NotifAction::Ingest {
                app: app_name,
                summary,
                replaces_id,
                sync_tag,
                transient,
                resident,
                urgency,
                expire_timeout,
                has_default_action,
                has_reply_action,
            } => {
                app.ingest(IncomingNotification {
                    app_name,
                    replaces_id,
                    summary,
                    body: "body text".to_owned(),
                    actions: notification_actions(has_default_action, has_reply_action),
                    expire_timeout,
                    urgency: NotificationUrgency::from_dbus_byte(urgency),
                    sync_tag,
                    transient,
                    resident,
                    ..IncomingNotification::default()
                });
            }
            NotifAction::BurstIngest(count) => app.ingest_burst(count),
            NotifAction::AdvanceMs(ms) => app.now += Duration::from_millis(ms),
            NotifAction::ExpireDue => {
                let _ = app.store.expire_due(app.now);
                app.last_expired = true;
            }
            NotifAction::PauseTimers => _ = app.store.pause_timers(app.now),
            NotifAction::ResumeTimers => _ = app.store.resume_timers(app.now),
            NotifAction::ToggleDnd => _ = app.store.toggle_dnd(),
            NotifAction::SetFullscreen(active) => _ = app.store.set_fullscreen_active(active),
            NotifAction::MuteApp { app: name, muted } => _ = app.store.set_app_muted(&name, muted),
            NotifAction::RemoveActive(id) => _ = app.store.remove_active(id),
            NotifAction::DismissNewest => _ = app.store.dismiss_newest(),
            NotifAction::DismissAll => _ = app.store.dismiss_all(),
            NotifAction::DismissBySummary(q) => _ = app.store.dismiss_by_summary(&q),
            NotifAction::Invoke(id) => _ = app.store.invoke(id),
            NotifAction::InvokeAction { id, key } => _ = app.store.invoke_action(id, &key),
            NotifAction::RemoveHistory(id) => _ = app.store.remove_history(id),
            NotifAction::MarkAllRead => _ = app.store.mark_all_read(),
            NotifAction::ClearHistory => _ = app.store.clear_history(),
            NotifAction::UpdateConfig {
                history_limit,
                pause_on_hover,
                quiet_on_fullscreen,
                critical_bypasses_dnd,
                persist_history,
            } => {
                app.update_config(|cfg| {
                    cfg.history_limit = history_limit;
                    cfg.pause_on_hover = pause_on_hover;
                    cfg.quiet_on_fullscreen = quiet_on_fullscreen;
                    cfg.critical_bypasses_dnd = critical_bypasses_dnd;
                    cfg.persist_history = persist_history;
                });
            }
            NotifAction::FlushAndReloadCheck => app.flush_and_reload()?,
        }
        Ok(())
    }

    fn observe(&self, app: &NotifApp, _ctx: &HostCtx) -> Option<NotifSnap> {
        let s = app.store.snapshot();
        Some(NotifSnap {
            dnd: s.dnd,
            timers_paused: s.timers_paused,
            active_ids: s.active_toasts.iter().map(|t| t.id()).collect(),
            history_ids: s.history.iter().map(|h| h.id).collect(),
            unread_count: s.unread_count,
            history_limit: s.config.history_limit,
        })
    }
}

fn notification_actions(has_default: bool, has_reply: bool) -> Vec<String> {
    let mut actions = Vec::new();
    if has_default {
        actions.extend(["default".to_owned(), "Open".to_owned()]);
    }
    if has_reply {
        actions.extend(["reply".to_owned(), "Reply".to_owned()]);
    }
    actions
}

impl NotifApp {
    fn reset_postconditions(&mut self) {
        self.last_ingest = None;
        self.reload_mismatch = None;
        self.last_expired = false;
        self.last_resumed_by_config = false;
    }

    fn ingest(&mut self, incoming: IncomingNotification) {
        let replaces_id = incoming.replaces_id;
        let transient = incoming.transient;
        let had_prev_active = replaces_id > 0
            && self
                .store
                .snapshot()
                .active_toasts
                .iter()
                .any(|t| t.id() == replaces_id);
        let outcome = self.store.ingest(incoming, &self.resolver, self.now);
        self.last_ingest = Some((replaces_id, transient, had_prev_active, outcome));
    }

    fn ingest_burst(&mut self, count: u32) {
        for i in 0..count {
            let incoming = IncomingNotification {
                app_name: "burst".to_owned(),
                summary: format!("Burst #{i}"),
                body: format!("body {i}"),
                expire_timeout: 5000,
                urgency: NotificationUrgency::Normal,
                ..IncomingNotification::default()
            };
            let _ = self.store.ingest(incoming, &self.resolver, self.now);
        }
    }

    fn update_config(&mut self, update: impl FnOnce(&mut NotificationsConfig)) {
        let prev = self.store.snapshot();
        let was_paused_with_expiring =
            prev.timers_paused && prev.active_toasts.iter().any(|t| t.timeout_ms.is_some());
        let mut cfg = prev.config;
        update(&mut cfg);
        let pause_on_hover = cfg.pause_on_hover;
        let _ = self.store.update_config_at(cfg, self.now);
        self.last_resumed_by_config = was_paused_with_expiring && !pause_on_hover;
    }

    fn flush_and_reload(&mut self) -> Result<(), Failure> {
        if let Err(err) = self.store.flush_persistence() {
            return Err(Failure::assert(
                "flush-persistence",
                format!("flush failed: {err}"),
            ));
        }
        let snap_before = self.store.snapshot();
        if snap_before.config.persist_history {
            let reloaded = NotificationStore::new(snap_before.config.clone(), self.paths.clone());
            let snap_after = reloaded.snapshot();
            if snap_before.dnd != snap_after.dnd {
                self.reload_mismatch = Some(format!(
                    "dnd mismatch: before={} after={}",
                    snap_before.dnd, snap_after.dnd
                ));
            } else if snap_before.history != snap_after.history {
                self.reload_mismatch = Some(format!(
                    "history mismatch: before len={} after len={}",
                    snap_before.history.len(),
                    snap_after.history.len()
                ));
            } else if snap_before.unread_count != snap_after.unread_count {
                self.reload_mismatch = Some(format!(
                    "unread_count mismatch: before={} after={}",
                    snap_before.unread_count, snap_after.unread_count
                ));
            }
        }
        Ok(())
    }
}

pub struct NotificationStoreTest;

impl Test for NotificationStoreTest {
    type State = ();
    type Action = NotifAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "notification-store".to_owned(),
            description: Some(
                "NotificationStore invariants: dedup, replace, timers, unread, persistence"
                    .to_owned(),
            ),
            max_steps: Some(25),
            bug: None,
            services: None,
            hosts: vec!["notif".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("notif", NotifHost)
    }

    fn state(&self) {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<NotifAction>> {
        let app = w.app::<NotifApp>("notif");
        let s = app.store.snapshot();

        choices::for_snapshot(&s)
    }

    fn act(&self, w: &mut World<'_, ()>, action: NotifAction) -> Result<(), Failure> {
        w.send("notif", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<NotifApp>("notif");
        let s = app.store.snapshot();
        if let Some(ref msg) = app.reload_mismatch {
            return Err(Failure::assert("persistence-roundtrip", msg.clone()));
        }
        check_counts(&s)?;
        check_active_ids(&s)?;
        check_history(&s)?;
        check_timers(app, &s)?;
        if let Some((replaces_id, transient, _, ref outcome)) = app.last_ingest {
            check_ingest(&s, replaces_id, transient, outcome)?;
        }
        Ok(())
    }
}

fn check_counts(s: &NotificationSnapshot) -> Result<(), Failure> {
    if s.active_toasts.len() > MAX_LIVE_TOASTS {
        return Err(Failure::assert(
            "active-cap",
            format!(
                "active_toasts len {} > {}",
                s.active_toasts.len(),
                MAX_LIVE_TOASTS
            ),
        ));
    }
    if s.history.len() > s.config.history_limit {
        return Err(Failure::assert(
            "history-cap",
            format!(
                "history len {} > limit {}",
                s.history.len(),
                s.config.history_limit
            ),
        ));
    }

    let actual_unread = s.history.iter().filter(|h| !h.read).count();
    if s.unread_count != actual_unread {
        return Err(Failure::assert(
            "unread-count-accurate",
            format!(
                "unread_count={} but actual unread in history={}",
                s.unread_count, actual_unread
            ),
        ));
    }

    Ok(())
}

fn check_active_ids(s: &NotificationSnapshot) -> Result<(), Failure> {
    let mut active_ids = BTreeSet::new();
    for t in &s.active_toasts {
        if t.id() == 0 {
            return Err(Failure::assert(
                "active-id-nonzero",
                "active toast has id 0",
            ));
        }
        if !active_ids.insert(t.id()) {
            return Err(Failure::assert(
                "active-ids-unique",
                format!("duplicate active toast id {}", t.id()),
            ));
        }
    }
    Ok(())
}

fn check_history(s: &NotificationSnapshot) -> Result<(), Failure> {
    let mut hist_ids = BTreeSet::new();
    for h in &s.history {
        if h.id == 0 {
            return Err(Failure::assert(
                "history-id-nonzero",
                "history record has id 0",
            ));
        }
        if !hist_ids.insert(h.id) {
            return Err(Failure::assert(
                "history-ids-unique",
                format!("duplicate history id {}", h.id),
            ));
        }
        if h.overlay.transient {
            return Err(Failure::assert(
                "no-transient-in-history",
                format!("transient notification {} found in history", h.id),
            ));
        }
    }

    Ok(())
}

fn check_timers(app: &NotifApp, s: &NotificationSnapshot) -> Result<(), Failure> {
    if !s.timers_paused {
        return check_running_timers(app, s);
    }
    if s.active_toasts.is_empty() {
        return Err(Failure::assert(
            "not-paused-when-empty",
            "timers_paused is true while active_toasts is empty",
        ));
    }
    if !s.config.pause_on_hover {
        return Err(Failure::assert(
            "not-paused-when-disabled",
            "timers_paused is true while pause_on_hover is false",
        ));
    }
    if app.store.next_expiry_deadline().is_some() {
        return Err(Failure::assert(
            "no-deadline-when-paused",
            "next_expiry_deadline is Some while timers_paused is true",
        ));
    }
    Ok(())
}

fn check_running_timers(app: &NotifApp, s: &NotificationSnapshot) -> Result<(), Failure> {
    let has_expiring = s.active_toasts.iter().any(|t| t.timeout_ms.is_some());
    let has_deadline = app.store.next_expiry_deadline().is_some();
    if has_expiring != has_deadline {
        return Err(Failure::assert(
            "deadline-matches-expiring-toasts",
            format!(
                "has_expiring={} but next_expiry_deadline.is_some()={}",
                has_expiring, has_deadline
            ),
        ));
    }
    if app.last_expired
        && app
            .store
            .next_expiry_deadline()
            .is_some_and(|d| d <= app.now)
    {
        return Err(Failure::assert(
            "expire-due-clears-due-toasts",
            "next_expiry_deadline is still <= now after expire_due",
        ));
    }
    if app.last_resumed_by_config
        && let Some(d) = app.store.next_expiry_deadline().filter(|d| *d <= app.now)
    {
        return Err(Failure::assert(
            "config-resume-uses-caller-clock",
            format!(
                "resumed deadline {d:?} is not after caller clock {:?}",
                app.now
            ),
        ));
    }
    Ok(())
}

fn check_ingest(
    s: &NotificationSnapshot,
    replaces_id: u32,
    transient: bool,
    outcome: &NotifyOutcome,
) -> Result<(), Failure> {
    if outcome.id == 0 {
        return Err(Failure::assert("ingest-id-nonzero", "ingest returned id 0"));
    }
    if outcome.ignored {
        return Ok(());
    }
    if replaces_id > 0 && outcome.id != replaces_id {
        return Err(Failure::assert(
            "replace-preserves-id",
            format!("replaces_id={} but returned id={}", replaces_id, outcome.id),
        ));
    }
    let in_active = s.active_toasts.iter().any(|t| t.id() == outcome.id);
    if outcome.shown_toast != in_active {
        return Err(Failure::assert(
            "shown-toast-matches-active",
            format!(
                "outcome.shown_toast={} but id {} in active={}",
                outcome.shown_toast, outcome.id, in_active
            ),
        ));
    }
    check_ingest_history(s, transient, outcome)
}

fn check_ingest_history(
    s: &NotificationSnapshot,
    transient: bool,
    outcome: &NotifyOutcome,
) -> Result<(), Failure> {
    let in_history = s.history.iter().any(|h| h.id == outcome.id);
    if !transient && !in_history {
        return Err(Failure::assert(
            "non-transient-in-history",
            format!("non-transient id {} missing from history", outcome.id),
        ));
    }
    if transient && in_history {
        return Err(Failure::assert(
            "transient-not-in-history",
            format!("transient id {} remained in history", outcome.id),
        ));
    }
    Ok(())
}
