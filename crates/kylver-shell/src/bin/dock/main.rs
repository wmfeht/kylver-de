// SPDX-License-Identifier: MIT

use std::{cell::RefCell, collections::BTreeMap, rc::Rc};

use kylver_protocol::ipc::{
    self, CompositorSnapshot, ControlRequest, ControlResponse, LauncherAction,
};
use kylver_services::{launcher, theme::ThemeService};
use kylver_shell_core::{WaylandEvent, WaylandShellClient, WaylandShellState};
use kylver_shell_ui::dock::{Action, Catalog, DockTheme};

mod panel;
use panel::Panel;

fn main() -> anyhow::Result<()> {
    let (connection, mut events, mut wl) = WaylandShellClient::connect_to_env()?.into_parts();
    let mut host = Host::new();
    loop {
        for event in wl.drain_events() {
            host.event(&mut wl, event)?;
        }
        for panel in host.panels.values_mut() {
            panel.draw()?;
        }
        launcher::reap_exited_children();
        connection.flush()?;
        events.blocking_dispatch(&mut wl)?;
    }
}

struct Host {
    panels: BTreeMap<String, Panel>,
    catalog: Rc<RefCell<Catalog>>,
    theme: ThemeService,
    look: DockTheme,
    snapshot: Box<CompositorSnapshot>,
}

impl Host {
    fn new() -> Self {
        let theme = ThemeService::load_default();
        Self {
            panels: BTreeMap::new(),
            catalog: Rc::new(RefCell::new(Catalog::load())),
            look: DockTheme::from_service(&theme),
            theme,
            snapshot: Box::default(),
        }
    }

    fn event(&mut self, wl: &mut WaylandShellState, event: WaylandEvent) -> anyhow::Result<()> {
        use WaylandEvent::*;
        match event {
            StateSnapshot(snapshot) => {
                self.snapshot = snapshot;
                self.sync(wl)?;
            }
            OutputChanged(_) => self.sync(wl)?,
            ThemeChanged(content) => self.apply_theme(&content),
            GpuReset => {
                for panel in self.panels.values_mut() {
                    panel.runtime.force_full_atlas_resync()
                }
            }
            PanelClosed { panel_id, .. } => self.remove(wl, &panel_id),
            _ => self.panel_event(wl, &event),
        }
        Ok(())
    }

    fn apply_theme(&mut self, content: &str) {
        if let Err(err) = self.theme.apply_compositor_toml(content) {
            eprintln!("kylver-dock: {err}");
            return;
        }
        self.look = DockTheme::from_service(&self.theme);
        for panel in self.panels.values_mut() {
            panel.theme(&self.look)
        }
    }

    fn remove(&mut self, wl: &mut WaylandShellState, key: &str) {
        if let Some(panel) = self.panels.remove(key) {
            wl.unregister_surface(&panel.handle.surface_id());
        }
    }

    fn sync(&mut self, wl: &mut WaylandShellState) -> anyhow::Result<()> {
        let outputs = wl.outputs();
        let mut active = Vec::new();
        for out in self
            .snapshot
            .outputs
            .iter()
            .filter(|o| o.layout_runtime.as_deref() == Some("dock"))
        {
            let Some((&global, _)) = outputs.iter().find(|(_, o)| o.connector_name == out.name)
            else {
                continue;
            };
            let key = format!("dock:{}", out.name);
            if !self.panels.contains_key(&key) {
                let dock = self.look.new_dock(self.catalog.clone());
                self.panels
                    .insert(key.clone(), Panel::new(wl, global, dock)?);
            }
            active.push(key);
        }
        self.panels.retain(|key, panel| {
            if active.contains(key) {
                return true;
            }
            wl.unregister_surface(&panel.handle.surface_id());
            false
        });
        self.refresh();
        Ok(())
    }

    fn refresh(&mut self) {
        for out in &self.snapshot.outputs {
            let Some(panel) = self.panels.get_mut(&format!("dock:{}", out.name)) else {
                continue;
            };
            panel
                .runtime
                .update_state(|d, _| d.sync(&self.snapshot, out));
        }
    }

    fn panel_event(&mut self, wl: &WaylandShellState, event: &WaylandEvent) {
        let Some(key) = panel_key(wl, event) else {
            return;
        };
        let Some(panel) = self.panels.get_mut(key) else {
            return;
        };
        use WaylandEvent::*;
        match event {
            PanelConfigure {
                width,
                height,
                scale_120,
                ..
            } => panel.configure(*width, *height, *scale_120),
            PanelFrameDone {
                slot_idx,
                frame_seq,
                ..
            } => panel.runtime.on_frame_done(*slot_idx, *frame_seq),
            _ => {
                if let Some(action) = panel.event(event) {
                    self.act(wl, key, action);
                }
            }
        }
    }

    fn act(&mut self, wl: &WaylandShellState, key: &str, action: Action) {
        let pins = matches!(action, Action::Pin(..) | Action::Move(..));
        let env = self
            .snapshot
            .xwayland_display
            .as_deref()
            .map(|x| [("DISPLAY", x)]);
        let result = execute(
            wl,
            &mut self.catalog.borrow_mut(),
            action,
            env.as_ref().map_or(&[], |v| v.as_slice()),
        );
        if let Err(err) = result {
            if let Some(panel) = self.panels.get_mut(key) {
                panel.runtime.update_state(|d, _| {
                    d.show_error(err);
                    true
                });
            }
        } else if pins {
            self.refresh()
        }
    }
}

fn panel_key<'a>(wl: &'a WaylandShellState, event: &'a WaylandEvent) -> Option<&'a str> {
    use WaylandEvent::*;
    match event {
        PanelConfigure { panel_id, .. } | PanelFrameDone { panel_id, .. } => Some(panel_id),
        PointerMove { surface_id, .. }
        | PointerButton { surface_id, .. }
        | PointerScroll { surface_id, .. }
        | PointerLeave { surface_id }
        | KeyboardKey { surface_id, .. }
        | KeyboardLeave { surface_id }
        | Touch { surface_id, .. } => wl.panel_id_for_surface(surface_id),
        _ => None,
    }
}

fn execute(
    wl: &WaylandShellState,
    catalog: &mut Catalog,
    action: Action,
    env: &[(&str, &str)],
) -> Result<(), String> {
    match action {
        Action::Launcher => {
            return request(ControlRequest::Launcher {
                action: LauncherAction::Show,
                route: None,
                item_id: None,
            });
        }
        Action::Focus(id) => wl.focus_window(id),
        Action::Minimize(id) => return request(ControlRequest::MinimizeWindow { id: Some(id) }),
        Action::Close(ids) => {
            for id in ids {
                wl.close_window(id)
            }
        }
        Action::Launch(id) => return catalog.launch(&id, env),
        Action::Pin(id, pinned) => return catalog.pin(&id, pinned),
        Action::Move(from, to, after) => return catalog.reorder(&from, &to, after),
        Action::Trash => {
            return launcher::spawn_exec_with_env("xdg-open trash:///", false, None, env)
                .map_err(|e| e.to_string());
        }
    }
    Ok(())
}

fn request(request: ControlRequest) -> Result<(), String> {
    match ipc::send_request(&ipc::default_socket_path(), &request).map_err(|e| e.to_string())? {
        ControlResponse::Ok { .. } => Ok(()),
        ControlResponse::Err { message } => Err(message),
    }
}
