// SPDX-License-Identifier: MIT

use std::collections::{HashMap, HashSet};

use kylver_core::{
    Action, OutputId, Rect, WindowId, WindowSizeHints, WorkspaceKey, rules::PlacementSource,
};
use smithay::{
    backend::input::TouchSlot,
    reexports::{
        wayland_protocols::xdg::toplevel_drag::v1::server::{
            xdg_toplevel_drag_manager_v1::{self, XdgToplevelDragManagerV1},
            xdg_toplevel_drag_v1::{self, XdgToplevelDragV1},
        },
        wayland_server::{
            Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, Weak,
            backend::{ClientId, GlobalId, ObjectId},
        },
    },
    utils::{Logical, Point, SERIAL_COUNTER},
};
use tracing::debug;

use crate::{input_capture::InputOwner, state::KylverState, xwayland::ManagedWindow};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct DragId(u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DragLifecycle {
    Pending,
    Active,
    Ended,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DragInput {
    None,
    Pointer,
    Touch(TouchSlot),
}

#[derive(Debug, Clone)]
pub(crate) struct DragRestoreState {
    output: OutputId,
    workspace: u32,
    floating: bool,
    floating_rect: Option<Rect>,
    pre_maximize_floating_rect: Option<Rect>,
    maximized: bool,
    placement_source: PlacementSource,
    placement_rule_id: Option<String>,
}

struct AttachedToplevel {
    wl_id: ObjectId,
    offset: Point<i32, Logical>,
    window_id: Option<WindowId>,
    restore: Option<DragRestoreState>,
}

struct ToplevelDragRecord {
    source_id: ObjectId,
    lifecycle: DragLifecycle,
    input: DragInput,
    attached: Option<AttachedToplevel>,
}

#[derive(Debug, Default)]
pub struct XdgToplevelDragUserData {
    drag_id: Option<DragId>,
}

#[derive(Debug)]
struct DragEndOutcome {
    window_id: Option<WindowId>,
    restore: Option<DragRestoreState>,
    input: DragInput,
    was_active: bool,
}

impl DragEndOutcome {
    fn from_record(record: ToplevelDragRecord, was_active: bool) -> Self {
        let (window_id, restore) = match record.attached {
            Some(attached) => (attached.window_id, attached.restore),
            None => (None, None),
        };
        Self {
            window_id,
            restore,
            input: record.input,
            was_active,
        }
    }
}

#[derive(Debug)]
struct PendingDragFinalize {
    window_id: WindowId,
    restore: Option<DragRestoreState>,
    cancelled: bool,
}

pub struct ToplevelDragState {
    global: GlobalId,
    next_id: u64,
    drags: HashMap<DragId, ToplevelDragRecord>,
    by_source: HashMap<ObjectId, DragId>,
    drag_sources: HashMap<ObjectId, Weak<XdgToplevelDragManagerV1>>,
    selection_sources: HashSet<ObjectId>,
    started_sources: HashSet<ObjectId>,
    active_drag: Option<DragId>,
    active_dnd_source: Option<ObjectId>,
    pending_input: DragInput,
    pending_cancel: bool,
    pending_finalize: Option<PendingDragFinalize>,
}

impl std::fmt::Debug for ToplevelDragState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToplevelDragState")
            .field("global", &self.global)
            .field("drag_count", &self.drags.len())
            .field("active_drag", &self.active_drag)
            .field("pending_input", &self.pending_input)
            .field("pending_cancel", &self.pending_cancel)
            .field("has_pending_finalize", &self.pending_finalize.is_some())
            .finish()
    }
}

impl ToplevelDragState {
    #[must_use]
    pub fn new(display: &DisplayHandle) -> Self {
        // Standard Wayland protocol exposed to all clients, including sandboxes.
        // Smithay 0.7.0 does not ship an xdg-toplevel-drag-v1 helper.
        let global = display.create_global::<KylverState, XdgToplevelDragManagerV1, ()>(1, ());
        Self {
            global,
            next_id: 1,
            drags: HashMap::new(),
            by_source: HashMap::new(),
            drag_sources: HashMap::new(),
            selection_sources: HashSet::new(),
            started_sources: HashSet::new(),
            active_drag: None,
            active_dnd_source: None,
            pending_input: DragInput::None,
            pending_cancel: false,
            pending_finalize: None,
        }
    }

    #[must_use]
    pub fn global(&self) -> GlobalId {
        self.global.clone()
    }

    #[must_use]
    pub(crate) const fn can_start_drag(owner: InputOwner, overview_active: bool) -> bool {
        !overview_active
            && matches!(
                owner,
                InputOwner::Compositor | InputOwner::ShortcutInhibited
            )
    }

    #[must_use]
    pub(crate) fn is_source_registered_for_drag(&self, source_id: &ObjectId) -> bool {
        self.drag_sources.contains_key(source_id)
    }

    #[must_use]
    pub(crate) fn drag_source_manager(
        &self,
        source_id: &ObjectId,
    ) -> Option<XdgToplevelDragManagerV1> {
        self.drag_sources.get(source_id)?.upgrade().ok()
    }

    pub(crate) fn mark_source_used_for_selection(&mut self, source_id: ObjectId) {
        self.selection_sources.insert(source_id);
    }

    pub(crate) fn set_pending_input(&mut self, input: DragInput) {
        self.pending_input = input;
    }

    pub(crate) fn take_pending_input(&mut self) -> DragInput {
        std::mem::replace(&mut self.pending_input, DragInput::None)
    }

    pub(crate) fn begin_cancel(&mut self) {
        self.pending_cancel = true;
    }

    pub(crate) fn end_cancel(&mut self) {
        self.pending_cancel = false;
    }

    pub(crate) fn take_pending_cancel(&mut self) -> bool {
        std::mem::take(&mut self.pending_cancel)
    }

    #[must_use]
    pub fn has_active_drag(&self) -> bool {
        self.active_drag.is_some()
    }

    #[must_use]
    pub fn has_pending_finalize(&self) -> bool {
        self.pending_finalize.is_some()
    }

    pub(crate) fn set_active_dnd_source(&mut self, source_id: Option<ObjectId>) {
        self.active_dnd_source = source_id;
    }

    pub(crate) fn take_active_dnd_source(&mut self) -> Option<ObjectId> {
        self.active_dnd_source.take()
    }

    fn active_record(&self) -> Option<&ToplevelDragRecord> {
        let id = self.active_drag?;
        self.drags.get(&id)
    }

    #[must_use]
    pub fn active_dragged_window_id(&self) -> Option<WindowId> {
        self.active_record()?.attached.as_ref()?.window_id
    }

    #[must_use]
    pub fn is_dragged_window(&self, id: WindowId) -> bool {
        self.active_dragged_window_id() == Some(id)
    }

    #[must_use]
    pub(crate) fn is_active_pointer_drag(&self) -> bool {
        self.active_record()
            .is_some_and(|r| matches!(r.input, DragInput::Pointer))
    }

    #[must_use]
    pub(crate) fn is_active_touch_drag(&self) -> bool {
        self.active_record()
            .is_some_and(|r| matches!(r.input, DragInput::Touch(_)))
    }

    #[must_use]
    pub(crate) fn active_touch_drag_slot(&self) -> Option<TouchSlot> {
        match self.active_record()?.input {
            DragInput::Touch(slot) => Some(slot),
            DragInput::None | DragInput::Pointer => None,
        }
    }

    #[must_use]
    pub(crate) fn is_active_touch_drag_slot(&self, slot: TouchSlot) -> bool {
        self.active_record()
            .is_some_and(|r| r.input == DragInput::Touch(slot))
    }

    #[must_use]
    fn active_attached_offset_for_surface(&self, wl_id: &ObjectId) -> Option<Point<i32, Logical>> {
        let attached = self.active_record()?.attached.as_ref()?;
        (attached.wl_id == *wl_id).then_some(attached.offset)
    }

    #[must_use]
    fn source_invalid_for_toplevel_drag(&self, source_id: &ObjectId) -> bool {
        self.drag_sources.contains_key(source_id)
            || self.selection_sources.contains(source_id)
            || self.started_sources.contains(source_id)
    }

    fn create_drag(&mut self, source_id: ObjectId, manager: &XdgToplevelDragManagerV1) -> DragId {
        let id = DragId(self.next_id);
        self.next_id = self.next_id.saturating_add(1);
        self.drag_sources
            .insert(source_id.clone(), manager.downgrade());
        self.by_source.insert(source_id.clone(), id);
        self.drags.insert(
            id,
            ToplevelDragRecord {
                source_id,
                lifecycle: DragLifecycle::Pending,
                input: DragInput::None,
                attached: None,
            },
        );
        id
    }

    fn is_surface_attached_to_other_active_or_pending_drag(
        &self,
        drag_id: DragId,
        wl_id: &ObjectId,
    ) -> bool {
        self.drags.iter().any(|(&id, record)| {
            id != drag_id
                && record.lifecycle != DragLifecycle::Ended
                && record.attached.as_ref().is_some_and(|a| a.wl_id == *wl_id)
        })
    }

    pub(crate) fn on_drag_started(
        &mut self,
        source_id: Option<ObjectId>,
        input: DragInput,
    ) -> Option<DragId> {
        let src_id = source_id?;
        self.started_sources.insert(src_id.clone());
        if self.active_drag.is_some() {
            return None;
        }
        let &drag_id = self.by_source.get(&src_id)?;
        let record = self.drags.get_mut(&drag_id)?;
        if record.lifecycle != DragLifecycle::Pending {
            return None;
        }
        record.lifecycle = DragLifecycle::Active;
        record.input = input;
        self.active_drag = Some(drag_id);
        Some(drag_id)
    }

    pub(crate) fn on_surface_unmapped_or_destroyed(&mut self, wl_id: &ObjectId) {
        for record in self.drags.values_mut() {
            if record.attached.as_ref().is_some_and(|a| a.wl_id == *wl_id) {
                record.attached = None;
            }
        }
    }

    fn bind_attached_window_id(&mut self, wl_id: &ObjectId, win_id: WindowId) {
        let Some(drag_id) = self.active_drag else {
            return;
        };
        if let Some(record) = self.drags.get_mut(&drag_id)
            && let Some(attached) = record.attached.as_mut()
            && attached.wl_id == *wl_id
        {
            attached.window_id = Some(win_id);
            attached.restore = None;
        }
    }

    fn finish_active_drag(&mut self, expected_source: Option<&ObjectId>) -> Option<DragEndOutcome> {
        let drag_id = self.active_drag?;
        if let Some(expected) = expected_source
            && self
                .drags
                .get(&drag_id)
                .is_some_and(|r| r.source_id != *expected)
        {
            return None;
        }
        self.active_drag = None;
        let record = self.drags.get_mut(&drag_id)?;
        if self.active_dnd_source.as_ref() == Some(&record.source_id) {
            self.active_dnd_source = None;
        }
        record.lifecycle = DragLifecycle::Ended;
        let attached = record.attached.take();
        let (window_id, restore) = match attached {
            Some(a) => (a.window_id, a.restore),
            None => (None, None),
        };
        Some(DragEndOutcome {
            window_id,
            restore,
            input: record.input,
            was_active: true,
        })
    }

    fn handle_source_destroyed(
        &mut self,
        source_id: &ObjectId,
        forget_source: bool,
    ) -> Option<DragEndOutcome> {
        if forget_source {
            self.selection_sources.remove(source_id);
            self.started_sources.remove(source_id);
            self.drag_sources.remove(source_id);
        }
        if self.active_dnd_source.as_ref() == Some(source_id) {
            self.active_dnd_source = None;
        }
        let drag_id = self.by_source.remove(source_id)?;
        let record = self.drags.get_mut(&drag_id)?;
        record.lifecycle = DragLifecycle::Ended;
        let was_active = self.active_drag == Some(drag_id);
        if was_active {
            self.active_drag = None;
        }
        let attached = record.attached.take();
        let (window_id, restore) = match attached {
            Some(a) => (a.window_id, a.restore),
            None => (None, None),
        };
        Some(DragEndOutcome {
            window_id,
            restore,
            input: record.input,
            was_active,
        })
    }

    fn remove_drag(&mut self, drag_id: DragId) -> Option<DragEndOutcome> {
        let record = self.drags.remove(&drag_id)?;
        if self.by_source.get(&record.source_id) == Some(&drag_id) {
            self.by_source.remove(&record.source_id);
        }
        if self.active_dnd_source.as_ref() == Some(&record.source_id) {
            self.active_dnd_source = None;
        }
        let was_active = self.active_drag == Some(drag_id);
        if was_active {
            self.active_drag = None;
        }
        Some(DragEndOutcome::from_record(record, was_active))
    }

    fn has_active_lifecycle(&self, drag_id: DragId) -> bool {
        self.drags
            .get(&drag_id)
            .is_some_and(|r| r.lifecycle == DragLifecycle::Active)
    }
}

fn default_drag_initial_size(
    raw_hints: WindowSizeHints,
    insets: kylver_ssd::SsdInsets,
) -> (f32, f32) {
    if raw_hints.is_fixed_size() || (raw_hints.min_width > 0 && raw_hints.min_height > 0) {
        return (
            raw_hints.min_width as f32 + insets.left + insets.right,
            raw_hints.min_height as f32 + insets.top + insets.bottom,
        );
    }
    (
        400.0 + insets.left + insets.right,
        300.0 + insets.top + insets.bottom,
    )
}

impl KylverState {
    fn active_drag_pointer_location(&self, input: DragInput) -> Point<f64, Logical> {
        match input {
            DragInput::Touch(slot) => self
                .touch_location_for_slot(slot)
                .unwrap_or(self.pointer_location),
            DragInput::None | DragInput::Pointer => self.pointer_location,
        }
    }

    fn drag_output_for_point(&self, pos: Point<f64, Logical>, fallback: OutputId) -> OutputId {
        self.outputs
            .output_at_point(pos)
            .filter(|o| o.is_independent())
            .map_or(fallback, |o| o.id)
    }

    fn snapshot_drag_restore(&self, id: WindowId) -> Option<DragRestoreState> {
        let win = self.core.window(id)?;
        Some(DragRestoreState {
            output: win.output,
            workspace: win.workspace,
            floating: win.floating,
            floating_rect: win.floating_rect,
            pre_maximize_floating_rect: win.pre_maximize_floating_rect,
            maximized: win.maximized,
            placement_source: self.window_placement_source(id),
            placement_rule_id: self.window_placement_rule_ids.get(&id).cloned(),
        })
    }

    pub(crate) fn toplevel_drag_initial_placement(
        &self,
        wl_id: &ObjectId,
        managed: &ManagedWindow,
        fallback_key: WorkspaceKey,
        raw_hints: WindowSizeHints,
        is_focused: bool,
    ) -> Option<(WorkspaceKey, Rect)> {
        let offset = self
            .toplevel_drag
            .active_attached_offset_for_surface(wl_id)?;
        let input = self
            .toplevel_drag
            .active_record()
            .map_or(DragInput::None, |r| r.input);
        let pos = self.active_drag_pointer_location(input);
        let out_id = self.drag_output_for_point(pos, fallback_key.output);
        let ws = self
            .core
            .output(out_id)
            .map_or(fallback_key.index, |o| o.active_workspace);
        let key = WorkspaceKey::new(out_id, ws);
        let insets = crate::ssd_input::ssd_insets_for_managed(
            self,
            managed,
            self.core.floating_chrome_mode_for_key(key),
            is_focused,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        let (w, h) = default_drag_initial_size(raw_hints, insets);
        let rect = Rect::new(
            pos.x as f32 - offset.x as f32 - insets.left,
            pos.y as f32 - offset.y as f32 - insets.top,
            w,
            h,
        );
        Some((key, rect))
    }

    pub(crate) fn on_toplevel_drag_surface_registered(&mut self, wl_id: &ObjectId, id: WindowId) {
        self.toplevel_drag.bind_attached_window_id(wl_id, id);
        if self.toplevel_drag.is_dragged_window(id) {
            self.position_active_dragged_toplevel();
        }
    }

    pub(crate) fn on_toplevel_drag_surface_gone(&mut self, wl_id: &ObjectId) {
        self.toplevel_drag.on_surface_unmapped_or_destroyed(wl_id);
    }

    fn finish_drag_teardown(&mut self, outcome: DragEndOutcome, cancel_active_dnd: bool) {
        if let Some(win_id) = outcome.window_id {
            self.settle_dragged_window_at_current_rect(win_id, false);
        }
        if cancel_active_dnd && outcome.was_active && self.dnd_active {
            let serial = SERIAL_COUNTER.next_serial();
            let time_ms = self.elapsed_ms();
            if matches!(outcome.input, DragInput::Touch(_)) {
                self.cancel_touch_dnd_grab(time_ms);
            }
            self.cancel_dnd(serial, time_ms);
        }
    }

    pub(crate) fn on_toplevel_drag_source_destroyed(
        &mut self,
        source_id: &ObjectId,
        forget_source: bool,
    ) {
        let Some(outcome) = self
            .toplevel_drag
            .handle_source_destroyed(source_id, forget_source)
        else {
            return;
        };
        self.finish_drag_teardown(outcome, true);
    }

    pub(crate) fn activate_attached_drag_toplevel(&mut self, drag_id: DragId) {
        if self.core.is_locked() || self.core.is_overview_active() {
            return;
        }
        let Some(wl_id) = self
            .toplevel_drag
            .drags
            .get(&drag_id)
            .and_then(|r| r.attached.as_ref())
            .map(|a| a.wl_id.clone())
        else {
            return;
        };
        let Some(&win_id) = self.surface_to_window.get(&wl_id) else {
            return;
        };
        if self
            .core
            .window(win_id)
            .is_some_and(|w| w.is_hidden() || w.fullscreen)
        {
            return;
        }
        let restore = self.snapshot_drag_restore(win_id);
        if let Some(record) = self.toplevel_drag.drags.get_mut(&drag_id)
            && let Some(attached) = record.attached.as_mut()
            && attached.wl_id == wl_id
        {
            attached.window_id = Some(win_id);
            attached.restore = restore;
        }
        self.position_active_dragged_toplevel();
    }

    pub(crate) fn position_active_dragged_toplevel(&mut self) {
        let Some(input) = self.toplevel_drag.active_record().map(|r| r.input) else {
            return;
        };
        let pos = self.active_drag_pointer_location(input);
        self.position_active_dragged_toplevel_at(pos);
    }

    pub(crate) fn position_active_dragged_toplevel_at(&mut self, pos: Point<f64, Logical>) {
        if self.core.is_locked() || self.core.is_overview_active() {
            return;
        }
        let Some((win_id, offset)) = self
            .toplevel_drag
            .active_record()
            .and_then(|r| r.attached.as_ref())
            .and_then(|a| a.window_id.map(|id| (id, a.offset)))
        else {
            return;
        };
        let Some(win) = self.core.window(win_id) else {
            return;
        };
        if win.is_hidden() || win.fullscreen {
            return;
        }
        let cur_rect = win.floating_rect.unwrap_or(win.desired_pose.rect);
        let fallback_out = win.output;
        let insets = crate::ssd_input::floating_window_ssd_insets(
            self,
            win_id,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        let next_rect = Rect::new(
            pos.x as f32 - offset.x as f32 - insets.left,
            pos.y as f32 - offset.y as f32 - insets.top,
            cur_rect.width.max(1.0),
            cur_rect.height.max(1.0),
        );
        let target_output = Some(self.drag_output_for_point(pos, fallback_out));
        self.dispatch_rule_action(Action::UpdateDraggedFloatingWindow {
            id: win_id,
            rect: next_rect,
            target_output,
        });
        if let Some(target) = self.core.window(win_id).map(|w| &w.desired_pose) {
            let _ = self.reconciler.snap_window_rect(win_id, target);
        }
        self.sync_window_output_membership(win_id);
        self.needs_redraw = true;
    }

    // Called from Smithay's PointerGrab/TouchGrab::unset while PointerInternal/TouchInternal
    // is locked, so record finalization here and execute core dispatches after unset returns.
    pub(crate) fn defer_finish_active_toplevel_drag_for_source(
        &mut self,
        expected_source: Option<&ObjectId>,
    ) {
        let Some(outcome) = self.toplevel_drag.finish_active_drag(expected_source) else {
            return;
        };
        let cancelled = self.toplevel_drag.take_pending_cancel();
        if let Some(window_id) = outcome.window_id {
            self.toplevel_drag.pending_finalize = Some(PendingDragFinalize {
                window_id,
                restore: outcome.restore,
                cancelled,
            });
        }
    }

    pub(crate) fn flush_pending_toplevel_drag_finalize(&mut self) {
        if self.toplevel_drag.has_active_drag() {
            self.defer_finish_active_toplevel_drag_for_source(None);
        } else {
            self.toplevel_drag.end_cancel();
        }
        let Some(pending) = self.toplevel_drag.pending_finalize.take() else {
            return;
        };
        if pending.cancelled {
            if let Some(restore) = pending.restore
                && !self.core.is_locked()
            {
                self.restore_dragged_window(pending.window_id, restore);
            } else {
                self.settle_dragged_window_at_current_rect(pending.window_id, false);
            }
        } else {
            self.settle_dragged_window_at_current_rect(pending.window_id, true);
        }
    }

    fn settle_dragged_window_at_current_rect(&mut self, id: WindowId, mark_user_override: bool) {
        let Some(rect) = self
            .core
            .window(id)
            .filter(|w| !w.is_hidden() && !w.fullscreen)
            .map(|w| w.floating_rect.unwrap_or(w.desired_pose.rect))
        else {
            return;
        };
        self.dispatch_rule_action(Action::SetFloatingRect { id, rect });
        if mark_user_override && self.window_placement_source(id) != PlacementSource::SessionRestore
        {
            self.record_window_placement(id, PlacementSource::UserOverride, None);
        }
        if let Some(target) = self.core.window(id).map(|w| &w.desired_pose) {
            let _ = self.reconciler.snap_window_rect(id, target);
        }
        self.sync_window_output_membership(id);
        self.needs_redraw = true;
    }

    fn restore_dragged_window(&mut self, id: WindowId, restore: DragRestoreState) {
        let Some(win) = self.core.window(id) else {
            return;
        };
        let cur_out = win.output;
        let cur_ws = win.workspace;
        let cur_floating = win.floating;
        let cur_rect = win.floating_rect.unwrap_or(win.desired_pose.rect);
        if cur_out != restore.output || cur_ws != restore.workspace {
            self.dispatch_rule_action(Action::RelocateWindowToWorkspace {
                windows: vec![id],
                output: Some(restore.output),
                workspace: restore.workspace,
                restore_maximized: Box::new([]),
                restore_last_maximized_focus: None,
                restore_fullscreen: Box::new([]),
                restore_last_fullscreen_focus: None,
                restore_focus: None,
            });
        }
        if restore.floating {
            let target_rect = if restore.maximized {
                restore
                    .pre_maximize_floating_rect
                    .or(restore.floating_rect)
                    .unwrap_or(cur_rect)
            } else {
                restore.floating_rect.unwrap_or(cur_rect)
            };
            self.dispatch_rule_action(Action::SetFloatingRect {
                id,
                rect: target_rect,
            });
        } else if cur_floating {
            self.dispatch_rule_action(Action::ToggleFloating { id });
        }
        if restore.maximized {
            self.dispatch_rule_action(Action::SetMaximized {
                id,
                maximized: true,
            });
        }
        self.record_window_placement(id, restore.placement_source, restore.placement_rule_id);
        if let Some(target) = self.core.window(id).map(|w| &w.desired_pose) {
            let _ = self.reconciler.snap_window_rect(id, target);
        }
        self.sync_window_output_membership(id);
        self.needs_redraw = true;
    }

    fn handle_attach_toplevel_request(
        &mut self,
        drag: &XdgToplevelDragV1,
        drag_id: DragId,
        toplevel: &smithay::reexports::wayland_protocols::xdg::shell::server::xdg_toplevel::XdgToplevel,
        offset: Point<i32, Logical>,
    ) {
        let Some(toplevel_surface) = self.xdg_shell_state.get_toplevel(toplevel) else {
            return;
        };
        let wl_surface = toplevel_surface.wl_surface();
        if !wl_surface.is_alive() {
            return;
        }
        let wl_id = wl_surface.id();
        let Some(record) = self.toplevel_drag.drags.get(&drag_id) else {
            return;
        };
        if record.lifecycle == DragLifecycle::Ended {
            return;
        }
        let existing_live = record
            .attached
            .as_ref()
            .is_some_and(|a| self.has_live_wayland_toplevel_role(&a.wl_id));
        let attached_elsewhere = self
            .toplevel_drag
            .is_surface_attached_to_other_active_or_pending_drag(drag_id, &wl_id);
        if existing_live || attached_elsewhere {
            drag.post_error(
                xdg_toplevel_drag_v1::Error::ToplevelAttached,
                "a valid toplevel is already attached to this drag",
            );
            return;
        }
        let is_active = record.lifecycle == DragLifecycle::Active;
        if let Some(record) = self.toplevel_drag.drags.get_mut(&drag_id) {
            record.attached = Some(AttachedToplevel {
                wl_id,
                offset,
                window_id: None,
                restore: None,
            });
        }
        if is_active {
            self.activate_attached_drag_toplevel(drag_id);
        }
    }

    fn cleanup_destroyed_drag(&mut self, drag_id: DragId) {
        if let Some(outcome) = self.toplevel_drag.remove_drag(drag_id) {
            self.finish_drag_teardown(outcome, true);
        }
    }
}

impl GlobalDispatch<XdgToplevelDragManagerV1, ()> for KylverState {
    fn bind(
        _state: &mut Self,
        _handle: &DisplayHandle,
        _client: &Client,
        resource: New<XdgToplevelDragManagerV1>,
        _global_data: &(),
        data_init: &mut DataInit<'_, Self>,
    ) {
        data_init.init(resource, ());
    }
}

impl Dispatch<XdgToplevelDragManagerV1, ()> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        manager: &XdgToplevelDragManagerV1,
        request: xdg_toplevel_drag_manager_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        data_init: &mut DataInit<'_, Self>,
    ) {
        match request {
            xdg_toplevel_drag_manager_v1::Request::GetXdgToplevelDrag { id, data_source } => {
                let source_id = data_source.id();
                if !data_source.is_alive()
                    || state
                        .toplevel_drag
                        .source_invalid_for_toplevel_drag(&source_id)
                {
                    // Must initialize new_id even when rejecting the request.
                    data_init.init(id, XdgToplevelDragUserData { drag_id: None });
                    manager.post_error(
                        xdg_toplevel_drag_manager_v1::Error::InvalidSource,
                        "wl_data_source already used or invalid for toplevel drag",
                    );
                    return;
                }
                let drag_id = state.toplevel_drag.create_drag(source_id, manager);
                data_init.init(
                    id,
                    XdgToplevelDragUserData {
                        drag_id: Some(drag_id),
                    },
                );
            }
            xdg_toplevel_drag_manager_v1::Request::Destroy => {}
            _ => {}
        }
    }
}

impl Dispatch<XdgToplevelDragV1, XdgToplevelDragUserData> for KylverState {
    fn request(
        state: &mut Self,
        _client: &Client,
        drag: &XdgToplevelDragV1,
        request: xdg_toplevel_drag_v1::Request,
        data: &XdgToplevelDragUserData,
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
        let Some(drag_id) = data.drag_id else {
            return;
        };
        match request {
            xdg_toplevel_drag_v1::Request::Attach {
                toplevel,
                x_offset,
                y_offset,
            } => {
                state.handle_attach_toplevel_request(
                    drag,
                    drag_id,
                    &toplevel,
                    (x_offset, y_offset).into(),
                );
            }
            xdg_toplevel_drag_v1::Request::Destroy => {
                if state.toplevel_drag.has_active_lifecycle(drag_id) {
                    drag.post_error(
                        xdg_toplevel_drag_v1::Error::OngoingDrag,
                        "cannot destroy xdg_toplevel_drag_v1 while drag is ongoing",
                    );
                    debug!("rejected xdg_toplevel_drag_v1.destroy during ongoing drag");
                    return;
                }
                let _ = state.toplevel_drag.remove_drag(drag_id);
            }
            _ => {}
        }
    }

    fn destroyed(
        state: &mut Self,
        _client_id: ClientId,
        _resource: &XdgToplevelDragV1,
        data: &XdgToplevelDragUserData,
    ) {
        if let Some(drag_id) = data.drag_id {
            state.cleanup_destroyed_drag(drag_id);
        }
    }
}

impl KylverState {
    pub(crate) fn touch_slot_for_grab_serial(
        &self,
        serial: smithay::utils::Serial,
    ) -> Option<TouchSlot> {
        self.touch
            .has_grab(serial)
            .then(|| self.touch.grab_start_data().map(|d| d.slot))
            .flatten()
    }
}
