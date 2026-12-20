// SPDX-License-Identifier: MIT

use super::*;

impl ExtensionManager {
    /// Fans out a topic event only to extensions subscribed to `topic`, returning notified
    /// extension IDs.
    ///
    /// A module-level `on_event(state, topic, payload)` hook may explicitly return `false` when
    /// the event produced no visual/state change, suppressing redundant bar cache invalidation.
    pub fn deliver_event(&mut self, topic: &str, payload: serde_json::Value) -> Vec<String> {
        let budget = self.interrupt_budget;
        let mut notified = Vec::new();

        for (ext_id, ext) in &mut self.extensions {
            if !matches!(ext.status, ExtensionStatus::Active) {
                continue;
            }
            if check_topic_capability(topic, |cap| ext.manifest.has_capability(cap)).is_err() {
                continue;
            }
            if deliver_event_to_instance(ext, topic, &payload, budget) {
                notified.push(ext_id.clone());
            }
        }

        if !notified.is_empty() {
            self.bump_state_revision();
        }

        notified
    }

    /// Alias for [`Self::deliver_event`].
    pub fn on_event(&mut self, topic: &str, payload: serde_json::Value) -> Vec<String> {
        self.deliver_event(topic, payload)
    }

    /// Fires any due local timers scheduled through `shell.timer.*` (when the active
    /// [`HostBridge`] delegates timer scheduling to [`ExtensionManager`]) whose deadline is at or
    /// before `now`.
    ///
    /// Returns the deduplicated list of extension IDs whose handlers ran.
    pub fn tick_timers(&mut self, now: Instant) -> Vec<String> {
        let due = {
            let mut queue = self
                .local_timers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            queue.pop_due(now)
        };

        if due.is_empty() {
            return Vec::new();
        }

        let budget = self.interrupt_budget;
        let mut notified = Vec::new();
        let mut seen = BTreeSet::new();

        for (ext_id, timer_id, topic) in due {
            let Some(ext) = self.extensions.get_mut(&ext_id) else {
                continue;
            };
            if !matches!(ext.status, ExtensionStatus::Active) {
                continue;
            }
            let payload = serde_json::json!({
                "timer_id": timer_id,
                "topic": topic,
            });
            if deliver_event_to_instance(ext, &topic, &payload, budget)
                && seen.insert(ext_id.clone())
            {
                notified.push(ext_id);
            }
        }

        if !notified.is_empty() {
            self.bump_state_revision();
        }

        notified
    }
}

fn deliver_event_to_instance(
    ext: &mut ExtensionInstance,
    topic: &str,
    payload: &serde_json::Value,
    budget: Duration,
) -> bool {
    let subscribed_patterns: Vec<String> = ext
        .bindings
        .lock()
        .map(|b| {
            b.subscribed_topics
                .iter()
                .filter(|pat| topic_matches(pat, topic))
                .cloned()
                .collect()
        })
        .unwrap_or_default();

    if subscribed_patterns.is_empty() {
        return false;
    }

    let Some(lua) = ext.lua.as_ref() else {
        return false;
    };

    let call_res = (|| -> Result<bool, (bool, String, String)> {
        let state: Value = lua
            .named_registry_value(STATE_KEY)
            .map_err(|e| split_lua_error(&e, false))?;
        let module: Table = lua
            .named_registry_value(MODULE_KEY)
            .map_err(|e| split_lua_error(&e, false))?;
        let handlers: Table = lua
            .named_registry_value(TOPIC_HANDLERS_KEY)
            .map_err(|e| split_lua_error(&e, false))?;
        let lua_payload = to_lua_value(lua, payload).map_err(|e| split_lua_error(&e, false))?;

        let guard = InterruptGuard::new(lua, &ext.interrupt_budget, budget);
        let event = TopicEvent {
            topic,
            payload: &lua_payload,
            state: &state,
        };
        let ran_callback = event.run_handlers(&handlers, &subscribed_patterns, &guard)?;
        let mut module_changed = true;
        if let Some(on_event_fn) = module
            .get::<Option<Function>>("on_event")
            .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?
        {
            let ret = on_event_fn
                .call::<Value>((state, topic, lua_payload))
                .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;
            guard.check_timeout()?;
            module_changed = !matches!(ret, Value::Boolean(false));
        }

        Ok(ran_callback || module_changed)
    })();

    match call_res {
        Ok(true) => {
            ext.dirty = true;
            ext.bar_cache.clear();
            true
        }
        Ok(false) => false,
        Err((_, message, traceback)) => {
            ext.dirty = true;
            ext.bar_cache.clear();
            record_extension_error(ext, &message, &traceback);
            true
        }
    }
}

struct TopicEvent<'a> {
    topic: &'a str,
    payload: &'a Value,
    state: &'a Value,
}

impl TopicEvent<'_> {
    fn run_handlers(
        &self,
        handlers: &Table,
        patterns: &[String],
        guard: &InterruptGuard<'_>,
    ) -> CallResult<bool> {
        let mut ran_callback = false;
        for pattern in patterns {
            let Value::Table(list) = handlers
                .get::<Value>(pattern.as_str())
                .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?
            else {
                continue;
            };
            for i in 1..=list.raw_len() {
                let Value::Function(cb) = list
                    .raw_get::<Value>(i)
                    .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?
                else {
                    continue;
                };
                ran_callback = true;
                cb.call::<()>((self.payload.clone(), self.topic, self.state.clone()))
                    .map_err(|e| split_lua_error(&e, guard.was_timed_out()))?;
                guard.check_timeout()?;
            }
        }
        Ok(ran_callback)
    }
}

fn topic_matches(pattern: &str, topic: &str) -> bool {
    if pattern == "*" || pattern == topic {
        return true;
    }
    if let Some(prefix) = pattern.strip_suffix(".*") {
        return topic == prefix
            || topic
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('.'));
    }
    false
}
