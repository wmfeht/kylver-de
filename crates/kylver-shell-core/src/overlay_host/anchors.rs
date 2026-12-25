// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};

use super::{BarEdge, LogicalRect};

/// Logical bar zone / section used to group widgets for `Tab` / `Shift+Tab` panel cycling.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BarSection {
    /// Leading (left/top) zone of the bar.
    Left,
    /// Left-of-center zone.
    CenterBegin,
    /// Center zone (e.g. clock / window title).
    Center,
    /// Right-of-center zone.
    CenterEnd,
    /// Trailing (right/bottom) zone of the bar.
    Right,
}

/// Recorded output-local bounding box for a rendered bar widget.
#[derive(Clone, Debug, PartialEq)]
pub struct BarWidgetAnchor {
    /// Widget or extension identifier.
    pub owner_id: String,
    /// Output connector name (e.g. `"DP-1"`).
    pub monitor_name: String,
    /// Optional Wayland `wl_output` registry global ID.
    pub monitor_global_id: Option<u32>,
    /// Bar section containing this widget.
    pub section: BarSection,
    /// Ordering index within [`Self::section`].
    pub order: usize,
    /// Output-local logical bounding rectangle.
    pub rect: LogicalRect,
    /// Whether this widget opens a panel participating in `Tab` / `Shift+Tab` cycling.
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

/// Thread-safe registry of live bar widget anchor rectangles keyed by `(monitor_name, owner_id)`.
#[derive(Debug, Default)]
pub struct BarAnchorRegistry {
    entries: Mutex<Anchors>,
    zones: Mutex<BTreeMap<String, (BarEdge, u32)>>,
}

impl BarAnchorRegistry {
    /// Creates an empty [`BarAnchorRegistry`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Keep popup clearance in sync with the actual per-output reservation, including cutouts.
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

    /// Actual edge and inward span reserved by this output's bar, in logical pixels.
    #[must_use]
    pub fn bar_zone(&self, monitor: &str) -> Option<(BarEdge, u32)> {
        self.zones
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(monitor)
            .copied()
    }

    /// Records or updates a widget's output-local anchor rectangle.
    ///
    /// A widget collapsed along one axis loses its anchor. Ignore invalid rectangles
    /// and unlaid-out (0 × 0) placeholders.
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

    /// Looks up a captured anchor for `owner_id` on `monitor_name` / `monitor_global_id`.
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

    /// Returns any recorded anchor for `owner_id` across connected monitors.
    #[must_use]
    pub fn any_for_owner(&self, owner_id: &str) -> Option<BarWidgetAnchor> {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .find(|entry| entry.owner_id == owner_id)
            .cloned()
    }

    /// Returns all recorded widget anchors matching `monitor_name` or `monitor_global_id`.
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

    /// Removes the anchor for `owner_id` on `monitor_name`.
    pub fn remove_for_owner(&self, monitor_name: &str, owner_id: &str) {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&(monitor_name.to_owned(), owner_id.to_owned()));
    }

    /// Removes all anchors associated with connector `monitor_name`.
    pub fn clear_monitor(&self, monitor_name: &str) {
        self.set_bar_zone(monitor_name, None);
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|(mon, _), _| mon != monitor_name);
    }

    /// Removes all anchors associated with `wl_output` global `monitor_global_id`.
    pub fn clear_monitor_global_id(&self, monitor_global_id: u32) {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|_, entry| entry.monitor_global_id != Some(monitor_global_id));
    }

    /// Returns the total number of recorded `(monitor, widget)` anchor entries.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Returns `true` if no widget anchors have been recorded yet.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
