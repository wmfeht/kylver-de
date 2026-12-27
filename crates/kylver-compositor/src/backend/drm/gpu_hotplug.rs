// SPDX-License-Identifier: MIT

use std::{collections::HashMap, path::PathBuf, time::Instant};

use smithay::{
    backend::{
        allocator::gbm::GbmDevice,
        drm::{
            DrmDevice, DrmDeviceFd, DrmDeviceNotifier, DrmNode,
            exporter::gbm::GbmFramebufferExporter,
        },
        session::{Session, libseat::LibSeatSession},
        udev::UdevEvent,
    },
    reexports::rustix::fs::OFlags,
    utils::DeviceFd,
};
use tracing::{debug, info, warn};

use super::{
    MAX_CLIENT_FB_CACHE_ENTRIES,
    buffers::ClientFramebufferCache,
    connectors::probe_desktop_connectors_summary,
    event_loop::{arm_gpu_debounce_timer, cancel_gpu_debounce_timer},
    gpu_discovery::{
        DiscoveredGpu, cached_connected_connector_count, discover_gpu_by_path, is_dumb_only_gpu,
    },
    gpu_lifecycle::{
        DesktopConnectorProbe, GpuEffect, GpuEvent, GpuLifecyclePhase, GpuLifecyclePolicy,
        GpuLifecycleState, reduce,
    },
    gpu_state::{
        ActiveDrmGpu, DebounceExpiryInput, DrmGpuLifecycle, DrmGpuMetadata, DrmGpuSlot,
        step_debounce_expiry,
    },
    hdr::validator::{evict_gpu_from_validator_snapshot, refresh_drm_validator_snapshot},
    outputs_multi_gpu::teardown_gpu_outputs_for_removal,
    outputs_reconcile::reconcile_drm_outputs_for_gpu,
    runtime::DrmRuntime,
    session_events::register_drm_notifier_source,
};
use crate::presentation::{DrmAsyncFlipCaps, probe_drm_presentation_clock_id};

pub(super) enum SecondaryOpenOutcome {
    Dormant(DrmGpuSlot),
    Active {
        slot: DrmGpuSlot,
        notifier: DrmDeviceNotifier,
        desktop_count: usize,
        dumb_only: bool,
    },
}

fn dormant_gpu_slot(
    meta: DrmGpuMetadata,
    last_disconnected_at: Option<Instant>,
    suppressed_non_desktop_count: Option<usize>,
) -> DrmGpuSlot {
    DrmGpuSlot {
        meta,
        state: DrmGpuLifecycle::Dormant {
            last_disconnected_at,
            suppressed_non_desktop_count,
        },
    }
}

pub(super) fn build_active_drm_gpu(
    meta: &DrmGpuMetadata,
    drm: DrmDevice,
    drm_fd: DrmDeviceFd,
    dumb_only: bool,
) -> ActiveDrmGpu {
    let gbm = if dumb_only {
        None
    } else {
        GbmDevice::new(drm_fd.clone()).ok()
    };
    let exporter = gbm
        .as_ref()
        .map(|dev| GbmFramebufferExporter::new(dev.clone(), Some(meta.render_node)));
    let async_flip_caps = DrmAsyncFlipCaps::probe(&drm);
    let presentation_clk_id = probe_drm_presentation_clock_id(&drm);
    ActiveDrmGpu {
        transfer_ctx: None,
        presentation_tier: kylver_gpu::CrossGpuPresentationTier::CpuFallback,
        client_fb_cache: ClientFramebufferCache::new(MAX_CLIENT_FB_CACHE_ENTRIES),
        overlay_fb_cache: HashMap::new(),
        exporter,
        gbm,
        drm,
        drm_fd,
        notifier_token: None,
        async_flip_caps,
        presentation_clk_id,
        empty_since: None,
        debounce_timer_token: None,
    }
}

#[derive(Clone, Copy)]
pub(super) struct SecondaryOpenOptions {
    pub(super) allow_dormant_secondary: bool,
    pub(super) skip_when_empty_sysfs: bool,
    pub(super) sysfs_connected_count: usize,
}

impl SecondaryOpenOptions {
    const fn skip_open(self) -> bool {
        self.allow_dormant_secondary
            && self.skip_when_empty_sysfs
            && self.sysfs_connected_count == 0
    }
}

fn probe_close_disposition(
    allow_dormant_secondary: bool,
    desktop_count: usize,
    non_desktop_only: bool,
    sysfs_connected_count: usize,
) -> Option<(Instant, Option<usize>)> {
    let policy = GpuLifecyclePolicy {
        is_primary: false,
        allow_dormant_secondary,
        dormant_teardown_delay: std::time::Duration::ZERO,
    };
    let (_, probe_effects) = reduce(
        GpuLifecycleState {
            policy,
            phase: GpuLifecyclePhase::Dormant {
                last_disconnected_at: None,
                suppressed_non_desktop_count: None,
            },
        },
        GpuEvent::ProbeDesktopConnectors(DesktopConnectorProbe {
            desktop_connector_count: desktop_count,
            non_desktop_only,
            sysfs_connected_count,
            now: Instant::now(),
        }),
    );
    probe_effects.into_iter().find_map(|effect| match effect {
        GpuEffect::CloseBackToDormant {
            disconnected_at,
            suppressed_non_desktop_count,
        } => Some((disconnected_at, suppressed_non_desktop_count)),
        _ => None,
    })
}

fn open_drm_pair(
    session: &mut LibSeatSession,
    card_path: &std::path::Path,
) -> Option<(DrmDevice, DrmDeviceNotifier, DrmDeviceFd)> {
    let fd = match session.open(
        card_path,
        OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK,
    ) {
        Ok(fd) => fd,
        Err(err) => {
            warn!(
                gpu = %card_path.display(),
                error = %err,
                "failed to open secondary DRM device; keeping Dormant"
            );
            return None;
        }
    };
    let drm_fd = DrmDeviceFd::new(DeviceFd::from(fd));
    match DrmDevice::new(drm_fd.clone(), true) {
        Ok((drm, notifier)) => Some((drm, notifier, drm_fd)),
        Err(err) => {
            warn!(
                gpu = %card_path.display(),
                error = %err,
                "failed to initialize secondary DRM device; keeping Dormant"
            );
            None
        }
    }
}

pub(super) fn open_secondary_drm_device(
    session: &mut LibSeatSession,
    meta: DrmGpuMetadata,
    opts: SecondaryOpenOptions,
) -> SecondaryOpenOutcome {
    if opts.skip_open() {
        return SecondaryOpenOutcome::Dormant(dormant_gpu_slot(meta, None, None));
    }
    let Some((drm, notifier, drm_fd)) = open_drm_pair(session, &meta.card_path) else {
        return SecondaryOpenOutcome::Dormant(dormant_gpu_slot(meta, None, None));
    };
    let (desktop_count, non_desktop_only) = probe_desktop_connectors_summary(&drm, true);
    if let Some((disconnected_at, suppressed_non_desktop_count)) = probe_close_disposition(
        opts.allow_dormant_secondary,
        desktop_count,
        non_desktop_only,
        opts.sysfs_connected_count,
    ) {
        info!(
            gpu = %meta.card_path.display(),
            boot_vga = meta.boot_vga,
            non_desktop_only,
            desktop_count,
            suppressed_non_desktop_count,
            "secondary DRM GPU has no desktop connectors; returning to Dormant"
        );
        drop(notifier);
        drop(drm);
        drop(drm_fd);
        return SecondaryOpenOutcome::Dormant(dormant_gpu_slot(
            meta,
            Some(disconnected_at),
            suppressed_non_desktop_count,
        ));
    }
    let has_render_node = meta.render_node != meta.primary_node;
    let dumb_only = is_dumb_only_gpu(has_render_node.then_some(meta.render_node), &meta.driver);
    let active = build_active_drm_gpu(&meta, drm, drm_fd, dumb_only);
    SecondaryOpenOutcome::Active {
        slot: DrmGpuSlot {
            meta,
            state: DrmGpuLifecycle::Active(Box::new(active)),
        },
        notifier,
        desktop_count,
        dumb_only,
    }
}

pub(super) fn open_secondary_startup_gpu(
    session: &mut LibSeatSession,
    gpu: DiscoveredGpu,
    allow_dormant_secondary: bool,
) -> Option<(DrmNode, DrmGpuSlot, Option<DrmDeviceNotifier>)> {
    let primary_node = gpu.primary_node?;
    let render_node = gpu.render_node.unwrap_or(primary_node);
    let card_path = PathBuf::from(&gpu.candidate.card_path);
    let sysfs_count = gpu.candidate.connected_connectors.len();
    let gpu_class = Some(kylver_core::classify_gpu_candidate(&gpu.candidate));
    let meta = DrmGpuMetadata {
        primary_node,
        render_node,
        card_path: card_path.clone(),
        pci_bus_id: gpu.candidate.pci_bus_id,
        driver: gpu.candidate.driver,
        boot_vga: gpu.candidate.boot_vga,
        gpu_class,
    };
    let opts = SecondaryOpenOptions {
        allow_dormant_secondary,
        skip_when_empty_sysfs: true,
        sysfs_connected_count: sysfs_count,
    };
    match open_secondary_drm_device(session, meta, opts) {
        SecondaryOpenOutcome::Dormant(slot) => {
            info!(
                gpu = %card_path.display(),
                driver = %slot.meta.driver,
                boot_vga = slot.meta.boot_vga,
                "registering secondary DRM GPU as Dormant (zero open handles)"
            );
            Some((primary_node, slot, None))
        }
        SecondaryOpenOutcome::Active {
            slot,
            notifier,
            desktop_count,
            dumb_only,
        } => {
            info!(
                gpu = %card_path.display(),
                driver = %slot.meta.driver,
                boot_vga = slot.meta.boot_vga,
                dumb_only,
                desktop_count,
                "opened secondary DRM GPU at startup"
            );
            Some((primary_node, slot, Some(notifier)))
        }
    }
}

pub(super) fn handle_udev_event(rt: &mut DrmRuntime, event: UdevEvent) {
    match event {
        UdevEvent::Changed { device_id } => handle_udev_changed(rt, device_id),
        UdevEvent::Added { device_id, path } => handle_udev_added(rt, device_id, path),
        UdevEvent::Removed { device_id } => handle_udev_removed(rt, device_id),
    }
}

#[derive(Clone, Copy)]
struct GpuEffectContext {
    sysfs_connected_count: usize,
    reconcile_on_open: bool,
}

pub(super) fn handle_gpu_debounce_timeout(rt: &mut DrmRuntime, gpu_node: DrmNode) {
    let policy = rt.gpu_lifecycle_policy(gpu_node);
    let connected_outputs = rt.connected_output_count_for_gpu(gpu_node);
    let Some(active) = rt.gpu_active_mut(gpu_node) else {
        return;
    };
    let (_, effects) = step_debounce_expiry(
        DebounceExpiryInput {
            policy,
            connected_outputs,
            now: Instant::now(),
        },
        &mut active.empty_since,
        &mut active.debounce_timer_token,
    );
    apply_gpu_effects(
        rt,
        gpu_node,
        effects,
        GpuEffectContext {
            sysfs_connected_count: 0,
            reconcile_on_open: true,
        },
    );
}

pub(super) fn wake_dormant_gpus_on_activate(rt: &mut DrmRuntime) {
    for gpu_node in rt.dormant_gpu_nodes() {
        let sysfs_connected_count = rt
            .gpu_meta(gpu_node)
            .map_or(0, |meta| cached_connected_connector_count(&meta.card_path));
        let Some(state) = gpu_lifecycle_state(rt, gpu_node) else {
            continue;
        };
        let (next, effects) = reduce(
            state,
            GpuEvent::SessionActivated {
                sysfs_connected_count,
            },
        );
        store_gpu_lifecycle_phase(rt, gpu_node, next.phase);
        // Defer output reconciliation to `reconcile_and_restore_outputs_on_resume` so
        // `preserve_dpms_off` is honored and newly woken GPUs are probed only once.
        apply_gpu_effects(
            rt,
            gpu_node,
            effects,
            GpuEffectContext {
                sysfs_connected_count,
                reconcile_on_open: false,
            },
        );
    }
}

pub(super) fn notify_secondary_gpu_outputs_reconciled(rt: &mut DrmRuntime, gpu_node: DrmNode) {
    let Some(state) = gpu_lifecycle_state(rt, gpu_node) else {
        return;
    };
    let connected_outputs = rt.connected_output_count_for_gpu(gpu_node);
    let (next, effects) = reduce(
        state,
        GpuEvent::OutputsReconciled {
            connected_outputs,
            now: Instant::now(),
        },
    );
    store_gpu_lifecycle_phase(rt, gpu_node, next.phase);
    for effect in effects {
        match effect {
            GpuEffect::ArmDebounceTimer { delay } => arm_gpu_debounce_timer(rt, gpu_node, delay),
            GpuEffect::CancelDebounceTimer => cancel_gpu_debounce_timer(rt, gpu_node),
            GpuEffect::TeardownToDormant { disconnected_at } => {
                teardown_secondary_gpu_to_dormant(rt, gpu_node, disconnected_at, None);
            }
            _ => {}
        }
    }
}

fn gpu_lifecycle_state(rt: &DrmRuntime, gpu_node: DrmNode) -> Option<GpuLifecycleState> {
    let connected = rt.connected_output_count_for_gpu(gpu_node);
    let policy = rt.gpu_lifecycle_policy(gpu_node);
    rt.gpus
        .get(&gpu_node)
        .map(|slot| slot.lifecycle_state(policy, connected))
}

fn store_gpu_lifecycle_phase(rt: &mut DrmRuntime, gpu_node: DrmNode, phase: GpuLifecyclePhase) {
    let Some(slot) = rt.gpus.get_mut(&gpu_node) else {
        return;
    };
    match (&mut slot.state, phase) {
        (DrmGpuLifecycle::Active(active), GpuLifecyclePhase::Active { empty_since, .. }) => {
            active.empty_since = empty_since;
        }
        (
            DrmGpuLifecycle::Dormant {
                last_disconnected_at,
                suppressed_non_desktop_count,
            },
            GpuLifecyclePhase::Dormant {
                last_disconnected_at: next_at,
                suppressed_non_desktop_count: next_suppressed,
            },
        ) => {
            *last_disconnected_at = next_at;
            *suppressed_non_desktop_count = next_suppressed;
        }
        _ => {}
    }
}

fn apply_gpu_effects(
    rt: &mut DrmRuntime,
    gpu_node: DrmNode,
    effects: Vec<GpuEffect>,
    ctx: GpuEffectContext,
) {
    for effect in effects {
        match effect {
            GpuEffect::OpenAndProbe => open_and_probe_secondary_gpu(rt, gpu_node, ctx),
            GpuEffect::CloseBackToDormant {
                disconnected_at,
                suppressed_non_desktop_count,
            } => teardown_secondary_gpu_to_dormant(
                rt,
                gpu_node,
                disconnected_at,
                suppressed_non_desktop_count,
            ),
            GpuEffect::TeardownToDormant { disconnected_at } => {
                teardown_secondary_gpu_to_dormant(rt, gpu_node, disconnected_at, None);
            }
            GpuEffect::ReconcileOutputs { force_probe } => {
                reconcile_drm_outputs_for_gpu(rt, gpu_node, force_probe);
                if gpu_node != rt.primary_node {
                    notify_secondary_gpu_outputs_reconciled(rt, gpu_node);
                }
            }
            GpuEffect::ArmDebounceTimer { delay } => arm_gpu_debounce_timer(rt, gpu_node, delay),
            GpuEffect::CancelDebounceTimer => cancel_gpu_debounce_timer(rt, gpu_node),
            GpuEffect::RemoveGpu => remove_secondary_gpu(rt, gpu_node),
        }
    }
}

struct ActivatedSecondaryGpu {
    slot: DrmGpuSlot,
    notifier: DrmDeviceNotifier,
    desktop_count: usize,
    dumb_only: bool,
}

fn register_and_activate_secondary_gpu(
    rt: &mut DrmRuntime,
    gpu_node: DrmNode,
    activated: ActivatedSecondaryGpu,
    reconcile_on_open: bool,
) {
    let ActivatedSecondaryGpu {
        mut slot,
        notifier,
        desktop_count,
        dumb_only,
    } = activated;
    let notifier_token = match register_drm_notifier_source(&rt.loop_handle, gpu_node, notifier) {
        Ok(token) => token,
        Err(err) => {
            warn!(
                ?gpu_node,
                path = %slot.meta.card_path.display(),
                error = %err,
                "failed to register secondary DRM notifier; keeping Dormant"
            );
            drop(slot);
            if let Some(existing) = rt.gpus.get_mut(&gpu_node) {
                existing.state = DrmGpuLifecycle::Dormant {
                    last_disconnected_at: Some(Instant::now()),
                    suppressed_non_desktop_count: None,
                };
            }
            return;
        }
    };
    if let Some(active) = slot.active_mut() {
        active.notifier_token = Some(notifier_token);
    }
    info!(
        ?gpu_node,
        path = %slot.meta.card_path.display(),
        driver = %slot.meta.driver,
        boot_vga = slot.meta.boot_vga,
        dumb_only,
        desktop_count,
        "woke secondary DRM GPU into Active state"
    );
    rt.gpus.insert(gpu_node, slot);
    super::cross_gpu::probe_and_attach_secondary_gpu_tier(rt, gpu_node);
    if reconcile_on_open {
        reconcile_drm_outputs_for_gpu(rt, gpu_node, true);
        notify_secondary_gpu_outputs_reconciled(rt, gpu_node);
        refresh_drm_validator_snapshot(rt);
    }
    super::gpu_telemetry::sync_gpu_telemetry_and_notify(rt);
}

fn open_and_probe_secondary_gpu(rt: &mut DrmRuntime, gpu_node: DrmNode, ctx: GpuEffectContext) {
    if rt.gpus.get(&gpu_node).is_none_or(DrmGpuSlot::is_active) {
        return;
    }
    let Some(meta) = rt.gpu_meta(gpu_node).cloned() else {
        return;
    };
    let opts = SecondaryOpenOptions {
        allow_dormant_secondary: rt.allow_dormant_secondary,
        skip_when_empty_sysfs: false,
        sysfs_connected_count: ctx.sysfs_connected_count,
    };
    match open_secondary_drm_device(&mut rt.session, meta, opts) {
        SecondaryOpenOutcome::Dormant(slot) => {
            if let Some(existing) = rt.gpus.get_mut(&gpu_node) {
                existing.state = slot.state;
            }
            super::gpu_telemetry::sync_gpu_telemetry_and_notify(rt);
        }
        SecondaryOpenOutcome::Active {
            slot,
            notifier,
            desktop_count,
            dumb_only,
        } => register_and_activate_secondary_gpu(
            rt,
            gpu_node,
            ActivatedSecondaryGpu {
                slot,
                notifier,
                desktop_count,
                dumb_only,
            },
            ctx.reconcile_on_open,
        ),
    }
}

fn teardown_secondary_gpu_to_dormant(
    rt: &mut DrmRuntime,
    gpu_node: DrmNode,
    disconnected_at: Instant,
    suppressed_non_desktop_count: Option<usize>,
) {
    if gpu_node == rt.primary_node {
        return;
    }
    super::dmabuf_feedback_sync::revoke_all_surface_feedback_for_gpu(rt, gpu_node);
    teardown_gpu_outputs_for_removal(rt, gpu_node);
    if let Some(ref shared) = rt.validator_snapshot {
        let _ = evict_gpu_from_validator_snapshot(shared, gpu_node);
    }
    let loop_handle = rt.loop_handle.clone();
    let mut evicted_staging_ids = Vec::new();
    if let Some(slot) = rt.gpus.get_mut(&gpu_node) {
        if let Some(active) = slot.active_mut() {
            evicted_staging_ids = active.prepare_for_drop(&loop_handle);
        }
        slot.state = DrmGpuLifecycle::Dormant {
            last_disconnected_at: Some(disconnected_at),
            suppressed_non_desktop_count,
        };
        info!(
            ?gpu_node,
            path = %slot.meta.card_path.display(),
            "secondary DRM GPU returned to Dormant state (zero open handles)"
        );
    }
    if !evicted_staging_ids.is_empty() {
        let _ = rt
            .scene
            .dmabuf_cache
            .evict_foreign_staging(&evicted_staging_ids);
    }
    refresh_drm_validator_snapshot(rt);
    super::dmabuf_feedback_sync::sync_allowed_secondary_scanout_formats(rt);
    super::gpu_telemetry::sync_gpu_telemetry_and_notify(rt);
}

fn remove_secondary_gpu(rt: &mut DrmRuntime, gpu_node: DrmNode) {
    if gpu_node == rt.primary_node {
        warn!(?gpu_node, "refusing to remove primary DRM GPU");
        return;
    }
    super::dmabuf_feedback_sync::revoke_all_surface_feedback_for_gpu(rt, gpu_node);
    teardown_gpu_outputs_for_removal(rt, gpu_node);
    if let Some(ref shared) = rt.validator_snapshot {
        let _ = evict_gpu_from_validator_snapshot(shared, gpu_node);
    }
    let loop_handle = rt.loop_handle.clone();
    let mut evicted_staging_ids = Vec::new();
    if let Some(mut slot) = rt.gpus.remove(&gpu_node) {
        if let Some(active) = slot.active_mut() {
            evicted_staging_ids = active.prepare_for_drop(&loop_handle);
        }
        info!(
            ?gpu_node,
            path = %slot.meta.card_path.display(),
            "removed secondary DRM GPU cleanly"
        );
    }
    if !evicted_staging_ids.is_empty() {
        let _ = rt
            .scene
            .dmabuf_cache
            .evict_foreign_staging(&evicted_staging_ids);
    }
    refresh_drm_validator_snapshot(rt);
    super::dmabuf_feedback_sync::sync_allowed_secondary_scanout_formats(rt);
    super::gpu_telemetry::sync_gpu_telemetry_and_notify(rt);
}

fn handle_udev_changed(rt: &mut DrmRuntime, device_id: u64) {
    let Some(gpu_node) = rt.gpu_node_for_dev_id(device_id) else {
        debug!(device_id, "ignoring udev change for untracked DRM node");
        return;
    };
    if gpu_node == rt.primary_node {
        info!(
            device_id,
            "udev DRM change event on primary GPU; reconciling outputs"
        );
        if rt.session_active {
            reconcile_drm_outputs_for_gpu(rt, gpu_node, true);
        } else {
            debug!("deferring udev output reconciliation until session activates");
        }
        return;
    }
    let sysfs_connected_count = rt
        .gpu_meta(gpu_node)
        .map_or(0, |meta| cached_connected_connector_count(&meta.card_path));
    let Some(state) = gpu_lifecycle_state(rt, gpu_node) else {
        return;
    };
    let (next, effects) = reduce(
        state,
        GpuEvent::UdevChanged {
            sysfs_connected_count,
            session_active: rt.session_active,
        },
    );
    store_gpu_lifecycle_phase(rt, gpu_node, next.phase);
    apply_gpu_effects(
        rt,
        gpu_node,
        effects,
        GpuEffectContext {
            sysfs_connected_count,
            reconcile_on_open: true,
        },
    );
}

fn try_register_hotplugged_gpu(
    rt: &mut DrmRuntime,
    device_id: u64,
    path: PathBuf,
    discovered: DiscoveredGpu,
) -> Option<(DrmNode, usize)> {
    let primary_node = discovered.primary_node?;
    if !rt.secondary_gpu_filter.accepts(&discovered.candidate) {
        info!(
            device_id,
            ?primary_node,
            driver = %discovered.candidate.driver,
            pci_bus_id = ?discovered.candidate.pci_bus_id,
            "ignoring hotplugged secondary DRM device excluded by stub or allowlist filter"
        );
        return None;
    }
    if discovered.candidate.class() != kylver_core::GpuClass::Stub {
        rt.secondary_gpu_filter.has_non_stub_gpu = true;
    }
    let render_node = discovered.render_node.unwrap_or(primary_node);
    let sysfs_connected_count = discovered.candidate.connected_connectors.len();
    info!(
        device_id,
        ?primary_node,
        path = %path.display(),
        sysfs_connected_count,
        "udev detected hotplugged secondary DRM device"
    );
    let gpu_class = Some(kylver_core::classify_gpu_candidate(&discovered.candidate));
    let meta = DrmGpuMetadata {
        primary_node,
        render_node,
        card_path: path,
        pci_bus_id: discovered.candidate.pci_bus_id,
        driver: discovered.candidate.driver,
        boot_vga: discovered.candidate.boot_vga,
        gpu_class,
    };
    rt.gpus
        .insert(primary_node, dormant_gpu_slot(meta, None, None));
    Some((primary_node, sysfs_connected_count))
}

fn handle_udev_added(rt: &mut DrmRuntime, device_id: u64, path: PathBuf) {
    if device_id == rt.primary_node.dev_id() {
        return;
    }
    if let Some(existing_node) = rt.gpu_node_for_dev_id(device_id) {
        handle_udev_changed(rt, existing_node.dev_id());
        return;
    }
    let Some(discovered) = discover_gpu_by_path(&path) else {
        debug!(
            device_id,
            path = %path.display(),
            "ignoring udev add for non-card or unreadable DRM device"
        );
        return;
    };
    let Some((primary_node, sysfs_connected_count)) =
        try_register_hotplugged_gpu(rt, device_id, path, discovered)
    else {
        return;
    };
    let Some(state) = gpu_lifecycle_state(rt, primary_node) else {
        return;
    };
    let (next, effects) = reduce(
        state,
        GpuEvent::UdevAdded {
            sysfs_connected_count,
            session_active: rt.session_active,
        },
    );
    store_gpu_lifecycle_phase(rt, primary_node, next.phase);
    apply_gpu_effects(
        rt,
        primary_node,
        effects,
        GpuEffectContext {
            sysfs_connected_count,
            reconcile_on_open: true,
        },
    );
}

fn handle_udev_removed(rt: &mut DrmRuntime, device_id: u64) {
    if device_id == rt.primary_node.dev_id() {
        warn!(
            device_id,
            "udev reported removal of primary DRM device; ignoring to avoid crash"
        );
        return;
    }
    let Some(gpu_node) = rt.gpu_node_for_dev_id(device_id) else {
        debug!(device_id, "udev reported removal of untracked DRM device");
        return;
    };
    let Some(state) = gpu_lifecycle_state(rt, gpu_node) else {
        return;
    };
    let (_, effects) = reduce(state, GpuEvent::UdevRemoved);
    apply_gpu_effects(
        rt,
        gpu_node,
        effects,
        GpuEffectContext {
            sysfs_connected_count: 0,
            reconcile_on_open: false,
        },
    );
}
