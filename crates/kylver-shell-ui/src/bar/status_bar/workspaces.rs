// SPDX-License-Identifier: MIT

//! Workspace selection, layout labels, and interactive strip.

use std::collections::BTreeMap;

use kylver_kit::icons::{icon_el, resolve_layout_icon};
use kylver_kit::look::KylverLook;
use kylver_services::KylverCompositorSnapshot;
use kylver_shell_core::ShellAction;
use rune::{Color, Cursor, El, TextStyle, col, el, row, text};

use super::{StatusBarActionSink, render::BarRenderCtx};
use crate::bar::chrome::active_indicator_sides;

/// Normalized workspace pill model rendered in the status bar's left workspace strip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkspacePillItem {
    /// 1-based workspace identifier.
    pub id: u32,
    /// Number of windows currently placed on this workspace.
    pub window_count: usize,
    /// `true` when this workspace is the one shown on the bar's output (or, for a bar without a
    /// known output, the compositor's focused workspace).
    pub active: bool,
    /// `true` when a window on this workspace requests urgent attention.
    pub urgent: bool,
    /// Active layout identifier for this workspace (used to resolve the active layout icon).
    pub layout_id: String,
}

impl WorkspacePillItem {
    fn empty(id: u32, active_id: u32) -> Self {
        Self {
            id,
            window_count: 0,
            active: id == active_id,
            urgent: false,
            layout_id: String::new(),
        }
    }
}

/// Builds the ordered workspace pill list (`1..=min_workspaces` plus any higher visible or occupied
/// workspaces) from `compositor` for the bar on `output_name`.
///
/// Only the workspace shown on `output_name` is marked active. A workspace visible on another
/// output still gets a pill, but not the active style. Without a known output (or one the
/// compositor doesn't report), the compositor's focused workspace is active.
#[must_use]
pub fn build_workspace_slots(
    compositor: &KylverCompositorSnapshot,
    output_name: Option<&str>,
    min_workspaces: u32,
) -> Vec<WorkspacePillItem> {
    let floor = min_workspaces.max(1);
    let active_id = output_name
        .and_then(|name| compositor.output_active_workspace_id(name))
        .unwrap_or_else(|| focused_workspace_id(compositor));
    let output_layout = output_name
        .map(|name| compositor.output_active_layout(name))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| compositor.active_layout());
    let output_workspaces = output_name
        .map(|name| compositor.output_workspaces(name))
        .filter(|ws| !ws.is_empty())
        .unwrap_or_else(|| compositor.workspaces());

    let mut slots: BTreeMap<_, _> = (1..=floor)
        .map(|id| (id, WorkspacePillItem::empty(id, active_id)))
        .collect();
    merge_workspaces(&mut slots, output_workspaces, floor, active_id);
    merge_visible_windows(&mut slots, compositor, output_name, active_id);
    if active_id > 0 {
        let active_entry = slots
            .entry(active_id)
            .or_insert_with(|| WorkspacePillItem::empty(active_id, active_id));
        active_entry.active = true;
        if active_entry.layout_id.is_empty() {
            active_entry.layout_id = output_layout.to_owned();
        }
    }

    slots.into_values().collect()
}

fn focused_workspace_id(compositor: &KylverCompositorSnapshot) -> u32 {
    compositor
        .active_workspace()
        .map(|ws| ws.id)
        .filter(|&id| id > 0)
        .unwrap_or_else(|| compositor.active_workspace_id())
}

fn merge_workspaces(
    slots: &mut BTreeMap<u32, WorkspacePillItem>,
    workspaces: &[kylver_protocol::ipc::WorkspaceSnapshot],
    floor: u32,
    active_id: u32,
) {
    for ws in workspaces {
        if ws.id == 0 {
            continue;
        }
        let is_active = ws.id == active_id;
        let needs_slot = is_active || ws.active || ws.window_count > 0 || ws.urgent;
        if ws.id > floor && !needs_slot {
            continue;
        }
        slots.insert(
            ws.id,
            WorkspacePillItem {
                id: ws.id,
                window_count: ws.window_count,
                active: is_active,
                urgent: ws.urgent,
                layout_id: ws.layout_id.clone(),
            },
        );
    }
}

fn merge_visible_windows(
    slots: &mut BTreeMap<u32, WorkspacePillItem>,
    compositor: &KylverCompositorSnapshot,
    output_name: Option<&str>,
    active_id: u32,
) {
    let mut window_counts: BTreeMap<u32, usize> = BTreeMap::new();
    for win in compositor.visible_windows() {
        if win.workspace_id == 0 {
            continue;
        }
        if let Some(target_output) = output_name
            && !win.output_name.is_empty()
            && win.output_name != target_output
        {
            continue;
        }
        *window_counts.entry(win.workspace_id).or_insert(0) += 1;
    }
    for (ws_id, count) in window_counts {
        let entry = slots
            .entry(ws_id)
            .or_insert_with(|| WorkspacePillItem::empty(ws_id, active_id));
        entry.window_count = entry.window_count.max(count);
    }
}

/// Formats a compositor layout plugin identifier (e.g. `"kylver.dwindle"`, `"layout-master"`)
/// into a concise human-readable label (`"dwindle"`, `"master"`).
#[must_use]
pub fn format_layout_label(layout_id: &str) -> String {
    let trimmed = layout_id.trim();
    if trimmed.is_empty() {
        return "tiling".to_owned();
    }
    let short = trimmed.rsplit('.').next().unwrap_or(trimmed);
    let slug = short.strip_prefix("layout-").unwrap_or(short);
    if slug.is_empty() {
        "tiling".to_owned()
    } else {
        slug.to_owned()
    }
}

impl WorkspacePillItem {
    fn colors(&self, look: &KylverLook) -> (Color, Color) {
        let kit = &look.kit;
        let fill = if self.active {
            kit.alpha(look.accent, 0.20)
        } else if self.urgent {
            kit.alpha(look.text_warning, 0.16)
        } else {
            kit.alpha(look.bg_bar, 0.0)
        };
        let ink = if self.active {
            look.text_accent
        } else if self.urgent {
            look.text_warning
        } else if self.window_count > 0 {
            look.text_strong
        } else {
            kit.alpha(look.text_muted, 0.72)
        };
        (fill, ink)
    }

    fn labels(&self) -> (String, String) {
        let ws_id = self.id;
        if self.active {
            let layout = format_layout_label(&self.layout_id);
            return (
                format!("Workspace {ws_id} ({layout}) — click to cycle layout"),
                format!("Workspace {ws_id} ({layout}) — Click to cycle layout"),
            );
        }
        let tooltip = if self.window_count == 1 {
            format!("Workspace {ws_id} (1 window)")
        } else {
            format!("Workspace {ws_id} ({} windows)", self.window_count)
        };
        (format!("Workspace {ws_id}"), tooltip)
    }
}

impl BarRenderCtx<'_> {
    pub(super) fn workspace_strip<S: StatusBarActionSink>(
        &self,
        slots: Vec<WorkspacePillItem>,
    ) -> El {
        let edge = self.params.edge;
        let thickness = self.params.metrics.bar_thickness(edge);
        let mut strip = if edge.is_horizontal() {
            row().h(thickness)
        } else {
            col().w(thickness)
        }
        .key("bar-workspaces")
        .role("tablist")
        .label("Workspaces")
        .gap(2.0)
        .items_center();
        for item in slots {
            strip = strip.child(self.workspace_pill::<S>(&item));
        }
        strip
    }

    fn workspace_pill<S: StatusBarActionSink>(&self, item: &WorkspacePillItem) -> El {
        let look = self.look;
        let kit = &look.kit;
        let metrics = self.params.metrics;
        let edge = self.params.edge;
        let horizontal = edge.is_horizontal();
        let thickness = metrics.bar_thickness(edge);
        let slot_main = 24.0 * metrics.font_scale;
        let font_ws = TextStyle::new(11.5 * metrics.font_scale, 600.0);
        let ws_id = item.id;
        let active = item.active;
        let key_str = format!("bar-ws-{ws_id}");

        let (fill, ink) = item.colors(look);
        let content = if active && let Some(layout_icon) = resolve_layout_icon(&item.layout_id) {
            icon_el(layout_icon, metrics.icon_size, ink)
        } else {
            text(ws_id.to_string()).font(font_ws).color(ink)
        };

        let (label, tooltip_text) = item.labels();
        let output_name = self.ctx.output_name().map(str::to_owned);
        let mut pill = el()
            .key(key_str.clone())
            .role("tab")
            .label(label)
            .center()
            .radius(metrics.corner_radius)
            .fill(fill)
            .hover_fill(kit.alpha(look.text_strong, 0.08))
            .press_fill(kit.alpha(look.text_strong, 0.18))
            .press_scale(0.9)
            .cursor(Cursor::Pointer)
            .on_press(move |sink: &mut S| {
                let action = match (active, output_name.clone()) {
                    (true, Some(name)) => ShellAction::CycleLayoutOnOutput(name),
                    (true, None) => ShellAction::CycleLayout,
                    (false, Some(name)) => ShellAction::SwitchWorkspaceOnOutput {
                        output_name: name,
                        workspace_id: ws_id,
                    },
                    (false, None) => ShellAction::SwitchWorkspace(ws_id),
                };
                sink.emit_action(action);
            })
            .child(content);

        pill = if horizontal {
            pill.w(slot_main).h(thickness)
        } else {
            pill.w(thickness).h(slot_main)
        };

        pill = self.workspace_indicator(pill, item);
        self.anchor::<S>(pill, &key_str, Some(tooltip_text))
    }

    fn workspace_indicator(&self, mut pill: El, item: &WorkspacePillItem) -> El {
        let look = self.look;
        let metrics = self.params.metrics;
        let edge = self.params.edge;
        if item.active {
            pill = pill.border_sides(
                active_indicator_sides(edge, metrics.active_indicator_thickness),
                look.accent,
            );
        } else if item.window_count > 0 {
            pill = pill.border_sides(
                active_indicator_sides(edge, 1.5),
                look.kit.alpha(look.text_muted, 0.55),
            );
        }
        pill
    }
}
