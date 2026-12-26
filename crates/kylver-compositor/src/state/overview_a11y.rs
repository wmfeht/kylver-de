// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::ffi::OsStr;

use kylver_core::{Action, CloseOverviewMode};
use rune::rune_a11y::{ActionRequest, NodeId};

mod model;

#[cfg(test)]
pub(crate) use model::{LISTBOX_KEY, SEARCH_FIELD_KEY, STASH_TOGGLE_KEY, STATUS_KEY};
use model::{NodeIdMap, blank_tree, build_snapshot, build_tree_update};
pub(crate) use model::{OverviewA11ySnapshot, OverviewA11yTarget};

use super::KylverState;

#[must_use]
fn at_bridge_enabled() -> bool {
    at_bridge_enabled_for(std::env::var_os("NO_AT_BRIDGE").as_deref())
}

#[must_use]
pub(super) fn at_bridge_enabled_for(value: Option<&OsStr>) -> bool {
    value != Some(OsStr::new("1"))
}

#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android")
))]
mod adapter {
    use std::collections::VecDeque;
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };

    use rune::rune_a11y::{
        Action, ActionHandler, ActionRequest, ActivationHandler, DeactivationHandler, Rect,
        TreeUpdate, linux::Adapter,
    };

    const MAX_PENDING_ACTIONS: usize = 64;

    struct Activate(Arc<AtomicBool>);

    impl ActivationHandler for Activate {
        fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
            self.0.store(true, Ordering::Relaxed);
            None
        }
    }

    struct QueueActions(Arc<Mutex<VecDeque<ActionRequest>>>);

    impl ActionHandler for QueueActions {
        fn do_action(&mut self, request: ActionRequest) {
            if request.action != Action::Click || request.data.is_some() {
                return;
            }
            if let Ok(mut queue) = self.0.lock()
                && queue.len() < MAX_PENDING_ACTIONS
            {
                queue.push_back(request);
            }
        }
    }

    struct Deactivate(Arc<AtomicBool>, Arc<Mutex<VecDeque<ActionRequest>>>);

    impl DeactivationHandler for Deactivate {
        fn deactivate_accessibility(&mut self) {
            self.0.store(false, Ordering::Relaxed);
            if let Ok(mut queue) = self.1.lock() {
                queue.clear();
            }
        }
    }

    pub(super) struct OverviewAdapter {
        adapter: Adapter,
        pending_activation: Arc<AtomicBool>,
        pending_actions: Arc<Mutex<VecDeque<ActionRequest>>>,
    }

    impl OverviewAdapter {
        pub(super) fn new() -> Self {
            let pending_activation = Arc::new(AtomicBool::new(false));
            let pending_actions = Arc::new(Mutex::new(VecDeque::new()));
            let adapter = Adapter::new(
                Activate(Arc::clone(&pending_activation)),
                QueueActions(Arc::clone(&pending_actions)),
                Deactivate(
                    Arc::clone(&pending_activation),
                    Arc::clone(&pending_actions),
                ),
            );
            Self {
                adapter,
                pending_activation,
                pending_actions,
            }
        }

        pub(super) fn requested(&self) -> bool {
            self.pending_activation.swap(false, Ordering::Relaxed)
        }

        pub(super) fn take_actions(&mut self) -> Vec<ActionRequest> {
            let Ok(mut queue) = self.pending_actions.lock() else {
                return Vec::new();
            };
            queue.drain(..).collect()
        }

        pub(super) fn update(
            &mut self,
            update: TreeUpdate,
            (width, height): (u32, u32),
            focused: bool,
        ) {
            let rect = Rect::new(0.0, 0.0, f64::from(width), f64::from(height));
            self.adapter.set_root_window_bounds(rect, rect);
            self.adapter.update_window_focus_state(focused);
            let pending = Arc::clone(&self.pending_activation);
            self.adapter.update_if_active(|| {
                pending.store(false, Ordering::Relaxed);
                update
            });
        }
    }
}

#[cfg(not(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android")
)))]
mod adapter {
    use rune::rune_a11y::{ActionRequest, TreeUpdate};

    pub(super) struct OverviewAdapter;

    impl OverviewAdapter {
        pub(super) fn new() -> Self {
            Self
        }

        pub(super) fn requested(&self) -> bool {
            false
        }

        pub(super) fn take_actions(&mut self) -> Vec<ActionRequest> {
            Vec::new()
        }

        pub(super) fn update(&mut self, _update: TreeUpdate, _size: (u32, u32), _focused: bool) {}
    }
}

#[derive(Default)]
pub(crate) struct OverviewA11yBridge {
    adapter: Option<adapter::OverviewAdapter>,
    node_ids: NodeIdMap,
    targets: HashMap<NodeId, OverviewA11yTarget>,
    last_snapshot: Option<OverviewA11ySnapshot>,
    #[cfg(test)]
    last_tree: Option<rune::rune_a11y::TreeUpdate>,
    #[cfg(test)]
    announcement_history: Vec<String>,
    #[cfg(test)]
    update_count: usize,
}

impl OverviewA11yBridge {
    fn ensure_adapter(&mut self) -> Option<&mut adapter::OverviewAdapter> {
        if self.adapter.is_none() && at_bridge_enabled() {
            self.adapter = Some(adapter::OverviewAdapter::new());
        }
        self.adapter.as_mut()
    }

    fn take_requested(&self) -> bool {
        self.adapter
            .as_ref()
            .is_some_and(adapter::OverviewAdapter::requested)
    }

    fn take_actions(&mut self) -> Vec<ActionRequest> {
        self.adapter
            .as_mut()
            .map_or_else(Vec::new, adapter::OverviewAdapter::take_actions)
    }

    fn apply_active(&mut self, snapshot: OverviewA11ySnapshot, viewport: (u32, u32), force: bool) {
        if !force && self.last_snapshot.as_ref() == Some(&snapshot) {
            return;
        }
        let (update, targets) = build_tree_update(&snapshot, &mut self.node_ids, viewport);
        self.targets = targets;
        #[cfg(test)]
        {
            let prev_announcement = self
                .last_snapshot
                .as_ref()
                .map(|prev| prev.announcement.as_str());
            if prev_announcement != Some(snapshot.announcement.as_str()) {
                self.announcement_history
                    .push(snapshot.announcement.clone());
            }
            self.last_tree = Some(update.clone());
            self.update_count += 1;
        }
        self.last_snapshot = Some(snapshot);
        if let Some(adapter) = self.ensure_adapter() {
            adapter.update(update, viewport, true);
        }
    }

    fn apply_inactive(&mut self, force: bool) {
        let had_snapshot = self.last_snapshot.take().is_some();
        if !force && !had_snapshot {
            return;
        }
        if had_snapshot {
            self.node_ids.clear();
            self.targets.clear();
            #[cfg(test)]
            {
                self.last_tree = Some(blank_tree());
                self.update_count += 1;
            }
        }
        if let Some(adapter) = &mut self.adapter {
            adapter.update(blank_tree(), (1, 1), false);
        }
    }

    #[cfg(test)]
    pub(crate) fn last_snapshot(&self) -> Option<&OverviewA11ySnapshot> {
        self.last_snapshot.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn last_tree(&self) -> Option<&rune::rune_a11y::TreeUpdate> {
        self.last_tree.as_ref()
    }

    #[cfg(test)]
    pub(crate) fn announcement_history(&self) -> &[String] {
        &self.announcement_history
    }

    #[cfg(test)]
    pub(crate) const fn update_count(&self) -> usize {
        self.update_count
    }

    #[cfg(test)]
    pub(crate) fn target_for_node(&self, id: NodeId) -> Option<&OverviewA11yTarget> {
        self.targets.get(&id)
    }
}

pub(super) fn resolve_click_target(
    overview_active: bool,
    filtered_items: &[kylver_core::OverviewItemId],
    target: &OverviewA11yTarget,
    can_confirm_item: impl Fn(&kylver_core::OverviewItemId) -> bool,
) -> Option<Vec<Action>> {
    if !overview_active {
        return None;
    }
    match target {
        OverviewA11yTarget::StashToggle => Some(vec![Action::OverviewToggleStashFilter]),
        OverviewA11yTarget::Item(item)
            if filtered_items.contains(item) && can_confirm_item(item) =>
        {
            Some(vec![
                Action::OverviewSelectItem(item.clone()),
                Action::CloseOverview {
                    mode: CloseOverviewMode::Confirm,
                },
            ])
        }
        OverviewA11yTarget::Item(_) => None,
    }
}

impl KylverState {
    fn overview_a11y_viewport(&self) -> (u32, u32) {
        let size = self.core.output(self.core.focused_output()).map_or_else(
            || self.core.output_size(),
            |o| {
                kylver_core::Size::new(
                    o.logical_rect.width.round().max(1.0) as i32,
                    o.logical_rect.height.round().max(1.0) as i32,
                )
            },
        );
        (size.width.max(1) as u32, size.height.max(1) as u32)
    }

    fn can_confirm_overview_item(&self, item: &kylver_core::OverviewItemId) -> bool {
        let kylver_core::OverviewItemId::Window(win_id) = item else {
            return true;
        };
        if !self.core.is_window_stashed(*win_id) {
            return true;
        }
        self.core
            .stash_restore_plan(*win_id)
            .is_some_and(|plan| !plan.destination_missing())
    }

    pub(crate) fn sync_overview_a11y(&mut self) {
        if !self.core.is_overview_active() {
            self.overview_a11y.apply_inactive(false);
            return;
        }
        let force = self.overview_a11y.take_requested();
        let snapshot = build_snapshot(self);
        let viewport = self.overview_a11y_viewport();
        self.overview_a11y.apply_active(snapshot, viewport, force);
    }

    pub(crate) fn poll_overview_a11y(&mut self) {
        let requests = self.overview_a11y.take_actions();
        for request in requests {
            self.dispatch_overview_a11y_action(request);
        }
        if self.overview_a11y.take_requested() {
            if self.core.is_overview_active() {
                let snapshot = build_snapshot(self);
                let viewport = self.overview_a11y_viewport();
                self.overview_a11y.apply_active(snapshot, viewport, true);
            } else {
                self.overview_a11y.apply_inactive(true);
            }
        }
    }

    pub(super) fn dispatch_overview_a11y_action(&mut self, request: ActionRequest) -> bool {
        if request.action != rune::rune_a11y::Action::Click || request.data.is_some() {
            return false;
        }
        let Some(target) = self
            .overview_a11y
            .targets
            .get(&request.target_node)
            .cloned()
        else {
            return false;
        };
        let Some(actions) = resolve_click_target(
            self.core.is_overview_active(),
            &self.core.overview().filtered_items,
            &target,
            |item| self.can_confirm_overview_item(item),
        ) else {
            return false;
        };
        for action in actions {
            self.dispatch(action);
        }
        true
    }
}
