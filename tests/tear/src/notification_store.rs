use std::collections::BTreeSet;
use std::time::{Duration, Instant};

use kylver_services::notifications::{
    IncomingNotification, MAX_LIVE_TOASTS, NotificationImageResolver, NotificationPaths,
    NotificationStore, NotificationUrgency, NotificationsConfig, NotifyOutcome,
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
        let mut cfg = NotificationsConfig::default();
        cfg.history_limit = 20; // minimum clamped value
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
        app.last_ingest = None;
        app.reload_mismatch = None;
        app.last_expired = false;
        app.last_resumed_by_config = false;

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
                let mut actions = Vec::new();
                if has_default_action {
                    actions.push("default".to_owned());
                    actions.push("Open".to_owned());
                }
                if has_reply_action {
                    actions.push("reply".to_owned());
                    actions.push("Reply".to_owned());
                }
                let incoming = IncomingNotification {
                    app_name,
                    replaces_id,
                    summary,
                    body: "body text".to_owned(),
                    actions,
                    expire_timeout,
                    urgency: NotificationUrgency::from_dbus_byte(urgency),
                    sync_tag,
                    transient,
                    resident,
                    ..IncomingNotification::default()
                };
                let had_prev_active = replaces_id > 0
                    && app
                        .store
                        .snapshot()
                        .active_toasts
                        .iter()
                        .any(|t| t.id() == replaces_id);
                let outcome = app.store.ingest(incoming, &app.resolver, app.now);
                app.last_ingest = Some((replaces_id, transient, had_prev_active, outcome));
            }
            NotifAction::BurstIngest(count) => {
                for i in 0..count {
                    let incoming = IncomingNotification {
                        app_name: "burst".to_owned(),
                        summary: format!("Burst #{i}"),
                        body: format!("body {i}"),
                        expire_timeout: 5000,
                        urgency: NotificationUrgency::Normal,
                        ..IncomingNotification::default()
                    };
                    let _ = app.store.ingest(incoming, &app.resolver, app.now);
                }
            }
            NotifAction::AdvanceMs(ms) => {
                app.now += Duration::from_millis(ms);
            }
            NotifAction::ExpireDue => {
                let _ = app.store.expire_due(app.now);
                app.last_expired = true;
            }
            NotifAction::PauseTimers => {
                let _ = app.store.pause_timers(app.now);
            }
            NotifAction::ResumeTimers => {
                let _ = app.store.resume_timers(app.now);
            }
            NotifAction::ToggleDnd => {
                let _ = app.store.toggle_dnd();
            }
            NotifAction::SetFullscreen(active) => {
                let _ = app.store.set_fullscreen_active(active);
            }
            NotifAction::MuteApp { app: name, muted } => {
                let _ = app.store.set_app_muted(&name, muted);
            }
            NotifAction::RemoveActive(id) => {
                let _ = app.store.remove_active(id);
            }
            NotifAction::DismissNewest => {
                let _ = app.store.dismiss_newest();
            }
            NotifAction::DismissAll => {
                let _ = app.store.dismiss_all();
            }
            NotifAction::DismissBySummary(q) => {
                let _ = app.store.dismiss_by_summary(&q);
            }
            NotifAction::Invoke(id) => {
                let _ = app.store.invoke(id);
            }
            NotifAction::InvokeAction { id, key } => {
                let _ = app.store.invoke_action(id, &key);
            }
            NotifAction::RemoveHistory(id) => {
                let _ = app.store.remove_history(id);
            }
            NotifAction::MarkAllRead => {
                let _ = app.store.mark_all_read();
            }
            NotifAction::ClearHistory => {
                let _ = app.store.clear_history();
            }
            NotifAction::UpdateConfig {
                history_limit,
                pause_on_hover,
                quiet_on_fullscreen,
                critical_bypasses_dnd,
                persist_history,
            } => {
                let prev = app.store.snapshot();
                let was_paused_with_expiring =
                    prev.timers_paused && prev.active_toasts.iter().any(|t| t.timeout_ms.is_some());
                let mut cfg = prev.config;
                cfg.history_limit = history_limit;
                cfg.pause_on_hover = pause_on_hover;
                cfg.quiet_on_fullscreen = quiet_on_fullscreen;
                cfg.critical_bypasses_dnd = critical_bypasses_dnd;
                cfg.persist_history = persist_history;
                let _ = app.store.update_config_at(cfg, app.now);
                if was_paused_with_expiring && !pause_on_hover {
                    app.last_resumed_by_config = true;
                }
            }
            NotifAction::FlushAndReloadCheck => {
                if let Err(err) = app.store.flush_persistence() {
                    return Err(Failure::assert(
                        "flush-persistence",
                        format!("flush failed: {err}"),
                    ));
                }
                let snap_before = app.store.snapshot();
                if snap_before.config.persist_history {
                    let reloaded =
                        NotificationStore::new(snap_before.config.clone(), app.paths.clone());
                    let snap_after = reloaded.snapshot();
                    if snap_before.dnd != snap_after.dnd {
                        app.reload_mismatch = Some(format!(
                            "dnd mismatch: before={} after={}",
                            snap_before.dnd, snap_after.dnd
                        ));
                    } else if snap_before.history != snap_after.history {
                        app.reload_mismatch = Some(format!(
                            "history mismatch: before len={} after len={}",
                            snap_before.history.len(),
                            snap_after.history.len()
                        ));
                    } else if snap_before.unread_count != snap_after.unread_count {
                        app.reload_mismatch = Some(format!(
                            "unread_count mismatch: before={} after={}",
                            snap_before.unread_count, snap_after.unread_count
                        ));
                    }
                }
            }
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

    fn state(&self) -> () {}

    fn choices(&self, w: &World<'_, ()>) -> Vec<Choice<NotifAction>> {
        let app = w.app::<NotifApp>("notif");
        let s = app.store.snapshot();

        let mut out = vec![
            Choice::exact(NotifAction::Ingest {
                app: "mail".to_owned(),
                summary: "New message".to_owned(),
                replaces_id: 0,
                sync_tag: None,
                transient: false,
                resident: false,
                urgency: 1,
                expire_timeout: -1,
                has_default_action: true,
                has_reply_action: true,
            })
            .weight(3),
            Choice::exact(NotifAction::Ingest {
                app: "chat".to_owned(),
                summary: "Ping".to_owned(),
                replaces_id: 0,
                sync_tag: Some("vol".to_owned()),
                transient: true,
                resident: false,
                urgency: 0,
                expire_timeout: 2000,
                has_default_action: false,
                has_reply_action: false,
            })
            .weight(2),
            Choice::exact(NotifAction::Ingest {
                app: "alert".to_owned(),
                summary: "Battery low".to_owned(),
                replaces_id: 0,
                sync_tag: None,
                transient: false,
                resident: true,
                urgency: 2,
                expire_timeout: 0,
                has_default_action: true,
                has_reply_action: false,
            })
            .weight(2),
            Choice::exact(NotifAction::AdvanceMs(3000)).weight(2),
            Choice::exact(NotifAction::AdvanceMs(20_000)).weight(3),
            Choice::exact(NotifAction::ExpireDue).weight(2),
            Choice::exact(NotifAction::PauseTimers).weight(2),
            Choice::exact(NotifAction::ResumeTimers),
            Choice::exact(NotifAction::ToggleDnd),
            Choice::exact(NotifAction::SetFullscreen(true)),
            Choice::exact(NotifAction::SetFullscreen(false)),
            Choice::exact(NotifAction::MuteApp {
                app: "mail".to_owned(),
                muted: true,
            }),
            Choice::exact(NotifAction::MuteApp {
                app: "mail".to_owned(),
                muted: false,
            }),
            Choice::exact(NotifAction::DismissNewest),
            Choice::exact(NotifAction::DismissAll),
            Choice::exact(NotifAction::DismissBySummary("ping".to_owned())),
            Choice::exact(NotifAction::Invoke(None)),
            Choice::exact(NotifAction::MarkAllRead),
            Choice::exact(NotifAction::ClearHistory),
            Choice::exact(NotifAction::UpdateConfig {
                history_limit: 20,
                pause_on_hover: false,
                quiet_on_fullscreen: true,
                critical_bypasses_dnd: true,
                persist_history: true,
            }),
            Choice::exact(NotifAction::UpdateConfig {
                history_limit: 25,
                pause_on_hover: true,
                quiet_on_fullscreen: false,
                critical_bypasses_dnd: false,
                persist_history: true,
            }),
            Choice::exact(NotifAction::UpdateConfig {
                history_limit: 20,
                pause_on_hover: true,
                quiet_on_fullscreen: true,
                critical_bypasses_dnd: true,
                persist_history: false,
            }),
            Choice::exact(NotifAction::BurstIngest(22)),
            Choice::exact(NotifAction::FlushAndReloadCheck).weight(2),
        ];

        // Actions referencing existing active or history IDs (replaces_id, remove, invoke).
        let mut known_ids: Vec<u32> = s
            .active_toasts
            .iter()
            .map(|t| t.id())
            .chain(s.history.iter().map(|h| h.id))
            .take(4)
            .collect();
        known_ids.sort_unstable();
        known_ids.dedup();

        for id in known_ids {
            out.push(Choice::exact(NotifAction::Ingest {
                app: "mail".to_owned(),
                summary: format!("Updated #{id}"),
                replaces_id: id,
                sync_tag: None,
                transient: false,
                resident: false,
                urgency: 1,
                expire_timeout: 5000,
                has_default_action: true,
                has_reply_action: false,
            }));
            out.push(Choice::exact(NotifAction::Ingest {
                app: "mail".to_owned(),
                summary: format!("Transient replace #{id}"),
                replaces_id: id,
                sync_tag: None,
                transient: true,
                resident: false,
                urgency: 1,
                expire_timeout: 5000,
                has_default_action: false,
                has_reply_action: false,
            }));
            out.push(Choice::exact(NotifAction::RemoveActive(id)));
            out.push(Choice::exact(NotifAction::RemoveHistory(id)));
            out.push(Choice::exact(NotifAction::Invoke(Some(id))));
            out.push(Choice::exact(NotifAction::InvokeAction {
                id,
                key: "0".to_owned(),
            }));
        }

        out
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

        // 1. Capacity bounds.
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

        // 2. unread_count matches actual unread records in history.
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

        // 3. Unique non-zero IDs in active_toasts and history.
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

        // 4. Timer pause invariants.
        if s.active_toasts.is_empty() && s.timers_paused {
            return Err(Failure::assert(
                "not-paused-when-empty",
                "timers_paused is true while active_toasts is empty",
            ));
        }
        if !s.config.pause_on_hover && s.timers_paused {
            return Err(Failure::assert(
                "not-paused-when-disabled",
                "timers_paused is true while pause_on_hover is false",
            ));
        }
        if s.timers_paused && app.store.next_expiry_deadline().is_some() {
            return Err(Failure::assert(
                "no-deadline-when-paused",
                "next_expiry_deadline is Some while timers_paused is true",
            ));
        }
        if !s.timers_paused {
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
            if app.last_expired {
                if let Some(d) = app.store.next_expiry_deadline()
                    && d <= app.now
                {
                    return Err(Failure::assert(
                        "expire-due-clears-due-toasts",
                        "next_expiry_deadline is still <= now after expire_due",
                    ));
                }
            }
            if app.last_resumed_by_config {
                if let Some(d) = app.store.next_expiry_deadline()
                    && d <= app.now
                {
                    return Err(Failure::assert(
                        "config-resume-uses-caller-clock",
                        format!(
                            "resumed deadline {d:?} is not after caller clock {:?}",
                            app.now
                        ),
                    ));
                }
            }
        }

        // 5. Ingest postconditions.
        if let Some((replaces_id, transient, _had_prev_active, ref outcome)) = app.last_ingest {
            if outcome.id == 0 {
                return Err(Failure::assert("ingest-id-nonzero", "ingest returned id 0"));
            }
            if !outcome.ignored {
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
            }
        }

        Ok(())
    }
}
