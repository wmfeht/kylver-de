// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_core::desktop_widgets::placement::{WidgetAnchor, resolve_widget_rect};

use super::config::{DesktopWidgetPlacement, DesktopWidgetsConfig};
use super::placement_types::{
    LogicalOutput, ParkReason, ParkedPlacement, PlacementLayoutSummary, ResolvedPlacement,
};

#[must_use]
pub fn resolve_layout(
    config: &DesktopWidgetsConfig,
    outputs: &[LogicalOutput],
    per_output_cap: usize,
    session_cap: usize,
) -> PlacementLayoutSummary {
    let mut summary = PlacementLayoutSummary::default();
    if !config.enabled {
        for widget in &config.widgets {
            summary.parked.push(ParkedPlacement {
                id: widget.id.clone(),
                reason: ParkReason::Disabled,
            });
        }
        return summary;
    }

    let output_map: BTreeMap<&str, &LogicalOutput> =
        outputs.iter().map(|o| (o.identity.as_str(), o)).collect();
    let primary = outputs
        .iter()
        .find(|o| o.is_primary && o.mirror_source.is_none())
        .or_else(|| outputs.iter().find(|o| o.mirror_source.is_none()));

    let mut tracker = CapTracker::new(per_output_cap, session_cap);
    let mut ordered: Vec<&DesktopWidgetPlacement> = config.widgets.iter().collect();
    ordered.sort_by(|a, b| a.z.cmp(&b.z).then_with(|| a.id.cmp(&b.id)));

    for widget in ordered {
        let Some(target) = resolve_target_output(widget, primary, &output_map, &mut summary.parked)
        else {
            continue;
        };
        if !check_workspace(widget, target, &mut summary.parked) {
            continue;
        }
        if !tracker.try_admit(widget, target, &mut summary.parked) {
            continue;
        }
        let rect = resolve_widget_rect(
            target.usable_rect,
            (widget.size[0], widget.size[1]),
            WidgetAnchor::from(widget.anchor),
            (widget.offset[0], widget.offset[1]),
        );
        summary.active.push(ResolvedPlacement {
            id: widget.id.clone(),
            output_identity: target.identity.clone(),
            rect,
            z: widget.z,
        });
    }
    summary
}

fn resolve_target_output<'a>(
    widget: &DesktopWidgetPlacement,
    primary: Option<&'a LogicalOutput>,
    output_map: &BTreeMap<&str, &'a LogicalOutput>,
    parked: &mut Vec<ParkedPlacement>,
) -> Option<&'a LogicalOutput> {
    if !widget.enabled {
        parked.push(ParkedPlacement {
            id: widget.id.clone(),
            reason: ParkReason::Disabled,
        });
        return None;
    }
    let resolved = if widget.output == "primary" {
        primary
    } else {
        output_map.get(widget.output.as_str()).copied()
    };
    let Some(output) = resolved else {
        parked.push(ParkedPlacement {
            id: widget.id.clone(),
            reason: ParkReason::OutputDisconnected {
                saved_output: widget.output.clone(),
            },
        });
        return None;
    };
    if let Some(source) = &output.mirror_source {
        parked.push(ParkedPlacement {
            id: widget.id.clone(),
            reason: ParkReason::MirroredDisplay {
                source_output: source.clone(),
            },
        });
        return None;
    }
    Some(output)
}

fn check_workspace(
    widget: &DesktopWidgetPlacement,
    output: &LogicalOutput,
    parked: &mut Vec<ParkedPlacement>,
) -> bool {
    if widget.workspace == "all" || widget.workspace == output.active_workspace {
        return true;
    }
    parked.push(ParkedPlacement {
        id: widget.id.clone(),
        reason: ParkReason::InactiveWorkspace {
            pinned_workspace: widget.workspace.clone(),
        },
    });
    false
}

struct CapTracker {
    per_output_cap: usize,
    session_cap: usize,
    session_mounted: usize,
    per_output_counts: BTreeMap<String, usize>,
}

impl CapTracker {
    fn new(per_output_cap: usize, session_cap: usize) -> Self {
        Self {
            per_output_cap,
            session_cap,
            session_mounted: 0,
            per_output_counts: BTreeMap::new(),
        }
    }

    fn try_admit(
        &mut self,
        widget: &DesktopWidgetPlacement,
        output: &LogicalOutput,
        parked: &mut Vec<ParkedPlacement>,
    ) -> bool {
        if self.session_mounted >= self.session_cap {
            parked.push(ParkedPlacement {
                id: widget.id.clone(),
                reason: ParkReason::SessionCapExceeded {
                    limit: self.session_cap,
                },
            });
            return false;
        }
        let count = self
            .per_output_counts
            .entry(output.identity.clone())
            .or_insert(0);
        if *count >= self.per_output_cap {
            parked.push(ParkedPlacement {
                id: widget.id.clone(),
                reason: ParkReason::PerOutputCapExceeded {
                    limit: self.per_output_cap,
                },
            });
            return false;
        }
        *count += 1;
        self.session_mounted += 1;
        true
    }
}
