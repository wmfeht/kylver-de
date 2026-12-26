// SPDX-License-Identifier: MIT

use std::collections::HashMap;

use kylver_core::{
    OverviewItemId, OverviewLaunchFailure, OverviewSelectionNotice, OverviewSelectionNoticeKind,
    StashRestorePlan, StashSuspendState, WindowId,
};
use rune::rune_a11y::{
    Action, Live, Node, NodeId, Rect, Role, Toggled, TreeId, TreeInfo, TreeUpdate, UpdateKind,
};

use crate::state::overview::{
    catalog_name_for_window, resolve_ghost_action_target, resolve_window_action_target,
};
use crate::state::{KylverState, managed_window_metadata, overview_can_confirm_empty_preview};

pub(crate) const SEARCH_FIELD_KEY: &str = "overview-search-field";
pub(crate) const STASH_TOGGLE_KEY: &str = "overview-stash-filter";
pub(crate) const STATUS_KEY: &str = "overview-status";
pub(crate) const LISTBOX_KEY: &str = "overview-results";

const ROOT_NODE_ID: NodeId = NodeId(1);
const SEARCH_FIELD_NODE_ID: NodeId = NodeId(2);
const STASH_TOGGLE_NODE_ID: NodeId = NodeId(3);
const STATUS_NODE_ID: NodeId = NodeId(4);
const LISTBOX_NODE_ID: NodeId = NodeId(5);
const FIRST_ITEM_NODE_ID: u64 = 100;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum OverviewA11yTarget {
    StashToggle,
    Item(OverviewItemId),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OverviewA11yOption {
    pub(crate) item: OverviewItemId,
    pub(crate) author_id: String,
    pub(crate) app_label: String,
    pub(crate) title: String,
    pub(crate) action_label: String,
    pub(crate) location: String,
    pub(crate) suspend_state: Option<StashSuspendState>,
    pub(crate) badge: Option<String>,
    pub(crate) secondary_action_hint: Option<String>,
    pub(crate) position: usize,
    pub(crate) total: usize,
    pub(crate) selected: bool,
    pub(crate) disabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct OverviewA11ySnapshot {
    pub(crate) search_label: String,
    pub(crate) search_placeholder: String,
    pub(crate) search_value: String,
    pub(crate) search_description: String,
    pub(crate) stash_count: usize,
    pub(crate) stash_only: bool,
    pub(crate) options: Vec<OverviewA11yOption>,
    pub(crate) announcement: String,
}

#[derive(Debug)]
pub(super) struct NodeIdMap {
    next: u64,
    by_item: HashMap<OverviewItemId, NodeId>,
}

impl Default for NodeIdMap {
    fn default() -> Self {
        Self {
            next: FIRST_ITEM_NODE_ID,
            by_item: HashMap::new(),
        }
    }
}

impl NodeIdMap {
    pub(super) fn get_or_assign(&mut self, item: &OverviewItemId) -> NodeId {
        if let Some(&id) = self.by_item.get(item) {
            return id;
        }
        let id = NodeId(self.next);
        self.next = self.next.saturating_add(1);
        self.by_item.insert(item.clone(), id);
        id
    }

    pub(super) fn retain_items(&mut self, items: &[OverviewA11yOption]) {
        self.by_item
            .retain(|item, _| items.iter().any(|opt| &opt.item == item));
    }

    pub(super) fn clear(&mut self) {
        self.by_item.clear();
        self.next = FIRST_ITEM_NODE_ID;
    }
}

pub(super) fn blank_tree() -> TreeUpdate {
    TreeUpdate {
        nodes: vec![(ROOT_NODE_ID, Node::new(Role::Window))],
        tree: Some(TreeInfo::new(ROOT_NODE_ID)),
        tree_id: TreeId::ROOT,
        focus: ROOT_NODE_ID,
        kind: UpdateKind::Full,
    }
}

pub(super) fn build_tree_update(
    snapshot: &OverviewA11ySnapshot,
    alloc: &mut NodeIdMap,
    (width, height): (u32, u32),
) -> (TreeUpdate, HashMap<NodeId, OverviewA11yTarget>) {
    alloc.retain_items(&snapshot.options);
    let mut targets = HashMap::with_capacity(snapshot.options.len() + 1);
    targets.insert(STASH_TOGGLE_NODE_ID, OverviewA11yTarget::StashToggle);

    let mut option_nodes = Vec::with_capacity(snapshot.options.len());
    let mut option_ids = Vec::with_capacity(snapshot.options.len());
    let mut active_descendant = None;

    for opt in &snapshot.options {
        let id = alloc.get_or_assign(&opt.item);
        option_ids.push(id);
        targets.insert(id, OverviewA11yTarget::Item(opt.item.clone()));
        if opt.selected {
            active_descendant = Some(id);
        }
        option_nodes.push((id, build_option_node(opt)));
    }

    let root = build_root_node((width, height));
    let search = build_search_node(snapshot, active_descendant);
    let stash = build_stash_toggle_node(snapshot);
    let status = build_status_node(&snapshot.announcement);
    let listbox = build_listbox_node(snapshot.options.len(), option_ids);

    let mut nodes = Vec::with_capacity(option_nodes.len() + 5);
    nodes.push((ROOT_NODE_ID, root));
    nodes.push((SEARCH_FIELD_NODE_ID, search));
    nodes.push((STASH_TOGGLE_NODE_ID, stash));
    nodes.push((STATUS_NODE_ID, status));
    nodes.push((LISTBOX_NODE_ID, listbox));
    nodes.extend(option_nodes);

    let update = TreeUpdate {
        nodes,
        tree: Some(TreeInfo::new(ROOT_NODE_ID)),
        tree_id: TreeId::ROOT,
        focus: SEARCH_FIELD_NODE_ID,
        kind: UpdateKind::Full,
    };
    (update, targets)
}

fn build_root_node((width, height): (u32, u32)) -> Node {
    let mut root = Node::new(Role::Window);
    root.set_label("Overview");
    root.set_bounds(Rect::new(0.0, 0.0, f64::from(width), f64::from(height)));
    root.set_children(vec![
        SEARCH_FIELD_NODE_ID,
        STASH_TOGGLE_NODE_ID,
        STATUS_NODE_ID,
        LISTBOX_NODE_ID,
    ]);
    root
}

fn build_search_node(snapshot: &OverviewA11ySnapshot, active_descendant: Option<NodeId>) -> Node {
    let mut node = Node::new(Role::SearchInput);
    node.set_author_id(SEARCH_FIELD_KEY);
    node.set_label(snapshot.search_label.clone());
    node.set_placeholder(snapshot.search_placeholder.clone());
    node.set_value(snapshot.search_value.clone());
    node.set_description(snapshot.search_description.clone());
    node.set_controls(vec![LISTBOX_NODE_ID]);
    if let Some(active) = active_descendant {
        node.set_active_descendant(active);
    }
    node
}

fn build_stash_toggle_node(snapshot: &OverviewA11ySnapshot) -> Node {
    let mut node = Node::new(Role::Button);
    node.set_author_id(STASH_TOGGLE_KEY);
    node.set_label(format!("Stash · {}", snapshot.stash_count));
    node.set_toggled(if snapshot.stash_only {
        Toggled::True
    } else {
        Toggled::False
    });
    node.add_action(Action::Click);
    node
}

fn build_status_node(announcement: &str) -> Node {
    let mut node = Node::new(Role::Status);
    node.set_author_id(STATUS_KEY);
    node.set_live(Live::Polite);
    node.set_live_atomic();
    node.set_label(announcement.to_owned());
    node
}

fn build_listbox_node(total: usize, children: Vec<NodeId>) -> Node {
    let mut node = Node::new(Role::ListBox);
    node.set_author_id(LISTBOX_KEY);
    node.set_label("Overview results");
    node.set_size_of_set(total);
    node.set_children(children);
    node
}

fn build_option_node(opt: &OverviewA11yOption) -> Node {
    let mut node = Node::new(Role::ListBoxOption);
    node.set_author_id(opt.author_id.clone());
    node.set_label(format_option_label(opt));
    if let Some(hint) = &opt.secondary_action_hint {
        node.set_description(hint.clone());
    }
    node.set_selected(opt.selected);
    node.set_position_in_set(opt.position);
    node.set_size_of_set(opt.total);
    if opt.disabled {
        node.set_disabled();
    } else {
        node.add_action(Action::Click);
    }
    node
}

pub(crate) fn format_option_label(opt: &OverviewA11yOption) -> String {
    let display = format_display_name(&opt.app_label, &opt.title);
    let mut parts = vec![format!("{} {display}", opt.action_label)];
    if let Some(state) = opt.suspend_state {
        parts.push(format!("Stashed ({})", suspend_state_label(state)));
    }
    if !opt.location.is_empty() {
        parts.push(opt.location.clone());
    }
    if let Some(badge) = &opt.badge {
        parts.push(badge.clone());
    }
    parts.join(", ")
}

pub(crate) const fn suspend_state_label(state: StashSuspendState) -> &'static str {
    match state {
        StashSuspendState::ProcessFrozen => "Frozen",
        StashSuspendState::WaylandSuspended => "Suspended",
        StashSuspendState::StashedExempt | StashSuspendState::Active => "Active",
    }
}

fn format_display_name(app_label: &str, title: &str) -> String {
    let app = app_label.trim();
    let title = title.trim();
    if title.is_empty() {
        return if app.is_empty() {
            "Window".to_owned()
        } else {
            app.to_owned()
        };
    }
    if app.is_empty() || app.eq_ignore_ascii_case(title) {
        return title.to_owned();
    }
    format!("{app} — {title}")
}

fn pluralize(count: usize, singular: &str, plural: &str) -> String {
    let noun = if count == 1 { singular } else { plural };
    format!("{count} {noun}")
}

struct SummaryInput<'a> {
    query: &'a str,
    stash_only: bool,
    workspace: u32,
    window_count: usize,
    ghost_count: usize,
    total_count: usize,
    can_confirm_empty: bool,
}

fn format_result_summary(input: &SummaryInput<'_>) -> String {
    let trimmed = input.query.trim();
    if input.window_count == 0 && input.ghost_count == 0 {
        return format_empty_summary(input, trimmed);
    }
    let count_summary = if input.ghost_count > 0 && input.window_count > 0 {
        format!(
            "{} to launch, {}",
            pluralize(input.ghost_count, "app", "apps"),
            pluralize(input.window_count, "window", "windows"),
        )
    } else if input.ghost_count > 0 {
        format!("{} to launch", pluralize(input.ghost_count, "app", "apps"))
    } else {
        format_window_count_summary(input, !trimmed.is_empty())
    };
    if input.can_confirm_empty {
        return format!(
            "Workspace {} empty. Enter switches to Workspace {}. {count_summary}",
            input.workspace, input.workspace
        );
    }
    count_summary
}

fn format_empty_summary(input: &SummaryInput<'_>, trimmed_query: &str) -> String {
    match (input.stash_only, trimmed_query.is_empty()) {
        (true, true) => "No stashed windows".to_owned(),
        (true, false) => format!("No stashed windows matching \"{trimmed_query}\""),
        (false, false) => format!("No windows or apps matching \"{trimmed_query}\""),
        (false, true) if input.can_confirm_empty => {
            format!(
                "Workspace {} empty. Enter switches to Workspace {}",
                input.workspace, input.workspace
            )
        }
        (false, true) => format!("Workspace {} empty", input.workspace),
    }
}

fn format_window_count_summary(input: &SummaryInput<'_>, is_query_filtered: bool) -> String {
    if input.stash_only {
        if is_query_filtered {
            format!(
                "{} of {} stashed windows",
                input.window_count, input.total_count
            )
        } else {
            pluralize(input.window_count, "stashed window", "stashed windows")
        }
    } else if is_query_filtered {
        format!("{} of {} windows", input.window_count, input.total_count)
    } else {
        pluralize(input.window_count, "window", "windows")
    }
}

fn format_notice_message(state: &KylverState, notice: &OverviewSelectionNotice) -> String {
    let app =
        catalog_name_for_window(state, &notice.app_id).unwrap_or_else(|| notice.app_id.clone());
    let target = format_display_name(&app, &notice.title);
    match notice.kind {
        OverviewSelectionNoticeKind::WindowClosed => {
            format!("Window closed: {target}. Selection cleared.")
        }
        OverviewSelectionNoticeKind::SelectionChanged => {
            format!("Selection changed: {target}. Selection cleared.")
        }
    }
}

fn format_launch_failure_message(failure: &OverviewLaunchFailure) -> String {
    format!(
        "Failed to launch {}: {}. Enter retries, Esc dismisses.",
        failure.attempt.app_label, failure.error
    )
}

fn format_announcement(
    state: &KylverState,
    summary: &str,
    notice: Option<&OverviewSelectionNotice>,
    launch_failure: Option<&OverviewLaunchFailure>,
) -> String {
    if let Some(failure) = launch_failure {
        return format_launch_failure_message(failure);
    }
    if let Some(notice) = notice {
        return format!("{} {summary}", format_notice_message(state, notice));
    }
    summary.to_owned()
}

fn format_search_description(
    state: &KylverState,
    input: &SummaryInput<'_>,
    notice: Option<&OverviewSelectionNotice>,
    launch_failure: Option<&OverviewLaunchFailure>,
) -> String {
    if let Some(failure) = launch_failure {
        return format_launch_failure_message(failure);
    }
    if let Some(notice) = notice {
        return format!(
            "{} Press Esc to clear filter.",
            format_notice_message(state, notice)
        );
    }
    if input.can_confirm_empty {
        return format!(
            "Workspace {} is empty. Enter switches to Workspace {}. Up and Down switch workspaces.",
            input.workspace, input.workspace
        );
    }
    if input.window_count == 0 && input.ghost_count == 0 {
        return format_empty_description(input);
    }
    let esc_hint = if input.query.is_empty() {
        if input.stash_only {
            "Esc shows all windows."
        } else {
            "Esc cancels."
        }
    } else {
        "Esc clears filter."
    };
    if input.stash_only {
        format!("Stash filter active. Arrow keys select, Enter restores, {esc_hint}")
    } else {
        format!(
            "Global overview. Arrow keys select, Enter activates, Shift+Enter moves here, {esc_hint}"
        )
    }
}

fn format_empty_description(input: &SummaryInput<'_>) -> String {
    let has_query = !input.query.trim().is_empty();
    match (input.stash_only, has_query) {
        (_, true) => "No results. Press Esc to clear filter.".to_owned(),
        (true, false) => "No stashed windows. Press Esc to show all windows.".to_owned(),
        (false, false) if input.can_confirm_empty => format!(
            "Workspace {} is empty. Enter switches to Workspace {}. Up and Down switch workspaces.",
            input.workspace, input.workspace
        ),
        (false, false) => format!(
            "Workspace {} is empty. Up and Down switch workspaces.",
            input.workspace
        ),
    }
}

struct CollectedOptions {
    options: Vec<OverviewA11yOption>,
    window_count: usize,
    ghost_count: usize,
}

fn collect_options(state: &KylverState, show_outputs: bool) -> CollectedOptions {
    let overview = state.core.overview();
    let total = overview.filtered_items.len();
    let origin_ws = overview.origin_workspace.max(1);
    let origin_dest = format_origin_dest(state, show_outputs);
    let is_filtered = !overview.filter_query.is_empty();
    let mut options = Vec::with_capacity(total);
    let mut window_count = 0usize;
    let mut ghost_count = 0usize;

    for (index, item) in overview.filtered_items.iter().enumerate() {
        let position = index + 1;
        let selected = overview.selected_item.as_ref() == Some(item);
        let opt = match item {
            OverviewItemId::Window(win_id) => {
                window_count += 1;
                build_window_option(
                    state,
                    *win_id,
                    OptionContext {
                        position,
                        total,
                        selected,
                        show_outputs,
                        origin_dest: &origin_dest,
                        is_filtered,
                    },
                )
            }
            OverviewItemId::GhostApp(desktop_id) => {
                ghost_count += 1;
                build_ghost_option(
                    state,
                    GhostOptionInput {
                        desktop_id,
                        position,
                        total,
                        selected,
                        origin_ws,
                    },
                )
            }
        };
        options.push(opt);
    }

    CollectedOptions {
        options,
        window_count,
        ghost_count,
    }
}

pub(super) fn build_snapshot(state: &KylverState) -> OverviewA11ySnapshot {
    let overview = state.core.overview();
    let show_outputs = state.core.independent_output_ids_ordered().len() > 1;
    let collected = collect_options(state, show_outputs);
    let stash_count = state.core.stash_len();
    let summary_input = SummaryInput {
        query: &overview.filter_query,
        stash_only: overview.stash_only,
        workspace: overview.workspace.max(1),
        window_count: collected.window_count,
        ghost_count: collected.ghost_count,
        total_count: if overview.stash_only {
            stash_count
        } else {
            overview.all_items.len()
        },
        can_confirm_empty: overview_can_confirm_empty_preview(overview),
    };
    let summary = format_result_summary(&summary_input);
    let notice = overview.selection_notice.as_ref();
    let launch_failure = overview.launch_failure.as_ref();
    let (search_label, search_placeholder) = if overview.stash_only {
        ("Filter stashed windows", "Filter stashed windows...")
    } else {
        ("Search windows or apps", "Search windows or apps...")
    };

    OverviewA11ySnapshot {
        search_label: search_label.to_owned(),
        search_placeholder: search_placeholder.to_owned(),
        search_value: overview.filter_query.clone(),
        search_description: format_search_description(
            state,
            &summary_input,
            notice,
            launch_failure,
        ),
        stash_count,
        stash_only: overview.stash_only,
        options: collected.options,
        announcement: format_announcement(state, &summary, notice, launch_failure),
    }
}

struct OptionContext<'a> {
    position: usize,
    total: usize,
    selected: bool,
    show_outputs: bool,
    origin_dest: &'a str,
    is_filtered: bool,
}

fn format_origin_dest(state: &KylverState, show_outputs: bool) -> String {
    let overview = state.core.overview();
    let ws = overview.origin_workspace.max(1);
    let out_name = show_outputs
        .then(|| {
            state
                .core
                .output(overview.origin_output)
                .map(|o| o.name.as_str())
        })
        .flatten()
        .map(str::trim)
        .filter(|name| !name.is_empty());
    match out_name {
        Some(name) => format!("Workspace {ws} · {name}"),
        None => format!("Workspace {ws}"),
    }
}

struct GhostOptionInput<'a> {
    desktop_id: &'a str,
    position: usize,
    total: usize,
    selected: bool,
    origin_ws: u32,
}

fn build_ghost_option(state: &KylverState, input: GhostOptionInput<'_>) -> OverviewA11yOption {
    let app_label = resolve_ghost_action_target(state, input.desktop_id);
    let location = format!("Launch on Workspace {}", input.origin_ws);
    let hint = format!(
        "Enter launches {app_label} on Workspace {}.",
        input.origin_ws
    );
    OverviewA11yOption {
        item: OverviewItemId::GhostApp(input.desktop_id.to_owned()),
        author_id: format!("overview-ghost-{}", input.desktop_id),
        app_label,
        title: String::new(),
        action_label: "Launch".to_owned(),
        location,
        suspend_state: None,
        badge: None,
        secondary_action_hint: Some(hint),
        position: input.position,
        total: input.total,
        selected: input.selected,
        disabled: false,
    }
}

fn build_window_option(
    state: &KylverState,
    win_id: WindowId,
    ctx: OptionContext<'_>,
) -> OverviewA11yOption {
    let (app_id, title) = window_metadata(state, win_id);
    let app_label = catalog_name_for_window(state, &app_id)
        .unwrap_or_else(|| resolve_window_app_label(&app_id, state, win_id));
    let badge = state.overview_badge_for_window(win_id);

    if state.core.is_window_stashed(win_id) {
        let plan = state.core.stash_restore_plan(win_id);
        let suspend_state = state
            .core
            .window(win_id)
            .map(|w| w.stash_suspend_state)
            .unwrap_or(StashSuspendState::Active);
        return build_stashed_window_option(
            StashedOptionInput {
                win_id,
                app_label,
                title,
                badge,
                suspend_state,
                plan: plan.as_ref(),
            },
            ctx,
        );
    }

    let (location, hint) = regular_window_location_and_hint(state, win_id, &ctx);
    OverviewA11yOption {
        item: OverviewItemId::Window(win_id),
        author_id: format!("overview-window-{}", win_id.0),
        app_label,
        title,
        action_label: "Switch to".to_owned(),
        location,
        suspend_state: None,
        badge,
        secondary_action_hint: Some(hint),
        position: ctx.position,
        total: ctx.total,
        selected: ctx.selected,
        disabled: false,
    }
}

struct StashedOptionInput<'a> {
    win_id: WindowId,
    app_label: String,
    title: String,
    badge: Option<String>,
    suspend_state: StashSuspendState,
    plan: Option<&'a StashRestorePlan>,
}

fn build_stashed_window_option(
    input: StashedOptionInput<'_>,
    ctx: OptionContext<'_>,
) -> OverviewA11yOption {
    let location = input
        .plan
        .map_or_else(|| "Stash".to_owned(), StashRestorePlan::source_label);
    let (action_label, hint, missing) = match input.plan {
        Some(plan) if !plan.destination_missing() => ("Restore", stash_restore_hint(plan), false),
        plan => (
            "Cannot restore",
            plan.and_then(StashRestorePlan::fallback_note)
                .unwrap_or_else(|| "No active output available.".to_owned()),
            true,
        ),
    };
    OverviewA11yOption {
        item: OverviewItemId::Window(input.win_id),
        author_id: format!("overview-window-{}", input.win_id.0),
        app_label: input.app_label,
        title: input.title,
        action_label: action_label.to_owned(),
        location,
        suspend_state: Some(input.suspend_state),
        badge: input.badge,
        secondary_action_hint: Some(hint),
        position: ctx.position,
        total: ctx.total,
        selected: ctx.selected,
        disabled: missing,
    }
}

fn stash_restore_hint(plan: &StashRestorePlan) -> String {
    let here = plan
        .here_destination_label()
        .unwrap_or_else(|| "current workspace".to_owned());
    let mut parts = vec![format!("Enter restores to {here}.")];
    if !plan.matches_here()
        && let Some(origin) = plan.origin_label()
    {
        parts.push(format!("Mod+Enter restores to {origin}."));
    }
    if let Some(note) = plan.fallback_note() {
        parts.push(note);
    }
    parts.join(" ")
}

fn regular_window_location_and_hint(
    state: &KylverState,
    win_id: WindowId,
    ctx: &OptionContext<'_>,
) -> (String, String) {
    let Some(win) = state.core.window(win_id) else {
        return (String::new(), "Enter switches to window.".to_owned());
    };
    let ws = win.workspace.max(1);
    let out_name = ctx
        .show_outputs
        .then(|| state.core.output(win.output).map(|o| o.name.as_str()))
        .flatten()
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let location = match out_name {
        Some(name) => format!("Workspace {ws} · {name}"),
        None => format!("Workspace {ws}"),
    };
    let overview = state.core.overview();
    let on_origin = win.output == overview.origin_output && ws == overview.origin_workspace.max(1);
    let mut hint_parts = if on_origin {
        vec!["Enter switches to window.".to_owned()]
    } else {
        vec![
            format!("Enter switches to {location}."),
            format!("Shift+Enter moves to {}.", ctx.origin_dest),
        ]
    };
    if !ctx.is_filtered {
        hint_parts.push("Delete closes.".to_owned());
    }
    (location, hint_parts.join(" "))
}

fn window_metadata(state: &KylverState, win_id: WindowId) -> (String, String) {
    state.windows.get(&win_id).map_or_else(
        || {
            state.core.window(win_id).map_or_else(
                || (String::new(), String::new()),
                |w| (w.app_id.clone(), w.title.clone()),
            )
        },
        managed_window_metadata,
    )
}

fn resolve_window_app_label(app_id: &str, state: &KylverState, win_id: WindowId) -> String {
    let leaf = app_id.rsplit(['.', '/']).next().unwrap_or(app_id).trim();
    if !leaf.is_empty() {
        return leaf.to_owned();
    }
    resolve_window_action_target(state, win_id)
}
