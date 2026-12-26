// SPDX-License-Identifier: MIT

//! Normalize, match, and deliver an incoming notification.

use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::notifications::images::{NotificationImageResolver, ResolvedNotificationImages};
use crate::notifications::markup::{ParsedBody, parse_body};
use crate::notifications::rules::{RuleDecision, RuleMatchContext, evaluate_rules};
use crate::notifications::{
    MAX_NOTIFICATION_TIMEOUT_MS, MIN_NOTIFICATION_TIMEOUT_MS, NotificationUrgency,
};

use super::{
    ActiveToast, ActiveToastEntry, IncomingNotification, MAX_ACTION_PAIRS, MAX_APP_NAME_BYTES,
    MAX_BODY_BYTES, MAX_LIVE_TOASTS, MAX_SUMMARY_BYTES, NotificationAction,
    NotificationOverlayHint, NotificationRecord, NotificationStore, NotifyOutcome, truncate_utf8,
};

fn parse_dbus_actions(raw: &[String], action_icons: bool) -> Vec<NotificationAction> {
    let mut out = Vec::new();
    let mut iter = raw.iter();
    while let (Some(key), Some(label)) = (iter.next(), iter.next()) {
        if out.len() >= MAX_ACTION_PAIRS {
            break;
        }
        let clean_key = truncate_utf8(key.trim(), 128);
        if clean_key.is_empty() || clean_key.contains('\0') {
            continue;
        }
        let clean_label = truncate_utf8(label.trim(), 256);
        let icon_name = (action_icons && clean_key != "default").then(|| clean_key.clone());
        out.push(NotificationAction {
            key: clean_key,
            label: clean_label,
            icon_name,
        });
    }
    out
}

fn current_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

impl NotificationStore {
    fn resolve_timeout_ms(
        &self,
        expire_timeout: i32,
        urgency: NotificationUrgency,
        rule_override_ms: Option<u32>,
    ) -> Option<u32> {
        if expire_timeout == 0 {
            return None;
        }
        let raw = match rule_override_ms {
            Some(0) => return None,
            Some(ms) => ms,
            None if expire_timeout > 0 => {
                u32::try_from(expire_timeout).unwrap_or(MAX_NOTIFICATION_TIMEOUT_MS)
            }
            None => self.default_timeout_ms(urgency)?,
        };
        Some(raw.clamp(MIN_NOTIFICATION_TIMEOUT_MS, MAX_NOTIFICATION_TIMEOUT_MS))
    }

    fn default_timeout_ms(&self, urgency: NotificationUrgency) -> Option<u32> {
        match urgency {
            NotificationUrgency::Low => Some(self.config.low_timeout_ms),
            NotificationUrgency::Normal => Some(self.config.default_timeout_ms),
            NotificationUrgency::Critical if self.config.critical_timeout_ms == 0 => None,
            NotificationUrgency::Critical => Some(self.config.critical_timeout_ms),
        }
    }
}

fn clean_hint(value: Option<&str>, limit: usize) -> Option<String> {
    value
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| truncate_utf8(s, limit))
}

impl IncomingNotification {
    fn normalize(&mut self) {
        self.app_name = truncate_utf8(self.app_name.trim(), MAX_APP_NAME_BYTES);
        self.summary = truncate_utf8(&self.summary, MAX_SUMMARY_BYTES);
        self.body = truncate_utf8(&self.body, MAX_BODY_BYTES);
        self.desktop_entry = clean_hint(self.desktop_entry.as_deref(), MAX_APP_NAME_BYTES);
        self.category = clean_hint(self.category.as_deref(), 128);
        self.sync_tag = clean_hint(self.sync_tag.as_deref(), 128);
    }

    fn rule_context(&self) -> RuleMatchContext<'_> {
        RuleMatchContext {
            app_name: &self.app_name,
            desktop_entry: self.desktop_entry.as_deref(),
            category: self.category.as_deref(),
            urgency: self.urgency,
            summary: &self.summary,
        }
    }
}

struct PreparedNotification {
    incoming: IncomingNotification,
    body: ParsedBody,
    images: ResolvedNotificationImages,
    actions: Vec<NotificationAction>,
    overlay: NotificationOverlayHint,
    decision: RuleDecision,
}

impl PreparedNotification {
    fn new(
        incoming: IncomingNotification,
        resolver: &NotificationImageResolver,
        decision: RuleDecision,
    ) -> Self {
        let desktop_entry = incoming.desktop_entry.as_deref();
        let body = parse_body(&incoming.body, &incoming.app_name, desktop_entry);
        let images = resolver.resolve(
            incoming.image_data.as_ref(),
            incoming.image_path.as_deref(),
            &incoming.app_icon,
            desktop_entry,
        );

        let actions = parse_dbus_actions(&incoming.actions, incoming.action_icons);
        let value = incoming.value.map(|v| v.clamp(0, 100) as u8);

        let overlay = NotificationOverlayHint {
            value,
            action_icons: incoming.action_icons,
            transient: incoming.transient,
            resident: incoming.resident,
            sync_tag: incoming.sync_tag.clone(),
            sound_name: incoming.sound_name.clone(),
            sound_file: incoming.sound_file.clone(),
            suppress_sound: incoming.suppress_sound || decision.suppress_sound,
        };

        Self {
            incoming,
            body,
            images,
            actions,
            overlay,
            decision,
        }
    }

    fn replaces(&self, rec: &NotificationRecord) -> bool {
        if self.incoming.replaces_id > 0 {
            return rec.id == self.incoming.replaces_id;
        }
        if !rec.app_name.eq_ignore_ascii_case(&self.incoming.app_name) {
            return false;
        }
        if let Some(tag) = &self.overlay.sync_tag {
            return rec.overlay.sync_tag.as_ref() == Some(tag);
        }
        rec.summary == self.incoming.summary
            && rec.body_plain == self.body.body_plain
            && rec.actions.len() == self.actions.len()
            && rec
                .actions
                .iter()
                .zip(&self.actions)
                .all(|(a, b)| a.key == b.key)
    }

    fn into_entry(
        self,
        id: u32,
        timeout_ms: Option<u32>,
        expires_at: Option<Instant>,
    ) -> ActiveToastEntry {
        let incoming = self.incoming;
        let record = NotificationRecord {
            id,
            app_name: incoming.app_name,
            desktop_entry: incoming.desktop_entry,
            source_origin: self.body.source_origin,
            category: incoming.category,
            app_icon: truncate_utf8(incoming.app_icon.trim(), 512),
            app_icon_path: self.images.app_icon_path,
            app_icon_symbolic: self.images.app_icon_symbolic,
            image_path: self.images.image_path,
            summary: incoming.summary,
            body_spans: self.body.spans,
            body_plain: self.body.body_plain,
            urgency: self.decision.effective_urgency,
            original_urgency: (incoming.urgency != self.decision.effective_urgency)
                .then_some(incoming.urgency),
            actions: self.actions,
            overlay: self.overlay,
            sender_pid: incoming.sender_pid,
            created_at_ms: current_unix_ms(),
            silenced: self.decision.silenced,
            read: false,
        };
        let toast = ActiveToast {
            record,
            image_data: self.images.image_data,
            timeout_ms,
            remaining_ms: timeout_ms.map(u64::from),
        };
        ActiveToastEntry {
            toast,
            expires_at,
            deferred: false,
        }
    }
}

impl NotificationStore {
    /// Ingests an incoming notification, resolving markup, images, rules, replacement/dedup,
    /// expiry deadlines, and history persistence.
    pub fn ingest(
        &mut self,
        mut incoming: IncomingNotification,
        resolver: &NotificationImageResolver,
        now: Instant,
    ) -> NotifyOutcome {
        incoming.normalize();
        let decision = evaluate_rules(
            &self.config,
            self.dnd,
            self.fullscreen_active,
            &self.runtime_muted_apps,
            &incoming.rule_context(),
        );
        if decision.ignore {
            return self.ignored_outcome(incoming.replaces_id, decision.suppression);
        }

        let prepared = PreparedNotification::new(incoming, resolver, decision);
        let timeout_ms = self.resolve_timeout_ms(
            prepared.incoming.expire_timeout,
            decision.effective_urgency,
            decision.timeout_override_ms,
        );
        let expires_at = timeout_ms
            .filter(|_| !self.timers_paused)
            .map(|ms| now + Duration::from_millis(u64::from(ms)));
        let suppression = decision.suppression;
        let existing_idx = self
            .active
            .iter()
            .position(|entry| prepared.replaces(&entry.toast.record));
        let id = self.delivery_id(existing_idx, prepared.incoming.replaces_id);
        let overlay = prepared.overlay.clone();
        let entry = prepared.into_entry(id, timeout_ms, expires_at);
        self.record_history(&entry.toast.record);
        let evicted_ids = self.update_toast(existing_idx, entry, decision.show_toast);
        let should_play_sound =
            decision.show_toast && !overlay.suppress_sound && existing_idx.is_none();

        NotifyOutcome {
            id,
            ignored: false,
            shown_toast: decision.show_toast,
            suppression,
            should_play_sound,
            sound_name: overlay.sound_name,
            sound_file: overlay.sound_file,
            evicted_ids,
        }
    }

    fn ignored_outcome(
        &mut self,
        replaces_id: u32,
        suppression: Option<crate::notifications::rules::SuppressionReason>,
    ) -> NotifyOutcome {
        let id = if replaces_id > 0 {
            replaces_id
        } else {
            self.alloc_id()
        };
        NotifyOutcome {
            id,
            ignored: true,
            shown_toast: false,
            suppression,
            should_play_sound: false,
            sound_name: None,
            sound_file: None,
            evicted_ids: Vec::new(),
        }
    }

    fn delivery_id(&mut self, existing_idx: Option<usize>, replaces_id: u32) -> u32 {
        if let Some(idx) = existing_idx {
            return self.active[idx].toast.record.id;
        }
        if replaces_id > 0 {
            self.advance_past_id(replaces_id);
            return replaces_id;
        }
        self.alloc_id()
    }

    fn record_history(&mut self, record: &NotificationRecord) {
        if record.overlay.transient {
            let _ = self.remove_history(record.id);
            return;
        }
        if let Some(previous) = self.history.iter_mut().find(|h| h.id == record.id) {
            let was_read = previous.read;
            *previous = record.clone();
            if was_read {
                self.unread_count = self.unread_count.saturating_add(1);
            }
        } else {
            self.history.push_front(record.clone());
            self.unread_count = self.unread_count.saturating_add(1);
            self.trim_history();
        }
        self.history_dirty = true;
    }

    fn update_toast(
        &mut self,
        existing_idx: Option<usize>,
        entry: ActiveToastEntry,
        show: bool,
    ) -> Vec<u32> {
        let mut evicted_ids = Vec::new();
        match (show, existing_idx) {
            (true, Some(idx)) => self.active[idx] = entry,
            (true, None) => {
                self.active.push_front(entry);
                while self.active.len() > MAX_LIVE_TOASTS {
                    if let Some(evicted) = self.active.pop_back() {
                        evicted_ids.push(evicted.toast.record.id);
                    }
                }
            }
            (false, Some(idx)) => {
                self.active.remove(idx);
                self.clear_pause_if_empty();
            }
            (false, None) => {}
        }
        evicted_ids
    }
}
