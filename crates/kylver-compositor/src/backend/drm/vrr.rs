// SPDX-License-Identifier: MIT

//! DRM Variable Refresh Rate (`vrr_capable` / `VRR_ENABLED`) state machine and commit fallback.

use kylver_protocol::ipc::VrrMode;
use smithay::{
    backend::drm::{DrmError, DrmSurface, PlaneState, VrrSupport},
    reexports::drm::control::{Device as ControlDevice, connector, crtc, property},
};
use tracing::debug;

use super::{
    connectors::probe_crtc_vrr_enabled_prop, cursor_plan::is_drm_error_busy, runtime::DrmOutputSlot,
};

/// Pure evaluation inputs determining whether KMS `VRR_ENABLED` should be active for a frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct VrrEvaluationContext {
    pub(super) mode: VrrMode,
    pub(super) vrr_capable: bool,
    pub(super) has_vrr_prop: bool,
    pub(super) output_active: bool,
    pub(super) has_fullscreen_surface: bool,
    pub(super) session_locked: bool,
    pub(super) overview_active: bool,
    pub(super) obscured_by_modal: bool,
    pub(super) workspace_sliding: bool,
    pub(super) has_active_grab: bool,
}

impl VrrEvaluationContext {
    const fn is_hardware_ready(self) -> bool {
        self.output_active && self.vrr_capable && self.has_vrr_prop
    }

    const fn is_fullscreen_unobstructed(self) -> bool {
        self.has_fullscreen_surface
            && !self.session_locked
            && !self.overview_active
            && !self.obscured_by_modal
            && !self.workspace_sliding
            && !self.has_active_grab
    }
}

/// Pure, deterministic VRR activation resolver.
///
/// - `VrrMode::Off` -> always `false`.
/// - `VrrMode::On` -> `true` whenever the output is active, the connector advertises
///   `vrr_capable`, and the CRTC exposes a writable `VRR_ENABLED` property.
/// - `VrrMode::FullscreenOnly` -> `true` only when capable, active, and presenting an eligible
///   fullscreen surface not obscured by session lock, overview, modal panels, workspace slide, or
///   interactive pointer grab.
#[must_use]
pub(super) const fn resolve_desired_vrr(ctx: VrrEvaluationContext) -> bool {
    if !ctx.is_hardware_ready() {
        return false;
    }
    match ctx.mode {
        VrrMode::Off => false,
        VrrMode::On => true,
        VrrMode::FullscreenOnly => ctx.is_fullscreen_unobstructed(),
    }
}

/// Planned atomic KMS VRR transition for the upcoming frame submission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum VrrCommitPlan {
    /// Committed CRTC `VRR_ENABLED` state already matches desired state; no toggle needed.
    Unchanged { active: bool },
    /// Desired `VRR_ENABLED` state differs from committed state (or requires resync after reset).
    Toggle { target: bool, require_modeset: bool },
}

/// Prepared VRR state passed into plane submission so seamless flips and `ALLOW_MODESET` fallback
/// retries keep `DrmVrrController` strictly synchronized with committed KMS state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct PreparedVrrCommit {
    pub(super) target_enabled: bool,
    pub(super) toggled: bool,
    pub(super) require_modeset: bool,
}

/// Inputs for probing a DRM output's VRR capabilities.
#[derive(Debug, Clone, Copy)]
pub(super) struct VrrProbeSpec {
    pub(super) connector: connector::Handle,
    pub(super) crtc: crtc::Handle,
    pub(super) connector_vrr_capable: bool,
    pub(super) mode: VrrMode,
}

/// Options controlling plane submission with VRR fallback.
#[derive(Debug, Clone, Copy)]
pub(super) struct VrrPlaneSubmitOptions {
    pub(super) vrr_commit: PreparedVrrCommit,
    pub(super) first_frame: bool,
}

/// Per-output KMS Variable Refresh Rate (`vrr_capable` / `VRR_ENABLED`) state controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DrmVrrController {
    mode: VrrMode,
    connector_capable: bool,
    vrr_prop: Option<property::Handle>,
    requires_modeset: bool,
    committed_enabled: Option<bool>,
    runtime_disabled_on_error: bool,
    post_flip_idle_cb_ready: bool,
}

impl DrmVrrController {
    pub(super) fn from_parts(
        mode: VrrMode,
        connector_capable: bool,
        vrr_prop: Option<property::Handle>,
        requires_modeset: bool,
    ) -> Self {
        Self {
            mode,
            connector_capable,
            vrr_prop,
            requires_modeset,
            committed_enabled: None,
            runtime_disabled_on_error: false,
            post_flip_idle_cb_ready: false,
        }
    }

    pub(super) fn probe(
        drm: &impl ControlDevice,
        drm_surface: &DrmSurface,
        spec: VrrProbeSpec,
    ) -> Self {
        if drm_surface.is_legacy() {
            return Self::from_parts(spec.mode, false, None, false);
        }
        let vrr_prop = probe_crtc_vrr_enabled_prop(drm, spec.crtc);
        let (surface_capable, requires_modeset) =
            probe_surface_vrr_support(drm_surface, spec.connector, spec.crtc);
        let connector_capable = spec.connector_vrr_capable && surface_capable;
        Self::from_parts(spec.mode, connector_capable, vrr_prop, requires_modeset)
    }

    pub(super) const fn mode(&self) -> VrrMode {
        self.mode
    }

    pub(super) const fn connector_capable(&self) -> bool {
        self.connector_capable
    }

    pub(super) const fn has_vrr_prop(&self) -> bool {
        self.vrr_prop.is_some()
    }

    pub(super) const fn is_capable(&self) -> bool {
        self.connector_capable && self.vrr_prop.is_some()
    }

    pub(super) const fn is_active(&self) -> bool {
        self.is_capable() && matches!(self.committed_enabled, Some(true))
    }

    #[cfg(test)]
    pub(super) const fn runtime_disabled_on_error(&self) -> bool {
        self.runtime_disabled_on_error
    }

    #[cfg(test)]
    pub(super) const fn committed_enabled(&self) -> Option<bool> {
        self.committed_enabled
    }

    #[cfg(test)]
    pub(super) const fn requires_modeset(&self) -> bool {
        self.requires_modeset
    }

    pub(super) const fn post_flip_idle_cb_ready(&self) -> bool {
        self.is_active() && self.post_flip_idle_cb_ready
    }

    pub(super) fn on_vblank(&mut self) {
        self.post_flip_idle_cb_ready = self.is_active();
    }

    pub(super) fn consume_post_flip_idle_cb(&mut self) {
        self.post_flip_idle_cb_ready = false;
    }

    pub(super) fn set_mode(&mut self, mode: VrrMode) {
        if self.mode != mode {
            self.mode = mode;
            self.runtime_disabled_on_error = false;
        }
    }

    pub(super) fn refresh_connector_capable(&mut self, capable: bool, requires_modeset: bool) {
        let was_capable = self.connector_capable;
        self.connector_capable = capable;
        if capable {
            self.requires_modeset |= requires_modeset;
            if !was_capable {
                self.runtime_disabled_on_error = false;
            }
        } else {
            self.post_flip_idle_cb_ready = false;
        }
    }

    pub(super) const fn desired_enabled(&self, ctx: VrrEvaluationContext) -> bool {
        if self.runtime_disabled_on_error {
            return false;
        }
        resolve_desired_vrr(ctx)
    }

    pub(super) const fn plan_commit(&self, desired: bool) -> VrrCommitPlan {
        let effective_desired = desired && self.is_capable() && !self.runtime_disabled_on_error;
        if !self.is_capable() && !matches!(self.committed_enabled, Some(true)) {
            return VrrCommitPlan::Unchanged { active: false };
        }
        match self.committed_enabled {
            Some(current) if current == effective_desired => VrrCommitPlan::Unchanged {
                active: effective_desired,
            },
            _ => VrrCommitPlan::Toggle {
                target: effective_desired,
                require_modeset: self.requires_modeset,
            },
        }
    }

    pub(super) fn mark_committed(&mut self, enabled: bool) {
        let active = enabled && self.is_capable();
        self.committed_enabled = Some(active);
        if !active {
            self.post_flip_idle_cb_ready = false;
        }
    }

    pub(super) fn mark_requires_modeset(&mut self) {
        self.requires_modeset = true;
    }

    pub(super) fn mark_enable_failed(&mut self) {
        self.runtime_disabled_on_error = true;
        self.committed_enabled = Some(false);
        self.post_flip_idle_cb_ready = false;
    }

    pub(super) fn reset_committed_state(&mut self) {
        self.committed_enabled = None;
        self.runtime_disabled_on_error = false;
        self.post_flip_idle_cb_ready = false;
    }
}

fn probe_surface_vrr_support(
    drm_surface: &DrmSurface,
    connector: connector::Handle,
    crtc: crtc::Handle,
) -> (bool, bool) {
    match drm_surface.vrr_supported(connector) {
        Ok(VrrSupport::Supported) => (true, false),
        Ok(VrrSupport::RequiresModeset) => (true, true),
        Ok(VrrSupport::NotSupported) => (false, false),
        Err(err) => {
            debug!(
                ?connector,
                ?crtc,
                error = %err,
                "failed to query DrmSurface VRR support; defaulting to unsupported"
            );
            (false, false)
        }
    }
}

/// Minimal surface commit/VRR abstraction enabling deterministic unit tests of
/// [`prepare_vrr_for_commit`], [`submit_planes_with_vrr_fallback`], and cursor-retry VRR
/// re-preparation without physical DRM hardware.
pub(super) trait DrmVrrSurfaceOps<'a> {
    type Error: std::fmt::Display;

    fn commit_pending(&self) -> bool;
    fn use_vrr(&self, enabled: bool) -> Result<(), Self::Error>;
    fn commit_planes(&self, planes: Vec<PlaneState<'a>>) -> Result<(), Self::Error>;
    fn page_flip_planes(&self, planes: Vec<PlaneState<'a>>) -> Result<(), Self::Error>;
    fn is_busy(err: &Self::Error) -> bool;
}

impl<'a> DrmVrrSurfaceOps<'a> for DrmSurface {
    type Error = DrmError;

    fn commit_pending(&self) -> bool {
        Self::commit_pending(self)
    }

    fn use_vrr(&self, enabled: bool) -> Result<(), Self::Error> {
        Self::use_vrr(self, enabled)
    }

    fn commit_planes(&self, planes: Vec<PlaneState<'a>>) -> Result<(), Self::Error> {
        self.commit(planes, true)
    }

    fn page_flip_planes(&self, planes: Vec<PlaneState<'a>>) -> Result<(), Self::Error> {
        self.page_flip(planes, true)
    }

    fn is_busy(err: &Self::Error) -> bool {
        is_drm_error_busy(err)
    }
}

/// Stages any pending `VRR_ENABLED` transition on `surface` ahead of an atomic KMS flip/commit
/// without breaking presentation if the driver rejects VRR.
pub(super) fn prepare_vrr_for_commit<'a, S: DrmVrrSurfaceOps<'a>>(
    surface: &S,
    connector_name: &str,
    vrr: &mut DrmVrrController,
    desired: bool,
) -> PreparedVrrCommit {
    match vrr.plan_commit(desired) {
        VrrCommitPlan::Unchanged { active } => PreparedVrrCommit {
            target_enabled: active,
            toggled: false,
            require_modeset: false,
        },
        VrrCommitPlan::Toggle {
            target,
            require_modeset,
        } => stage_vrr_toggle(surface, connector_name, vrr, (target, require_modeset)),
    }
}

fn stage_vrr_toggle<'a, S: DrmVrrSurfaceOps<'a>>(
    surface: &S,
    connector_name: &str,
    vrr: &mut DrmVrrController,
    toggle: (bool, bool),
) -> PreparedVrrCommit {
    let (target, require_modeset) = toggle;
    match surface.use_vrr(target) {
        Ok(()) => PreparedVrrCommit {
            target_enabled: target,
            toggled: true,
            require_modeset: require_modeset || surface.commit_pending(),
        },
        Err(err) => {
            debug!(
                connector = %connector_name,
                target_vrr = target,
                error = %err,
                "DRM surface rejected VRR_ENABLED staging; keeping VRR disabled on this mode"
            );
            if target {
                vrr.mark_enable_failed();
            }
            PreparedVrrCommit {
                target_enabled: false,
                toggled: false,
                require_modeset: false,
            }
        }
    }
}

/// Plans a [`PreparedVrrCommit`] purely from [`DrmVrrController`] without calling
/// `DrmSurface::use_vrr()` (used on steady-state HDR frames where `VRR_ENABLED` is committed
/// directly via `rt.drm.atomic_commit`).
#[must_use]
pub(super) const fn plan_hdr_vrr_commit(
    vrr: &DrmVrrController,
    desired: bool,
) -> PreparedVrrCommit {
    match vrr.plan_commit(desired) {
        VrrCommitPlan::Unchanged { active } => PreparedVrrCommit {
            target_enabled: active,
            toggled: false,
            require_modeset: false,
        },
        VrrCommitPlan::Toggle {
            target,
            require_modeset,
        } => PreparedVrrCommit {
            target_enabled: target,
            toggled: true,
            require_modeset,
        },
    }
}

pub(super) fn prepare_slot_vrr_for_commit(
    slot: &mut DrmOutputSlot,
    desired: bool,
) -> PreparedVrrCommit {
    if slot.hdr_enabled {
        return plan_hdr_vrr_commit(&slot.vrr, desired);
    }
    let Some(surface) = slot.drm_surface.as_ref() else {
        return PreparedVrrCommit::default();
    };
    prepare_vrr_for_commit(surface, &slot.name, &mut slot.vrr, desired)
}

/// Submits an atomic KMS plane update with clean VRR fallback:
/// - Uses seamless `page_flip` when no modeset is required.
/// - If a driver rejects a seamless `VRR_ENABLED` toggle without `ALLOW_MODESET`, retries with
///   `commit` (`ALLOW_MODESET`) and remembers `requires_modeset` for future toggles on this CRTC.
/// - If enabling `VRR_ENABLED` fails even with `ALLOW_MODESET`, temporarily disables VRR and
///   retries presentation. Only marks VRR failed (`mark_enable_failed`) when the `VRR_ENABLED=0`
///   fallback succeeds — when it ALSO fails (e.g., cursor/overlay/modifier rejection unrelated to
///   VRR), `runtime_disabled_on_error` is left untouched so subsequent cursor or composited retries
///   cleanly re-stage VRR.
pub(super) fn submit_planes_with_vrr_fallback<'a, S: DrmVrrSurfaceOps<'a>>(
    surface: &S,
    vrr: &mut DrmVrrController,
    opts: VrrPlaneSubmitOptions,
    build_planes: impl Fn() -> Vec<PlaneState<'a>>,
) -> Result<(), S::Error> {
    let use_modeset =
        opts.first_frame || opts.vrr_commit.require_modeset || surface.commit_pending();
    if use_modeset {
        return submit_modeset_with_vrr_fallback(surface, vrr, opts, &build_planes);
    }
    submit_page_flip_with_vrr_fallback(surface, vrr, opts.vrr_commit, &build_planes)
}

fn submit_modeset_with_vrr_fallback<'a, S: DrmVrrSurfaceOps<'a>>(
    surface: &S,
    vrr: &mut DrmVrrController,
    opts: VrrPlaneSubmitOptions,
    build_planes: &impl Fn() -> Vec<PlaneState<'a>>,
) -> Result<(), S::Error> {
    match surface.commit_planes(build_planes()) {
        Ok(()) => {
            vrr.mark_committed(opts.vrr_commit.target_enabled);
            Ok(())
        }
        Err(err) if should_test_vrr_off_after_modeset(&opts.vrr_commit, !S::is_busy(&err)) => {
            debug!(
                error = %err,
                "DRM atomic commit with VRR_ENABLED=1 failed even with ALLOW_MODESET; testing VRR_ENABLED=0 fallback"
            );
            retry_with_vrr_disabled(surface, vrr, opts.first_frame, build_planes)
        }
        Err(err) => Err(err),
    }
}

fn submit_page_flip_with_vrr_fallback<'a, S: DrmVrrSurfaceOps<'a>>(
    surface: &S,
    vrr: &mut DrmVrrController,
    vrr_commit: PreparedVrrCommit,
    build_planes: &impl Fn() -> Vec<PlaneState<'a>>,
) -> Result<(), S::Error> {
    match surface.page_flip_planes(build_planes()) {
        Ok(()) => {
            vrr.mark_committed(vrr_commit.target_enabled);
            Ok(())
        }
        Err(err) if vrr_commit.toggled && !S::is_busy(&err) => {
            debug!(
                target_vrr = vrr_commit.target_enabled,
                error = %err,
                "DRM non-modeset page_flip rejected VRR_ENABLED toggle; retrying with ALLOW_MODESET"
            );
            retry_toggle_with_modeset(surface, vrr, vrr_commit, build_planes)
        }
        Err(err) => Err(err),
    }
}

fn retry_toggle_with_modeset<'a, S: DrmVrrSurfaceOps<'a>>(
    surface: &S,
    vrr: &mut DrmVrrController,
    vrr_commit: PreparedVrrCommit,
    build_planes: &impl Fn() -> Vec<PlaneState<'a>>,
) -> Result<(), S::Error> {
    match surface.commit_planes(build_planes()) {
        Ok(()) => {
            vrr.mark_requires_modeset();
            vrr.mark_committed(vrr_commit.target_enabled);
            Ok(())
        }
        Err(modeset_err) if vrr_commit.target_enabled && !S::is_busy(&modeset_err) => {
            debug!(
                error = %modeset_err,
                "DRM ALLOW_MODESET retry for VRR_ENABLED=1 failed; testing VRR_ENABLED=0 fallback"
            );
            retry_with_vrr_disabled(surface, vrr, false, build_planes)
        }
        Err(modeset_err) => Err(modeset_err),
    }
}

fn retry_with_vrr_disabled<'a, S: DrmVrrSurfaceOps<'a>>(
    surface: &S,
    vrr: &mut DrmVrrController,
    force_commit: bool,
    build_planes: &impl Fn() -> Vec<PlaneState<'a>>,
) -> Result<(), S::Error> {
    let _ = surface.use_vrr(false);
    let fallback_res = if force_commit || surface.commit_pending() {
        surface.commit_planes(build_planes())
    } else {
        surface.page_flip_planes(build_planes())
    };
    if fallback_res.is_ok() {
        vrr.mark_enable_failed();
    }
    fallback_res
}

const fn should_test_vrr_off_after_modeset(vrr_commit: &PreparedVrrCommit, not_busy: bool) -> bool {
    vrr_commit.toggled && vrr_commit.target_enabled && not_busy
}
