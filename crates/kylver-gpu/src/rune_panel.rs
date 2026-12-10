//! Headless/embedded Rune `wgpu` panel renderer host (`rune::render::Gpu` +
//! `rune::render::Renderer` + `rune::render::Offscreen`) with dirty tracking and pointer routing.

use std::time::Instant;

use rune::{
    Cx, El, Env, Picked, Runtime,
    render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer},
};

/// Hosts a [`rune::Runtime<S>`] and renders it via Rune's `wgpu` [`Renderer`] into an RGBA8
/// offscreen pixel buffer whenever state, viewport, pointer hover/press, or animations are dirty.
pub struct RunePanelRenderer<S: 'static> {
    gpu: Gpu,
    renderer: Renderer,
    target: Offscreen,
    runtime: Runtime<S>,
    width: u32,
    height: u32,
    pixels: Vec<u8>,
    last_hover: Option<Picked>,
    dirty: bool,
    animating: bool,
    last_frame: Instant,
}

impl<S: 'static> RunePanelRenderer<S> {
    /// Initializes a `wgpu` [`Gpu::headless`] context, Rune [`Renderer`], [`Offscreen`] target,
    /// and [`Runtime<S>`] at `(width, height)`.
    #[must_use]
    pub fn new(state: S, view: fn(&S, &mut Cx<S>) -> El, width: u32, height: u32) -> Self {
        let w = width.max(1);
        let h = height.max(1);
        let gpu = Gpu::headless();
        let renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let target = Offscreen::new(&gpu.device, w, h);
        let runtime = Runtime::new(state, view, (w as f32, h as f32), Env::new(true, 1.0));

        Self {
            gpu,
            renderer,
            target,
            runtime,
            width: w,
            height: h,
            pixels: Vec::new(),
            last_hover: None,
            dirty: true,
            animating: true,
            last_frame: Instant::now(),
        }
    }

    /// Current surface width in pixels.
    #[must_use]
    pub const fn width(&self) -> u32 {
        self.width
    }

    /// Current surface height in pixels.
    #[must_use]
    pub const fn height(&self) -> u32 {
        self.height
    }

    /// Resizes the Rune viewport and offscreen `wgpu` target if dimensions changed.
    pub fn resize(&mut self, width: u32, height: u32) {
        let w = width.max(1);
        let h = height.max(1);
        if self.width == w && self.height == h {
            return;
        }
        self.width = w;
        self.height = h;
        self.target = Offscreen::new(&self.gpu.device, w, h);
        self.runtime.set_viewport((w as f32, h as f32), 1.0);
        self.dirty = true;
    }

    /// Mutates the Rune runtime state via `f`. If `f` returns `true`, marks the panel dirty for
    /// re-rendering on the next [`Self::render_if_needed`] call.
    pub fn update_state(&mut self, f: impl FnOnce(&mut S) -> bool) -> bool {
        let changed = self.runtime.update_if(|state, _tx| f(state));
        if changed {
            self.dirty = true;
        }
        changed
    }

    /// Reads and/or consumes state via `f` without forcing a redraw unless `f` mutates via
    /// [`Self::update_state`].
    pub fn inspect_state<R>(&mut self, f: impl FnOnce(&mut S) -> R) -> R {
        let mut out: Option<R> = None;
        let _ = self.runtime.update_if(|state, _tx| {
            out = Some(f(state));
            false
        });
        out.expect("update_if closure always executes")
    }

    /// Returns whether Rune currently holds an active pointer press capture.
    #[must_use]
    pub fn is_pressing(&self) -> bool {
        self.runtime.pressing()
    }

    /// Returns whether the panel currently has an active animation or pending dirty redraw.
    #[must_use]
    pub const fn needs_render(&self) -> bool {
        self.dirty || self.animating
    }

    /// Returns the center `(x, y)` in panel-local coordinates of the mounted element with `key`,
    /// if present in the last laid-out frame.
    #[must_use]
    pub fn element_center(&self, key: &str) -> Option<(f32, f32)> {
        let ([x, y, w, h], _opacity) = self.runtime.presented(key)?;
        Some((x + w * 0.5, y + h * 0.5))
    }

    /// Forwards a panel-local pointer motion event into Rune, marking the panel dirty only when
    /// the hovered element changes or an active pointer press is held.
    pub fn pointer_move(&mut self, x: f32, y: f32) {
        self.runtime.pointer_move(x, y);
        let next_hover = self.runtime.element_at(x, y);
        if next_hover != self.last_hover || self.runtime.pressing() {
            self.last_hover = next_hover;
            self.dirty = true;
        }
    }

    /// Forwards a panel-local primary pointer press into Rune and flushes queued input handlers
    /// immediately so press callbacks take effect on the same event.
    pub fn pointer_down(&mut self, x: f32, y: f32) {
        self.runtime.pointer_down(x, y);
        self.animating |= self.runtime.frame(0.0);
        self.dirty = true;
    }

    /// Forwards a panel-local primary pointer release into Rune and flushes queued click/press
    /// handlers immediately so `on_press` state changes are visible without waiting for a render.
    pub fn pointer_up(&mut self, x: f32, y: f32) {
        self.runtime.pointer_up(x, y);
        self.animating |= self.runtime.frame(0.0);
        self.dirty = true;
    }

    /// Notifies Rune that the pointer left this panel.
    pub fn pointer_leave(&mut self) {
        self.runtime.pointer_leave();
        if self.last_hover.take().is_some() || self.runtime.pressing() {
            self.dirty = true;
        }
    }

    /// Programmatically clicks a keyed Rune element (useful in tests and automation).
    ///
    /// # Errors
    /// Returns an error string if the element key is not found or not clickable.
    pub fn try_click(&mut self, key: &str) -> Result<(), String> {
        self.runtime
            .try_click(key)
            .map_err(|err| format!("{err:?}"))?;
        self.dirty = true;
        Ok(())
    }

    /// Renders a new RGBA8 frame into the offscreen `wgpu` target only when dirty or animating.
    /// Returns `Some(&[u8])` with tightly packed RGBA8 pixels when a fresh frame was rendered, or
    /// `None` when the cached frame is still up to date (zero GPU work while idle).
    pub fn render_if_needed(&mut self) -> Option<&[u8]> {
        if !self.dirty && !self.animating {
            return None;
        }

        let now = Instant::now();
        let dt = now
            .saturating_duration_since(self.last_frame)
            .as_secs_f64()
            .clamp(0.0, 0.05);
        self.last_frame = now;

        self.animating = self.runtime.frame(dt);
        self.renderer.render_runtime_to_offscreen(
            &self.gpu.device,
            &self.gpu.queue,
            &self.target,
            &mut self.runtime,
        );
        self.pixels = self.target.read(&self.gpu.device);
        self.dirty = false;
        Some(&self.pixels)
    }

    /// Returns the most recently rendered RGBA8 pixels (empty before the first render).
    #[must_use]
    pub fn cached_pixels(&self) -> &[u8] {
        &self.pixels
    }
}
