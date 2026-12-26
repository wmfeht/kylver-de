// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use super::{BarEdge, LogicalRect};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BarSection {
    Left,
    CenterBegin,
    Center,
    CenterEnd,
    Right,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BarWidgetAnchor {
    pub owner_id: String,
    pub monitor_name: String,
    pub monitor_global_id: Option<u32>,
    pub section: BarSection,
    pub order: usize,
    pub rect: LogicalRect,
    pub has_panel: bool,
}

impl BarWidgetAnchor {
    fn has_concrete_monitor(&self) -> bool {
        self.monitor_name != "primary" || self.monitor_global_id.is_some()
    }

    fn is_collapsed(&self) -> bool {
        let rect = self.rect;
        rect.to_array().into_iter().all(f32::is_finite)
            && rect.width.min(rect.height) == 0.0
            && rect.width.max(rect.height) > 0.0
    }
}

type Anchors = BTreeMap<(String, String), BarWidgetAnchor>;

fn lookup_monitor<'a>(
    entries: &'a Anchors,
    name: Option<&str>,
    global_id: Option<u32>,
    owner: &str,
) -> Option<&'a BarWidgetAnchor> {
    if let Some(name) = name
        && let Some(exact) = entries.get(&(name.to_owned(), owner.to_owned()))
    {
        return Some(exact);
    }
    let gid = global_id?;
    entries
        .values()
        .find(|entry| entry.owner_id == owner && entry.monitor_global_id == Some(gid))
}

#[derive(Debug, Default)]
pub struct BarAnchorRegistry {
    entries: Mutex<Anchors>,
    zones: Mutex<BTreeMap<String, (BarEdge, u32)>>,
}

impl BarAnchorRegistry {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_bar_zone(&self, monitor: &str, zone: Option<(BarEdge, u32)>) {
        let mut zones = self
            .zones
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(zone) = zone {
            zones.insert(monitor.to_owned(), zone);
        } else {
            zones.remove(monitor);
        }
    }

    #[must_use]
    pub fn bar_zone(&self, monitor: &str) -> Option<(BarEdge, u32)> {
        self.zones
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(monitor)
            .copied()
    }

    pub fn record(&self, anchor: BarWidgetAnchor) {
        let collapsed = anchor.is_collapsed();
        if !collapsed && !anchor.rect.has_finite_area() {
            return;
        }
        let key = (anchor.monitor_name.clone(), anchor.owner_id.clone());
        let mut entries = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if collapsed {
            entries.remove(&key);
        } else {
            entries.insert(key, anchor);
        }
    }

    #[must_use]
    pub fn get(
        &self,
        monitor_name: Option<&str>,
        monitor_global_id: Option<u32>,
        owner_id: &str,
    ) -> Option<BarWidgetAnchor> {
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        let normalized_name = monitor_name.filter(|s| !s.is_empty());

        if let Some(exact) = lookup_monitor(&guard, normalized_name, monitor_global_id, owner_id) {
            return Some(exact.clone());
        }

        let has_concrete_monitors = guard.values().any(BarWidgetAnchor::has_concrete_monitor);
        let concrete_monitor_requested =
            normalized_name.is_some_and(|n| n != "primary") || monitor_global_id.is_some();

        let allow_primary = !concrete_monitor_requested || !has_concrete_monitors;
        if allow_primary
            && let Some(primary) = guard.get(&("primary".to_owned(), owner_id.to_owned()))
        {
            return Some(primary.clone());
        }

        if normalized_name.is_none() && monitor_global_id.is_none() {
            return guard
                .values()
                .find(|entry| entry.owner_id == owner_id)
                .cloned();
        }

        None
    }

    #[must_use]
    pub fn any_for_owner(&self, owner_id: &str) -> Option<BarWidgetAnchor> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .find(|entry| entry.owner_id == owner_id)
            .cloned()
    }

    #[must_use]
    pub fn anchors_for_monitor(
        &self,
        monitor_name: Option<&str>,
        monitor_global_id: Option<u32>,
    ) -> Vec<BarWidgetAnchor> {
        let guard = self
            .entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let normalized_name = monitor_name.filter(|s| !s.is_empty());

        if normalized_name.is_some() || monitor_global_id.is_some() {
            let concrete: Vec<BarWidgetAnchor> = guard
                .values()
                .filter(|entry| {
                    let name_matches = normalized_name.is_some_and(|n| entry.monitor_name == n);
                    let gid_matches =
                        monitor_global_id.is_some_and(|gid| entry.monitor_global_id == Some(gid));
                    name_matches || gid_matches
                })
                .cloned()
                .collect();
            if !concrete.is_empty() {
                return concrete;
            }
            let has_other_concrete_monitors =
                guard.values().any(BarWidgetAnchor::has_concrete_monitor);
            if !has_other_concrete_monitors {
                return guard
                    .values()
                    .filter(|entry| entry.monitor_name == "primary")
                    .cloned()
                    .collect();
            }
            return Vec::new();
        }

        let primary_only: Vec<BarWidgetAnchor> = guard
            .values()
            .filter(|entry| entry.monitor_name == "primary")
            .cloned()
            .collect();
        if !primary_only.is_empty() {
            primary_only
        } else {
            guard.values().cloned().collect()
        }
    }

    pub fn remove_for_owner(&self, monitor_name: &str, owner_id: &str) {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&(monitor_name.to_owned(), owner_id.to_owned()));
    }

    pub fn clear_monitor(&self, monitor_name: &str) {
        self.set_bar_zone(monitor_name, None);
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|(mon, _), _| mon != monitor_name);
    }

    pub fn clear_monitor_global_id(&self, monitor_global_id: u32) {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|_, entry| entry.monitor_global_id != Some(monitor_global_id));
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
