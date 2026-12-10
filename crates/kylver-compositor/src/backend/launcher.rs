//! Shared Rune Start Menu overlay controller used by both the bare-metal TTY (`drm`) and
//! nested (`winit`) compositor backends.

use kylver_core::Size;
use kylver_gpu::RunePanelRenderer;
use kylver_kit::{
    start_menu::{DesktopApp, START_MENU_HEIGHT, START_MENU_WIDTH, StartMenuState, view},
    top_bar::BAR_HEIGHT,
};
use smithay::{
    backend::{
        allocator::Fourcc, input::ButtonState, renderer::element::memory::MemoryRenderBuffer,
    },
    input::keyboard::{ModifiersState, xkb},
    utils::{Buffer as BufferCoord, Logical, Point, Rectangle, Transform},
};

/// Renderable reference to the open Start Menu panel passed into [`crate::backend::render::build_scene_elements`].
pub struct LauncherRenderRef<'a> {
    /// Top-left logical/physical origin of the centered panel.
    pub origin: (i32, i32),
    /// Uploaded RGBA8 panel buffer.
    pub buffer: &'a MemoryRenderBuffer,
    /// Full output dimensions used to size the backdrop scrim.
    pub output_size: Size,
}

/// Manages the Rune Start Menu panel lifecycle, keyboard capture, pointer routing, and offscreen
/// RGBA8 upload.
pub struct LauncherOverlay {
    open: bool,
    renderer: RunePanelRenderer<StartMenuState>,
    buffer: MemoryRenderBuffer,
    output_size: Size,
    panel_origin: (i32, i32),
    panel_size: (i32, i32),
    hovered: bool,
    scroll_accum: f64,
}

impl LauncherOverlay {
    /// Initializes a closed Start Menu overlay sized to fit `output_size`.
    #[must_use]
    pub fn new(output_size: Size) -> Self {
        let (origin, size) = compute_panel_geometry(output_size);
        let renderer = RunePanelRenderer::new(
            StartMenuState::default(),
            view,
            size.0.max(1) as u32,
            size.1.max(1) as u32,
        );
        let buffer = MemoryRenderBuffer::new(
            Fourcc::Abgr8888,
            (size.0.max(1), size.1.max(1)),
            1,
            Transform::Normal,
            None,
        );
        Self {
            open: false,
            renderer,
            buffer,
            output_size,
            panel_origin: origin,
            panel_size: size,
            hovered: false,
            scroll_accum: 0.0,
        }
    }

    /// Returns whether the Start Menu overlay is currently visible.
    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.open
    }

    /// Returns whether the overlay has pending visual work to render.
    #[must_use]
    pub const fn needs_render(&self) -> bool {
        self.open && self.renderer.needs_render()
    }

    /// Toggles the Start Menu open/closed, refreshing XDG `.desktop` apps whenever opened.
    pub fn toggle(&mut self) {
        if self.open {
            self.close();
        } else {
            self.open();
        }
    }

    /// Opens the Start Menu, scans installed `.desktop` applications, and resets search/selection.
    pub fn open(&mut self) {
        self.open = true;
        self.hovered = false;
        self.scroll_accum = 0.0;
        self.renderer.update_state(|s| {
            s.open_and_refresh();
            true
        });
    }

    /// Closes the Start Menu overlay.
    pub fn close(&mut self) {
        if self.open {
            self.open = false;
            if self.hovered {
                self.renderer.pointer_leave();
                self.hovered = false;
            }
        }
    }

    /// Recomputes panel centering and size when the primary output resizes.
    pub fn resize_output(&mut self, output_size: Size) {
        self.output_size = output_size;
        let (origin, size) = compute_panel_geometry(output_size);
        self.panel_origin = origin;
        if size != self.panel_size {
            self.panel_size = size;
            self.renderer
                .resize(size.0.max(1) as u32, size.1.max(1) as u32);
            self.buffer.render().resize((size.0.max(1), size.1.max(1)));
        }
    }

    /// Processes a key press captured while the Start Menu is open.
    pub fn handle_key_pressed(
        &mut self,
        modifiers: &ModifiersState,
        raw_sym: xkb::Keysym,
        modified_sym: xkb::Keysym,
    ) {
        const XK_ESCAPE: u32 = 0xff1b;
        const XK_RETURN: u32 = 0xff0d;
        const XK_KP_ENTER: u32 = 0xff8d;
        const XK_BACKSPACE: u32 = 0xff08;
        const XK_TAB: u32 = 0xff09;
        const XK_ISO_LEFT_TAB: u32 = 0xfe20;
        const XK_UP: u32 = 0xff52;
        const XK_DOWN: u32 = 0xff54;
        const XK_PAGE_UP: u32 = 0xff55;
        const XK_PAGE_DOWN: u32 = 0xff56;
        const XK_SPACE: u32 = 0x0020;

        let raw = raw_sym.raw();
        let mod_held = modifiers.alt || modifiers.logo;

        // Escape or Mod+Space closes the launcher immediately.
        if raw == XK_ESCAPE || (mod_held && !modifiers.shift && !modifiers.ctrl && raw == XK_SPACE)
        {
            self.close();
            return;
        }

        // Alt+1..9 quick-launch pinned grid tiles.
        if modifiers.alt && !modifiers.ctrl && !modifiers.logo {
            let key_char = raw_sym.key_char();
            if let Some(ch) = key_char
                && ('1'..='9').contains(&ch)
            {
                let slot = (ch as usize) - ('0' as usize);
                self.renderer.update_state(|s| s.activate_pinned_slot(slot));
                return;
            }
        }

        match raw {
            XK_RETURN | XK_KP_ENTER => {
                self.renderer
                    .update_state(StartMenuState::activate_selected);
            }
            XK_BACKSPACE => {
                if modifiers.ctrl {
                    self.renderer.update_state(StartMenuState::clear_query);
                } else {
                    self.renderer.update_state(StartMenuState::backspace);
                }
            }
            XK_UP | XK_ISO_LEFT_TAB => {
                self.renderer.update_state(|s| s.move_selection(-1));
            }
            XK_DOWN => {
                self.renderer.update_state(|s| s.move_selection(1));
            }
            XK_TAB => {
                let delta = if modifiers.shift { -1 } else { 1 };
                self.renderer.update_state(|s| s.move_selection(delta));
            }
            XK_PAGE_UP => {
                self.renderer.update_state(|s| s.move_selection(-5));
            }
            XK_PAGE_DOWN => {
                self.renderer.update_state(|s| s.move_selection(5));
            }
            _ => {
                if modifiers.ctrl && !modifiers.alt && !modifiers.logo {
                    match raw_sym.key_char().map(|c| c.to_ascii_lowercase()) {
                        Some('n' | 'j') => {
                            self.renderer.update_state(|s| s.move_selection(1));
                        }
                        Some('p' | 'k') => {
                            self.renderer.update_state(|s| s.move_selection(-1));
                        }
                        Some('u' | 'w') => {
                            self.renderer.update_state(StartMenuState::clear_query);
                        }
                        _ => {}
                    }
                    return;
                }

                if !modifiers.ctrl
                    && !modifiers.alt
                    && !modifiers.logo
                    && let Some(ch) = modified_sym.key_char()
                {
                    self.renderer.update_state(|s| s.push_char(ch));
                }
            }
        }
    }

    /// Routes pointer motion while the Start Menu is open.
    pub fn handle_pointer_motion(&mut self, pos: Point<f64, Logical>) {
        if let Some((lx, ly)) = self.local_point(pos) {
            self.hovered = true;
            self.renderer.pointer_move(lx, ly);
        } else if self.renderer.is_pressing() {
            let lx = (pos.x - f64::from(self.panel_origin.0)) as f32;
            let ly = (pos.y - f64::from(self.panel_origin.1)) as f32;
            self.renderer.pointer_move(lx, ly);
        } else if self.hovered {
            self.renderer.pointer_leave();
            self.hovered = false;
        }
    }

    /// Routes pointer button clicks while the Start Menu is open; clicking outside dismisses it.
    pub fn handle_pointer_button(
        &mut self,
        pos: Point<f64, Logical>,
        button_code: u32,
        btn_state: ButtonState,
    ) {
        const BTN_LEFT: u32 = 0x110;
        if button_code != BTN_LEFT {
            return;
        }

        if let Some((lx, ly)) = self.local_point(pos) {
            match btn_state {
                ButtonState::Pressed => self.renderer.pointer_down(lx, ly),
                ButtonState::Released => self.renderer.pointer_up(lx, ly),
            }
        } else if self.renderer.is_pressing() {
            let lx = (pos.x - f64::from(self.panel_origin.0)) as f32;
            let ly = (pos.y - f64::from(self.panel_origin.1)) as f32;
            if btn_state == ButtonState::Released {
                self.renderer.pointer_up(lx, ly);
            }
        } else if btn_state == ButtonState::Pressed {
            self.close();
        }
    }

    /// Scrolls the application list window on mouse wheel / touchpad vertical scroll.
    pub fn handle_pointer_axis(&mut self, vertical_delta: f64) {
        if vertical_delta == 0.0 {
            return;
        }
        self.scroll_accum += vertical_delta;
        const STEP: f64 = 12.0;
        let rows = (self.scroll_accum / STEP).trunc() as isize;
        if rows != 0 {
            self.scroll_accum -= (rows as f64) * STEP;
            self.renderer.update_state(|s| s.scroll_by(rows));
        }
    }

    /// Re-renders the Rune Start Menu offscreen texture only when open and dirty/animating.
    pub fn render_if_needed(&mut self) -> bool {
        if !self.open {
            return false;
        }
        let bw = self.renderer.width() as i32;
        let bh = self.renderer.height() as i32;
        if let Some(rgba) = self.renderer.render_if_needed() {
            let mut ctx = self.buffer.render();
            let _ = ctx.draw(
                |dst| -> Result<Vec<Rectangle<i32, BufferCoord>>, std::convert::Infallible> {
                    let len = dst.len().min(rgba.len());
                    dst[..len].copy_from_slice(&rgba[..len]);
                    Ok(vec![Rectangle::from_size((bw, bh).into())])
                },
            );
            return true;
        }
        false
    }

    /// Consumes a pending app launch or dismissal triggered by user interaction, closing the menu
    /// automatically when an app is launched.
    pub fn take_launch(&mut self) -> Option<DesktopApp> {
        if self.renderer.inspect_state(StartMenuState::take_dismiss) {
            self.close();
        }
        let app = self.renderer.inspect_state(StartMenuState::take_launch)?;
        self.close();
        Some(app)
    }

    /// Returns a render reference for [`crate::backend::render::build_scene_elements`] when open.
    #[must_use]
    pub fn render_ref(&self) -> Option<LauncherRenderRef<'_>> {
        if !self.open {
            return None;
        }
        Some(LauncherRenderRef {
            origin: self.panel_origin,
            buffer: &self.buffer,
            output_size: self.output_size,
        })
    }

    fn local_point(&self, pos: Point<f64, Logical>) -> Option<(f32, f32)> {
        let lx = pos.x - f64::from(self.panel_origin.0);
        let ly = pos.y - f64::from(self.panel_origin.1);
        if lx >= 0.0
            && ly >= 0.0
            && lx < f64::from(self.panel_size.0)
            && ly < f64::from(self.panel_size.1)
        {
            Some((lx as f32, ly as f32))
        } else {
            None
        }
    }
}

/// Computes centered `(origin, size)` for the Start Menu below the top status bar.
#[must_use]
pub fn compute_panel_geometry(output_size: Size) -> ((i32, i32), (i32, i32)) {
    let top_inset = BAR_HEIGHT.round() as i32;
    let margin = 24;
    let avail_w = (output_size.width - margin * 2).max(320);
    let avail_h = (output_size.height - top_inset - margin * 2).max(280);
    let w = (START_MENU_WIDTH.round() as i32).min(avail_w);
    let h = (START_MENU_HEIGHT.round() as i32).min(avail_h);
    let x = ((output_size.width - w) / 2).max(0);
    let y = (top_inset + ((output_size.height - top_inset - h) / 2).max(0)).max(top_inset);
    ((x, y), (w, h))
}
