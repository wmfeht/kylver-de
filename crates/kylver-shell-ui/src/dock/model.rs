// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::{CompositorSnapshot, OutputSummary, WindowSummary};

use super::catalog::Catalog;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Launcher,
    App(String),
    Window(u64),
    Trash,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Launcher,
    Trash,
    Launch(String),
    Focus(u64),
    Minimize(u64),
    Close(Vec<u64>),
    Pin(String, bool),
    Move(String, String, bool),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub label: String,
    pub action: Action,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub target: Target,
    pub label: String,
    pub app: String,
    pub icon: Option<String>,
    pub pinned: bool,
    pub running: bool,
    pub focused: bool,
    pub urgent: bool,
    pub primary: Action,
    pub rows: Vec<Row>,
}

impl Item {
    fn new(target: Target, label: String, primary: Action) -> Self {
        Self {
            target,
            label,
            primary,
            app: String::new(),
            icon: None,
            pinned: false,
            running: false,
            focused: false,
            urgent: false,
            rows: Vec::new(),
        }
    }

    fn push(&mut self, label: impl Into<String>, action: Action) {
        self.rows.push(Row {
            label: label.into(),
            action,
        });
    }

    fn minimized(app: &str, win: &WindowSummary) -> Self {
        let label = window_title(win);
        let mut item = Self::new(
            Target::Window(win.id),
            format!("Restore {label}"),
            Action::Focus(win.id),
        );
        item.app = app.to_owned();
        item.icon.clone_from(&win.icon_name);
        item.push(item.label.clone(), item.primary.clone());
        item.push("Close Window", Action::Close(vec![win.id]));
        item
    }

    pub fn alternate(&self) -> Option<Action> {
        self.rows
            .iter()
            .find_map(|row| matches!(row.action, Action::Launch(_)).then(|| row.action.clone()))
    }
}

fn window_title(win: &WindowSummary) -> &str {
    if win.title.trim().is_empty() {
        &win.app_id
    } else {
        &win.title
    }
}

struct Group<'a> {
    id: String,
    pinned: bool,
    windows: Vec<&'a WindowSummary>,
}

impl Group<'_> {
    fn new(id: String, pinned: bool) -> Self {
        Self {
            id,
            pinned,
            windows: Vec::new(),
        }
    }

    fn primary(&self) -> Action {
        if self.windows.is_empty() {
            return Action::Launch(self.id.clone());
        }
        let start = self
            .windows
            .iter()
            .position(|w| w.focused)
            .map_or(0, |i| i + 1);
        let next = self.windows[start..]
            .iter()
            .chain(&self.windows[..start])
            .find(|w| !w.minimized)
            .unwrap_or_else(|| self.windows.last().expect("running app"));
        Action::Focus(next.id)
    }

    fn item(&self, catalog: &Catalog) -> Item {
        let name = catalog.name(&self.id);
        let mut item = Item::new(
            Target::App(self.id.clone()),
            name.unwrap_or(&self.id).to_owned(),
            self.primary(),
        );
        item.app.clone_from(&self.id);
        item.pinned = self.pinned;
        item.icon = self.windows.iter().find_map(|w| w.icon_name.clone());
        item.running = !self.windows.is_empty();
        item.focused = self.windows.iter().any(|w| w.focused);
        item.urgent = self.windows.iter().any(|w| w.urgent);
        self.add_window_list(&mut item);
        if name.is_some() {
            self.add_launch_actions(&mut item);
        }
        self.add_window_actions(&mut item);
        item
    }

    fn add_window_list(&self, item: &mut Item) {
        for win in &self.windows {
            let prefix = if win.minimized { "Restore " } else { "" };
            item.push(
                format!("{prefix}{}", window_title(win)),
                Action::Focus(win.id),
            );
        }
    }

    fn add_launch_actions(&self, item: &mut Item) {
        item.push(
            if item.running { "New Window" } else { "Open" },
            Action::Launch(self.id.clone()),
        );
        item.push(
            if self.pinned {
                "Remove from Dock"
            } else {
                "Keep in Dock"
            },
            Action::Pin(self.id.clone(), !self.pinned),
        );
    }

    fn add_window_actions(&self, item: &mut Item) {
        let active = self
            .windows
            .iter()
            .find(|w| w.focused)
            .or_else(|| self.windows.iter().find(|w| !w.minimized));
        if let Some(win) = active {
            item.push("Minimize", Action::Minimize(win.id));
        }
        if item.running {
            item.push(
                "Quit",
                Action::Close(self.windows.iter().map(|w| w.id).collect()),
            );
        }
    }
}

pub fn windows<'a>(
    snapshot: &'a CompositorSnapshot,
    output: &'a OutputSummary,
) -> impl Iterator<Item = &'a WindowSummary> {
    snapshot.windows.iter().filter(move |w| {
        !w.stashed && w.output_name == output.name && w.workspace_id == output.active_workspace
    })
}

pub fn items(
    snapshot: &CompositorSnapshot,
    output: &OutputSummary,
    catalog: &Catalog,
) -> Vec<Item> {
    let mut groups: Vec<_> = catalog
        .pins()
        .into_iter()
        .map(|id| Group::new(id, true))
        .collect();
    let mut minimized = Vec::new();
    for window in windows(snapshot, output) {
        let id = catalog
            .match_id(&window.app_id)
            .unwrap_or_else(|| fallback_id(window));
        if window.minimized {
            minimized.push(Item::minimized(&id, window));
        }
        if let Some(group) = groups.iter_mut().find(|g| g.id == id) {
            group.windows.push(window);
        } else {
            groups.push(Group {
                id,
                pinned: false,
                windows: vec![window],
            });
        }
    }
    let mut list = vec![Item::new(
        Target::Launcher,
        "Applications".into(),
        Action::Launcher,
    )];
    list.extend(groups.iter().map(|g| g.item(catalog)));
    list.extend(minimized);
    list.push(Item::new(Target::Trash, "Trash".into(), Action::Trash));
    list
}

fn fallback_id(window: &WindowSummary) -> String {
    if window.app_id.trim().is_empty() {
        format!("Window {}", window.id)
    } else {
        window.app_id.clone()
    }
}
