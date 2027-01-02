// SPDX-License-Identifier: MIT

use std::{cell::RefCell, rc::Rc};

use kylver_kit::{KylverLook, register_shell_fonts_on_runtime};
use kylver_protocol::{
    ipc::{CompositorSnapshot, OutputSummary},
    shm_ring::PanelGlassSpec,
};
use kylver_services::theme::ThemeService;
use kylver_shell_core::{CpuPanelRuntime, PanelRuntimeError, WaylandEvent};
use kylver_tokens::{SemanticTokens, WindowStyleState};
use rune::{PointerButton, TouchPhase};

mod catalog;
mod model;
mod state;
#[cfg(test)]
mod tests;
mod view;

pub use catalog::Catalog;
pub use model::Action;
pub use state::{Area, Dock};

pub const EXCLUSIVE_HEIGHT: u32 = (state::HEIGHT + 2. * state::PAD) as u32;

pub struct DockTheme(Rc<KylverLook>);

impl DockTheme {
    #[must_use]
    pub fn from_service(theme: &ThemeService) -> Self {
        Self::from_tokens(&theme.snapshot().tokens)
    }

    fn from_tokens(tokens: &SemanticTokens) -> Self {
        let inherit = tokens.effects.shell_inherit_decorations;
        let at_rest = inherit && tokens.effects.dock_use_at_rest;
        let mut look = KylverLook::from_tokens_with_focus(tokens, !at_rest);
        if inherit {
            let style = if at_rest {
                WindowStyleState::AtRest
            } else {
                WindowStyleState::Focused
            };
            look = look.with_decoration(crate::decoration_bridge::decoration_for_state(
                tokens, style,
            ));
        }
        Self(Rc::new(look))
    }

    #[must_use]
    pub fn new_dock(&self, catalog: Rc<RefCell<Catalog>>) -> Dock {
        Dock::new(catalog, self.0.clone())
    }

    pub fn apply(&self, runtime: &mut CpuPanelRuntime<Dock>) {
        register_shell_fonts_on_runtime(runtime.runtime_mut(), Some(&self.0.families));
        runtime.update_state(|dock, _| {
            dock.look = self.0.clone();
            true
        });
    }
}

impl Dock {
    pub fn runtime(self, key: String) -> Result<CpuPanelRuntime<Self>, PanelRuntimeError> {
        let look = self.look.clone();
        let mut runtime = CpuPanelRuntime::new(key, self, view::view, (1., 1.), 1.)?;
        register_shell_fonts_on_runtime(runtime.runtime_mut(), Some(&look.families));
        Ok(runtime)
    }

    pub fn show_error(&mut self, message: String) {
        self.error = Some(message);
    }

    pub fn sync(&mut self, snapshot: &CompositorSnapshot, out: &OutputSummary) -> bool {
        let items = model::items(snapshot, out, &self.catalog.borrow());
        self.refresh(out.active_workspace, items)
    }

    pub fn resize(&mut self, size: (f32, f32)) {
        self.reset();
        (self.width, self.height) = size;
        self.first = self.layout().range.0;
    }

    pub fn bounds(&mut self) -> (Area, bool, f32) {
        (
            self.layout().shelf,
            self.menu.is_some(),
            self.look.panel_corner_radius(self.look.round(14.)),
        )
    }

    pub fn glass(&mut self) -> PanelGlassSpec {
        crate::panel_glass_spec_from_look(&self.look)
    }
}

pub fn input(dock: &mut Dock, event: &WaylandEvent) -> Option<Action> {
    use WaylandEvent::*;
    match event {
        PointerMove { x, y, .. } => dock.motion(*x, *y),
        PointerLeave { .. } => dock.hover = None,
        PointerButton {
            x,
            y,
            button,
            pressed,
            ..
        } => return dock.button((*x, *y), *button, *pressed),
        PointerScroll { event, .. } => {
            let (x, y) = dock.wheel.accumulate_event(event);
            let steps = x.saturating_add(y).saturating_neg();
            if steps != 0 {
                dock.scroll(steps as isize);
            }
        }
        KeyboardKey {
            event,
            pressed: true,
            ..
        } => return dock.key(&event.key),
        KeyboardLeave { .. } => dock.reset(),
        Touch { x, y, phase, .. } => return touch(dock, (*x, *y), *phase),
        _ => {}
    }
    None
}

fn touch(dock: &mut Dock, point: (f32, f32), phase: TouchPhase) -> Option<Action> {
    match phase {
        TouchPhase::Started => dock.button(point, PointerButton::Primary, true),
        TouchPhase::Ended => dock.button(point, PointerButton::Primary, false),
        TouchPhase::Moved => {
            dock.motion(point.0, point.1);
            None
        }
        TouchPhase::Cancelled => {
            dock.reset();
            None
        }
    }
}
