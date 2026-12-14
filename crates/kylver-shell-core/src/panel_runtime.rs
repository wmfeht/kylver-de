//! GPU-free CPU-only [`rune::Runtime`] panel host streaming 128-byte [`rune::render::Instance`]
//! slices and incremental `R8` glyph atlas rows into double-buffered Linux `memfd` rings.
//!
//! Every [`CpuPanelRuntime`] enforces [`FontSmoothing::Off`] so glyph rasterization stays 100%
//! CPU-side and `kylver-shell` never initializes Vulkan or `wgpu`.

use std::os::fd::{BorrowedFd, OwnedFd};

use kylver_protocol::shm_ring::{
    DEFAULT_MAX_INSTANCES, FrameCommitMeta, INSTANCE_BYTE_SIZE, ImagePageUpdate,
    MAX_IMAGE_REGION_BYTES, PanelGlassSpec, RING_SLOTS, RingLayout, ShmRingError, ShmRingWriter,
    encoded_image_delta_size,
};
use kylver_services::ServiceSlice;
use rune::image::pixels::ImagePage;
use rune::render::Instance;
use rune::text::ATLAS_SIZE;
use rune::{
    Cx, El, Env, FontSmoothing, Ime, KeyEvent, KeyModifierState, Mods, Pick, Picked, PointerButton,
    Runtime, TouchPhase, Tx,
};
use thiserror::Error;

use crate::surface::{
    ComponentHost, PanelDriver, PanelImeState, ShellComponent, ShellDispatcher, SurfaceContext,
    SurfaceSpec,
};

const _: () = assert!(std::mem::size_of::<Instance>() == INSTANCE_BYTE_SIZE);

/// Errors emitted by [`CpuPanelRuntime`] when allocating or writing `memfd` ring buffers.
#[derive(Debug, Error)]
pub enum PanelRuntimeError {
    /// Underlying `memfd` ring creation, bounds validation, or I/O error.
    #[error("panel shm ring error: {0}")]
    ShmRing(#[from] ShmRingError),
    /// Instance or atlas count overflowed protocol 32-bit bounds.
    #[error("panel ring capacity overflow: {reason}")]
    CapacityOverflow {
        /// Human-readable description of the overflow.
        reason: &'static str,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SentImagePageState {
    active: bool,
    width: u32,
    height: u32,
}

/// Minimum per-slot RGBA8 image region size allocated once a panel emits `KIND_IMAGE` pages (`1 MiB`).
const INITIAL_IMAGE_REGION_BYTES: usize = 1024 * 1024;

/// CPU-only Rune runtime paired with a double-buffered [`ShmRingWriter`] and incremental `R8`
/// glyph atlas and RGBA8 image atlas dirty-row tracking.
pub struct CpuPanelRuntime<S: 'static> {
    panel_id: String,
    runtime: Runtime<S>,
    ring: ShmRingWriter,
    ring_needs_reattach: bool,
    next_slot: usize,
    frame_seq: u32,
    in_flight_seq: Option<u32>,
    last_hover: Option<Picked>,
    dirty: bool,
    wants_next_frame: bool,
    max_seen_row: u32,
    last_atlas_height: u32,
    last_atlas_resets: u64,
    force_full_atlas_resync: bool,
    last_image_pages: Vec<SentImagePageState>,
    force_full_image_resync: bool,
    logical_size: (f32, f32),
    scale: f32,
}

impl<S: 'static> CpuPanelRuntime<S> {
    /// Creates a new CPU-only [`CpuPanelRuntime`] with [`FontSmoothing::Off`] and a default
    /// `memfd` ring sized for Rune's `2048 × 2048` `R8` glyph atlas.
    ///
    /// # Errors
    /// Returns [`PanelRuntimeError`] if creating the `memfd` ring fails.
    pub fn new(
        panel_id: impl Into<String>,
        state: S,
        view: fn(&S, &mut Cx<S>) -> El,
        logical_size: (f32, f32),
        scale: f32,
    ) -> Result<Self, PanelRuntimeError> {
        let layout = RingLayout::new(DEFAULT_MAX_INSTANCES, ATLAS_SIZE, ATLAS_SIZE)?;
        Self::with_ring_layout(panel_id, state, view, logical_size, scale, layout)
    }

    /// Creates a new CPU-only [`CpuPanelRuntime`] with an explicit initial [`RingLayout`].
    ///
    /// If future frames exceed `layout.max_instances()` or `layout.atlas_max_height()`, the ring
    /// automatically grows and signals [`Self::take_ring_reattach`].
    ///
    /// # Errors
    /// Returns [`PanelRuntimeError`] if `layout.atlas_width() != rune::text::ATLAS_SIZE` or if
    /// creating the `memfd` ring fails.
    pub fn with_ring_layout(
        panel_id: impl Into<String>,
        state: S,
        view: fn(&S, &mut Cx<S>) -> El,
        logical_size: (f32, f32),
        scale: f32,
        layout: RingLayout,
    ) -> Result<Self, PanelRuntimeError> {
        if layout.atlas_width() != ATLAS_SIZE {
            return Err(PanelRuntimeError::ShmRing(
                ShmRingError::AtlasWidthMismatch {
                    expected: ATLAS_SIZE,
                    actual: layout.atlas_width(),
                },
            ));
        }

        let panel_id = panel_id.into();
        let safe_w = if logical_size.0.is_finite() && logical_size.0 >= 1.0 {
            logical_size.0
        } else {
            1.0
        };
        let safe_h = if logical_size.1.is_finite() && logical_size.1 >= 1.0 {
            logical_size.1
        } else {
            1.0
        };
        let safe_scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };

        let mut runtime = Runtime::new(state, view, (safe_w, safe_h), Env::new(true, safe_scale));
        // Keep glyph rasterization 100% CPU-side (`rt.text.atlas.data`), zero GPU init.
        runtime.set_font_smoothing(FontSmoothing::Off);
        runtime.set_transparent(true);

        let memfd_name = sanitize_memfd_name(&panel_id);
        let ring = ShmRingWriter::create(&memfd_name, layout)?;
        let last_atlas_resets = runtime.text.atlas.resets();

        Ok(Self {
            panel_id,
            runtime,
            ring,
            ring_needs_reattach: true,
            next_slot: 0,
            frame_seq: 0,
            in_flight_seq: None,
            last_hover: None,
            dirty: true,
            wants_next_frame: false,
            max_seen_row: 0,
            last_atlas_height: 0,
            last_atlas_resets,
            force_full_atlas_resync: false,
            last_image_pages: Vec::new(),
            force_full_image_resync: false,
            logical_size: (safe_w, safe_h),
            scale: safe_scale,
        })
    }

    /// Returns the stable panel identifier.
    #[must_use]
    pub fn panel_id(&self) -> &str {
        &self.panel_id
    }

    /// Returns a shared reference to the underlying CPU-only [`rune::Runtime<S>`].
    #[must_use]
    pub const fn runtime(&self) -> &Runtime<S> {
        &self.runtime
    }

    /// Returns a mutable reference to the underlying CPU-only [`rune::Runtime<S>`].
    #[must_use]
    pub const fn runtime_mut(&mut self) -> &mut Runtime<S> {
        &mut self.runtime
    }

    /// Returns the active [`FontSmoothing`] mode (always [`FontSmoothing::Off`]).
    #[must_use]
    pub fn font_smoothing(&self) -> FontSmoothing {
        self.runtime.font_smoothing()
    }

    /// Returns the most recently built 128-byte Rune draw instances.
    #[must_use]
    pub fn instances(&self) -> &[Instance] {
        &self.runtime.instances
    }

    /// Returns the current backing [`RingLayout`].
    #[must_use]
    pub const fn ring_layout(&self) -> &RingLayout {
        self.ring.layout()
    }

    /// Returns a borrowed `memfd` file descriptor for `kylver_shell_panel_v1.attach_ring`.
    #[must_use]
    pub fn ring_fd(&self) -> BorrowedFd<'_> {
        self.ring.as_fd()
    }

    /// Duplicates the backing `memfd` descriptor into an owned handle (useful for tests).
    ///
    /// # Errors
    /// Returns [`PanelRuntimeError::ShmRing`] if duplicating the descriptor fails.
    pub fn try_clone_ring_fd(&self) -> Result<OwnedFd, PanelRuntimeError> {
        Ok(self.ring.try_clone_fd()?)
    }

    /// Returns the total byte length of the active `memfd` ring.
    #[must_use]
    pub fn ring_byte_size(&self) -> u32 {
        self.ring.byte_size_u32()
    }

    /// Returns `true` and clears the reattach flag when the `memfd` ring was created or grown and
    /// needs `kylver_shell_panel_v1.attach_ring`.
    pub fn take_ring_reattach(&mut self) -> bool {
        std::mem::replace(&mut self.ring_needs_reattach, false)
    }

    /// Returns the last committed monotonic frame sequence number (`0` before the first commit).
    #[must_use]
    pub const fn frame_seq(&self) -> u32 {
        self.frame_seq
    }

    /// Returns the highest page-0 `R8` glyph atlas row observed so far.
    #[must_use]
    pub const fn max_seen_atlas_row(&self) -> u32 {
        self.max_seen_row
    }

    /// Marks the panel dirty so the next [`Self::step_frame`] builds and commits a frame.
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Forces a full `0..max_seen_row` `R8` glyph atlas and RGBA8 image atlas upload on the next
    /// committed frame (called after compositor `gpu_reset` or ring re-attachment).
    pub fn force_full_atlas_resync(&mut self) {
        self.force_full_atlas_resync = true;
        self.force_full_image_resync = true;
        self.dirty = true;
    }

    /// Updates logical viewport size and scale, marking the panel dirty when changed.
    pub fn set_viewport(&mut self, logical_size: (f32, f32), scale: f32) {
        let safe_w = if logical_size.0.is_finite() && logical_size.0 >= 1.0 {
            logical_size.0
        } else {
            self.logical_size.0
        };
        let safe_h = if logical_size.1.is_finite() && logical_size.1 >= 1.0 {
            logical_size.1
        } else {
            self.logical_size.1
        };
        let safe_scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            self.scale
        };

        if (self.logical_size.0 - safe_w).abs() < 0.01
            && (self.logical_size.1 - safe_h).abs() < 0.01
            && (self.scale - safe_scale).abs() < 0.001
        {
            return;
        }
        self.logical_size = (safe_w, safe_h);
        self.scale = safe_scale;
        self.runtime.set_viewport((safe_w, safe_h), safe_scale);
        self.dirty = true;
    }

    /// Mutates Rune state `S` via `f`, marking the panel dirty when `f` returns `true`.
    pub fn update_state(&mut self, f: impl FnOnce(&mut S, &mut Tx) -> bool) -> bool {
        let changed = self.runtime.update_if(f);
        if changed {
            self.dirty = true;
        }
        changed
    }

    /// Inspects or drains side effects from state `S` without forcing a redraw.
    pub fn inspect_state<R>(&mut self, f: impl FnOnce(&mut S) -> R) -> R {
        let mut out = None;
        let _ = self.runtime.update_if(|state, _tx| {
            out = Some(f(state));
            false
        });
        out.expect("update_if closure always runs")
    }

    /// Forwards a panel-local pointer motion event into Rune.
    pub fn pointer_move(&mut self, x: f32, y: f32) {
        self.runtime.pointer_move(x, y);
        // Query live interactive hit targets first so `.inert()` decorative overlays (such as
        // `startmenu-panel-border`) never shadow hover transitions between buttons underneath.
        let next_hover = self
            .runtime
            .element_at_with(x, y, Pick::new().interactive(true))
            .or_else(|| self.runtime.element_at(x, y));
        if next_hover != self.last_hover
            || self.runtime.pressing()
            || self.runtime.has_pending_input()
        {
            self.last_hover = next_hover;
            self.dirty = true;
        }
    }

    /// Forwards a panel-local pointer button press or release into Rune.
    pub fn pointer_button(&mut self, x: f32, y: f32, button: PointerButton, pressed: bool) {
        match (button, pressed) {
            (PointerButton::Primary, true) => self.runtime.pointer_down(x, y),
            (PointerButton::Primary, false) => self.runtime.pointer_up(x, y),
            (PointerButton::Secondary, true) => self.runtime.secondary_down(x, y),
            (PointerButton::Secondary, false) => self.runtime.secondary_up(x, y),
            (other, true) => self.runtime.button_down(x, y, other),
            (other, false) => self.runtime.button_up(x, y, other),
        }
        self.dirty = true;
    }

    /// Forwards a panel-local scroll delta `(dx, dy)` into Rune.
    pub fn pointer_scroll(&mut self, x: f32, y: f32, dx: f32, dy: f32) {
        if dx == 0.0 && dy == 0.0 {
            return;
        }
        self.runtime.wheel_xy(x, y, dx, dy);
        self.dirty = true;
    }

    /// Notifies Rune that the pointer left this panel surface.
    pub fn pointer_leave(&mut self) {
        self.runtime.pointer_leave();
        if self.last_hover.take().is_some()
            || self.runtime.pressing()
            || self.runtime.has_pending_input()
        {
            self.dirty = true;
        }
    }

    /// Notifies Rune of Wayland keyboard focus entry or loss.
    pub fn set_keyboard_focus(&mut self, focused: bool) {
        self.runtime.window_focus(focused);
        self.dirty = true;
    }

    /// Forwards a translated keyboard press, repeat, or release event into Rune.
    pub fn key_event(&mut self, event: KeyEvent, pressed: bool, repeat: bool) -> bool {
        let handled = if pressed {
            if repeat {
                self.runtime.repeat_key(event);
            } else {
                self.runtime.key(event);
            }
            true
        } else {
            self.runtime.key_up(event)
        };
        self.dirty = true;
        handled
    }

    /// Updates Rune's held keyboard modifiers and extended lock state.
    pub fn set_modifiers(&mut self, mods: Mods, mod_state: KeyModifierState) {
        self.runtime
            .physical_input(rune::PhysicalInput::Modifiers(mods));
        self.runtime.set_key_modifier_state(mod_state);
    }

    /// Notifies Rune that Wayland `zwp_text_input_v3` IME focus entered (`true`) or left (`false`).
    ///
    /// Leaving IME focus cleanly commits/closes any active composition via
    /// [`rune::Runtime::finish_composition`] before notifying [`Ime::Disabled`].
    pub fn ime_focus(&mut self, entered: bool) {
        if entered {
            self.runtime.ime(Ime::Enabled);
        } else {
            self.runtime.finish_composition();
            self.runtime.ime(Ime::Disabled);
        }
        self.dirty = true;
    }

    /// Forwards a committed `zwp_text_input_v3` preedit string and byte cursor range into Rune.
    ///
    /// Negative `cursor_begin` or `cursor_end` hides the preedit cursor (`None`); non-negative
    /// offsets are clamped onto valid UTF-8 character boundaries before calling [`Runtime::ime`].
    pub fn ime_preedit(&mut self, text: Option<String>, cursor_begin: i32, cursor_end: i32) {
        let preedit = text.unwrap_or_default();
        let cursor = if cursor_begin < 0 || cursor_end < 0 {
            None
        } else {
            let a = clamp_utf8_boundary(&preedit, cursor_begin as usize);
            let b = clamp_utf8_boundary(&preedit, cursor_end as usize);
            Some((a.min(b), a.max(b)))
        };
        self.runtime.ime(Ime::Preedit(preedit, cursor, Vec::new()));
        self.dirty = true;
    }

    /// Forwards committed `zwp_text_input_v3` text into Rune's focused text input.
    pub fn ime_commit(&mut self, text: String) {
        self.runtime.ime(Ime::Commit(text));
        self.dirty = true;
    }

    /// Handles a `zwp_text_input_v3` `delete_surrounding_text` request.
    ///
    /// Because `kylver-shell` and `kylver-settings` do not advertise `set_surrounding_text`,
    /// byte-based surrounding-text deletion is unsupported; this method safely clears any active
    /// preedit per `text-input-unstable-v3` `done` step 1 when an editable non-secure input holds
    /// focus, and is a strict no-op when `before_length == 0 && after_length == 0`, when a secure
    /// password field holds focus, or when no editable text input is focused.
    pub fn ime_delete_surrounding(&mut self, before_length: u32, after_length: u32) {
        if (before_length == 0 && after_length == 0)
            || self.runtime.has_secure_focus()
            || self.runtime.ime_area.is_none()
        {
            return;
        }
        tracing::debug!(
            panel_id = %self.panel_id,
            before_length,
            after_length,
            "ignoring delete_surrounding_text because set_surrounding_text is not advertised"
        );
        self.runtime
            .ime(Ime::Preedit(String::new(), None, Vec::new()));
        self.dirty = true;
    }

    /// Computes this panel's active [`PanelImeState`] from Rune's live focus, secure-input flag,
    /// and painted caret rectangle (`runtime.ime_area`).
    #[must_use]
    pub fn ime_state(&self) -> PanelImeState {
        let secure = self.runtime.has_secure_focus();
        let cursor_rect = self.runtime.ime_area.map(ime_area_to_i32_rect);
        let enabled = cursor_rect.is_some() || secure;
        PanelImeState {
            enabled,
            secure,
            cursor_rect,
        }
    }

    /// Forwards a panel-local `wl_touch` event into Rune (`time_ms` converted to seconds).
    pub fn touch(&mut self, id: i32, phase: TouchPhase, x: f32, y: f32, time_ms: u32) {
        let touch_id = u64::from(id.cast_unsigned());
        let time_secs = f64::from(time_ms) / 1000.0;
        self.runtime.touch(touch_id, phase, x, y, time_secs);
        self.dirty = true;
    }

    /// Acknowledges compositor completion of `(slot_idx, frame_seq)`.
    pub fn on_frame_done(&mut self, _slot_idx: u32, frame_seq: u32) {
        if self.in_flight_seq == Some(frame_seq) {
            self.in_flight_seq = None;
        }
    }

    /// Returns `true` if a committed frame is awaiting `frame_done` from the compositor.
    #[must_use]
    pub const fn has_frame_in_flight(&self) -> bool {
        self.in_flight_seq.is_some()
    }

    /// Returns `true` when this runtime has pending work requiring a [`Self::step_frame`] call.
    #[must_use]
    pub fn needs_frame(&self) -> bool {
        self.dirty
            || self.wants_next_frame
            || self.force_full_atlas_resync
            || self.force_full_image_resync
            || self.runtime.has_pending_input()
    }

    /// Steps Rune by `dt` seconds only when dirty, animating, or resyncing, writes raw 128-byte
    /// instances and dirty `R8` atlas rows into the alternating `memfd` ring slot, and returns
    /// `Ok(Some(meta))` for `kylver_shell_panel_v1.commit_frame` (or `Ok(None)` when idle).
    ///
    /// # Errors
    /// Returns [`PanelRuntimeError`] if growing or writing the `memfd` ring fails.
    pub fn step_frame(
        &mut self,
        dt: f64,
        glass: PanelGlassSpec,
    ) -> Result<Option<FrameCommitMeta>, PanelRuntimeError> {
        if !self.needs_frame() {
            return Ok(None);
        }

        let safe_dt = if dt.is_finite() && dt >= 0.0 {
            dt.min(0.1)
        } else {
            0.0
        };
        let animating = self.runtime.frame(safe_dt);

        let instance_count = self.runtime.instances.len();
        let atlas_data_len = self.runtime.text.atlas.data.len();
        let atlas_height = u32::try_from(atlas_data_len / ATLAS_SIZE as usize).map_err(|_| {
            PanelRuntimeError::CapacityOverflow {
                reason: "glyph atlas height overflowed u32",
            }
        })?;

        let has_image_activity = !self.runtime.images.pages.is_empty()
            || !self.last_image_pages.is_empty()
            || self.ring.layout().image_region_bytes() > 0;
        let (delta_image_bytes, full_image_bytes) = if has_image_activity {
            let delta_updates = collect_image_updates(
                &self.runtime.images.pages,
                &self.last_image_pages,
                self.force_full_image_resync,
            )?;
            let delta_bytes = encoded_image_delta_size(&delta_updates)?;
            let full_bytes = if self.force_full_image_resync {
                delta_bytes
            } else {
                let full_updates = collect_image_updates(
                    &self.runtime.images.pages,
                    &self.last_image_pages,
                    true,
                )?;
                encoded_image_delta_size(&full_updates)?
            };
            (delta_bytes, full_bytes)
        } else {
            (0, 0)
        };

        self.ensure_ring_capacity(
            instance_count,
            atlas_height,
            delta_image_bytes,
            full_image_bytes,
        )?;

        let current_resets = self.runtime.text.atlas.resets();
        if current_resets != self.last_atlas_resets {
            self.last_atlas_resets = current_resets;
            self.max_seen_row = 0;
            self.force_full_atlas_resync = true;
        }

        let raw_dirty = self.runtime.text.atlas.dirty.take();
        if let Some((_, y1)) = raw_dirty {
            self.max_seen_row = self.max_seen_row.max(y1).min(atlas_height);
        }
        if atlas_height > self.last_atlas_height && self.last_atlas_height > 0 {
            // Resend all previously populated rows when Rune's page-0 atlas grows.
            self.force_full_atlas_resync = true;
        }
        self.last_atlas_height = atlas_height;

        let (atlas_dirty_y_start, atlas_dirty_y_end) = if self.force_full_atlas_resync {
            self.force_full_atlas_resync = false;
            if atlas_height > 0 && self.max_seen_row > 0 {
                (0, self.max_seen_row.min(atlas_height))
            } else {
                (0, 0)
            }
        } else if let Some((y0, y1)) = raw_dirty {
            let start = y0.min(atlas_height);
            let end = y1.min(atlas_height);
            if end > start { (start, end) } else { (0, 0) }
        } else {
            (0, 0)
        };

        let slot = self.next_slot;
        self.next_slot = (self.next_slot + 1) % RING_SLOTS;
        self.frame_seq = self.frame_seq.wrapping_add(1).max(1);

        let instance_bytes: &[u8] = bytemuck::cast_slice(&self.runtime.instances);
        let written_instances = self.ring.write_slot_instances(slot, instance_bytes)?;

        if atlas_dirty_y_end > atlas_dirty_y_start {
            let start_byte = (atlas_dirty_y_start as usize) * (ATLAS_SIZE as usize);
            let end_byte = (atlas_dirty_y_end as usize) * (ATLAS_SIZE as usize);
            let dirty_slice = &self.runtime.text.atlas.data[start_byte..end_byte];
            self.ring.write_slot_atlas_rows(
                slot,
                atlas_dirty_y_start,
                atlas_dirty_y_end,
                dirty_slice,
            )?;
        }

        if self.ring.layout().image_region_bytes() > 0 {
            let full_resync = self.force_full_image_resync;
            let page_count = u32::try_from(self.runtime.images.pages.len()).map_err(|_| {
                PanelRuntimeError::CapacityOverflow {
                    reason: "image atlas page count overflowed u32",
                }
            })?;
            let updates = collect_image_updates(
                &self.runtime.images.pages,
                &self.last_image_pages,
                full_resync,
            )?;
            let _written_img =
                self.ring
                    .write_slot_image_delta(slot, full_resync, page_count, &updates)?;
            for page in &mut self.runtime.images.pages {
                page.dirty = None;
            }
            self.last_image_pages = self
                .runtime
                .images
                .pages
                .iter()
                .map(|p| SentImagePageState {
                    active: p.is_active(),
                    width: if p.is_active() { p.width } else { 0 },
                    height: if p.is_active() { p.height } else { 0 },
                })
                .collect();
            self.force_full_image_resync = false;
        }

        self.dirty = false;
        self.wants_next_frame = animating;
        self.in_flight_seq = Some(self.frame_seq);

        Ok(Some(FrameCommitMeta {
            slot_idx: slot as u32,
            frame_seq: self.frame_seq,
            instance_count: written_instances,
            atlas_dirty_y_start,
            atlas_dirty_y_end,
            atlas_width: ATLAS_SIZE,
            atlas_height,
            glass,
            wants_next_frame: animating,
        }))
    }

    fn ensure_ring_capacity(
        &mut self,
        needed_instances: usize,
        needed_atlas_height: u32,
        needed_delta_image_bytes: usize,
        needed_full_image_bytes: usize,
    ) -> Result<(), PanelRuntimeError> {
        let cur = *self.ring.layout();
        let needs_instances_growth = needed_instances > cur.max_instances() as usize;
        let needs_atlas_growth = needed_atlas_height > cur.atlas_max_height();
        let needs_image_growth = needed_delta_image_bytes > cur.image_region_bytes();
        if !needs_instances_growth && !needs_atlas_growth && !needs_image_growth {
            return Ok(());
        }

        let next_instances_usize = if needs_instances_growth {
            needed_instances
                .checked_next_power_of_two()
                .ok_or(PanelRuntimeError::CapacityOverflow {
                    reason: "instance capacity overflowed usize",
                })?
                .max(cur.max_instances() as usize)
        } else {
            cur.max_instances() as usize
        };
        let next_instances = u32::try_from(next_instances_usize).map_err(|_| {
            PanelRuntimeError::CapacityOverflow {
                reason: "instance capacity overflowed u32",
            }
        })?;

        let next_atlas_height = if needs_atlas_growth {
            needed_atlas_height
                .checked_next_power_of_two()
                .unwrap_or(ATLAS_SIZE)
                .min(ATLAS_SIZE)
                .max(cur.atlas_max_height())
        } else {
            cur.atlas_max_height()
        };

        let required_image_bytes = needed_full_image_bytes.max(needed_delta_image_bytes);
        if required_image_bytes > MAX_IMAGE_REGION_BYTES as usize {
            return Err(PanelRuntimeError::CapacityOverflow {
                reason: "image atlas delta exceeded MAX_IMAGE_REGION_BYTES",
            });
        }
        let next_image_region_bytes = if required_image_bytes == 0 && cur.image_region_bytes() == 0
        {
            0_u32
        } else {
            let grown = required_image_bytes
                .max(cur.image_region_bytes())
                .max(INITIAL_IMAGE_REGION_BYTES)
                .checked_next_power_of_two()
                .unwrap_or(MAX_IMAGE_REGION_BYTES as usize)
                .min(MAX_IMAGE_REGION_BYTES as usize);
            u32::try_from(grown).map_err(|_| PanelRuntimeError::CapacityOverflow {
                reason: "image region bytes overflowed u32",
            })?
        };

        let next_layout = RingLayout::with_image_region(
            next_instances,
            ATLAS_SIZE,
            next_atlas_height,
            next_image_region_bytes,
        )?;
        let memfd_name = sanitize_memfd_name(&self.panel_id);
        self.ring = ShmRingWriter::create(&memfd_name, next_layout)?;
        self.ring_needs_reattach = true;
        self.force_full_atlas_resync = true;
        if next_image_region_bytes > 0 {
            self.force_full_image_resync = true;
        }
        self.next_slot = 0;
        tracing::debug!(
            panel_id = %self.panel_id,
            max_instances = next_instances,
            atlas_max_height = next_atlas_height,
            image_region_bytes = next_image_region_bytes,
            byte_size = self.ring.byte_size(),
            "grew panel memfd ring"
        );
        Ok(())
    }
}

fn collect_image_updates<'a>(
    pages: &'a [ImagePage],
    prev: &[SentImagePageState],
    full_resync: bool,
) -> Result<Vec<ImagePageUpdate<'a>>, PanelRuntimeError> {
    let mut updates = Vec::new();
    for (idx, page) in pages.iter().enumerate() {
        let page_idx = u32::try_from(idx).map_err(|_| PanelRuntimeError::CapacityOverflow {
            reason: "image page index overflowed u32",
        })?;
        let prior = prev.get(idx).copied();
        if !page.is_active() || page.width == 0 || page.height == 0 {
            if full_resync || prior.is_some_and(|p| p.active) {
                updates.push(ImagePageUpdate {
                    page_idx,
                    active: false,
                    width: 0,
                    height: 0,
                    dirty_y_start: 0,
                    dirty_y_end: 0,
                    rgba: &[],
                });
            }
            continue;
        }

        let (w, h) = (page.width, page.height);
        let row_bytes = (w as usize)
            .checked_mul(4)
            .ok_or(PanelRuntimeError::CapacityOverflow {
                reason: "image page row stride overflowed usize",
            })?;
        let max_rows = u32::try_from(page.data.len() / row_bytes.max(1)).unwrap_or(0);
        let clamped_h = h.min(max_rows);
        if clamped_h == 0 {
            if full_resync || prior.is_some_and(|p| p.active) {
                updates.push(ImagePageUpdate {
                    page_idx,
                    active: false,
                    width: 0,
                    height: 0,
                    dirty_y_start: 0,
                    dirty_y_end: 0,
                    rgba: &[],
                });
            }
            continue;
        }

        let resized_or_new =
            full_resync || prior.is_none_or(|p| !p.active || p.width != w || p.height != clamped_h);
        let dirty_range = if resized_or_new {
            Some((0_u32, clamped_h))
        } else {
            page.dirty
                .map(|(y0, y1)| (y0.min(clamped_h), y1.min(clamped_h)))
        };

        if let Some((y0, y1)) = dirty_range
            && y1 > y0
        {
            let start = (y0 as usize) * row_bytes;
            let end = (y1 as usize) * row_bytes;
            updates.push(ImagePageUpdate {
                page_idx,
                active: true,
                width: w,
                height: clamped_h,
                dirty_y_start: y0,
                dirty_y_end: y1,
                rgba: &page.data[start..end],
            });
        }
    }
    Ok(updates)
}

fn sanitize_memfd_name(panel_id: &str) -> String {
    let mut name = String::from("kylver-");
    for ch in panel_id.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.' | ':') {
            name.push(ch);
        } else {
            name.push('_');
        }
        if name.len() >= 48 {
            break;
        }
    }
    name
}

fn clamp_utf8_boundary(text: &str, idx: usize) -> usize {
    let mut pos = idx.min(text.len());
    while pos > 0 && !text.is_char_boundary(pos) {
        pos -= 1;
    }
    pos
}

fn ime_area_to_i32_rect([x, y, w, h]: [f32; 4]) -> [i32; 4] {
    let rx = if x.is_finite() { x.round() as i32 } else { 0 };
    let ry = if y.is_finite() { y.round() as i32 } else { 0 };
    let rw = if w.is_finite() && w > 0.0 {
        w.ceil() as i32
    } else {
        0
    };
    let rh = if h.is_finite() && h > 0.0 {
        h.ceil() as i32
    } else {
        0
    };
    [rx, ry, rw, rh]
}

type SnapshotHook<S> = Box<dyn FnMut(&mut S, &SurfaceContext, &mut Tx) -> bool>;
type CommandHook<S> =
    Box<dyn FnMut(&mut S, &str, &[String], &ShellDispatcher) -> Result<serde_json::Value, String>>;
type ActionDrainHook<S> = Box<dyn FnMut(&mut S, &ShellDispatcher)>;
type LifecycleHook<S> = Box<dyn FnMut(&mut S)>;
type GlassHook<S> = Box<dyn Fn(&S, &SurfaceSpec) -> PanelGlassSpec>;
type KeyboardModeHook<S> = Box<dyn Fn(&S, &SurfaceSpec) -> crate::surface::KeyboardMode>;
type GeometryHook<S> =
    Box<dyn Fn(&S, &SurfaceSpec, (f32, f32), bool) -> crate::overlay_host::LogicalRect>;
type ExclusiveZoneHook<S> =
    Box<dyn Fn(&S, &SurfaceSpec, bool, bool) -> Option<(crate::surface::BarEdge, u32)>>;
type InputRegionHook<S> = Box<
    dyn Fn(&S, &SurfaceSpec, &[rune::ElementInfo]) -> Option<Vec<crate::overlay_host::LogicalRect>>,
>;

/// Generic [`PanelDriver`] wrapper hosting any concrete Rune state type `S` inside a CPU-only
/// [`CpuPanelRuntime<S>`] without requiring components to touch Wayland or `memfd` plumbing.
pub struct RunePanelComponent<S: 'static> {
    spec: SurfaceSpec,
    runtime: CpuPanelRuntime<S>,
    visible: bool,
    interested_slices: &'static [ServiceSlice],
    on_snapshot: Option<SnapshotHook<S>>,
    on_command: Option<CommandHook<S>>,
    on_action_drain: Option<ActionDrainHook<S>>,
    on_show: Option<LifecycleHook<S>>,
    on_hide: Option<LifecycleHook<S>>,
    glass_fn: Option<GlassHook<S>>,
    keyboard_mode_fn: Option<KeyboardModeHook<S>>,
    geometry_fn: Option<GeometryHook<S>>,
    exclusive_zone_fn: Option<ExclusiveZoneHook<S>>,
    input_region_fn: Option<InputRegionHook<S>>,
}

impl<S: 'static> RunePanelComponent<S> {
    /// Creates a [`RunePanelComponent`] from `(spec, initial_state, view_fn)` using the spec's
    /// default initial geometry.
    ///
    /// # Errors
    /// Returns [`PanelRuntimeError`] if creating the backing `memfd` ring fails.
    pub fn new(
        spec: SurfaceSpec,
        initial_state: S,
        view_fn: fn(&S, &mut Cx<S>) -> El,
    ) -> Result<Self, PanelRuntimeError> {
        let initial_rect = spec.resolve_geometry(
            (
                crate::surface::DEFAULT_OUTPUT_WIDTH,
                crate::surface::DEFAULT_OUTPUT_HEIGHT,
            ),
            false,
        );
        let initially_visible = spec.initially_visible;
        let runtime = CpuPanelRuntime::new(
            spec.panel_id.clone(),
            initial_state,
            view_fn,
            (initial_rect.width, initial_rect.height),
            1.0,
        )?;
        Ok(Self {
            spec,
            runtime,
            visible: initially_visible,
            interested_slices: &ServiceSlice::ALL,
            on_snapshot: None,
            on_command: None,
            on_action_drain: None,
            on_show: None,
            on_hide: None,
            glass_fn: None,
            keyboard_mode_fn: None,
            geometry_fn: None,
            exclusive_zone_fn: None,
            input_region_fn: None,
        })
    }

    /// Limits which [`ServiceSlice`] updates wake this panel.
    #[must_use]
    pub const fn with_interested_slices(mut self, slices: &'static [ServiceSlice]) -> Self {
        self.interested_slices = slices;
        self
    }

    /// Installs a snapshot/context update hook invoked whenever [`SurfaceContext`] changes.
    /// Return `true` when state mutated and requires a Rune view rebuild.
    #[must_use]
    pub fn with_on_snapshot(
        mut self,
        mut hook: impl FnMut(&mut S, &SurfaceContext) -> bool + 'static,
    ) -> Self {
        self.on_snapshot = Some(Box::new(move |state, ctx, _tx| hook(state, ctx)));
        self
    }

    /// Installs a snapshot/context update hook that also receives [`rune::Tx`] so the panel can
    /// live-update Rune runtime settings (such as typography font families) on theme changes.
    /// Return `true` when state mutated and requires a Rune view rebuild.
    #[must_use]
    pub fn with_on_snapshot_tx(
        mut self,
        hook: impl FnMut(&mut S, &SurfaceContext, &mut Tx) -> bool + 'static,
    ) -> Self {
        self.on_snapshot = Some(Box::new(hook));
        self
    }

    /// Installs a Rune fallback keyboard handler (`runtime.on_key`) for keys unhandled by focused
    /// text inputs or controls.
    #[must_use]
    pub fn with_on_key(mut self, handler: fn(&mut S, &KeyEvent, &mut Tx) -> bool) -> Self {
        self.runtime.runtime_mut().on_key = Some(handler);
        self
    }

    /// Installs an IPC command handler for `launcher_command`, `bar_command`, and `shell_command`.
    #[must_use]
    pub fn with_on_command(
        mut self,
        hook: impl FnMut(&mut S, &str, &[String], &ShellDispatcher) -> Result<serde_json::Value, String>
        + 'static,
    ) -> Self {
        self.on_command = Some(Box::new(hook));
        self
    }

    /// Installs an action drain hook invoked after input and frame stepping so actions queued
    /// inside `S` by Rune event handlers are forwarded through [`ShellDispatcher`].
    #[must_use]
    pub fn with_on_action_drain(
        mut self,
        hook: impl FnMut(&mut S, &ShellDispatcher) + 'static,
    ) -> Self {
        self.on_action_drain = Some(Box::new(hook));
        self
    }

    /// Installs a lifecycle hook invoked when this panel transitions from hidden to visible.
    #[must_use]
    pub fn with_on_show(mut self, hook: impl FnMut(&mut S) + 'static) -> Self {
        self.on_show = Some(Box::new(hook));
        self
    }

    /// Installs a lifecycle hook invoked when this panel transitions from visible to hidden.
    #[must_use]
    pub fn with_on_hide(mut self, hook: impl FnMut(&mut S) + 'static) -> Self {
        self.on_hide = Some(Box::new(hook));
        self
    }

    /// Installs a dynamic [`PanelGlassSpec`] resolver reading from state `S`.
    #[must_use]
    pub fn with_glass_fn(
        mut self,
        hook: impl Fn(&S, &SurfaceSpec) -> PanelGlassSpec + 'static,
    ) -> Self {
        self.glass_fn = Some(Box::new(hook));
        self
    }

    /// Installs a dynamic [`crate::surface::KeyboardMode`] resolver reading from state `S`.
    #[must_use]
    pub fn with_keyboard_mode_fn(
        mut self,
        hook: impl Fn(&S, &SurfaceSpec) -> crate::surface::KeyboardMode + 'static,
    ) -> Self {
        self.keyboard_mode_fn = Some(Box::new(hook));
        self
    }

    /// Installs a dynamic output-local [`crate::overlay_host::LogicalRect`] geometry resolver
    /// reading live state `S` (e.g. dynamic bar edge, thickness, or floating margins).
    #[must_use]
    pub fn with_geometry_fn(
        mut self,
        hook: impl Fn(&S, &SurfaceSpec, (f32, f32), bool) -> crate::overlay_host::LogicalRect + 'static,
    ) -> Self {
        self.geometry_fn = Some(Box::new(hook));
        self
    }

    /// Installs a dynamic exclusive zone resolver `(state, spec, visible, floating)` reading live
    /// state `S`.
    #[must_use]
    pub fn with_exclusive_zone_fn(
        mut self,
        hook: impl Fn(&S, &SurfaceSpec, bool, bool) -> Option<(crate::surface::BarEdge, u32)> + 'static,
    ) -> Self {
        self.exclusive_zone_fn = Some(Box::new(hook));
        self
    }

    /// Installs a dynamic `wl_surface` input region resolver `(state, spec, elements)` reading
    /// live state `S` and laid-out Rune elements.
    #[must_use]
    pub fn with_input_region_fn(
        mut self,
        hook: impl Fn(
            &S,
            &SurfaceSpec,
            &[rune::ElementInfo],
        ) -> Option<Vec<crate::overlay_host::LogicalRect>>
        + 'static,
    ) -> Self {
        self.input_region_fn = Some(Box::new(hook));
        self
    }

    /// Returns a shared reference to the inner [`CpuPanelRuntime<S>`].
    #[must_use]
    pub const fn cpu_runtime(&self) -> &CpuPanelRuntime<S> {
        &self.runtime
    }

    /// Returns a mutable reference to the inner [`CpuPanelRuntime<S>`].
    #[must_use]
    pub const fn cpu_runtime_mut(&mut self) -> &mut CpuPanelRuntime<S> {
        &mut self.runtime
    }

    fn drain_actions(&mut self, dispatcher: &ShellDispatcher) {
        if let Some(drain) = &mut self.on_action_drain {
            self.runtime.inspect_state(|state| drain(state, dispatcher));
        }
    }
}

impl<S: 'static> PanelDriver for RunePanelComponent<S> {
    fn spec(&self) -> &SurfaceSpec {
        &self.spec
    }

    fn interested_slices(&self) -> &'static [ServiceSlice] {
        self.interested_slices
    }

    fn ring_fd(&self) -> BorrowedFd<'_> {
        self.runtime.ring_fd()
    }

    fn ring_byte_size(&self) -> u32 {
        self.runtime.ring_byte_size()
    }

    fn take_ring_reattach(&mut self) -> bool {
        self.runtime.take_ring_reattach()
    }

    fn set_viewport(&mut self, logical_size: (f32, f32), scale: f32) {
        self.runtime.set_viewport(logical_size, scale);
    }

    fn set_visible(&mut self, visible: bool) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        if visible {
            if let Some(on_show) = &mut self.on_show {
                let _ = self.runtime.update_state(|state, _tx| {
                    on_show(state);
                    true
                });
            }
            self.runtime.mark_dirty();
        } else if let Some(on_hide) = &mut self.on_hide {
            let _ = self.runtime.update_state(|state, _tx| {
                on_hide(state);
                true
            });
        }
    }

    fn is_visible(&self) -> bool {
        self.visible
    }

    fn on_context(&mut self, ctx: &SurfaceContext) {
        if let Some(hook) = &mut self.on_snapshot {
            let _ = self.runtime.update_state(|state, tx| hook(state, ctx, tx));
        }
    }

    fn on_pointer_move(&mut self, x: f32, y: f32) {
        self.runtime.pointer_move(x, y);
    }

    fn on_pointer_button(&mut self, x: f32, y: f32, button: PointerButton, pressed: bool) {
        self.runtime.pointer_button(x, y, button, pressed);
    }

    fn on_pointer_scroll(&mut self, x: f32, y: f32, dx: f32, dy: f32) {
        self.runtime.pointer_scroll(x, y, dx, dy);
    }

    fn on_pointer_leave(&mut self) {
        self.runtime.pointer_leave();
    }

    fn on_keyboard_enter(&mut self) {
        self.runtime.set_keyboard_focus(true);
    }

    fn on_keyboard_leave(&mut self) {
        self.runtime.set_keyboard_focus(false);
    }

    fn on_key(
        &mut self,
        event: KeyEvent,
        pressed: bool,
        repeat: bool,
        dispatcher: &ShellDispatcher,
    ) -> bool {
        let handled = self.runtime.key_event(event, pressed, repeat);
        self.drain_actions(dispatcher);
        handled
    }

    fn on_modifiers(&mut self, mods: Mods, mod_state: KeyModifierState) {
        self.runtime.set_modifiers(mods, mod_state);
    }

    fn on_ime_focus(&mut self, entered: bool) {
        self.runtime.ime_focus(entered);
    }

    fn on_ime_preedit(&mut self, text: Option<String>, cursor_begin: i32, cursor_end: i32) {
        self.runtime.ime_preedit(text, cursor_begin, cursor_end);
    }

    fn on_ime_commit(&mut self, text: String) {
        self.runtime.ime_commit(text);
    }

    fn on_ime_delete_surrounding(&mut self, before_length: u32, after_length: u32) {
        self.runtime
            .ime_delete_surrounding(before_length, after_length);
    }

    fn ime_state(&self) -> PanelImeState {
        self.runtime.ime_state()
    }

    fn on_touch(&mut self, id: i32, phase: TouchPhase, x: f32, y: f32, time_ms: u32) {
        self.runtime.touch(id, phase, x, y, time_ms);
    }

    fn on_command(
        &mut self,
        action: &str,
        args: &[String],
        dispatcher: &ShellDispatcher,
    ) -> Result<serde_json::Value, String> {
        let Some(hook) = &mut self.on_command else {
            return Err(format!(
                "panel `{}` does not handle command `{action}`",
                self.spec.panel_id
            ));
        };
        let mut result = None;
        let _ = self.runtime.update_state(|state, _tx| {
            let res = hook(state, action, args, dispatcher);
            let ok = res.is_ok();
            result = Some(res);
            ok
        });
        self.drain_actions(dispatcher);
        result.unwrap_or_else(|| Err("command hook did not run".to_owned()))
    }

    fn on_gpu_reset(&mut self) {
        self.runtime.force_full_atlas_resync();
    }

    fn on_frame_done(&mut self, slot_idx: u32, frame_seq: u32) {
        self.runtime.on_frame_done(slot_idx, frame_seq);
    }

    fn needs_frame(&self) -> bool {
        self.runtime.needs_frame()
    }

    fn step_frame(
        &mut self,
        dt: f64,
        dispatcher: &ShellDispatcher,
    ) -> Result<Option<FrameCommitMeta>, PanelRuntimeError> {
        let glass = self.glass_spec();
        let meta = self.runtime.step_frame(dt, glass)?;
        self.drain_actions(dispatcher);
        Ok(meta)
    }

    fn glass_spec(&self) -> PanelGlassSpec {
        match &self.glass_fn {
            Some(f) => f(&self.runtime.runtime().state, &self.spec),
            None => self.spec.glass_spec(),
        }
    }

    fn keyboard_mode(&self) -> crate::surface::KeyboardMode {
        match &self.keyboard_mode_fn {
            Some(f) => f(&self.runtime.runtime().state, &self.spec),
            None => self.spec.keyboard_mode,
        }
    }

    fn desired_geometry(
        &self,
        output_size: (f32, f32),
        floating: bool,
    ) -> crate::overlay_host::LogicalRect {
        match &self.geometry_fn {
            Some(f) => f(
                &self.runtime.runtime().state,
                &self.spec,
                output_size,
                floating,
            ),
            None => self.spec.resolve_geometry(output_size, floating),
        }
    }

    fn desired_exclusive_zone(&self, floating: bool) -> Option<(crate::surface::BarEdge, u32)> {
        match &self.exclusive_zone_fn {
            Some(f) => f(
                &self.runtime.runtime().state,
                &self.spec,
                self.visible,
                floating,
            ),
            None => {
                if !self.visible || (self.spec.placement.is_bar() && floating) {
                    None
                } else {
                    self.spec.exclusive_zone
                }
            }
        }
    }

    fn input_region(&self) -> Option<Vec<crate::overlay_host::LogicalRect>> {
        let hook = self.input_region_fn.as_ref()?;
        let elements = self.runtime.runtime().elements();
        hook(&self.runtime.runtime().state, &self.spec, &elements)
    }
}

fn component_host_view(host: &ComponentHost, cx: &mut Cx<ComponentHost>) -> El {
    host.component.view(&host.ctx, cx)
}

fn component_host_on_key(host: &mut ComponentHost, key: &KeyEvent, tx: &mut Tx) -> bool {
    host.component.on_key(&host.ctx, key, tx, &host.dispatcher)
}

/// [`PanelDriver`] adapter hosting any [`ShellComponent`] trait object on a CPU-only
/// [`CpuPanelRuntime<ComponentHost>`].
pub struct ComponentPanelDriver {
    spec: SurfaceSpec,
    interested_slices: &'static [ServiceSlice],
    runtime: CpuPanelRuntime<ComponentHost>,
    visible: bool,
    last_font_families: Option<(String, String)>,
}

impl ComponentPanelDriver {
    /// Wraps `component` into a CPU-only [`PanelDriver`].
    ///
    /// # Errors
    /// Returns [`PanelRuntimeError`] if creating the `memfd` ring fails.
    pub fn new(
        mut component: Box<dyn ShellComponent>,
        initial_ctx: SurfaceContext,
        dispatcher: ShellDispatcher,
    ) -> Result<Self, PanelRuntimeError> {
        let spec = component.spec();
        let interested_slices = component.interested_slices();
        let visible = spec.initially_visible;
        let logical_size = initial_ctx.logical_size;
        let scale = initial_ctx.scale;
        component.on_context(&initial_ctx);
        let initial_fonts = component.font_families(&initial_ctx);
        let host = ComponentHost::new(component, initial_ctx, dispatcher);
        let mut runtime = CpuPanelRuntime::new(
            spec.panel_id.clone(),
            host,
            component_host_view,
            logical_size,
            scale,
        )?;
        if let Some((sans, mono)) = &initial_fonts {
            runtime.runtime_mut().set_font_families(sans, mono);
        }
        runtime.runtime_mut().on_key = Some(component_host_on_key);
        Ok(Self {
            spec,
            interested_slices,
            runtime,
            visible,
            last_font_families: initial_fonts,
        })
    }

    /// Returns a shared reference to the underlying [`CpuPanelRuntime<ComponentHost>`].
    #[must_use]
    pub const fn cpu_runtime(&self) -> &CpuPanelRuntime<ComponentHost> {
        &self.runtime
    }

    /// Returns a mutable reference to the underlying [`CpuPanelRuntime<ComponentHost>`].
    #[must_use]
    pub const fn cpu_runtime_mut(&mut self) -> &mut CpuPanelRuntime<ComponentHost> {
        &mut self.runtime
    }
}

impl PanelDriver for ComponentPanelDriver {
    fn spec(&self) -> &SurfaceSpec {
        &self.spec
    }

    fn interested_slices(&self) -> &'static [ServiceSlice] {
        self.interested_slices
    }

    fn ring_fd(&self) -> BorrowedFd<'_> {
        self.runtime.ring_fd()
    }

    fn ring_byte_size(&self) -> u32 {
        self.runtime.ring_byte_size()
    }

    fn take_ring_reattach(&mut self) -> bool {
        self.runtime.take_ring_reattach()
    }

    fn set_viewport(&mut self, logical_size: (f32, f32), scale: f32) {
        self.runtime.set_viewport(logical_size, scale);
    }

    fn set_visible(&mut self, visible: bool) {
        if self.visible == visible {
            return;
        }
        self.visible = visible;
        let _ = self.runtime.update_state(|host, _tx| {
            host.ctx.visible = visible;
            if visible {
                host.component.on_show();
            } else {
                host.component.on_hide();
            }
            true
        });
    }

    fn is_visible(&self) -> bool {
        self.visible
    }

    fn on_context(&mut self, ctx: &SurfaceContext) {
        let next = ctx.clone();
        let last_fonts = &mut self.last_font_families;
        let _ = self.runtime.update_state(|host, tx| {
            host.ctx = next;
            host.component.on_context_with_tx(&host.ctx, tx);
            if let Some(families) = host.component.font_families(&host.ctx)
                && last_fonts.as_ref() != Some(&families)
            {
                tx.set_font_families(families.0.clone(), families.1.clone());
                *last_fonts = Some(families);
            }
            true
        });
    }

    fn on_pointer_move(&mut self, x: f32, y: f32) {
        self.runtime.pointer_move(x, y);
    }

    fn on_pointer_button(&mut self, x: f32, y: f32, button: PointerButton, pressed: bool) {
        self.runtime.pointer_button(x, y, button, pressed);
    }

    fn on_pointer_scroll(&mut self, x: f32, y: f32, dx: f32, dy: f32) {
        self.runtime.pointer_scroll(x, y, dx, dy);
    }

    fn on_pointer_leave(&mut self) {
        self.runtime.pointer_leave();
    }

    fn on_keyboard_enter(&mut self) {
        self.runtime.set_keyboard_focus(true);
    }

    fn on_keyboard_leave(&mut self) {
        self.runtime.set_keyboard_focus(false);
    }

    fn on_key(
        &mut self,
        event: KeyEvent,
        pressed: bool,
        repeat: bool,
        _dispatcher: &ShellDispatcher,
    ) -> bool {
        self.runtime.key_event(event, pressed, repeat)
    }

    fn on_modifiers(&mut self, mods: Mods, mod_state: KeyModifierState) {
        self.runtime.set_modifiers(mods, mod_state);
    }

    fn on_ime_focus(&mut self, entered: bool) {
        self.runtime.ime_focus(entered);
    }

    fn on_ime_preedit(&mut self, text: Option<String>, cursor_begin: i32, cursor_end: i32) {
        self.runtime.ime_preedit(text, cursor_begin, cursor_end);
    }

    fn on_ime_commit(&mut self, text: String) {
        self.runtime.ime_commit(text);
    }

    fn on_ime_delete_surrounding(&mut self, before_length: u32, after_length: u32) {
        self.runtime
            .ime_delete_surrounding(before_length, after_length);
    }

    fn ime_state(&self) -> PanelImeState {
        self.runtime.ime_state()
    }

    fn on_touch(&mut self, id: i32, phase: TouchPhase, x: f32, y: f32, time_ms: u32) {
        self.runtime.touch(id, phase, x, y, time_ms);
    }

    fn on_command(
        &mut self,
        action: &str,
        args: &[String],
        dispatcher: &ShellDispatcher,
    ) -> Result<serde_json::Value, String> {
        let mut result = None;
        let _ = self.runtime.update_state(|host, _tx| {
            let res = host.component.on_command(action, args, dispatcher);
            let ok = res.is_ok();
            result = Some(res);
            ok
        });
        result.unwrap_or_else(|| Err("command hook did not run".to_owned()))
    }

    fn on_gpu_reset(&mut self) {
        self.runtime.force_full_atlas_resync();
    }

    fn on_frame_done(&mut self, slot_idx: u32, frame_seq: u32) {
        self.runtime.on_frame_done(slot_idx, frame_seq);
    }

    fn needs_frame(&self) -> bool {
        self.runtime.needs_frame()
    }

    fn step_frame(
        &mut self,
        dt: f64,
        _dispatcher: &ShellDispatcher,
    ) -> Result<Option<FrameCommitMeta>, PanelRuntimeError> {
        let glass = self.glass_spec();
        self.runtime.step_frame(dt, glass)
    }

    fn glass_spec(&self) -> PanelGlassSpec {
        let host = &self.runtime.runtime().state;
        host.component.glass_spec(&host.ctx)
    }

    fn input_region(&self) -> Option<Vec<crate::overlay_host::LogicalRect>> {
        let host = &self.runtime.runtime().state;
        if !host.component.has_custom_input_region() {
            return None;
        }
        let elements = self.runtime.runtime().elements();
        host.component.input_region(&host.ctx, &elements)
    }

    fn desired_geometry(
        &self,
        output_size: (f32, f32),
        floating: bool,
    ) -> crate::overlay_host::LogicalRect {
        let host = &self.runtime.runtime().state;
        host.component
            .desired_geometry(&host.ctx, output_size, floating)
            .unwrap_or_else(|| self.spec.resolve_geometry(output_size, floating))
    }

    fn desired_exclusive_zone(&self, floating: bool) -> Option<(crate::surface::BarEdge, u32)> {
        let host = &self.runtime.runtime().state;
        if let Some(custom) =
            host.component
                .desired_exclusive_zone(&host.ctx, self.visible, floating)
        {
            return custom;
        }
        if self.visible && !floating {
            self.spec.exclusive_zone
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc;

    use kylver_protocol::shm_ring::ShmRingReader;
    use rune::{Color, Key, col, el, text};

    use super::*;
    use crate::surface::{BarEdge, ShellAction};

    #[derive(Default)]
    struct TestState {
        label: String,
        clicks: usize,
        queued_actions: Vec<ShellAction>,
    }

    fn test_view(state: &TestState, _cx: &mut Cx<TestState>) -> El {
        col()
            .w_full()
            .h_full()
            .fill(Color {
                r: 0.1,
                g: 0.12,
                b: 0.16,
                a: 1.0,
            })
            .px(8.0)
            .py(8.0)
            .child(
                el().key("btn")
                    .w(120.0)
                    .h(28.0)
                    .fill(Color {
                        r: 0.25,
                        g: 0.45,
                        b: 0.85,
                        a: 1.0,
                    })
                    .on_press(|s: &mut TestState| {
                        s.clicks += 1;
                        s.label = format!("Clicked {}", s.clicks);
                        s.queued_actions.push(ShellAction::CycleLayout);
                    })
                    .child(text(&state.label).color(Color::WHITE)),
            )
    }

    #[test]
    fn cpu_panel_runtime_rasterizes_cpu_atlas_writes_memfd_suppresses_idle_and_resyncs() {
        let state = TestState {
            label: "Kylver Bar 12:34".to_owned(),
            clicks: 0,
            queued_actions: Vec::new(),
        };
        let mut rt = CpuPanelRuntime::new("bar:DP-1", state, test_view, (400.0, 48.0), 1.0)
            .expect("create cpu panel runtime");

        assert_eq!(rt.font_smoothing(), FontSmoothing::Off);
        assert!(rt.take_ring_reattach());
        assert!(!rt.take_ring_reattach());

        let glass = PanelGlassSpec {
            blur_px: 12,
            opacity_u8: 220,
        };

        // Frame 1: builds instances + CPU glyph atlas rows and writes into slot 0.
        let meta1 = rt
            .step_frame(0.0, glass)
            .expect("step frame 1")
            .expect("frame 1 commits");
        assert_eq!(meta1.slot_idx, 0);
        assert_eq!(meta1.frame_seq, 1);
        assert!(meta1.instance_count > 0, "expected non-empty instances");
        assert_eq!(meta1.atlas_width, ATLAS_SIZE);
        assert!(meta1.atlas_height > 0, "expected CPU atlas allocation");
        assert!(
            meta1.atlas_dirty_y_end > meta1.atlas_dirty_y_start,
            "expected dirty R8 glyph atlas rows on first text render"
        );
        assert_eq!(meta1.glass, glass);

        // Verify ShmRingReader reads back identical instance and dirty R8 atlas bytes!
        let reader_fd = rt.try_clone_ring_fd().expect("clone memfd");
        let reader =
            ShmRingReader::from_fd(reader_fd, rt.ring_byte_size() as usize).expect("open reader");
        reader
            .layout()
            .validate_commit(&meta1)
            .expect("valid commit metadata");

        let mut read_instances = Vec::new();
        reader
            .read_slot_instances(
                meta1.slot_idx as usize,
                meta1.instance_count,
                &mut read_instances,
            )
            .expect("read instances");
        let expected_instances: &[u8] = bytemuck::cast_slice(rt.instances());
        assert_eq!(read_instances.as_slice(), expected_instances);

        let mut read_atlas = Vec::new();
        reader
            .read_slot_atlas_rows(
                meta1.slot_idx as usize,
                meta1.atlas_dirty_y_start,
                meta1.atlas_dirty_y_end,
                &mut read_atlas,
            )
            .expect("read dirty atlas rows");
        let start_b = meta1.atlas_dirty_y_start as usize * ATLAS_SIZE as usize;
        let end_b = meta1.atlas_dirty_y_end as usize * ATLAS_SIZE as usize;
        assert_eq!(
            read_atlas.as_slice(),
            &rt.runtime().text.atlas.data[start_b..end_b]
        );
        assert!(
            read_atlas.iter().any(|&px| px > 0),
            "CPU glyph rasterization must produce non-zero alpha coverage bytes"
        );

        // Settle any pending initial animations if Rune requested another frame, then verify idle returns None.
        let mut settle_steps = 0;
        while rt.needs_frame() && settle_steps < 120 {
            let _ = rt.step_frame(1.0 / 60.0, glass).expect("settle step");
            settle_steps += 1;
        }
        assert!(
            rt.step_frame(1.0 / 60.0, glass)
                .expect("idle step")
                .is_none(),
            "idle panel must produce None without redundant memfd commits"
        );

        // Mutate text with brand-new glyphs and verify the next commit alternates to slot 1
        // (when frame 1 settled in slot 0) and writes incremental dirty R8 atlas rows readable by
        // ShmRingReader.
        let prev_slot = rt.frame_seq() % (RING_SLOTS as u32);
        let expected_next_slot = prev_slot % (RING_SLOTS as u32);
        assert!(rt.update_state(|s, _tx| {
            s.label = "Quartz Sphinx 9876 @#%!".to_owned();
            true
        }));
        let meta2 = rt
            .step_frame(1.0 / 60.0, glass)
            .expect("step frame 2")
            .expect("frame 2 with new glyphs commits");
        assert_eq!(meta2.slot_idx, expected_next_slot);
        assert_eq!(
            meta2.slot_idx, 1,
            "second committed frame should alternate to ring slot 1"
        );
        assert!(meta2.frame_seq > meta1.frame_seq);
        assert!(meta2.instance_count > 0);
        assert!(
            meta2.atlas_dirty_y_end > meta2.atlas_dirty_y_start,
            "mutating text with new glyphs must emit incremental dirty R8 atlas rows"
        );
        reader
            .layout()
            .validate_commit(&meta2)
            .expect("valid commit 2 metadata");

        let mut read_instances2 = Vec::new();
        reader
            .read_slot_instances(
                meta2.slot_idx as usize,
                meta2.instance_count,
                &mut read_instances2,
            )
            .expect("read slot 1 instances");
        let expected_instances2: &[u8] = bytemuck::cast_slice(rt.instances());
        assert_eq!(read_instances2.as_slice(), expected_instances2);

        let mut read_atlas2 = Vec::new();
        reader
            .read_slot_atlas_rows(
                meta2.slot_idx as usize,
                meta2.atlas_dirty_y_start,
                meta2.atlas_dirty_y_end,
                &mut read_atlas2,
            )
            .expect("read slot 1 incremental dirty atlas rows");
        let start_b2 = meta2.atlas_dirty_y_start as usize * ATLAS_SIZE as usize;
        let end_b2 = meta2.atlas_dirty_y_end as usize * ATLAS_SIZE as usize;
        assert_eq!(
            read_atlas2.as_slice(),
            &rt.runtime().text.atlas.data[start_b2..end_b2]
        );
        assert!(
            read_atlas2.iter().any(|&px| px > 0),
            "incremental dirty atlas strip must carry non-zero rasterized glyph coverage"
        );

        // Simulate compositor gpu_reset: force_full_atlas_resync must re-upload 0..max_seen_row.
        let max_row = rt.max_seen_atlas_row();
        assert!(max_row > 0);
        rt.force_full_atlas_resync();
        let meta_resync = rt
            .step_frame(0.0, glass)
            .expect("resync step")
            .expect("resync commits");
        assert_eq!(meta_resync.atlas_dirty_y_start, 0);
        assert_eq!(meta_resync.atlas_dirty_y_end, max_row);

        let mut full_rows = Vec::new();
        reader
            .read_slot_atlas_rows(
                meta_resync.slot_idx as usize,
                meta_resync.atlas_dirty_y_start,
                meta_resync.atlas_dirty_y_end,
                &mut full_rows,
            )
            .expect("read resynced atlas rows");
        assert_eq!(
            full_rows.as_slice(),
            &rt.runtime().text.atlas.data[0..(max_row as usize * ATLAS_SIZE as usize)]
        );
    }

    #[test]
    fn cpu_panel_runtime_grows_ring_automatically_when_instances_exceed_capacity() {
        let tiny_layout = RingLayout::new(1, ATLAS_SIZE, 128).expect("tiny ring layout");
        let state = TestState {
            label: "Grow Ring".to_owned(),
            clicks: 0,
            queued_actions: Vec::new(),
        };
        let mut rt = CpuPanelRuntime::with_ring_layout(
            "test-grow",
            state,
            test_view,
            (300.0, 48.0),
            1.0,
            tiny_layout,
        )
        .expect("create with tiny ring");
        assert!(rt.take_ring_reattach());

        let meta = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("step triggers growth")
            .expect("commit after growth");
        assert!(meta.instance_count > 1);
        assert!(
            rt.take_ring_reattach(),
            "growing memfd ring must request attach_ring"
        );
        assert!(rt.ring_layout().max_instances() >= meta.instance_count);
    }

    #[test]
    fn rune_panel_component_routes_pointer_keyboard_and_drains_actions() {
        let spec = SurfaceSpec::bar("bar:test", BarEdge::Top, 48.0);
        let state = TestState {
            label: "Click Me".to_owned(),
            clicks: 0,
            queued_actions: Vec::new(),
        };
        let mut panel = RunePanelComponent::new(spec, state, test_view)
            .expect("create rune panel component")
            .with_on_key(|s, ev, _tx| {
                if ev.key == Key::Escape {
                    s.queued_actions.push(ShellAction::HideLauncher);
                    true
                } else {
                    false
                }
            })
            .with_on_action_drain(|s, disp| {
                for action in s.queued_actions.drain(..) {
                    disp.dispatch(action);
                }
            });

        let (tx, rx) = mpsc::channel();
        let dispatcher = ShellDispatcher::from_mpsc(tx);

        panel.set_viewport((400.0, 48.0), 1.0);
        let _ = panel
            .step_frame(0.0, &dispatcher)
            .expect("initial layout frame");

        // Click inside the "btn" element at (40, 20).
        panel.on_pointer_move(40.0, 20.0);
        panel.on_pointer_button(40.0, 20.0, PointerButton::Primary, true);
        panel.on_pointer_button(40.0, 20.0, PointerButton::Primary, false);
        let _ = panel
            .step_frame(0.0, &dispatcher)
            .expect("frame after click");
        assert_eq!(
            rx.try_recv().expect("click action"),
            ShellAction::CycleLayout
        );

        // Press Escape and verify on_key fires + drains HideLauncher.
        panel.on_keyboard_enter();
        panel.on_key(KeyEvent::from(Key::Escape), true, false, &dispatcher);
        let _ = panel
            .step_frame(0.0, &dispatcher)
            .expect("frame after escape");
        assert_eq!(
            rx.try_recv().expect("escape action"),
            ShellAction::HideLauncher
        );
    }

    struct SimpleBarComponent {
        spec: SurfaceSpec,
    }

    impl ShellComponent for SimpleBarComponent {
        fn spec(&self) -> SurfaceSpec {
            self.spec.clone()
        }

        fn view(&self, ctx: &SurfaceContext, _cx: &mut Cx<ComponentHost>) -> El {
            el().w_full()
                .h_full()
                .child(text(ctx.panel_id.as_str()).color(Color::WHITE))
        }
    }

    #[test]
    fn component_panel_driver_renders_shell_component_to_memfd() {
        let hub = kylver_services::ServiceHub::offline();
        let snap = std::sync::Arc::new(hub.snapshot());
        let spec = SurfaceSpec::bar("bar:simple", BarEdge::Top, 30.0);
        let ctx = SurfaceContext::new("bar:simple", snap, None, (320.0, 30.0), 1.0, true);
        let dispatcher = ShellDispatcher::noop();
        let mut driver = ComponentPanelDriver::new(
            Box::new(SimpleBarComponent { spec }),
            ctx,
            dispatcher.clone(),
        )
        .expect("create component panel driver");

        let meta = driver
            .step_frame(0.0, &dispatcher)
            .expect("step frame")
            .expect("initial commit");
        assert!(meta.instance_count > 0);
        assert!(meta.atlas_dirty_y_end > meta.atlas_dirty_y_start);
    }

    #[test]
    fn cpu_panel_runtime_handles_ime_preedit_commit_delete_finish_and_secure_password_state() {
        use rune::{TextEdit, TextStyle, text_input};

        struct ImeTestState {
            query: TextEdit,
            password: TextEdit,
        }

        fn ime_view(state: &ImeTestState, _cx: &mut Cx<ImeTestState>) -> El {
            let style = TextStyle::new(14.0, 400.0);
            col()
                .w_full()
                .h_full()
                .px(8.0)
                .py(8.0)
                .gap(8.0)
                .child(
                    text_input(&state.query, style)
                        .single_line()
                        .key("search-query")
                        .w(240.0)
                        .h(32.0)
                        .on_edit(|s: &mut ImeTestState| &mut s.query),
                )
                .child(
                    text_input(&state.password, style)
                        .single_line()
                        .secure()
                        .key("wifi-password")
                        .w(240.0)
                        .h(32.0)
                        .on_edit(|s: &mut ImeTestState| &mut s.password),
                )
        }

        let mut query = TextEdit::new("");
        query.focused = true;
        let state = ImeTestState {
            query,
            password: TextEdit::new("").secure(),
        };
        let mut rt = CpuPanelRuntime::new("ime-test", state, ime_view, (320.0, 120.0), 1.0)
            .expect("create ime runtime");
        rt.set_keyboard_focus(true);
        let _ = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("initial layout");

        // Focused normal text_input publishes enabled=true, secure=false, and a caret rect.
        let initial_ime = rt.ime_state();
        assert!(initial_ime.enabled, "focused text_input must enable IME");
        assert!(
            !initial_ime.secure,
            "normal search input must not be secure"
        );
        assert!(
            initial_ime.cursor_rect.is_some(),
            "focused text_input must report a caret rectangle"
        );

        // Preedit (including mid-UTF-8-codepoint offsets safely clamped without panicking).
        rt.ime_focus(true);
        rt.ime_preedit(Some("にほん".to_owned()), 1, 5);
        let _ = rt
            .step_frame(1.0 / 60.0, PanelGlassSpec::default())
            .expect("preedit frame");
        assert!(
            rt.inspect_state(|s| s.query.is_composing()),
            "text_input must show active composition during preedit"
        );

        // Commit replaces preedit with finalized CJK text.
        rt.ime_commit("日本".to_owned());
        let _ = rt
            .step_frame(1.0 / 60.0, PanelGlassSpec::default())
            .expect("commit frame");
        assert_eq!(rt.inspect_state(|s| s.query.text.clone()), "日本");
        assert!(!rt.inspect_state(|s| s.query.is_composing()));

        // Focus leave finishes an open composition cleanly.
        rt.ime_preedit(Some("ご".to_owned()), 0, 3);
        let _ = rt
            .step_frame(1.0 / 60.0, PanelGlassSpec::default())
            .expect("second preedit");
        assert!(rt.inspect_state(|s| s.query.is_composing()));
        rt.ime_focus(false);
        let _ = rt
            .step_frame(1.0 / 60.0, PanelGlassSpec::default())
            .expect("leave finishes composition");
        assert!(!rt.inspect_state(|s| s.query.is_composing()));
        assert_eq!(rt.inspect_state(|s| s.query.text.clone()), "日本ご");

        // delete_surrounding_text clears active preedit safely without panicking or corrupting
        // multi-byte CJK text even for large byte lengths (`u32::MAX`).
        rt.ime_focus(true);
        rt.ime_preedit(Some("かな".to_owned()), 0, 6);
        let _ = rt
            .step_frame(1.0 / 60.0, PanelGlassSpec::default())
            .expect("preedit before delete_surrounding");
        assert!(rt.inspect_state(|s| s.query.is_composing()));
        rt.ime_delete_surrounding(u32::MAX, u32::MAX);
        let _ = rt
            .step_frame(1.0 / 60.0, PanelGlassSpec::default())
            .expect("delete surrounding clears preedit");
        assert!(!rt.inspect_state(|s| s.query.is_composing()));
        assert_eq!(
            rt.inspect_state(|s| s.query.text.clone()),
            "日本ご",
            "multi-byte CJK text must remain intact when set_surrounding_text is not advertised"
        );

        // Focusing the secure password field reports secure=true so zwp_text_input_v3 emits
        // ContentPurpose::Password + ContentHint::SensitiveData, and delete_surrounding_text is a
        // strict no-op (never deletes password characters or marks dirty).
        let _ = rt.update_state(|s, _tx| {
            s.query.focused = false;
            s.password = TextEdit::new("s3cr3t").secure();
            s.password.focused = true;
            true
        });
        let _ = rt
            .step_frame(1.0 / 60.0, PanelGlassSpec::default())
            .expect("password focus frame");
        while rt.needs_frame() {
            let _ = rt
                .step_frame(1.0 / 60.0, PanelGlassSpec::default())
                .expect("settle password frame");
        }
        let pw_ime = rt.ime_state();
        assert!(pw_ime.enabled, "secure password field must sync text-input");
        assert!(
            pw_ime.secure,
            "secure password field must advertise ContentPurpose::Password"
        );
        rt.ime_delete_surrounding(6, 0);
        assert!(
            !rt.needs_frame(),
            "delete_surrounding_text must be a strict no-op on secure password fields"
        );
        assert_eq!(rt.inspect_state(|s| s.password.text.clone()), "s3cr3t");

        // When no editable input is focused, delete_surrounding_text must also be a strict no-op
        // without leaking synthetic keys.
        let _ = rt.update_state(|s, _tx| {
            s.query.focused = false;
            s.password.focused = false;
            true
        });
        let _ = rt
            .step_frame(1.0 / 60.0, PanelGlassSpec::default())
            .expect("blur frame");
        while rt.needs_frame() {
            let _ = rt
                .step_frame(1.0 / 60.0, PanelGlassSpec::default())
                .expect("settle blur frame");
        }
        assert!(!rt.ime_state().enabled);
        rt.ime_delete_surrounding(3, 3);
        assert!(
            !rt.needs_frame(),
            "delete_surrounding_text must be a strict no-op when no editable input is focused"
        );
        assert_eq!(rt.inspect_state(|s| s.query.text.clone()), "日本ご");
        assert_eq!(rt.inspect_state(|s| s.password.text.clone()), "s3cr3t");
    }

    #[test]
    fn cpu_panel_runtime_forwards_wl_touch_tap_and_scroll_into_rune() {
        use rune::ScrollSpec;

        #[derive(Default)]
        struct TouchState {
            taps: usize,
        }

        fn touch_view(_state: &TouchState, _cx: &mut Cx<TouchState>) -> El {
            let mut list = col().w_full().gap(4.0);
            for idx in 0..20 {
                list = list.child(el().key(format!("row-{idx}")).w_full().h(28.0).fill(Color {
                    r: 0.2,
                    g: 0.22,
                    b: 0.28,
                    a: 1.0,
                }));
            }
            col()
                .w_full()
                .h_full()
                .gap(8.0)
                .child(
                    el().key("touch-btn")
                        .w(140.0)
                        .h(36.0)
                        .fill(Color {
                            r: 0.25,
                            g: 0.45,
                            b: 0.85,
                            a: 1.0,
                        })
                        .on_press(|s: &mut TouchState| {
                            s.taps += 1;
                        }),
                )
                .child(
                    col()
                        .key("touch-scroll")
                        .w_full()
                        .h(120.0)
                        .scroll(ScrollSpec::default())
                        .child(list),
                )
        }

        let mut rt = CpuPanelRuntime::new(
            "touch-test",
            TouchState::default(),
            touch_view,
            (240.0, 200.0),
            1.0,
        )
        .expect("create touch runtime");
        let _ = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("initial layout");

        // 1. Tap the button via wl_touch Started -> Ended.
        rt.touch(0, TouchPhase::Started, 50.0, 18.0, 100);
        let _ = rt
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("touch down");
        rt.touch(0, TouchPhase::Ended, 50.0, 18.0, 140);
        let _ = rt
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("touch up");
        assert_eq!(
            rt.inspect_state(|s| s.taps),
            1,
            "touch tap must trigger on_press"
        );

        // 2. Vertical drag inside the scroll viewport must pan list items upward.
        let (_, before_row0_y) = rt.runtime().find("row-0").expect("row-0 before scroll");
        rt.touch(1, TouchPhase::Started, 100.0, 140.0, 300);
        let _ = rt
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("drag start");
        for step in 1..=6 {
            let y = 140.0 - (step as f32) * 14.0;
            rt.touch(1, TouchPhase::Moved, 100.0, y, 300 + step * 16);
            let _ = rt
                .step_frame(0.016, PanelGlassSpec::default())
                .expect("drag move");
        }
        rt.touch(1, TouchPhase::Ended, 100.0, 56.0, 420);
        let _ = rt
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("drag end");
        let (_, after_row0_y) = rt.runtime().find("row-0").expect("row-0 after scroll");
        assert!(
            after_row0_y < before_row0_y,
            "vertical touch pan must scroll list content upward (before={before_row0_y}, after={after_row0_y})"
        );
    }

    #[test]
    fn pointer_move_under_inert_overlay_marks_dirty_between_interactive_buttons() {
        use rune::row;

        fn overlay_view(_state: &TestState, _cx: &mut Cx<TestState>) -> El {
            let btn_a = el()
                .key("btn-a")
                .w(40.0)
                .h(40.0)
                .fill(Color::TRANSPARENT)
                .hover_fill(Color {
                    r: 0.2,
                    g: 0.5,
                    b: 0.9,
                    a: 0.4,
                })
                .on_press(|s: &mut TestState| s.clicks += 1);
            let btn_b = el()
                .key("btn-b")
                .w(40.0)
                .h(40.0)
                .fill(Color::TRANSPARENT)
                .hover_fill(Color {
                    r: 0.9,
                    g: 0.2,
                    b: 0.2,
                    a: 0.4,
                })
                .on_press(|s: &mut TestState| s.clicks += 1);
            let inert_border = el()
                .key("inert-panel-border")
                .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                .border(1.0, Color::WHITE.alpha(0.2))
                .inert();
            row()
                .key("panel")
                .w_full()
                .h_full()
                .gap(8.0)
                .child(btn_a)
                .child(btn_b)
                .child(inert_border)
        }

        let mut rt = CpuPanelRuntime::new(
            "inert-hover-test",
            TestState::default(),
            overlay_view,
            (160.0, 60.0),
            1.0,
        )
        .expect("create runtime");
        let _ = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("initial frame");
        assert!(!rt.needs_frame());

        let (ax, ay) = rt.runtime().find("btn-a").expect("btn-a");
        let (bx, by) = rt.runtime().find("btn-b").expect("btn-b");

        rt.pointer_move(ax, ay);
        assert!(rt.needs_frame(), "hovering btn-a must mark runtime dirty");
        let _ = rt
            .step_frame(0.1, PanelGlassSpec::default())
            .expect("hover btn-a");
        rt.runtime_mut().settle_all();
        let _ = rt
            .step_frame(0.1, PanelGlassSpec::default())
            .expect("settle btn-a");

        // Moving directly to btn-b underneath the `.inert()` border overlay must still mark dirty.
        rt.pointer_move(bx, by);
        assert!(
            rt.needs_frame(),
            "moving from btn-a to btn-b beneath an inert overlay must mark runtime dirty"
        );
    }

    #[test]
    fn cpu_panel_runtime_streams_image_atlas_deltas_and_reuses_steady_frames() {
        use kylver_protocol::shm_ring::{RING_VERSION_IMAGES, ShmRingReader};
        use rune::{Pixels, SurfaceFit};

        struct ImgPanelState {
            pixels: Option<Pixels>,
            tick: u32,
        }

        fn img_panel_view(state: &ImgPanelState, _cx: &mut Cx<ImgPanelState>) -> El {
            let mut root = el().w_full().h_full();
            if let Some(px) = state.pixels.as_ref() {
                root = root.child(el().size(96.0, 54.0).pixels_fit(px, SurfaceFit::Fill));
            }
            root
        }

        let mut rgba = Vec::with_capacity(64 * 36 * 4);
        for _ in 0..(64 * 36) {
            rgba.extend_from_slice(&[240, 80, 30, 255]);
        }
        let px = Pixels::from_rgba(64, 36, rgba);

        let mut rt = CpuPanelRuntime::new(
            "img-stream-test",
            ImgPanelState {
                pixels: Some(px),
                tick: 0,
            },
            img_panel_view,
            (120.0, 80.0),
            1.0,
        )
        .expect("create runtime");
        assert_eq!(rt.ring_layout().image_region_bytes(), 0);
        let _ = rt.take_ring_reattach();

        // First frame emitting KIND_IMAGE must auto-grow the ring to v2 with an image region and
        // request ring reattach.
        let meta1 = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("step 1")
            .expect("commit 1");
        assert!(
            rt.take_ring_reattach(),
            "growing to v2 image ring must request reattach"
        );
        assert!(rt.ring_layout().image_region_bytes() > 0);
        assert_eq!(rt.ring_layout().to_header().version, RING_VERSION_IMAGES);

        let reader = ShmRingReader::from_fd(
            rt.try_clone_ring_fd().expect("clone fd"),
            rt.ring_layout().total_byte_size(),
        )
        .expect("open v2 reader");
        let delta1 = reader
            .read_slot_image_delta(meta1.slot_idx as usize)
            .expect("read delta 1")
            .expect("image delta present");
        assert!(delta1.full_resync);
        assert!(delta1.page_count >= 1);
        assert!(!delta1.updates.is_empty());
        assert!(delta1.updates[0].active);
        assert!(!delta1.updates[0].rgba.is_empty());

        // Subsequent redraw with the same stable `Pixels` handle must emit zero dirty image
        // records (zero per-frame pixel re-uploads!).
        rt.update_state(|s, _tx| {
            s.tick += 1;
            true
        });
        let meta2 = rt
            .step_frame(1.0 / 60.0, PanelGlassSpec::default())
            .expect("step 2")
            .expect("commit 2");
        assert!(!rt.take_ring_reattach());
        let delta2 = reader
            .read_slot_image_delta(meta2.slot_idx as usize)
            .expect("read delta 2")
            .expect("header present");
        assert!(!delta2.full_resync);
        assert_eq!(delta2.page_count, delta1.page_count);
        assert!(
            delta2.updates.is_empty(),
            "stable Pixels handle must produce zero dirty image records on steady redraw"
        );

        // `force_full_atlas_resync` (e.g. after gpu_reset) must resend full image pages.
        rt.force_full_atlas_resync();
        let meta3 = rt
            .step_frame(1.0 / 60.0, PanelGlassSpec::default())
            .expect("step 3")
            .expect("commit 3");
        let delta3 = reader
            .read_slot_image_delta(meta3.slot_idx as usize)
            .expect("read delta 3")
            .expect("resync delta");
        assert!(delta3.full_resync);
        assert!(!delta3.updates.is_empty());

        // Removing the image and settling exit transitions stops emitting KIND_IMAGE instances
        // and resting the image atlas clears page_count to 0 so the host releases GPU textures.
        rt.update_state(|s, _tx| {
            s.pixels = None;
            true
        });
        let _meta4 = rt
            .step_frame(1.0 / 60.0, PanelGlassSpec::default())
            .expect("step 4")
            .expect("commit 4");
        rt.runtime_mut().settle_all();
        rt.mark_dirty();
        let _meta4b = rt
            .step_frame(1.0 / 60.0, PanelGlassSpec::default())
            .expect("step 4b")
            .expect("commit 4b");
        assert!(
            !rt.instances()
                .iter()
                .any(|inst| inst.params[1] == rune::render::KIND_IMAGE),
            "removing the image node and settling must stop emitting KIND_IMAGE instances"
        );
        rt.runtime_mut().images.rest();
        rt.mark_dirty();
        let meta5 = rt
            .step_frame(1.0 / 60.0, PanelGlassSpec::default())
            .expect("step 5")
            .expect("commit 5");
        let delta5 = reader
            .read_slot_image_delta(meta5.slot_idx as usize)
            .expect("read delta 5")
            .expect("cleared delta");
        assert_eq!(delta5.page_count, 0);
        assert!(delta5.updates.is_empty());
    }
}
