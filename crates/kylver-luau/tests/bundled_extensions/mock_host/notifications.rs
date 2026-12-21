// SPDX-License-Identifier: MIT

use serde_json::{Value, json};

use super::MockHostState;

impl MockHostState {
    pub(crate) fn notification_call(
        &mut self,
        ext_id: &str,
        action: impl Into<String>,
    ) -> &mut Self {
        self.notification_calls
            .push((ext_id.to_owned(), action.into()));
        self
    }

    pub(crate) fn notification_status(&self) -> Value {
        json!({
            "owned_dbus": true,
            "dnd": self.dnd,
            "active_count": 1,
            "history_count": self.history.len(),
            "unread_count": self.unread_count,
            "muted_apps": []
        })
    }

    pub(crate) fn active_notifications(&self) -> Value {
        let active: Vec<Value> = self
            .history
            .iter()
            .filter(|item| item["is_active"].as_bool().unwrap_or(false))
            .cloned()
            .collect();
        Value::Array(active)
    }

    pub(crate) fn mark_read(&mut self, id: u32) -> bool {
        let Some(item) = self
            .history
            .iter_mut()
            .find(|item| item["id"].as_u64() == Some(u64::from(id)))
        else {
            return false;
        };
        if item["read"].as_bool().unwrap_or(false) {
            return false;
        }
        if let Some(obj) = item.as_object_mut() {
            obj.insert("read".to_owned(), Value::Bool(true));
        }
        self.unread_count = self.unread_count.saturating_sub(1);
        true
    }

    pub(crate) fn mark_all_read(&mut self) {
        self.unread_count = 0;
        for item in &mut self.history {
            if let Some(obj) = item.as_object_mut() {
                obj.insert("read".to_owned(), Value::Bool(true));
            }
        }
    }

    pub(crate) fn remove_notification(&mut self, id: u32) -> bool {
        let before = self.history.len();
        self.history
            .retain(|item| item["id"].as_u64() != Some(u64::from(id)));
        self.history.len() != before
    }

    pub(crate) fn clear_history(&mut self) {
        self.history.clear();
        self.unread_count = 0;
    }
}
