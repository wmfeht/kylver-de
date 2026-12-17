// SPDX-License-Identifier: MIT

//! Reconcile per-app mutes with live toasts and Notification Center history.

use std::collections::BTreeSet;

use super::{NotificationRecord, NotificationStore, NotificationsConfig};
use crate::notifications::rules::{RuleMatchContext, is_app_muted, strip_desktop_suffix};

// Keep the original key for display and round trips. Stripping a suffix twice
// would collapse distinct names such as `Mail.desktop.desktop` and `Mail`.
fn same_mute_key(left: &str, right: &str) -> bool {
    strip_desktop_suffix(left).eq_ignore_ascii_case(strip_desktop_suffix(right))
}

impl NotificationRecord {
    pub(super) fn app_muted(
        &self,
        config: &NotificationsConfig,
        runtime_muted: &BTreeSet<String>,
    ) -> bool {
        let ctx = RuleMatchContext {
            app_name: &self.app_name,
            desktop_entry: self.desktop_entry.as_deref(),
            category: self.category.as_deref(),
            urgency: self.original_urgency.unwrap_or(self.urgency),
            summary: &self.summary,
        };
        ctx.first_match(config).is_some_and(|rule| rule.mute)
            || is_app_muted(config, runtime_muted, ctx.app_name, ctx.desktop_entry)
    }
}

impl NotificationStore {
    /// Muting an application also removes its live toasts and saved history.
    pub fn set_app_muted(&mut self, app_name: &str, muted: bool) -> bool {
        self.apply_app_mute(app_name, muted).is_some()
    }

    pub(in crate::notifications) fn apply_app_mute(
        &mut self,
        app_name: &str,
        muted: bool,
    ) -> Option<Vec<u32>> {
        let key = app_name.trim();
        if strip_desktop_suffix(key).is_empty() {
            return None;
        }
        if muted {
            if self
                .runtime_muted_apps
                .iter()
                .any(|app| same_mute_key(app, key))
            {
                return None;
            }
            self.runtime_muted_apps.insert(key.to_owned());
            return Some(self.prune_muted_apps());
        }
        let before = self.runtime_muted_apps.len() + self.config.muted_apps.len();
        self.runtime_muted_apps
            .retain(|app| !same_mute_key(app, key));
        self.config
            .muted_apps
            .retain(|app| !same_mute_key(app, key));
        let after = self.runtime_muted_apps.len() + self.config.muted_apps.len();
        (before != after).then(Vec::new)
    }

    pub(super) fn reconcile_app_mutes(&mut self) -> Vec<u32> {
        // An explicit configuration entry takes over the same runtime key.
        // Editing another app's mute must not silently unmute this one.
        self.runtime_muted_apps.retain(|key| {
            !self
                .config
                .muted_apps
                .iter()
                .any(|app| same_mute_key(app, key))
        });
        self.prune_muted_apps()
    }

    fn prune_muted_apps(&mut self) -> Vec<u32> {
        let keep =
            |record: &NotificationRecord| !record.app_muted(&self.config, &self.runtime_muted_apps);
        let before = self.history.len();
        self.history.retain(keep);
        if before != self.history.len() {
            self.unread_count = self.history.iter().filter(|record| !record.read).count();
            self.history_dirty = true;
        }

        let mut dismissed = Vec::new();
        self.active.retain(|entry| {
            let retain = keep(&entry.toast.record);
            if !retain {
                dismissed.push(entry.toast.id());
            }
            retain
        });
        self.clear_pause_if_empty();
        dismissed
    }

    pub(super) fn muted_apps(&self) -> Vec<String> {
        let mut muted_set: BTreeSet<String> = self
            .config
            .muted_apps
            .iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !strip_desktop_suffix(s).is_empty())
            .collect();
        for rt in &self.runtime_muted_apps {
            if !muted_set.iter().any(|app| same_mute_key(app, rt)) {
                muted_set.insert(rt.clone());
            }
        }
        muted_set.into_iter().collect()
    }
}
