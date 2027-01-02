// SPDX-License-Identifier: MIT

use super::{ConfigThemeTzAction, ConfigThemeTzApp};
use kylver_services::config::{BarLayoutConfig, BarZone};
use std::collections::BTreeSet;
use tear_host::{Choice, Failure};

fn zone_from_u8(z: u8) -> BarZone {
    BarZone::ALL[(z as usize) % BarZone::ALL.len()]
}

fn dirty_layout() -> BarLayoutConfig {
    BarLayoutConfig {
        left: vec![
            " kylver.clock ".to_owned(),
            "".to_owned(),
            "kylver.clock".to_owned(),
        ],
        center_begin: vec!["kylver.clock".to_owned(), "kylver.perf".to_owned()],
        center: vec!["   ".to_owned(), "kylver.perf".to_owned()],
        center_end: Vec::new(),
        right: vec!["kylver.power".to_owned()],
    }
}

fn placed(layout: &BarLayoutConfig, widget: &str, zone: BarZone, added: bool) -> bool {
    added && layout.contains(widget) == Some(zone)
}

impl ConfigThemeTzApp {
    pub(super) fn add_widget(&mut self, zone: u8, widget: String) {
        let layout = self
            .config
            .bar
            .layout
            .get_or_insert_with(BarLayoutConfig::default);
        let z = zone_from_u8(zone);
        let existed = layout.contains(&widget).is_some();
        let added = layout.add_to_zone(z, widget.clone());
        let trimmed = widget.trim();
        match (trimmed.is_empty(), existed, added) {
            (true, _, true) => {
                self.err = Some((
                    "bar-layout-rejects-blank".to_owned(),
                    "add_to_zone accepted blank widget".to_owned(),
                ));
            }
            (_, true, true) => {
                self.err = Some((
                    "bar-layout-no-dup-add".to_owned(),
                    format!("add_to_zone duplicated existing widget {widget:?}"),
                ));
            }
            (false, false, _) if !placed(layout, trimmed, z, added) => {
                self.err = Some((
                    "bar-layout-add-places".to_owned(),
                    format!("add_to_zone failed to place {widget:?} in {z:?}"),
                ));
            }
            _ => {}
        }
    }

    pub(super) fn remove_widget(&mut self, zone: u8, widget: &str) {
        if let Some(ref mut layout) = self.config.bar.layout {
            let z = zone_from_u8(zone);
            let was_in_zone = layout.contains(widget) == Some(z);
            let removed = layout.remove_from_zone(z, widget);
            if was_in_zone != removed {
                self.err = Some((
                    "bar-layout-remove-agrees".to_owned(),
                    format!(
                        "remove_from_zone({z:?}, {widget:?}) returned {removed}, expected {was_in_zone}"
                    ),
                ));
            }
        }
    }

    pub(super) fn move_in_zone(&mut self, zone: u8, widget: &str, delta: isize) {
        if let Some(ref mut layout) = self.config.bar.layout {
            let z = zone_from_u8(zone);
            let before: BTreeSet<String> = layout.zone(z).iter().cloned().collect();
            let _ = layout.move_in_zone(z, widget, delta);
            let after: BTreeSet<String> = layout.zone(z).iter().cloned().collect();
            if before != after {
                self.err = Some((
                    "bar-layout-move-in-zone-preserves-set".to_owned(),
                    format!("move_in_zone changed set: {before:?} -> {after:?}"),
                ));
            }
        }
    }

    pub(super) fn move_to_zone(&mut self, widget: &str, zone: u8) {
        let Some(layout) = &mut self.config.bar.layout else {
            return;
        };
        let z = zone_from_u8(zone);
        let prev = layout.contains(widget);
        let moved = layout.move_to_zone(widget, z);
        match prev {
            Some(old_z) if old_z != z => {
                if !moved || layout.contains(widget) != Some(z) {
                    self.err = Some((
                        "bar-layout-move-to-zone".to_owned(),
                        format!("move_to_zone({widget:?}, {z:?}) failed from {old_z:?}"),
                    ));
                }
            }
            _ => {
                if moved {
                    self.err = Some((
                        "bar-layout-move-noop".to_owned(),
                        format!("move_to_zone({widget:?}, {z:?}) returned true when prev={prev:?}"),
                    ));
                }
            }
        }
    }

    pub(super) fn inject_dirty_layout(&mut self) {
        self.config.bar.layout = Some(dirty_layout());
        let norm = self.config.bar.layout.clone().unwrap().normalized();
        let norm2 = norm.clone().normalized();
        if norm != norm2 {
            self.err = Some((
                "bar-layout-normalize-idempotent".to_owned(),
                format!("BarLayoutConfig::normalized not idempotent: {norm:?} != {norm2:?}"),
            ));
        }
        self.config.bar.layout = Some(norm);
    }
}

pub(super) fn check_layout(layout: &BarLayoutConfig) -> Result<(), Failure> {
    let mut seen = BTreeSet::new();
    for zone in BarZone::ALL {
        if BarZone::from_key(zone.key()) != Some(zone) {
            return Err(Failure::assert(
                "bar-zone-key-roundtrip",
                format!("BarZone::from_key({:?}) failed", zone.key()),
            ));
        }
        for widget in layout.zone(zone) {
            check_widget(layout, zone, widget, &mut seen)?;
        }
    }
    Ok(())
}

fn check_widget(
    layout: &BarLayoutConfig,
    zone: BarZone,
    widget: &str,
    seen: &mut BTreeSet<String>,
) -> Result<(), Failure> {
    if widget.trim().is_empty() {
        return Err(Failure::assert(
            "bar-layout-no-empty-widget",
            format!("empty widget in {zone:?}"),
        ));
    }
    if !seen.insert(widget.to_owned()) {
        return Err(Failure::assert(
            "bar-layout-unique-across-zones",
            format!("widget {widget:?} duplicated across zones"),
        ));
    }
    if layout.contains(widget) != Some(zone) {
        return Err(Failure::assert(
            "bar-layout-contains-agrees",
            format!("contains({widget:?}) != Some({zone:?})"),
        ));
    }
    Ok(())
}

pub(super) fn choices(out: &mut Vec<Choice<ConfigThemeTzAction>>) {
    // Bar layout actions
    for z in 0..5u8 {
        for w in ["kylver.clock", "kylver.workspaces", "kylver.power", "  "] {
            out.push(Choice::exact(ConfigThemeTzAction::BarAddWidget {
                zone: z,
                widget: w.to_owned(),
            }));
            out.push(Choice::exact(ConfigThemeTzAction::BarRemoveWidget {
                zone: z,
                widget: w.to_owned(),
            }));
        }
    }
    for (w, z, delta) in [
        ("kylver.clock", 0u8, -2isize),
        ("kylver.clock", 0, 1),
        ("kylver.workspaces", 2, 10),
    ] {
        out.push(Choice::exact(ConfigThemeTzAction::BarMoveInZone {
            zone: z,
            widget: w.to_owned(),
            delta,
        }));
        out.push(Choice::exact(ConfigThemeTzAction::BarMoveToZone {
            widget: w.to_owned(),
            zone: (z + 1) % 5,
        }));
    }
    out.push(Choice::exact(ConfigThemeTzAction::BarClearLayout));
    out.push(Choice::exact(ConfigThemeTzAction::BarInjectDirtyLayout));
}
