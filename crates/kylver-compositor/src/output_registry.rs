//! Multi-output registry managing Smithay `wl_output` globals, global logical layout rects,
//! cycle-free mirror validation, and gap-free multi-monitor pointer clamping.

use std::{
    collections::{BTreeMap, HashSet},
    time::{Duration, Instant},
};

use kylver_core::{
    CompositorState as CoreState, OutputCoreState, OutputId, OutputInsets, Rect, Size,
};
use kylver_protocol::ipc::OutputSummary;
use smithay::{
    output::{Mode as OutputMode, Output, PhysicalProperties, Scale as OutputScale, Subpixel},
    reexports::wayland_server::{DisplayHandle, backend::GlobalId, protocol::wl_output::WlOutput},
    utils::{Logical, Point},
};

use crate::{
    monitors::{
        PendingOutputChange, is_internal_connector, logical_output_size,
        transform_from_quarter_turns,
    },
    state::KylverState,
};

/// Grace period between `disable_global` (`wl_registry.global_remove`) and `remove_global` so
/// clients with an in-flight `wl_registry.bind` are never disconnected with a protocol error.
const GLOBAL_REAP_GRACE: Duration = Duration::from_secs(5);

/// Compositor-side state for a single registered Wayland/DRM display output.
pub struct ManagedOutput {
    /// Stable monotonic compositor-assigned identifier (`1..`, never reused within a session).
    pub id: OutputId,
    /// Smithay `wl_output` / `xdg_output` handle.
    pub wl_output: Output,
    /// Registered Wayland global handle (`None` while the output is disabled or mirroring another
    /// output).
    pub global: Option<GlobalId>,
    /// Rich output summary synchronized to snapshots, IPC, and protocol clients.
    pub info: OutputSummary,
    /// Global logical bounding rectangle `(x, y, logical_w, logical_h)` in compositor space.
    pub logical_rect: Rect,
    /// Target output identifier being mirrored when mirror mode is active.
    pub mirror_of: Option<OutputId>,
    /// Whether this output is enabled and participating in the active desktop layout.
    pub enabled: bool,
    /// Queued live reconfiguration awaiting hardware backend application (`drm` / `nested`).
    pub pending_change: Option<PendingOutputChange>,
}

impl ManagedOutput {
    /// Returns `true` when this output is enabled and not mirroring another output, meaning it
    /// owns an independent active workspace and participates in layout and pointer space.
    #[must_use]
    pub const fn is_independent(&self) -> bool {
        self.enabled && self.mirror_of.is_none()
    }

    /// Returns the integer logical dimensions `(width, height)` of this output (clamped `>= 1`).
    #[must_use]
    pub fn logical_size(&self) -> Size {
        Size::new(
            (self.logical_rect.width.round() as i32).max(1),
            (self.logical_rect.height.round() as i32).max(1),
        )
    }

    /// Projects this managed output into a pure [`OutputCoreState`] for [`CoreState`] reducer
    /// synchronization.
    #[must_use]
    pub fn to_core_state(
        &self,
        active_workspace: u32,
        prev_workspace: u32,
        insets: OutputInsets,
    ) -> OutputCoreState {
        OutputCoreState {
            id: self.id,
            name: self.info.name.clone(),
            logical_rect: self.logical_rect,
            scale_120: self.info.scale_120.max(60),
            transform: self.info.transform % 4,
            insets: insets.clamped(),
            active_workspace: active_workspace.max(1),
            prev_workspace: prev_workspace.max(1),
            mirror_of: self.mirror_of,
            enabled: self.enabled,
        }
    }
}

/// Registry owning all connected Wayland/DRM outputs keyed by monotonic [`OutputId`].
#[derive(Default)]
pub struct OutputRegistry {
    next_id: u32,
    outputs: BTreeMap<OutputId, ManagedOutput>,
    retired_globals: Vec<(Instant, GlobalId)>,
}

impl OutputRegistry {
    /// Creates an empty [`OutputRegistry`] whose first allocated identifier will be
    /// [`OutputId::DEFAULT`] (`OutputId(1)`).
    #[must_use]
    pub const fn new() -> Self {
        Self {
            next_id: 1,
            outputs: BTreeMap::new(),
            retired_globals: Vec::new(),
        }
    }

    /// Registers a new output, publishes its `wl_output` global when enabled and independent
    /// (not mirroring another output), and returns its stable [`OutputId`].
    pub fn register_output(&mut self, dh: &DisplayHandle, info: OutputSummary) -> OutputId {
        self.reap_retired_globals(dh, GLOBAL_REAP_GRACE);
        let id = self.allocate_id();
        let mut normalized = normalize_output_summary(info);

        // Resolve and validate optional initial `mirror_of` against existing outputs.
        let mirror_of = normalized
            .mirror_of
            .as_deref()
            .and_then(|target| self.validate_mirror_target(id, target).ok());
        normalized.mirror_of =
            mirror_of.and_then(|tid| self.outputs.get(&tid).map(|t| t.info.name.clone()));

        let is_independent = normalized.enabled && mirror_of.is_none();
        let wl_output = create_smithay_output(&normalized);
        let global = is_independent.then(|| wl_output.create_global::<KylverState>(dh));
        let logical_rect = compute_logical_rect(&normalized);
        let enabled = normalized.enabled;

        self.outputs.insert(
            id,
            ManagedOutput {
                id,
                wl_output,
                global,
                info: normalized,
                logical_rect,
                mirror_of,
                enabled,
                pending_change: None,
            },
        );
        id
    }

    /// Removes output `id`, disables its `wl_output` global (emitting `wl_registry.global_remove`
    /// while safely tolerating in-flight client binds), and clears `mirror_of` on any remaining
    /// outputs that mirrored `id` (publishing their `wl_output` globals when they become
    /// independent).
    ///
    /// Returns the removed [`ManagedOutput`] alongside the list of [`OutputId`]s whose mirror
    /// target was cleared.
    pub fn remove_output(
        &mut self,
        dh: &DisplayHandle,
        id: OutputId,
    ) -> Option<(ManagedOutput, Vec<OutputId>)> {
        self.reap_retired_globals(dh, GLOBAL_REAP_GRACE);
        let mut removed = self.outputs.remove(&id)?;
        if let Some(global) = removed.global.take() {
            self.retire_global(dh, global);
        }

        let mut unmirrored = Vec::new();
        for other in self.outputs.values_mut() {
            if other.mirror_of == Some(id) {
                other.mirror_of = None;
                other.info.mirror_of = None;
                if other.is_independent() && other.global.is_none() {
                    other.wl_output = create_smithay_output(&other.info);
                    other.global = Some(other.wl_output.create_global::<KylverState>(dh));
                }
                unmirrored.push(other.id);
            }
        }

        Some((removed, unmirrored))
    }

    fn validate_output_update(
        &self,
        id: OutputId,
        info: OutputSummary,
    ) -> Result<ValidatedOutputUpdate, String> {
        let Some(managed) = self.outputs.get(&id) else {
            return Err(format!("unknown output id {}", id.0));
        };

        let normalized = normalize_output_summary(info);
        let mirror_of = if let Some(ref target_name) = normalized.mirror_of {
            let target_id = self.validate_mirror_target(id, target_name)?;
            Some(target_id)
        } else {
            None
        };

        let will_be_independent = normalized.enabled && mirror_of.is_none();
        if !will_be_independent && !self.has_other_independent_output(id) {
            if !normalized.enabled {
                return Err("cannot disable the last active monitor".to_owned());
            }
            return Err("cannot mirror the last independent monitor".to_owned());
        }

        let name_changed = managed.info.name != normalized.name;
        let will_retire_global = managed.global.is_some() && (name_changed || !will_be_independent);

        Ok(ValidatedOutputUpdate {
            normalized,
            mirror_of,
            will_be_independent,
            name_changed,
            will_retire_global,
        })
    }

    /// Validates a prospective [`Self::update_output`] call and reports whether applying it will
    /// retire an active `wl_output` global (due to disabling, entering mirror mode, or renaming
    /// the connector).
    ///
    /// Callers can use this to emit `wl_surface.leave` for surfaces on the old `wl_output`
    /// strictly before [`Self::update_output`] disables the global and sends
    /// `wl_registry.global_remove`.
    ///
    /// # Errors
    /// Returns the same validation error as [`Self::update_output`] when `info` is invalid.
    pub fn will_retire_global_on_update(
        &self,
        id: OutputId,
        info: &OutputSummary,
    ) -> Result<bool, String> {
        self.validate_output_update(id, info.clone())
            .map(|validated| validated.will_retire_global)
    }

    /// Validates and applies updated metadata/mode/scale/position/transform/mirroring/enabled
    /// state to existing output `id`.
    ///
    /// Returns the updated [`ManagedOutput`] alongside any [`OutputId`]s whose `mirror_of` target
    /// was cleared because `id` was disabled.
    ///
    /// # Errors
    /// Returns a human-readable validation error if `id` is unknown, `mirror_of` targets an
    /// unknown/disabled output or would form a cycle, or disabling/mirroring `id` would leave no
    /// independent enabled outputs.
    pub fn update_output(
        &mut self,
        dh: &DisplayHandle,
        id: OutputId,
        info: OutputSummary,
    ) -> Result<(&ManagedOutput, Vec<OutputId>), String> {
        self.reap_retired_globals(dh, GLOBAL_REAP_GRACE);
        let ValidatedOutputUpdate {
            mut normalized,
            mirror_of,
            will_be_independent,
            name_changed,
            ..
        } = self.validate_output_update(id, info)?;

        let mut retired_global = None;
        {
            let Some(managed) = self.outputs.get_mut(&id) else {
                return Err(format!("unknown output id {}", id.0));
            };

            // Keep the existing Smithay `Output` and `wl_output` global only while an already-
            // published independent output stays independent under the same connector name.
            // Otherwise (rename, disable, mirror, re-enable, or unmirror), retire any active
            // global and allocate a fresh Smithay `Output` so clients still holding an unreleased
            // `wl_output` bound to a removed global never receive further `wl_output` or
            // `wl_surface.enter` events on that dead object.
            let keep_existing_global =
                !name_changed && managed.global.is_some() && will_be_independent;
            if keep_existing_global {
                apply_summary_to_smithay_output(&managed.wl_output, &normalized);
            } else {
                retired_global = managed.global.take();
                managed.wl_output = create_smithay_output(&normalized);
                if will_be_independent {
                    managed.global = Some(managed.wl_output.create_global::<KylverState>(dh));
                }
            }
        }
        if let Some(old_global) = retired_global {
            self.retire_global(dh, old_global);
        }

        normalized.mirror_of = mirror_of
            .and_then(|tid| self.outputs.get(&tid).map(|t| t.info.name.clone()))
            .or(normalized.mirror_of);

        let new_name = normalized.name.clone();
        let new_enabled = normalized.enabled;
        let logical_rect = compute_logical_rect(&normalized);
        let Some(managed) = self.outputs.get_mut(&id) else {
            return Err(format!("unknown output id {}", id.0));
        };
        managed.logical_rect = logical_rect;
        managed.mirror_of = mirror_of;
        managed.enabled = new_enabled;
        managed.info = normalized;

        // If this output was disabled, clear any mirrors targeting it so they do not point to a
        // disabled head (publishing their `wl_output` globals on fresh Smithay `Output`s once they
        // become independent); otherwise keep mirrored connector names in sync if `id` was renamed.
        let mut unmirrored = Vec::new();
        if !new_enabled {
            for other in self.outputs.values_mut() {
                if other.mirror_of == Some(id) {
                    other.mirror_of = None;
                    other.info.mirror_of = None;
                    if other.is_independent() && other.global.is_none() {
                        other.wl_output = create_smithay_output(&other.info);
                        other.global = Some(other.wl_output.create_global::<KylverState>(dh));
                    }
                    unmirrored.push(other.id);
                }
            }
        } else if name_changed {
            for other in self.outputs.values_mut() {
                if other.mirror_of == Some(id) {
                    other.info.mirror_of = Some(new_name.clone());
                }
            }
        }

        self.outputs
            .get(&id)
            .map(|out| (out, unmirrored))
            .ok_or_else(|| format!("unknown output id {}", id.0))
    }

    /// Destroys previously disabled `wl_output` globals that have aged past `grace_period`.
    pub fn reap_retired_globals(&mut self, dh: &DisplayHandle, grace_period: Duration) {
        let now = Instant::now();
        self.retired_globals.retain(|(retired_at, global)| {
            if now.saturating_duration_since(*retired_at) >= grace_period {
                dh.remove_global::<KylverState>(global.clone());
                false
            } else {
                true
            }
        });
    }

    /// Returns the number of disabled `wl_output` globals awaiting grace-period reaping.
    #[must_use]
    pub fn retired_global_count(&self) -> usize {
        self.retired_globals.len()
    }

    fn retire_global(&mut self, dh: &DisplayHandle, global: GlobalId) {
        dh.disable_global::<KylverState>(global.clone());
        self.retired_globals.push((Instant::now(), global));
    }

    /// Validates that `source_id` may legally mirror connector `target_name` (target must exist,
    /// be enabled, not be `source_id`, and not form a mirror cycle such as `A -> B -> A`).
    ///
    /// # Errors
    /// Returns a descriptive error string when the target is missing, disabled, or cyclic.
    pub fn validate_mirror_target(
        &self,
        source_id: OutputId,
        target_name: &str,
    ) -> Result<OutputId, String> {
        let trimmed = target_name.trim();
        let Some(target) = self.output_by_name(trimmed) else {
            let connected = self.connected_names().join(", ");
            return Err(format!(
                "unknown mirror target `{trimmed}` (connected: {connected})"
            ));
        };
        if target.id == source_id {
            return Err(format!("monitor `{trimmed}` cannot mirror itself"));
        }
        if !target.enabled {
            return Err(format!("cannot mirror disabled monitor `{trimmed}`"));
        }

        // Walk the existing mirror chain starting at `target.id` to reject `A -> B -> A` and
        // longer cycles.
        let mut visited = HashSet::new();
        visited.insert(source_id);
        let mut cursor = Some(target.id);
        while let Some(cur_id) = cursor {
            if !visited.insert(cur_id) {
                return Err(format!(
                    "mirror_of cycle detected involving monitor `{trimmed}`"
                ));
            }
            let Some(cur) = self.outputs.get(&cur_id) else {
                break;
            };
            if !cur.enabled {
                return Err(format!(
                    "mirror_of chain leads to disabled monitor `{}`",
                    cur.info.name
                ));
            }
            cursor = cur.mirror_of;
        }

        Ok(target.id)
    }

    /// Returns the number of currently enabled, non-mirrored independent outputs.
    #[must_use]
    pub fn independent_output_count(&self) -> usize {
        self.outputs
            .values()
            .filter(|out| out.is_independent())
            .count()
    }

    /// Returns `true` when at least one independent enabled output other than `excluding` exists.
    #[must_use]
    pub fn has_other_independent_output(&self, excluding: OutputId) -> bool {
        self.outputs
            .values()
            .any(|out| out.id != excluding && out.is_independent())
    }

    /// Returns `true` when output `id` can be safely disabled without leaving zero active outputs.
    #[must_use]
    pub fn can_disable_output(&self, id: OutputId) -> bool {
        self.has_other_independent_output(id)
    }

    /// Looks up a managed output by [`OutputId`].
    #[must_use]
    pub fn get(&self, id: OutputId) -> Option<&ManagedOutput> {
        self.outputs.get(&id)
    }

    /// Looks up a mutable managed output by [`OutputId`].
    #[must_use]
    pub fn get_mut(&mut self, id: OutputId) -> Option<&mut ManagedOutput> {
        self.outputs.get_mut(&id)
    }

    /// Looks up a managed output by Wayland connector name (e.g. `"DP-1"`, `"HDMI-A-1"`).
    #[must_use]
    pub fn output_by_name(&self, name: &str) -> Option<&ManagedOutput> {
        let trimmed = name.trim();
        self.outputs.values().find(|out| out.info.name == trimmed)
    }

    /// Looks up a mutable managed output by Wayland connector name.
    #[must_use]
    pub fn output_by_name_mut(&mut self, name: &str) -> Option<&mut ManagedOutput> {
        let trimmed = name.trim();
        self.outputs
            .values_mut()
            .find(|out| out.info.name == trimmed)
    }

    /// Looks up a managed output matching a Smithay [`Output`] handle by object identity so
    /// stale `wl_output` resources from retired globals never alias a re-enabled output.
    #[must_use]
    pub fn output_by_wl_output(&self, wl_output: &Output) -> Option<&ManagedOutput> {
        self.outputs
            .values()
            .find(|out| out.wl_output == *wl_output)
    }

    /// Looks up a managed output from a client `wl_output` protocol resource.
    #[must_use]
    pub fn output_by_resource(&self, resource: &WlOutput) -> Option<&ManagedOutput> {
        let wl_out = Output::from_resource(resource)?;
        self.output_by_wl_output(&wl_out)
    }

    /// Returns the primary output (lowest [`OutputId`] that is enabled and non-mirrored, falling
    /// back to any enabled output or the first registered output).
    #[must_use]
    pub fn primary_output(&self) -> Option<&ManagedOutput> {
        self.outputs
            .values()
            .find(|out| out.is_independent())
            .or_else(|| self.outputs.values().find(|out| out.enabled))
            .or_else(|| self.outputs.values().next())
    }

    /// Returns the independent enabled output whose global logical rectangle contains `pt`.
    #[must_use]
    pub fn output_at_point(&self, pt: Point<f64, Logical>) -> Option<&ManagedOutput> {
        self.outputs
            .values()
            .find(|out| out.is_independent() && rect_contains_point(out.logical_rect, pt))
    }

    /// Clamps logical pointer position `pos` (moving from `prev_pos`) onto the union of
    /// non-mirrored enabled output rectangles, sliding smoothly along edges instead of teleporting
    /// across gaps between offset monitors.
    #[must_use]
    pub fn clamp_pointer_to_outputs(
        &self,
        pos: Point<f64, Logical>,
        prev_pos: Point<f64, Logical>,
    ) -> Point<f64, Logical> {
        let rects: Vec<Rect> = self
            .outputs
            .values()
            .filter(|out| out.is_independent())
            .map(|out| out.logical_rect)
            .collect();
        clamp_pointer_to_rects(&rects, pos, prev_pos)
    }

    /// Returns the combined global logical bounding rectangle spanning all independent enabled
    /// outputs, or `None` when no independent outputs are registered.
    #[must_use]
    pub fn independent_bounding_rect(&self) -> Option<Rect> {
        let mut iter = self
            .outputs
            .values()
            .filter(|out| out.is_independent())
            .map(|out| out.logical_rect);
        let first = iter.next()?;
        let mut min_x = first.x;
        let mut min_y = first.y;
        let mut max_x = first.x + first.width.max(1.0);
        let mut max_y = first.y + first.height.max(1.0);
        for r in iter {
            min_x = min_x.min(r.x);
            min_y = min_y.min(r.y);
            max_x = max_x.max(r.x + r.width.max(1.0));
            max_y = max_y.max(r.y + r.height.max(1.0));
        }
        Some(Rect::new(
            min_x,
            min_y,
            (max_x - min_x).max(1.0),
            (max_y - min_y).max(1.0),
        ))
    }

    /// Computes a default `(x, y)` logical placement directly to the right of the rightmost
    /// independent enabled output (or `(0, 0)` when no independent outputs exist).
    #[must_use]
    pub fn auto_place_origin(&self) -> (i32, i32) {
        let max_right = self
            .outputs
            .values()
            .filter(|out| out.is_independent())
            .map(|out| (out.logical_rect.x + out.logical_rect.width).round() as i32)
            .max()
            .unwrap_or(0);
        (max_right, 0)
    }

    /// Returns an iterator over all registered outputs ordered by [`OutputId`].
    pub fn iter(&self) -> impl Iterator<Item = &ManagedOutput> {
        self.outputs.values()
    }

    /// Returns a mutable iterator over all registered outputs ordered by [`OutputId`].
    pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut ManagedOutput> {
        self.outputs.values_mut()
    }

    /// Returns the total number of registered outputs (enabled and disabled).
    #[must_use]
    pub fn len(&self) -> usize {
        self.outputs.len()
    }

    /// Returns `true` when no outputs are registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.outputs.is_empty()
    }

    /// Returns all connected connector names sorted deterministically by `(x, y, name)`.
    #[must_use]
    pub fn connected_names(&self) -> Vec<String> {
        let mut entries: Vec<(i32, i32, String)> = self
            .outputs
            .values()
            .map(|out| (out.info.x, out.info.y, out.info.name.clone()))
            .collect();
        entries.sort();
        entries.into_iter().map(|(_, _, name)| name).collect()
    }

    /// Builds [`OutputSummary`] entries for all registered outputs with live `focused` and
    /// `active_workspace` state from `core`, sorted deterministically by `(x, y, name)`.
    #[must_use]
    pub fn ordered_summaries(&self, focused_id: OutputId, core: &CoreState) -> Vec<OutputSummary> {
        let mut summaries: Vec<OutputSummary> = self
            .outputs
            .values()
            .map(|out| {
                let mut summary = out.info.clone();
                summary.enabled = out.enabled;
                summary.focused = out.id == focused_id && out.is_independent();
                summary.active_workspace = core
                    .output(out.id)
                    .filter(|o| o.is_independent())
                    .map_or(0, |o| o.active_workspace);
                summary
            })
            .collect();
        summaries.sort_by(|a, b| (a.x, a.y, a.name.as_str()).cmp(&(b.x, b.y, b.name.as_str())));
        summaries
    }

    /// Consumes the first pending [`PendingOutputChange`] across all registered outputs.
    #[must_use]
    pub fn take_pending_change(&mut self) -> Option<PendingOutputChange> {
        for out in self.outputs.values_mut() {
            if let Some(change) = out.pending_change.take() {
                return Some(change);
            }
        }
        None
    }

    /// Consumes a queued [`PendingOutputChange`] for a specific output `id`.
    #[must_use]
    pub fn take_pending_change_for(&mut self, id: OutputId) -> Option<PendingOutputChange> {
        self.outputs.get_mut(&id)?.pending_change.take()
    }

    fn allocate_id(&mut self) -> OutputId {
        let id = OutputId(self.next_id.max(1));
        self.next_id = id.0.saturating_add(1);
        id
    }
}

struct ValidatedOutputUpdate {
    normalized: OutputSummary,
    mirror_of: Option<OutputId>,
    will_be_independent: bool,
    name_changed: bool,
    will_retire_global: bool,
}

/// Pure multi-rectangle pointer clamping with smooth edge-sliding.
///
/// 1. Non-finite (`NaN` / `±Inf`) coordinates in `pos` and `prev_pos` are sanitized against the
///    finite bounding box of `rects` so clamping always produces a finite coordinate on a valid
///    output (replacing `NaN` with finite `prev_pos` or `rects[0]` origin, and clamping `±Inf`
///    just outside the bounding box so ray-segment edge-sliding stays on `prev_pos`'s monitor).
/// 2. If `pos` already lies inside any rectangle in `rects`, returns `pos` unchanged.
/// 3. Otherwise (when `prev_pos` is finite), traces the movement segment `prev_pos -> pos` across
///    all rectangles in `rects` and clamps `pos` onto the last rectangle visited along that
///    segment. This lets fast motion cross shared edges cleanly while keeping cursor movement into
///    dead-zones sliding smoothly along the active monitor's edge without teleporting across gaps.
/// 4. If `prev_pos` is non-finite or outside every rectangle (e.g. after a monitor unplug), clamps
///    `pos` to the nearest point across all rectangles in `rects`.
#[must_use]
pub fn clamp_pointer_to_rects(
    rects: &[Rect],
    pos: Point<f64, Logical>,
    prev_pos: Point<f64, Logical>,
) -> Point<f64, Logical> {
    if rects.is_empty() {
        let sx = if pos.x.is_finite() {
            pos.x
        } else if prev_pos.x.is_finite() {
            prev_pos.x
        } else {
            0.0
        };
        let sy = if pos.y.is_finite() {
            pos.y
        } else if prev_pos.y.is_finite() {
            prev_pos.y
        } else {
            0.0
        };
        return (sx, sy).into();
    }

    let mut min_x = f64::from(rects[0].x);
    let mut min_y = f64::from(rects[0].y);
    let mut max_x = min_x + f64::from(rects[0].width.max(1.0));
    let mut max_y = min_y + f64::from(rects[0].height.max(1.0));
    for &r in &rects[1..] {
        let rx0 = f64::from(r.x);
        let ry0 = f64::from(r.y);
        let rx1 = rx0 + f64::from(r.width.max(1.0));
        let ry1 = ry0 + f64::from(r.height.max(1.0));
        min_x = min_x.min(rx0);
        min_y = min_y.min(ry0);
        max_x = max_x.max(rx1);
        max_y = max_y.max(ry1);
    }

    let sanitize_axis = |v: f64, prev: f64, rect0_origin: f64, lo: f64, hi: f64| -> f64 {
        if v.is_nan() {
            if prev.is_finite() { prev } else { rect0_origin }
        } else if v.is_finite() {
            v
        } else if v.is_sign_positive() {
            hi + 1.0
        } else {
            lo - 1.0
        }
    };

    let pos: Point<f64, Logical> = (
        sanitize_axis(pos.x, prev_pos.x, f64::from(rects[0].x), min_x, max_x),
        sanitize_axis(pos.y, prev_pos.y, f64::from(rects[0].y), min_y, max_y),
    )
        .into();

    // 1. Already inside a valid output rect.
    if rects.iter().any(|&r| rect_contains_point(r, pos)) {
        return pos;
    }

    // 2. Find the last rect visited along the segment `prev_pos -> pos` (only when `prev_pos` is
    //    finite).
    if prev_pos.x.is_finite() && prev_pos.y.is_finite() {
        let mut best_visited: Option<(f64, Rect)> = None;
        for &rect in rects {
            if let Some(t_exit) = segment_last_t_in_rect(prev_pos, pos, rect) {
                let replace = match best_visited {
                    None => true,
                    Some((best_t, _)) => t_exit > best_t,
                };
                if replace {
                    best_visited = Some((t_exit, rect));
                }
            }
        }
        if let Some((_, rect)) = best_visited {
            return clamp_point_to_rect(rect, pos);
        }
    }

    // 3. Fallback when `prev_pos` is non-finite or no longer on any output (e.g. disconnected
    //    head): pick the nearest clamped point across all remaining rects.
    let mut best_point = clamp_point_to_rect(rects[0], pos);
    let mut best_dist_sq = squared_distance(pos, best_point);
    for &rect in &rects[1..] {
        let candidate = clamp_point_to_rect(rect, pos);
        let dist_sq = squared_distance(pos, candidate);
        if dist_sq < best_dist_sq {
            best_dist_sq = dist_sq;
            best_point = candidate;
        }
    }
    best_point
}

fn rect_contains_point(rect: Rect, pt: Point<f64, Logical>) -> bool {
    let x0 = f64::from(rect.x);
    let y0 = f64::from(rect.y);
    let x1 = x0 + f64::from(rect.width.max(1.0));
    let y1 = y0 + f64::from(rect.height.max(1.0));
    pt.x >= x0 && pt.x < x1 && pt.y >= y0 && pt.y < y1
}

fn clamp_point_to_rect(rect: Rect, pt: Point<f64, Logical>) -> Point<f64, Logical> {
    let min_x = f64::from(rect.x);
    let min_y = f64::from(rect.y);
    let max_x = (min_x + f64::from(rect.width.max(1.0)) - 1.0).max(min_x);
    let max_y = (min_y + f64::from(rect.height.max(1.0)) - 1.0).max(min_y);
    let x = if pt.x.is_nan() {
        min_x
    } else {
        pt.x.clamp(min_x, max_x)
    };
    let y = if pt.y.is_nan() {
        min_y
    } else {
        pt.y.clamp(min_y, max_y)
    };
    (x, y).into()
}

fn squared_distance(a: Point<f64, Logical>, b: Point<f64, Logical>) -> f64 {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    dx * dx + dy * dy
}

/// Computes the largest parameter `t_exit` in `[0.0, 1.0]` where segment `p0 -> p1` lies inside
/// the half-open rectangle `rect` (`[x0, x1) × [y0, y1)`), returning `None` if the segment never
/// enters `rect`.
fn segment_last_t_in_rect(
    p0: Point<f64, Logical>,
    p1: Point<f64, Logical>,
    rect: Rect,
) -> Option<f64> {
    let x0 = f64::from(rect.x);
    let y0 = f64::from(rect.y);
    let x1 = x0 + f64::from(rect.width.max(1.0));
    let y1 = y0 + f64::from(rect.height.max(1.0));

    let dx = p1.x - p0.x;
    let dy = p1.y - p0.y;

    let mut t_enter = 0.0_f64;
    let mut t_exit = 1.0_f64;

    if dx.abs() < 1e-12 {
        if p0.x < x0 || p0.x >= x1 {
            return None;
        }
    } else {
        let mut tx0 = (x0 - p0.x) / dx;
        let mut tx1 = (x1 - p0.x) / dx;
        if tx0 > tx1 {
            std::mem::swap(&mut tx0, &mut tx1);
        }
        t_enter = t_enter.max(tx0);
        t_exit = t_exit.min(tx1);
        if t_enter > t_exit {
            return None;
        }
    }

    if dy.abs() < 1e-12 {
        if p0.y < y0 || p0.y >= y1 {
            return None;
        }
    } else {
        let mut ty0 = (y0 - p0.y) / dy;
        let mut ty1 = (y1 - p0.y) / dy;
        if ty0 > ty1 {
            std::mem::swap(&mut ty0, &mut ty1);
        }
        t_enter = t_enter.max(ty0);
        t_exit = t_exit.min(ty1);
        if t_enter > t_exit {
            return None;
        }
    }

    // Verify the midpoint of the clipped segment lies strictly inside the half-open rect so
    // grazing an adjacent rect's open right/bottom edge (`x == x1` or `y == y1`) never registers
    // as entering that adjacent rect.
    let t_mid = 0.5 * (t_enter + t_exit);
    let mid: Point<f64, Logical> = (p0.x + dx * t_mid, p0.y + dy * t_mid).into();
    if rect_contains_point(rect, mid) {
        Some(t_exit)
    } else {
        None
    }
}

fn normalize_output_summary(mut info: OutputSummary) -> OutputSummary {
    info.width = info.width.max(1);
    info.height = info.height.max(1);
    if info.refresh_mhz < 1_000 {
        info.refresh_mhz = 60_000;
    }
    if info.scale_120 == 0 {
        info.scale_120 = 120;
    } else {
        info.scale_120 = info.scale_120.clamp(60, 480);
    }
    info.transform %= 4;
    if info.description.trim().is_empty() {
        info.description = if !info.make.is_empty() && !info.model.is_empty() {
            format!("{} {}", info.make, info.model)
        } else if !info.model.is_empty() {
            info.model.clone()
        } else {
            info.name.clone()
        };
    }
    if !info.internal {
        info.internal = is_internal_connector(&info.name);
    }
    if let Some(ref m) = info.mirror_of
        && m.trim().is_empty()
    {
        info.mirror_of = None;
    }
    info
}

fn compute_logical_rect(info: &OutputSummary) -> Rect {
    let logical = logical_output_size(info.width, info.height, info.scale_120, info.transform);
    Rect::new(
        info.x as f32,
        info.y as f32,
        logical.width.max(1) as f32,
        logical.height.max(1) as f32,
    )
}

fn create_smithay_output(info: &OutputSummary) -> Output {
    let phys_w = i32::try_from(info.physical_width_mm).unwrap_or(0);
    let phys_h = i32::try_from(info.physical_height_mm).unwrap_or(0);
    let wl_output = Output::new(
        info.name.clone(),
        PhysicalProperties {
            size: (phys_w, phys_h).into(),
            subpixel: Subpixel::Unknown,
            make: if info.make.is_empty() {
                "Kylver".to_owned()
            } else {
                info.make.clone()
            },
            model: if info.model.is_empty() {
                info.name.clone()
            } else {
                info.model.clone()
            },
        },
    );
    apply_summary_to_smithay_output(&wl_output, info);
    wl_output
}

fn apply_summary_to_smithay_output(wl_output: &Output, info: &OutputSummary) {
    let phys_w = i32::try_from(info.width.max(1)).unwrap_or(1);
    let phys_h = i32::try_from(info.height.max(1)).unwrap_or(1);
    let refresh = i32::try_from(info.refresh_mhz.max(1_000)).unwrap_or(60_000);
    let scale_f64 = f64::from(info.scale_120.max(60)) / 120.0;
    let transform = transform_from_quarter_turns(info.transform);
    let mode = OutputMode {
        size: (phys_w, phys_h).into(),
        refresh,
    };
    wl_output.change_current_state(
        Some(mode),
        Some(transform),
        Some(OutputScale::Fractional(scale_f64)),
        Some((info.x, info.y).into()),
    );
    wl_output.set_preferred(mode);
}

#[cfg(test)]
mod tests {
    use kylver_core::Size;
    use smithay::reexports::wayland_server::Display;

    use super::*;

    fn summary(name: &str, x: i32, y: i32, w: u32, h: u32) -> OutputSummary {
        OutputSummary {
            name: name.to_owned(),
            width: w,
            height: h,
            refresh_mhz: 60_000,
            scale_120: 120,
            x,
            y,
            ..OutputSummary::default()
        }
    }

    #[test]
    fn register_lookup_update_and_remove_outputs() {
        let display: Display<KylverState> = Display::new().expect("display");
        let dh = display.handle();
        let mut reg = OutputRegistry::new();

        let id1 = reg.register_output(&dh, summary("DP-1", 0, 0, 2560, 1440));
        let id2 = reg.register_output(&dh, summary("HDMI-A-1", 2560, 360, 1920, 1080));
        assert_eq!(id1, OutputId(1));
        assert_eq!(id2, OutputId(2));
        assert_eq!(reg.len(), 2);
        assert_eq!(reg.primary_output().map(|o| o.id), Some(id1));
        assert_eq!(reg.output_by_name("HDMI-A-1").map(|o| o.id), Some(id2));
        assert_eq!(
            reg.output_at_point((100.0, 100.0).into()).map(|o| o.id),
            Some(id1)
        );
        assert_eq!(
            reg.output_at_point((3000.0, 500.0).into()).map(|o| o.id),
            Some(id2)
        );
        // Dead zone above bottom-aligned right monitor returns None.
        assert!(reg.output_at_point((3000.0, 100.0).into()).is_none());

        // Auto-place puts a third monitor right of HDMI-A-1 (2560 + 1920 = 4480).
        assert_eq!(reg.auto_place_origin(), (4480, 0));

        // Remove DP-1: HDMI-A-1 becomes primary.
        let (removed, unmirrored) = reg.remove_output(&dh, id1).expect("removed DP-1");
        assert_eq!(removed.id, id1);
        assert!(unmirrored.is_empty());
        assert_eq!(reg.primary_output().map(|o| o.id), Some(id2));
    }

    #[test]
    fn validates_mirror_targets_against_self_cycles_missing_and_disabled() {
        let display: Display<KylverState> = Display::new().expect("display");
        let dh = display.handle();
        let mut reg = OutputRegistry::new();

        let a = reg.register_output(&dh, summary("DP-1", 0, 0, 2560, 1440));
        let b = reg.register_output(&dh, summary("DP-2", 2560, 0, 1920, 1080));
        let c = reg.register_output(&dh, summary("HDMI-A-1", 4480, 0, 1920, 1080));

        // Self-mirror rejected.
        assert!(reg.validate_mirror_target(a, "DP-1").is_err());
        // Unknown target rejected.
        assert!(reg.validate_mirror_target(a, "VGA-9").is_err());

        // Valid B -> A mirror accepted.
        let mut b_info = reg.get(b).expect("b").info.clone();
        b_info.mirror_of = Some("DP-1".to_owned());
        reg.update_output(&dh, b, b_info)
            .expect("B mirroring A must succeed");
        assert_eq!(reg.get(b).expect("b").mirror_of, Some(a));

        // Direct 2-cycle A -> B -> A rejected.
        assert!(reg.validate_mirror_target(a, "DP-2").is_err());

        // Valid C -> B chain accepted; 3-cycle A -> C -> B -> A rejected.
        let mut c_info = reg.get(c).expect("c").info.clone();
        c_info.mirror_of = Some("DP-2".to_owned());
        reg.update_output(&dh, c, c_info)
            .expect("C mirroring B must succeed");
        assert!(reg.validate_mirror_target(a, "HDMI-A-1").is_err());

        // Cannot disable A while B and C are mirroring A (no other independent outputs left).
        assert!(!reg.can_disable_output(a));
        let mut a_disabled = reg.get(a).expect("a").info.clone();
        a_disabled.enabled = false;
        assert!(reg.update_output(&dh, a, a_disabled).is_err());

        // Removing A clears mirror_of on B.
        let (_, unmirrored) = reg.remove_output(&dh, a).expect("remove a");
        assert_eq!(unmirrored, vec![b]);
        assert_eq!(reg.get(b).expect("b").mirror_of, None);
    }

    #[test]
    fn clamps_pointer_and_slides_smoothly_across_offset_monitors_without_teleporting() {
        // 1440p left monitor + 1080p right monitor aligned at bottom (y=360..1440).
        let left = Rect::new(0.0, 0.0, 2560.0, 1440.0);
        let right = Rect::new(2560.0, 360.0, 1920.0, 1080.0);
        let rects = [left, right];

        // 1. Fast rightward flick from upper-right of left monitor into dead-zone above right
        //    monitor must slide smoothly along left's right edge (never teleport down to y=360).
        let slid_left =
            clamp_pointer_to_rects(&rects, (2800.0, 220.0).into(), (2559.0, 200.0).into());
        assert_eq!(slid_left, (2559.0, 220.0).into());

        // 2. Moving upward from right monitor into dead-zone must slide smoothly along right's
        //    top edge (y=360) without teleporting left onto left monitor.
        let slid_right =
            clamp_pointer_to_rects(&rects, (2900.0, 200.0).into(), (2700.0, 365.0).into());
        assert_eq!(slid_right, (2900.0, 360.0).into());

        // 3. Moving straight up right on right's top-left corner x=2560 must stay on right's edge
        //    and NOT falsely snap onto left's open right edge.
        let corner_up =
            clamp_pointer_to_rects(&rects, (2560.0, 200.0).into(), (2560.0, 360.0).into());
        assert_eq!(corner_up, (2560.0, 360.0).into());

        // 4. Crossing across the shared edge (y >= 360) lands directly inside right monitor.
        let crossed =
            clamp_pointer_to_rects(&rects, (2610.0, 600.0).into(), (2550.0, 600.0).into());
        assert_eq!(crossed, (2610.0, 600.0).into());

        // 5. Huge rightward flick from left monitor overshooting right monitor's far edge crosses
        //    through right monitor and clamps cleanly to right monitor's far right edge (4479).
        let overshoot =
            clamp_pointer_to_rects(&rects, (5000.0, 500.0).into(), (2550.0, 500.0).into());
        assert_eq!(overshoot, (4479.0, 500.0).into());

        // 6. When previous position is outside all remaining rects (after monitor unplug), falls
        //    back to nearest clamped point on remaining rect.
        let recovered =
            clamp_pointer_to_rects(&[left], (3100.0, 700.0).into(), (3000.0, 700.0).into());
        assert_eq!(recovered, (2559.0, 700.0).into());
    }

    #[test]
    fn ordered_summaries_sorts_deterministically_by_x_y_name() {
        let display: Display<KylverState> = Display::new().expect("display");
        let dh = display.handle();
        let mut reg = OutputRegistry::new();

        let id1 = reg.register_output(&dh, summary("HDMI-A-1", 2560, 0, 1920, 1080));
        let _id2 = reg.register_output(&dh, summary("DP-2", 0, 1080, 1920, 1080));
        let _id3 = reg.register_output(&dh, summary("DP-1", 0, 0, 2560, 1440));
        let core = CoreState::new(Size::new(2560, 1440));

        let ordered = reg.ordered_summaries(id1, &core);
        let names: Vec<&str> = ordered.iter().map(|o| o.name.as_str()).collect();
        assert_eq!(names, vec!["DP-1", "DP-2", "HDMI-A-1"]);
    }

    #[test]
    fn clamps_non_finite_pointer_coordinates_and_empty_rects_safely() {
        let left = Rect::new(0.0, 0.0, 2560.0, 1440.0);
        let right = Rect::new(2560.0, 360.0, 1920.0, 1080.0);
        let rects = [left, right];

        // 1. NaN pos falls back to finite prev_pos.
        let nan_pos =
            clamp_pointer_to_rects(&rects, (f64::NAN, 200.0).into(), (500.0, 100.0).into());
        assert_eq!(nan_pos, (500.0, 200.0).into());

        // 2. NaN pos AND NaN prev_pos fall back to rects[0] origin cleanly.
        let all_nan = clamp_pointer_to_rects(
            &rects,
            (f64::NAN, f64::NAN).into(),
            (f64::NAN, f64::NAN).into(),
        );
        assert_eq!(all_nan, (0.0, 0.0).into());

        // 3. +Inf X from upper-left of `left` (y=100, above `right`) stays on `left`'s right edge
        //    rather than producing NaN or teleporting down onto `right`.
        let pos_inf_upper =
            clamp_pointer_to_rects(&rects, (f64::INFINITY, 100.0).into(), (500.0, 100.0).into());
        assert_eq!(pos_inf_upper, (2559.0, 100.0).into());

        // 4. -Inf X and -Inf Y clamp cleanly to (0, 0).
        let neg_inf = clamp_pointer_to_rects(
            &rects,
            (f64::NEG_INFINITY, f64::NEG_INFINITY).into(),
            (500.0, 500.0).into(),
        );
        assert_eq!(neg_inf, (0.0, 0.0).into());

        // 5. Non-finite prev_pos skips ray-segment step and clamps to nearest valid rect.
        let inf_prev = clamp_pointer_to_rects(
            &rects,
            (3000.0, 100.0).into(),
            (f64::INFINITY, f64::NAN).into(),
        );
        assert!(inf_prev.x.is_finite() && inf_prev.y.is_finite());
        assert!(rects.iter().any(|&r| rect_contains_point(r, inf_prev)));

        // 6. Empty rects sanitizes non-finite coords to finite values without panicking.
        assert_eq!(
            clamp_pointer_to_rects(&[], (42.0, 84.0).into(), (0.0, 0.0).into()),
            (42.0, 84.0).into()
        );
        assert_eq!(
            clamp_pointer_to_rects(&[], (f64::NAN, f64::INFINITY).into(), (10.0, 20.0).into()),
            (10.0, 20.0).into()
        );
        assert_eq!(
            clamp_pointer_to_rects(
                &[],
                (f64::NAN, f64::NEG_INFINITY).into(),
                (f64::NAN, f64::INFINITY).into(),
            ),
            (0.0, 0.0).into()
        );
    }

    #[test]
    fn reap_retired_globals_destroys_removed_output_globals_after_grace_period() {
        let display: Display<KylverState> = Display::new().expect("display");
        let dh = display.handle();
        let mut reg = OutputRegistry::new();

        let id1 = reg.register_output(&dh, summary("DP-1", 0, 0, 1920, 1080));
        let id2 = reg.register_output(&dh, summary("DP-2", 1920, 0, 1920, 1080));
        assert_eq!(reg.retired_global_count(), 0);

        let _ = reg.remove_output(&dh, id2).expect("remove DP-2");
        assert_eq!(reg.retired_global_count(), 1);

        // Long grace period retains the recently retired global.
        reg.reap_retired_globals(&dh, Duration::from_secs(60));
        assert_eq!(reg.retired_global_count(), 1);

        // Zero grace period immediately reaps and destroys the retired global.
        reg.reap_retired_globals(&dh, Duration::ZERO);
        assert_eq!(reg.retired_global_count(), 0);
        assert!(reg.get(id1).is_some());
    }

    #[test]
    fn disabling_mirrored_target_promotes_mirror_to_independent_with_workspace_in_core_and_registry()
     {
        let display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-mirror-disable-test".to_owned(),
            Size::new(2560, 1440),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");

        // Primary is A (kylver-0, OutputId(1)). Add B (DP-2, mirroring A) and C (HDMI-A-1, independent).
        let id_a = OutputId(1);
        let id_b = state.add_output(OutputSummary {
            name: "DP-2".to_owned(),
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            scale_120: 120,
            x: 2560,
            y: 0,
            mirror_of: Some("kylver-0".to_owned()),
            ..OutputSummary::default()
        });
        let id_c = state.add_output(OutputSummary {
            name: "HDMI-A-1".to_owned(),
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            scale_120: 120,
            x: 4480,
            y: 0,
            ..OutputSummary::default()
        });

        assert_eq!(state.outputs.get(id_b).expect("B").mirror_of, Some(id_a));
        assert!(
            state.outputs.get(id_b).expect("B").global.is_none(),
            "mirrored output B must not publish a wl_output global"
        );
        assert!(
            state.outputs.get(id_a).expect("A").global.is_some(),
            "independent output A must publish a wl_output global"
        );
        assert!(!state.core.output(id_b).expect("core B").is_independent());

        // Renaming A while enabled keeps B's `info.mirror_of` synchronized.
        let mut a_renamed = state.outputs.get(id_a).expect("A").info.clone();
        a_renamed.name = "DP-1".to_owned();
        state
            .reconfigure_output(id_a, a_renamed)
            .expect("rename A to DP-1");
        assert_eq!(
            state
                .outputs
                .get(id_b)
                .expect("B")
                .info
                .mirror_of
                .as_deref(),
            Some("DP-1")
        );
        assert!(
            state.outputs.get(id_b).expect("B").global.is_none(),
            "mirrored output B must keep no wl_output global after target rename"
        );

        // Disable A (C remains independent) -> B must be promoted to independent in BOTH
        // OutputRegistry and CoreState with a valid non-zero active_workspace distinct from C,
        // and immediately publish its `wl_output` global.
        let mut a_disabled = state.outputs.get(id_a).expect("A").info.clone();
        a_disabled.enabled = false;
        state
            .reconfigure_output(id_a, a_disabled)
            .expect("disable mirrored target A");

        let reg_b = state.outputs.get(id_b).expect("registry B");
        assert!(reg_b.is_independent());
        assert_eq!(reg_b.mirror_of, None);
        assert_eq!(reg_b.info.mirror_of, None);
        assert!(
            reg_b.global.is_some(),
            "promoted output B must immediately publish its wl_output global"
        );
        assert!(
            state.outputs.get(id_a).expect("A").global.is_none(),
            "disabled output A must withdraw its wl_output global"
        );

        let core_b = state.core.output(id_b).expect("core B");
        let core_c = state.core.output(id_c).expect("core C");
        assert!(core_b.is_independent());
        assert_eq!(core_b.mirror_of, None);
        assert!(core_b.active_workspace > 0);
        assert_ne!(core_b.active_workspace, core_c.active_workspace);

        let snap_b = state
            .ordered_output_summaries()
            .into_iter()
            .find(|o| o.name == "DP-2")
            .expect("snapshot B");
        assert_eq!(snap_b.mirror_of, None);
        assert_eq!(snap_b.active_workspace, core_b.active_workspace);
    }

    #[test]
    fn mirrored_output_omits_wl_output_global_and_restores_on_unmirror_or_source_loss() {
        let display: Display<KylverState> = Display::new().expect("display");
        let dh = display.handle();
        let mut reg = OutputRegistry::new();

        // 1. Register independent A and initially-mirrored B -> only A publishes a global.
        let a = reg.register_output(&dh, summary("DP-1", 0, 0, 2560, 1440));
        let mut b_init = summary("HDMI-A-1", 2560, 0, 1920, 1080);
        b_init.mirror_of = Some("DP-1".to_owned());
        let b = reg.register_output(&dh, b_init);

        assert!(reg.get(a).expect("A").global.is_some());
        assert!(
            reg.get(b).expect("B").global.is_none(),
            "registering mirrored output B must omit its wl_output global"
        );
        assert_eq!(reg.retired_global_count(), 0);

        // Management/IPC summaries still expose B with its mirror_of metadata.
        let core = CoreState::new(Size::new(2560, 1440));
        let summaries = reg.ordered_summaries(a, &core);
        let b_sum = summaries
            .iter()
            .find(|o| o.name == "HDMI-A-1")
            .expect("B must remain visible in ordered_summaries");
        assert_eq!(b_sum.mirror_of.as_deref(), Some("DP-1"));
        assert!(b_sum.enabled);

        // Renaming a mirrored output keeps its global omitted.
        let mut b_renamed = reg.get(b).expect("B").info.clone();
        b_renamed.name = "HDMI-A-2".to_owned();
        reg.update_output(&dh, b, b_renamed)
            .expect("rename mirrored B");
        assert!(
            reg.get(b).expect("B").global.is_none(),
            "renaming mirrored output B must not publish a wl_output global"
        );

        // 2. Unmirror B -> immediately publishes its wl_output global.
        let mut b_unmirrored = reg.get(b).expect("B").info.clone();
        b_unmirrored.mirror_of = None;
        reg.update_output(&dh, b, b_unmirrored).expect("unmirror B");
        assert!(
            reg.get(b).expect("B").global.is_some(),
            "unmirroring B must publish its wl_output global"
        );

        // 3. Re-mirror B onto A -> retires B's wl_output global.
        let mut b_remirrored = reg.get(b).expect("B").info.clone();
        b_remirrored.mirror_of = Some("DP-1".to_owned());
        reg.update_output(&dh, b, b_remirrored)
            .expect("re-mirror B onto A");
        assert!(
            reg.get(b).expect("B").global.is_none(),
            "transitioning B into mirror mode must withdraw its wl_output global"
        );
        assert_eq!(reg.retired_global_count(), 1);

        // Also register C mirroring B (chain C -> B -> A) and disabled D mirroring A.
        let mut c_init = summary("DP-2", 4480, 0, 1920, 1080);
        c_init.mirror_of = Some("HDMI-A-2".to_owned());
        let c = reg.register_output(&dh, c_init);
        let mut d_init = summary("DP-3", 6400, 0, 1920, 1080);
        d_init.enabled = false;
        d_init.mirror_of = Some("DP-1".to_owned());
        let d = reg.register_output(&dh, d_init);
        assert!(reg.get(c).expect("C").global.is_none());
        assert!(reg.get(d).expect("D").global.is_none());

        // 4. Removing mirror source A unmirrors B (restoring B's global) and clears D's mirror_of
        //    WITHOUT publishing a global for disabled D; C stays mirrored to B with no global.
        let (_, unmirrored) = reg.remove_output(&dh, a).expect("remove A");
        assert!(unmirrored.contains(&b));
        assert!(unmirrored.contains(&d));
        assert!(
            reg.get(b).expect("B").global.is_some(),
            "removing mirror source A must restore B's wl_output global"
        );
        assert!(
            reg.get(c).expect("C").global.is_none(),
            "second-hop mirror C (still mirroring B) must keep no wl_output global"
        );
        assert!(
            reg.get(d).expect("D").global.is_none(),
            "disabled output D must not gain a wl_output global when mirror source A is removed"
        );
    }

    #[test]
    fn move_window_to_output_action_updates_wl_output_enter_and_leave() {
        use std::{collections::HashMap, os::unix::net::UnixStream, sync::Arc};

        use kylver_core::Action;
        use wayland_client::{
            Connection, Dispatch, Proxy, QueueHandle,
            protocol::{wl_compositor, wl_output, wl_registry, wl_surface},
        };
        use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

        use crate::state::ClientState;

        #[derive(Default)]
        struct OutputMembershipClient {
            compositor: Option<wl_compositor::WlCompositor>,
            wm_base: Option<xdg_wm_base::XdgWmBase>,
            output_names_by_obj: HashMap<wayland_client::backend::ObjectId, String>,
            entered_outputs: Vec<String>,
            left_outputs: Vec<String>,
        }

        impl Dispatch<wl_registry::WlRegistry, ()> for OutputMembershipClient {
            fn event(
                state: &mut Self,
                registry: &wl_registry::WlRegistry,
                event: wl_registry::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = event
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor = Some(registry.bind(name, version.min(6), qh, ()));
                        }
                        "xdg_wm_base" => {
                            state.wm_base = Some(registry.bind(name, version.min(6), qh, ()));
                        }
                        "wl_output" => {
                            let _out: wl_output::WlOutput =
                                registry.bind(name, version.min(4), qh, ());
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<wl_compositor::WlCompositor, ()> for OutputMembershipClient {
            fn event(
                _: &mut Self,
                _: &wl_compositor::WlCompositor,
                _: wl_compositor::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_output::WlOutput, ()> for OutputMembershipClient {
            fn event(
                state: &mut Self,
                proxy: &wl_output::WlOutput,
                event: wl_output::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let wl_output::Event::Name { name } = event {
                    state.output_names_by_obj.insert(proxy.id(), name);
                }
            }
        }
        impl Dispatch<wl_surface::WlSurface, ()> for OutputMembershipClient {
            fn event(
                state: &mut Self,
                _: &wl_surface::WlSurface,
                event: wl_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                match event {
                    wl_surface::Event::Enter { output } => {
                        if let Some(name) = state.output_names_by_obj.get(&output.id()).cloned() {
                            state.entered_outputs.push(name);
                        }
                    }
                    wl_surface::Event::Leave { output } => {
                        if let Some(name) = state.output_names_by_obj.get(&output.id()).cloned() {
                            state.left_outputs.push(name);
                        }
                    }
                    _ => {}
                }
            }
        }
        impl Dispatch<xdg_wm_base::XdgWmBase, ()> for OutputMembershipClient {
            fn event(
                _: &mut Self,
                wm_base: &xdg_wm_base::XdgWmBase,
                event: xdg_wm_base::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = event {
                    wm_base.pong(serial);
                }
            }
        }
        impl Dispatch<xdg_surface::XdgSurface, ()> for OutputMembershipClient {
            fn event(
                _: &mut Self,
                xdg_surf: &xdg_surface::XdgSurface,
                event: xdg_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = event {
                    xdg_surf.ack_configure(serial);
                }
            }
        }
        impl Dispatch<xdg_toplevel::XdgToplevel, ()> for OutputMembershipClient {
            fn event(
                _: &mut Self,
                _: &xdg_toplevel::XdgToplevel,
                _: xdg_toplevel::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-move-output-membership-test".to_owned(),
            Size::new(1440, 900),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");
        let out2_id = state.add_output(summary("DP-2", 1440, 0, 1920, 1080));

        let (server_sock, client_sock) = UnixStream::pair().expect("socket pair");
        let _srv = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert client");

        let conn = Connection::from_socket(client_sock).expect("connect");
        let mut queue = conn.new_event_queue::<OutputMembershipClient>();
        let qh = queue.handle();
        let mut client = OutputMembershipClient::default();
        let _reg = conn.display().get_registry(&qh, ());

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    queue: &mut wayland_client::EventQueue<OutputMembershipClient>,
                    client: &mut OutputMembershipClient| {
            for _ in 0..5 {
                let _ = conn.flush();
                display.dispatch_clients(state).expect("dispatch server");
                display.flush_clients().expect("flush server");
                if let Some(guard) = queue.prepare_read() {
                    let _ = guard.read();
                }
                queue.dispatch_pending(client).expect("dispatch client");
            }
        };

        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        assert_eq!(client.output_names_by_obj.len(), 2);

        let comp = client.compositor.clone().expect("compositor");
        let wm = client.wm_base.clone().expect("wm_base");
        let surf = comp.create_surface(&qh, ());
        let xdg = wm.get_xdg_surface(&surf, &qh, ());
        let _top = xdg.get_toplevel(&qh, ());
        surf.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        let win_id = *state.windows.keys().next().expect("window registered");
        assert!(
            client.entered_outputs.iter().any(|n| n == "kylver-0"),
            "window must initially enter kylver-0: {:?}",
            client.entered_outputs
        );
        client.entered_outputs.clear();
        client.left_outputs.clear();

        // Dispatch MoveWindowToOutput -> must emit wl_surface::leave(kylver-0) and enter(DP-2).
        state.dispatch(Action::MoveWindowToOutput {
            window: win_id,
            output: out2_id,
        });
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        assert!(
            client.left_outputs.iter().any(|n| n == "kylver-0"),
            "moving window to DP-2 must leave kylver-0: {:?}",
            client.left_outputs
        );
        assert!(
            client.entered_outputs.iter().any(|n| n == "DP-2"),
            "moving window to DP-2 must enter DP-2: {:?}",
            client.entered_outputs
        );
    }

    #[test]
    fn disabling_or_mirroring_and_reenabling_allocates_fresh_smithay_output_and_rejects_stale_lookup()
     {
        let display: Display<KylverState> = Display::new().expect("display");
        let dh = display.handle();
        let mut reg = OutputRegistry::new();

        let _a = reg.register_output(&dh, summary("DP-1", 0, 0, 1600, 900));
        let b = reg.register_output(&dh, summary("HDMI-A-8", 1600, 0, 1920, 1080));
        let out_initial = reg.get(b).expect("b").wl_output.clone();
        assert_eq!(reg.output_by_wl_output(&out_initial).map(|o| o.id), Some(b));

        // Normal in-place mode/scale update preserves the same Smithay `Output`.
        let mut b_rescaled = reg.get(b).expect("b").info.clone();
        b_rescaled.scale_120 = 180;
        assert!(
            !reg.will_retire_global_on_update(b, &b_rescaled)
                .expect("validate rescale")
        );
        reg.update_output(&dh, b, b_rescaled).expect("rescale b");
        assert_eq!(reg.get(b).expect("b").wl_output, out_initial);

        // Disabling B must retire its global and detach the old Smithay `Output`.
        let mut b_disabled = reg.get(b).expect("b").info.clone();
        b_disabled.enabled = false;
        assert!(
            reg.will_retire_global_on_update(b, &b_disabled)
                .expect("validate disable")
        );
        reg.update_output(&dh, b, b_disabled).expect("disable b");
        assert!(reg.get(b).expect("b").global.is_none());
        assert_ne!(reg.get(b).expect("b").wl_output, out_initial);
        assert!(reg.output_by_wl_output(&out_initial).is_none());

        // Re-enabling B under the same name must publish a fresh Smithay `Output`, and stale
        // lookup with `out_initial` must still return `None`.
        let mut b_reenabled = reg.get(b).expect("b").info.clone();
        b_reenabled.enabled = true;
        reg.update_output(&dh, b, b_reenabled).expect("re-enable b");
        let out_after_reenable = reg.get(b).expect("b").wl_output.clone();
        assert!(reg.get(b).expect("b").global.is_some());
        assert_ne!(out_after_reenable, out_initial);
        assert!(reg.output_by_wl_output(&out_initial).is_none());
        assert_eq!(
            reg.output_by_wl_output(&out_after_reenable).map(|o| o.id),
            Some(b)
        );

        // Mirroring then unmirroring B must likewise replace the Smithay `Output`.
        let mut b_mirrored = reg.get(b).expect("b").info.clone();
        b_mirrored.mirror_of = Some("DP-1".to_owned());
        assert!(
            reg.will_retire_global_on_update(b, &b_mirrored)
                .expect("validate mirror")
        );
        reg.update_output(&dh, b, b_mirrored).expect("mirror b");
        assert!(reg.output_by_wl_output(&out_after_reenable).is_none());

        let mut b_unmirrored = reg.get(b).expect("b").info.clone();
        b_unmirrored.mirror_of = None;
        reg.update_output(&dh, b, b_unmirrored).expect("unmirror b");
        let out_after_unmirror = reg.get(b).expect("b").wl_output.clone();
        assert_ne!(out_after_unmirror, out_after_reenable);
        assert_ne!(out_after_unmirror, out_initial);
        assert!(reg.output_by_wl_output(&out_after_reenable).is_none());
        assert_eq!(
            reg.output_by_wl_output(&out_after_unmirror).map(|o| o.id),
            Some(b)
        );
    }
}
