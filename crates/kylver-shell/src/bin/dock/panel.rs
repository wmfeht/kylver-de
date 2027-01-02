// SPDX-License-Identifier: MIT

use std::time::Instant;

use kylver_shell_core::{
    BarEdge, CpuPanelRuntime, KeyboardMode, PanelRole, SurfaceLayer, WaylandEvent,
    WaylandPanelHandle, WaylandShellState,
};
use kylver_shell_ui::dock::{self, Action, Area, Dock, DockTheme, EXCLUSIVE_HEIGHT};

pub struct Panel {
    pub handle: WaylandPanelHandle,
    pub runtime: CpuPanelRuntime<Dock>,
    pub configured: bool,
    bounds: Option<(Area, bool)>,
    last: Instant,
}

impl Panel {
    pub fn new(wl: &mut WaylandShellState, output: u32, state: Dock) -> anyhow::Result<Self> {
        let name = &wl.outputs()[&output].connector_name;
        let key = format!("dock:{name}");
        let handle = wl.create_panel(&key, Some(output), PanelRole::Panel, SurfaceLayer::Top)?;
        let runtime = state.runtime(key)?;
        handle.attach_ring(runtime.ring_fd(), runtime.ring_byte_size());
        Ok(Self {
            handle,
            runtime,
            configured: false,
            bounds: None,
            last: Instant::now(),
        })
    }

    pub fn theme(&mut self, look: &DockTheme) {
        look.apply(&mut self.runtime);
        self.bounds = None;
    }

    pub fn configure(&mut self, width: u32, height: u32, scale: u32) {
        let h = height.min(432);
        let size = (width as f32, h as f32);
        self.runtime.set_viewport(size, scale as f32 / 120.);
        self.runtime.update_state(|dock, _| {
            dock.resize(size);
            true
        });
        self.handle.set_geometry(0, (height - h) as i32, width, h);
        self.handle
            .set_exclusive_zone(Some((BarEdge::Bottom, EXCLUSIVE_HEIGHT)));
        self.configured = true;
        self.bounds = None;
    }

    fn sync_bounds(&mut self) {
        let (area, menu, radius) = self.runtime.inspect_state(Dock::bounds);
        if self.bounds == Some((area, menu)) {
            return;
        }
        let rect = (area.x as i32, area.y as i32, area.w as i32, area.h as i32);
        if menu {
            self.handle.set_input_region(None);
            self.handle
                .set_keyboard_interactivity(KeyboardMode::Exclusive);
        } else {
            self.handle.set_input_region(Some(&[rect]));
            self.handle.set_keyboard_interactivity(KeyboardMode::None);
        }
        let _ = self.handle.set_blur_rect(
            rect.0,
            rect.1,
            area.w as u32,
            area.h as u32,
            radius.round() as u32,
        );
        self.bounds = Some((area, menu));
    }

    pub fn draw(&mut self) -> anyhow::Result<()> {
        if !self.configured || self.runtime.has_frame_in_flight() {
            return Ok(());
        }
        if !self.runtime.needs_frame() {
            return Ok(());
        }
        self.sync_bounds();
        let now = Instant::now();
        let glass = self.runtime.inspect_state(Dock::glass);
        let frame = self
            .runtime
            .step_frame(now.duration_since(self.last).as_secs_f64(), glass)?;
        self.last = now;
        if self.runtime.take_ring_reattach() {
            self.handle
                .attach_ring(self.runtime.ring_fd(), self.runtime.ring_byte_size());
        }
        if let Some(meta) = frame {
            self.handle.commit_frame(&meta);
            self.handle.set_visible(true);
        }
        Ok(())
    }

    pub fn event(&mut self, event: &WaylandEvent) -> Option<Action> {
        let mut action = None;
        self.runtime.update_state(|dock, _| {
            action = dock::input(dock, event);
            true
        });
        action
    }
}
