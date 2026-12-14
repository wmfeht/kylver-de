//! Stage B bare-metal Linux TTY backend using Smithay DRM/KMS, GBM, Vulkan/`wgpu`
//! (`ScanoutSwapchain` + `StageBSceneHost`), zero-copy Direct Scanout, `libseat`, `udev`, and
//! `libinput`.
//!
//! This module is 100% safe Rust (zero `unsafe`). All Vulkan external-memory DMA-BUF scanout
//! import and explicit-sync `unsafe` operations are quarantined inside `kylver-gpu`.
//!
//! Launches directly from a Linux virtual terminal (`Ctrl+Alt+F2`), supports native monitor modes
//! and refresh rates, advertises Vulkan-driven `zwp_linux_dmabuf_v1` (with KMS `SCANOUT` tranche
//! hints) and `wp_linux_drm_syncobj_manager_v1`, bypasses 100% of GPU compositing during Direct
//! Scanout for unobstructed fullscreen clients, falls back cleanly in one frame when overlays
//! appear, supports software-Vulkan (`llvmpipe`) KMS dumb-buffer fallback, and handles
//! `Ctrl+Alt+F1..F12` VT switching, `libseat` pause/resume, and `GPU_LOST` recovery.

use std::{
    cell::Cell,
    collections::{BTreeMap, HashMap, HashSet},
    os::fd::{AsFd, BorrowedFd, OwnedFd},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Context, bail};
use kylver_core::{
    Action, DecorationStyle, DpmsMode, OutputId, PowerButtonAction, Rect, Size, WindowId,
    WindowPose,
};
use kylver_gpu::{
    AcquireSyncHandle, BackdropBlurPipeline, ClientBufferId, DRM_FORMAT_ABGR8888,
    DRM_FORMAT_ABGR2101010, DRM_FORMAT_ARGB8888, DRM_FORMAT_ARGB2101010, DRM_FORMAT_MOD_INVALID,
    DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888, DirectScanoutFallbackReason,
    DirectScanoutStats, DmabufPlaneDesc, DrmFormatModifier, DrmNodeId, ExplicitSyncPool,
    ExportedDmabuf, GpuError, HardwareCursorCandidate, HardwareCursorCaps, MAX_DMABUF_PLANES,
    MemfdPanelHost, MemfdPanelSurface, MultiPlaneScanoutDecision, OutputScanoutCaps,
    OutputTransform, OverlayBlocker, OverlayBlockerKind, OverlayPlaneAssignment, OverlayPlaneCaps,
    OverlayPromotionCandidate, PanelId, PanelTargetMode, PhysicalRect, ReclaimReport,
    ScanoutCandidateSurface, ScanoutCpuFallback, ScanoutDmabufDesc, ScanoutFormatModifier,
    ScanoutSwapchain, SceneTextureKey, TearingPolicy, VulkanHostContext,
    copy_packed_pixels_to_strided, encode_scanout_release, evaluate_hardware_cursor,
    evaluate_multi_plane_scanout, fourcc_to_client_format,
};
use kylver_protocol::{
    ipc::{OutputModeSummary, OutputSummary, VrrMode},
    wayland::server::kylver_shell_manager_v1::{PanelLayer, PanelRole},
};
use smithay::{
    backend::{
        allocator::{
            Buffer as AllocatorBuffer, Fourcc, Modifier, Slot, Swapchain,
            dmabuf::{AsDmabuf, Dmabuf, DmabufFlags},
            gbm::{GbmAllocator, GbmBuffer, GbmBufferFlags, GbmDevice},
        },
        drm::{
            DrmDevice, DrmDeviceFd, DrmEvent, DrmNode, DrmSurface, NodeType, PlaneConfig,
            PlaneDamageClips, PlaneInfo, PlaneState, VrrSupport,
            exporter::{ExportBuffer, ExportFramebuffer, gbm::GbmFramebufferExporter},
            gbm::{GbmFramebuffer, framebuffer_from_dmabuf},
        },
        input::{
            ButtonState, Event as InputEventTrait, InputBackend, InputEvent, KeyState,
            KeyboardKeyEvent, PointerButtonEvent, Switch, SwitchState, SwitchToggleEvent,
        },
        libinput::{LibinputInputBackend, LibinputSessionInterface},
        renderer::utils::{Buffer as RendererBuffer, with_renderer_surface_state},
        session::{Event as SessionEvent, Session, libseat::LibSeatSession},
        udev::{self, UdevBackend, UdevEvent},
    },
    desktop::{PopupManager, WindowSurfaceType, utils::under_from_surface_tree},
    input::{
        keyboard::LedState,
        pointer::{CursorIcon, CursorImageStatus, CursorImageSurfaceData},
    },
    reexports::{
        calloop::{
            EventLoop, Interest, LoopHandle, Mode as TriggerMode, PostAction, RegistrationToken,
            generic::Generic,
            ping,
            timer::{TimeoutAction, Timer},
        },
        drm::{
            Device as BasicDrmDevice, DriverCapability,
            buffer::Buffer as DrmBuffer,
            control::{
                AtomicCommitFlags, Device as ControlDevice, Mode, ModeFlags, ModeTypeFlags,
                atomic::AtomicModeReq, connector, crtc, dumbbuffer::DumbBuffer, framebuffer, plane,
                property,
            },
        },
        input::{
            Device as LibinputDevice, DeviceCapability as LibinputDeviceCapability,
            Event as LibinputEvent, Led as LibinputLed, Libinput,
            event::{
                DeviceEvent as LibinputDeviceEvent, EventTrait as LibinputEventTrait,
                SwitchEvent as LibinputSwitchEvent,
            },
        },
        rustix::{
            fs::{OFlags, major as dev_major, minor as dev_minor},
            io::fcntl_dupfd_cloexec,
        },
        wayland_server::{
            Display, DisplayHandle, ListeningSocket, Resource,
            backend::ObjectId,
            protocol::{wl_buffer::WlBuffer, wl_surface::WlSurface},
        },
    },
    utils::{
        Buffer as BufferCoords, DeviceFd, IsAlive, Logical, Point, Rectangle, SERIAL_COUNTER,
        Transform,
    },
    wayland::{
        compositor::{
            BufferAssignment, SurfaceAttributes, TraversalAction, with_states,
            with_surface_tree_downward,
        },
        dmabuf::get_dmabuf,
    },
    xwayland::XWaylandClientData,
};
use tracing::{debug, info, warn};

use crate::{
    CompositorConfig, LockerPollOutcome, LockerSupervisor, SdNotifyGuard, ShellOwnershipMode,
    ShellSupervisor,
    autostart::AutostartRunner,
    backend::{
        damage::{OutputDamageTracker, OutputFrameDamagePlan},
        scene::{
            CURSOR_HEIGHT, CURSOR_WIDTH, OutputRenderTargetSpec, StageBDamageHook,
            StageBExplicitSyncBatch, StageBExplicitSyncOutcome, StageBRenderOptions,
            StageBScanoutSubmission, StageBSceneHost,
        },
    },
    build_session_env,
    capture::{CAPTURE_HUD_PANEL_KEY, CAPTURE_OVERLAY_PANEL_KEY},
    ctm::{ColorTransformMatrix, DrmCtmController},
    cursor_theme::{CursorThemeCache, ssd_cursor_to_cursor_icon},
    dbus::DbusBridge,
    dpms::{
        DpmsController, DrmConnectorDpms, DrmLockPowerPolicy, InputWakeKind, LidCloseOutcome,
        LidStateSource, LidStateTransition, OutputPowerState, classify_evdev_key_wake,
        evaluate_lid_close_policy, has_external_connected_display,
        should_keep_internal_clamshell_off,
    },
    edid::{ParsedEdid, parse_edid},
    frame_scheduling::{
        FrameSchedulingConfig, FrameSchedulingMode, LateLatchBypassContext,
        MultiOutputSchedulePlan, OutputFrameScheduler, RenderScheduleDecision,
        aggregate_output_schedule, is_direct_scanout_tearing_eligible, vblank_instant_from_clock,
    },
    gamma_control::{GammaLut, MAX_GAMMA_LUT_SIZE, PendingGammaUpdate},
    input_config::DeviceRegistry,
    ipc::{IpcServer, resolve_control_socket_path},
    logind::{LogindBridge, LogindConfig, LogindLidUpdate, SleepInhibitState},
    monitors::{
        MonitorConfigStore, PendingOutputChange, SavedMonitorConfig, is_internal_connector,
        logical_output_size,
    },
    night_light::apply_output_color_plan,
    output_registry::ManagedOutput,
    poll_shell_supervisor,
    presentation::{
        DrmAsyncFlipCaps, DrmContentTypeController, DrmPrimaryPlaneAsyncProps, LastVBlankSample,
        PendingPresentationFeedbacks, compute_presentation_refresh, current_clock_duration,
        drm_event_metadata_to_timestamp, mode_frame_interval, probe_drm_presentation_clock_id,
        submit_drm_async_page_flip, surface_wants_async_flip,
    },
    security_context::accept_sandboxed_client,
    session::SessionEnvSync,
    shell_protocol::{ExternalShellTrustConfig, ShellPanelRecord, classify_accepted_client},
    signals::ShutdownSignalWatcher,
    spawn_initial_command,
    ssd_input::{
        SsdCursorIcon, SsdPointerOutcome, build_ssd_window_spec_with_policy,
        route_ssd_button_press_with_policy,
    },
    state::{
        ClientState, INACTIVE_WORKSPACE_FRAME_CALLBACK_INTERVAL, InputDeviceContext, KylverState,
        resolve_committed_surface_size,
    },
    syncobj::{
        PendingReleaseSyncQueue, SurfaceSyncPoints, surface_sync_points,
        take_release_point_preserving_acquire_from_states, take_surface_sync_points,
        take_surface_sync_points_from_states,
    },
    xwayland::{ManagedWindow, XWaylandHost},
};

/// Maximum number of client DMA-BUF framebuffers cached for zero-copy Direct Scanout.
const MAX_CLIENT_FB_CACHE_ENTRIES: usize = 32;

/// Number of KMS dumb buffers allocated for the software-Vulkan CPU fallback ring.
const CPU_DUMB_SLOT_COUNT: usize = 3;

/// Number of rendered frames before an idle panel's Rune `Renderer` is returned to the shared pool.
const PANEL_RENDERER_IDLE_RECLAIM_FRAMES: u64 = 120;

/// Short backoff before retrying a DRM commit after a transient kernel `EBUSY` response (for
/// example while an earlier non-blocking cursor-plane-only commit is finishing on the CRTC).
const DRM_EBUSY_RETRY_DELAY: Duration = Duration::from_millis(2);

/// Preferred scanout FourCCs in priority order for GBM swapchain allocation.
const PREFERRED_SCANOUT_FOURCCS: [Fourcc; 4] = [
    Fourcc::Xrgb8888,
    Fourcc::Argb8888,
    Fourcc::Xbgr8888,
    Fourcc::Abgr8888,
];

/// Pure connector candidate descriptor consumed by [`allocate_connector_crtcs`].
#[derive(Debug, Clone, PartialEq, Eq)]
struct ConnectorCrtcCandidate {
    connector: connector::Handle,
    name: String,
    possible_crtcs: Vec<crtc::Handle>,
}

/// Discovered connected DRM connector with parsed EDID metadata, available modes, and eligible
/// CRTC handles.
#[derive(Debug, Clone)]
struct DiscoveredConnector {
    connector: connector::Handle,
    name: String,
    available_modes: Vec<Mode>,
    preferred_mode: Mode,
    possible_crtcs: Vec<crtc::Handle>,
    physical_width_mm: u32,
    physical_height_mm: u32,
    make: String,
    model: String,
    serial: String,
    description: String,
    vrr_capable: bool,
}

impl DiscoveredConnector {
    fn to_candidate(&self) -> ConnectorCrtcCandidate {
        ConnectorCrtcCandidate {
            connector: self.connector,
            name: self.name.clone(),
            possible_crtcs: self.possible_crtcs.clone(),
        }
    }

    fn mode_summaries(&self) -> Vec<OutputModeSummary> {
        let candidates: Vec<DrmModeCandidate> = self
            .available_modes
            .iter()
            .map(DrmModeCandidate::from_drm_mode)
            .collect();
        let preferred = DrmModeCandidate::from_drm_mode(&self.preferred_mode);
        build_mode_summaries(&candidates, preferred)
    }
}

/// Deterministic augmenting-path (Kuhn) bipartite matcher allocating distinct physical CRTCs to
/// connected DRM connectors.
///
/// Guarantees:
/// 1. Every active `(connector, crtc)` pair in `existing` whose `connector` is still connected and
///    whose `crtc` remains eligible in `possible_crtcs` is preserved and locked first (preventing
///    flicker or unnecessary modesets on already-active displays during hotplug).
/// 2. Remaining unmatched connectors are matched in deterministic input order via Kuhn augmenting
///    paths over non-locked CRTCs so overlapping `possible_crtcs` masks (e.g. DisplayPort MST
///    docks) achieve maximum cardinality without disturbing active outputs.
/// 3. If more connectors are connected than physical CRTCs permit, overflow connectors are omitted
///    from the returned bindings so the caller can log CRTC starvation and register them disabled.
fn allocate_connector_crtcs(
    connectors: &[ConnectorCrtcCandidate],
    existing: &[(connector::Handle, crtc::Handle)],
) -> Vec<(connector::Handle, crtc::Handle)> {
    // Deduplicate connectors while preserving input order.
    let mut unique_connectors: Vec<&ConnectorCrtcCandidate> = Vec::with_capacity(connectors.len());
    let mut seen_connectors: HashSet<connector::Handle> = HashSet::with_capacity(connectors.len());
    for candidate in connectors {
        if seen_connectors.insert(candidate.connector) {
            unique_connectors.push(candidate);
        }
    }

    let n = unique_connectors.len();
    let mut assigned_crtc: Vec<Option<crtc::Handle>> = vec![None; n];
    let mut crtc_owner: HashMap<crtc::Handle, usize> = HashMap::new();
    let mut locked_crtcs: HashSet<crtc::Handle> = HashSet::new();

    // Pass 1: preserve active `(connector, crtc)` bindings first (zero flicker on hotplug).
    for &(conn_handle, crtc_handle) in existing {
        if locked_crtcs.contains(&crtc_handle) {
            continue;
        }
        if let Some(idx) = unique_connectors
            .iter()
            .position(|c| c.connector == conn_handle)
            && assigned_crtc[idx].is_none()
            && unique_connectors[idx].possible_crtcs.contains(&crtc_handle)
        {
            assigned_crtc[idx] = Some(crtc_handle);
            crtc_owner.insert(crtc_handle, idx);
            locked_crtcs.insert(crtc_handle);
        }
    }

    // Pass 2: Kuhn augmenting-path bipartite matching for remaining connectors over non-locked CRTCs.
    fn try_augment(
        conn_idx: usize,
        connectors: &[&ConnectorCrtcCandidate],
        locked_crtcs: &HashSet<crtc::Handle>,
        crtc_owner: &mut HashMap<crtc::Handle, usize>,
        assigned_crtc: &mut [Option<crtc::Handle>],
        visited_crtcs: &mut HashSet<crtc::Handle>,
    ) -> bool {
        for &crtc_handle in &connectors[conn_idx].possible_crtcs {
            if locked_crtcs.contains(&crtc_handle) || !visited_crtcs.insert(crtc_handle) {
                continue;
            }
            let can_claim = match crtc_owner.get(&crtc_handle).copied() {
                None => true,
                Some(prev_owner) => try_augment(
                    prev_owner,
                    connectors,
                    locked_crtcs,
                    crtc_owner,
                    assigned_crtc,
                    visited_crtcs,
                ),
            };
            if can_claim {
                crtc_owner.insert(crtc_handle, conn_idx);
                assigned_crtc[conn_idx] = Some(crtc_handle);
                return true;
            }
        }
        false
    }

    for idx in 0..n {
        if assigned_crtc[idx].is_some() {
            continue;
        }
        let mut visited_crtcs: HashSet<crtc::Handle> = HashSet::new();
        let _ = try_augment(
            idx,
            &unique_connectors,
            &locked_crtcs,
            &mut crtc_owner,
            &mut assigned_crtc,
            &mut visited_crtcs,
        );
    }

    unique_connectors
        .into_iter()
        .zip(assigned_crtc)
        .filter_map(|(candidate, maybe_crtc)| maybe_crtc.map(|crtc| (candidate.connector, crtc)))
        .collect()
}

/// Pure plan specifying how a plane transform is split between KMS hardware `"rotation"` and
/// compositor/sprite pre-rotation so buffers are never double-rotated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PlaneTransformPlan {
    /// Transform to pass on KMS `PlaneConfig::transform`.
    kms_transform: Transform,
    /// Residual transform that must be pre-baked into the buffer (`OutputTransform::Normal` when
    /// the buffer already matches physical orientation or KMS hardware handles rotation).
    pre_rotate: OutputTransform,
}

/// Converts a Smithay-free [`OutputTransform`] to a Smithay [`Transform`].
const fn output_transform_to_smithay(transform: OutputTransform) -> Transform {
    match transform {
        OutputTransform::Normal => Transform::Normal,
        OutputTransform::Rotate90 => Transform::_90,
        OutputTransform::Rotate180 => Transform::_180,
        OutputTransform::Rotate270 => Transform::_270,
        OutputTransform::Flipped => Transform::Flipped,
        OutputTransform::Flipped90 => Transform::Flipped90,
        OutputTransform::Flipped180 => Transform::Flipped180,
        OutputTransform::Flipped270 => Transform::Flipped270,
    }
}

/// Resolves whether a KMS plane can present a buffer with `buffer_transform` on an output with
/// physical `output_transform` using hardware `"rotation"` (`supported_transforms`) or must fall
/// back to pre-rotating pixels (`pre_rotate`) and passing `Transform::Normal` to KMS.
fn resolve_plane_transform_for_buffer(
    buffer_transform: OutputTransform,
    output_transform: OutputTransform,
    supported_transforms: &[OutputTransform],
) -> PlaneTransformPlan {
    if buffer_transform == output_transform {
        return PlaneTransformPlan {
            kms_transform: Transform::Normal,
            pre_rotate: OutputTransform::Normal,
        };
    }
    if buffer_transform == OutputTransform::Normal
        && supported_transforms.contains(&output_transform)
    {
        return PlaneTransformPlan {
            kms_transform: output_transform_to_smithay(output_transform),
            pre_rotate: OutputTransform::Normal,
        };
    }
    PlaneTransformPlan {
        kms_transform: Transform::Normal,
        pre_rotate: output_transform,
    }
}

/// Maps an output-local logical pointer position `(local_x, local_y)` into physical CRTC pixel
/// coordinates accounting for fractional `scale` and `output_transform`.
fn map_point_logical_to_physical(
    local_x: f64,
    local_y: f64,
    scale: f64,
    physical_size: (u32, u32),
    output_transform: OutputTransform,
) -> (i32, i32) {
    let eff_scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let sx = local_x * eff_scale;
    let sy = local_y * eff_scale;
    let pw = f64::from(physical_size.0.max(1));
    let ph = f64::from(physical_size.1.max(1));
    let (px, py) = match output_transform {
        OutputTransform::Normal => (sx, sy),
        OutputTransform::Rotate90 => (sy, ph - sx),
        OutputTransform::Rotate180 => (pw - sx, ph - sy),
        OutputTransform::Rotate270 => (pw - sy, sx),
        OutputTransform::Flipped => (pw - sx, sy),
        OutputTransform::Flipped90 => (sy, sx),
        OutputTransform::Flipped180 => (sx, ph - sy),
        OutputTransform::Flipped270 => (pw - sy, ph - sx),
    };
    (px.round() as i32, py.round() as i32)
}

/// Remaps a hotspot `(hx, hy)` inside a `(buf_w, buf_h)` cursor dumb buffer when KMS rotates the
/// hardware cursor plane by `kms_transform` in hardware.
fn map_buffer_hotspot_for_transform(
    hx: i32,
    hy: i32,
    buf_w: u32,
    buf_h: u32,
    kms_transform: Transform,
) -> (i32, i32) {
    let w = i32::try_from(buf_w.max(1)).unwrap_or(1);
    let h = i32::try_from(buf_h.max(1)).unwrap_or(1);
    let cx = hx.clamp(0, w.saturating_sub(1));
    let cy = hy.clamp(0, h.saturating_sub(1));
    match map_smithay_transform(kms_transform) {
        OutputTransform::Normal => (cx, cy),
        OutputTransform::Rotate90 => (cy, w.saturating_sub(1).saturating_sub(cx)),
        OutputTransform::Rotate180 => (
            w.saturating_sub(1).saturating_sub(cx),
            h.saturating_sub(1).saturating_sub(cy),
        ),
        OutputTransform::Rotate270 => (h.saturating_sub(1).saturating_sub(cy), cx),
        OutputTransform::Flipped => (w.saturating_sub(1).saturating_sub(cx), cy),
        OutputTransform::Flipped90 => (cy, cx),
        OutputTransform::Flipped180 => (cx, h.saturating_sub(1).saturating_sub(cy)),
        OutputTransform::Flipped270 => (
            h.saturating_sub(1).saturating_sub(cy),
            w.saturating_sub(1).saturating_sub(cx),
        ),
    }
}

/// Selects the single enabled independent [`OutputId`] owning the hardware cursor plane for
/// `pointer_location` from an iterator of `(id, logical_rect, enabled, is_mirror)` tuples without
/// heap allocation.
fn select_cursor_owner_output_iter(
    outputs: impl IntoIterator<Item = (OutputId, Rect, bool, bool)>,
    pointer_location: Point<f64, Logical>,
) -> Option<OutputId> {
    outputs
        .into_iter()
        .find(|(_, rect, enabled, is_mirror)| {
            *enabled
                && !*is_mirror
                && pointer_location.x >= f64::from(rect.x)
                && pointer_location.y >= f64::from(rect.y)
                && pointer_location.x < f64::from(rect.x + rect.width.max(1.0))
                && pointer_location.y < f64::from(rect.y + rect.height.max(1.0))
        })
        .map(|(id, _, _, _)| id)
}

/// Selects the single enabled independent [`OutputId`] owning the hardware cursor plane for
/// `pointer_location` across all `(id, logical_rect, enabled, is_mirror)` outputs.
#[cfg(test)]
fn select_cursor_owner_output(
    outputs: &[(OutputId, Rect, bool, bool)],
    pointer_location: Point<f64, Logical>,
) -> Option<OutputId> {
    select_cursor_owner_output_iter(outputs.iter().copied(), pointer_location)
}

/// Creates a DRM property blob for a serialized `struct drm_color_lut` slice (`8` bytes/entry)
/// using exact heap-allocated fixed-size arrays (100% safe Rust, zero stack bloat).
///
/// Returns `Ok(None)` if `blob_bytes.len()` does not match a standard kernel LUT entry count so
/// [`DrmGammaController`] can fall back transparently to legacy `ControlDevice::set_gamma`.
fn create_gamma_lut_property_blob(
    drm: &impl ControlDevice,
    blob_bytes: &[u8],
) -> anyhow::Result<Option<u64>> {
    if !blob_bytes.len().is_multiple_of(8) {
        return Ok(None);
    }
    let entry_count = blob_bytes.len() / 8;

    macro_rules! dispatch_lut_sizes {
        ($($entries:literal),+ $(,)?) => {
            match entry_count {
                $(
                    $entries => {
                        let boxed: Box<[u8; $entries * 8]> = blob_bytes
                            .to_vec()
                            .into_boxed_slice()
                            .try_into()
                            .map_err(|_| {
                                anyhow::anyhow!(
                                    "gamma LUT blob byte length mismatch for {} entries",
                                    $entries
                                )
                            })?;
                        let blob_val = drm
                            .create_property_blob(&*boxed)
                            .context("failed to create DRM GAMMA_LUT property blob")?;
                        let Some(blob_id) = blob_val.as_blob() else {
                            bail!(
                                "DRM create_property_blob returned non-blob property value: {blob_val:?}"
                            );
                        };
                        Ok(Some(blob_id))
                    }
                )+
                _ => Ok(None),
            }
        };
    }

    dispatch_lut_sizes!(
        1, 2, 4, 8, 16, 32, 64, 128, 256, 257, 512, 513, 1024, 1025, 2048, 2049, 4096
    )
}

/// Safe controller managing a DRM/KMS CRTC's `"GAMMA_LUT"` blob property with zero-leak error
/// cleanup and automatic fallback to legacy `ControlDevice::set_gamma`.
///
/// Mirrors [`DrmCtmController`]'s blob ownership invariants: unchanged LUTs are deduplicated with
/// zero ioctls, newly created blobs are destroyed immediately if `set_property` fails, superseded
/// blobs are destroyed only after the replacement commit succeeds, and `reset()` always releases
/// any owned kernel blob and invalidates the deduplication cache.
#[derive(Debug)]
struct DrmGammaController {
    gamma_lut_property: Option<property::Handle>,
    gamma_size: u32,
    active_blob: Option<u64>,
    applied_lut: Option<GammaLut>,
}

impl DrmGammaController {
    /// Returns a no-op controller representing a CRTC without hardware gamma LUT support.
    const fn unsupported() -> Self {
        Self {
            gamma_lut_property: None,
            gamma_size: 0,
            active_blob: None,
            applied_lut: None,
        }
    }

    /// Probes `crtc` on `drm` for atomic `"GAMMA_LUT"` + `"GAMMA_LUT_SIZE"` properties, falling
    /// back to legacy `drm.get_crtc(crtc)?.gamma_length()` when atomic gamma properties are absent.
    fn probe(drm: &impl ControlDevice, crtc: crtc::Handle) -> Self {
        let mut lut_prop: Option<property::Handle> = None;
        let mut lut_size: u32 = 0;

        if let Ok(props) = drm.get_properties(crtc) {
            for (&handle, &raw_value) in props.iter() {
                let Ok(info) = drm.get_property(handle) else {
                    continue;
                };
                match info.name().to_bytes() {
                    b"GAMMA_LUT" => {
                        if info.mutable() && matches!(info.value_type(), property::ValueType::Blob)
                        {
                            lut_prop = Some(handle);
                        }
                    }
                    b"GAMMA_LUT_SIZE" => {
                        if let Ok(sz) = u32::try_from(raw_value)
                            && sz > 0
                            && (sz as usize) <= MAX_GAMMA_LUT_SIZE
                        {
                            lut_size = sz;
                        }
                    }
                    _ => {}
                }
            }
        }

        if let Some(prop) = lut_prop
            && lut_size > 0
        {
            debug!(
                ?crtc,
                ?prop,
                gamma_size = lut_size,
                "probed DRM CRTC atomic GAMMA_LUT support"
            );
            return Self {
                gamma_lut_property: Some(prop),
                gamma_size: lut_size,
                active_blob: None,
                applied_lut: None,
            };
        }

        if let Ok(crtc_info) = drm.get_crtc(crtc) {
            let legacy_size = crtc_info.gamma_length();
            if legacy_size > 0 && (legacy_size as usize) <= MAX_GAMMA_LUT_SIZE {
                debug!(
                    ?crtc,
                    gamma_size = legacy_size,
                    "probed DRM CRTC legacy set_gamma fallback support"
                );
                return Self {
                    gamma_lut_property: None,
                    gamma_size: legacy_size,
                    active_blob: None,
                    applied_lut: None,
                };
            }
        }

        debug!(
            ?crtc,
            "DRM CRTC exposes neither GAMMA_LUT nor legacy gamma ramp; gamma control disabled"
        );
        Self::unsupported()
    }

    /// Returns the hardware CRTC gamma LUT ramp length (`0` when unsupported).
    const fn gamma_size(&self) -> u32 {
        self.gamma_size
    }

    #[cfg(test)]
    const fn supported(&self) -> bool {
        self.gamma_size > 0
    }

    #[cfg(test)]
    const fn active_blob_id(&self) -> Option<u64> {
        self.active_blob
    }

    /// Programs `lut` onto `crtc` via `"GAMMA_LUT"` blob property (or legacy `drm.set_gamma`).
    ///
    /// Returns `Ok(false)` when hardware gamma is unsupported on this CRTC, or `Ok(true)` when
    /// `lut` was applied or already active (0 ioctls).
    fn apply_lut(
        &mut self,
        drm: &impl ControlDevice,
        crtc: crtc::Handle,
        lut: &GammaLut,
    ) -> anyhow::Result<bool> {
        if self.gamma_size == 0 {
            return Ok(false);
        }
        let expected_size = self.gamma_size as usize;
        if lut.size != expected_size
            || lut.red.len() != expected_size
            || lut.green.len() != expected_size
            || lut.blue.len() != expected_size
        {
            bail!(
                "gamma LUT length mismatch for {crtc:?}: expected {expected_size} entries, got {} (r={}, g={}, b={})",
                lut.size,
                lut.red.len(),
                lut.green.len(),
                lut.blue.len()
            );
        }

        if self.applied_lut.as_ref() == Some(lut) {
            return Ok(true);
        }

        if let Some(prop) = self.gamma_lut_property {
            let blob_bytes = lut.to_drm_lut_blob();
            if let Some(new_blob_id) = create_gamma_lut_property_blob(drm, &blob_bytes)? {
                if let Err(err) = drm.set_property(crtc, prop, new_blob_id) {
                    // Kernel CRTC state is uncertain; invalidate dedup cache while preserving
                    // `active_blob` so the previous owned blob is cleaned up on next commit/reset.
                    self.applied_lut = None;
                    if let Err(cleanup_err) = drm.destroy_property_blob(new_blob_id) {
                        warn!(
                            ?crtc,
                            blob = new_blob_id,
                            error = %cleanup_err,
                            "failed to destroy newly created DRM GAMMA_LUT blob after set_property error"
                        );
                    }
                    return Err(err).with_context(|| {
                        format!(
                            "failed to apply DRM GAMMA_LUT property blob {new_blob_id} on {crtc:?}"
                        )
                    });
                }

                if let Some(old_blob) = self.active_blob.replace(new_blob_id)
                    && old_blob != new_blob_id
                    && let Err(err) = drm.destroy_property_blob(old_blob)
                {
                    warn!(
                        ?crtc,
                        blob = old_blob,
                        error = %err,
                        "failed to destroy previous DRM GAMMA_LUT property blob after replacement"
                    );
                }

                self.applied_lut = Some(lut.clone());
                debug!(
                    ?crtc,
                    blob = new_blob_id,
                    gamma_size = self.gamma_size,
                    "applied DRM CRTC GAMMA_LUT blob"
                );
                return Ok(true);
            }
        }

        // Fallback to legacy `DRM_IOCTL_MODE_SETGAMMA` when `"GAMMA_LUT"` property is absent or
        // uses a non-standard entry count.
        if let Err(err) = drm.set_gamma(crtc, &lut.red, &lut.green, &lut.blue) {
            self.applied_lut = None;
            return Err(err).with_context(|| format!("failed legacy DRM set_gamma on {crtc:?}"));
        }
        self.applied_lut = Some(lut.clone());
        debug!(
            ?crtc,
            gamma_size = self.gamma_size,
            "applied DRM CRTC legacy gamma ramp"
        );
        Ok(true)
    }

    /// Resets `crtc` gamma back to identity (null `"GAMMA_LUT"` blob `0` or legacy identity ramp)
    /// and destroys any owned kernel blob even if the DRM ioctl fails.
    fn reset(&mut self, drm: &impl ControlDevice, crtc: crtc::Handle) {
        if self.gamma_size == 0 {
            return;
        }
        if let Some(prop) = self.gamma_lut_property {
            if let Err(err) = drm.set_property(crtc, prop, 0) {
                warn!(
                    ?crtc,
                    error = %err,
                    "failed to clear DRM CRTC GAMMA_LUT property back to identity"
                );
            }
            if let Some(old_blob) = self.active_blob.take()
                && let Err(err) = drm.destroy_property_blob(old_blob)
            {
                warn!(
                    ?crtc,
                    blob = old_blob,
                    error = %err,
                    "failed to destroy DRM GAMMA_LUT property blob during reset"
                );
            }
        } else {
            let identity = GammaLut::identity(self.gamma_size as usize);
            if let Err(err) = drm.set_gamma(crtc, &identity.red, &identity.green, &identity.blue) {
                warn!(
                    ?crtc,
                    error = %err,
                    "failed to reset legacy DRM CRTC gamma ramp to identity"
                );
            }
        }
        self.applied_lut = None;
    }

    /// Applies a queued [`PendingGammaUpdate`] from `zwlr_gamma_control_v1`.
    fn apply_pending_update(
        &mut self,
        drm: &impl ControlDevice,
        crtc: crtc::Handle,
        update: PendingGammaUpdate,
    ) -> anyhow::Result<bool> {
        match update {
            PendingGammaUpdate::Set(lut) => self.apply_lut(drm, crtc, &lut),
            PendingGammaUpdate::Reset => {
                self.reset(drm, crtc);
                Ok(true)
            }
        }
    }

    /// Re-programs `active_lut` after VT resume/modeset (or resets back to identity when `None`).
    fn reapply_or_reset(
        &mut self,
        drm: &impl ControlDevice,
        crtc: crtc::Handle,
        active_lut: Option<&GammaLut>,
    ) {
        self.applied_lut = None;
        if let Some(lut) = active_lut {
            if let Err(err) = self.apply_lut(drm, crtc, lut) {
                warn!(
                    ?crtc,
                    error = %err,
                    "failed to restore active zwlr_gamma_control_v1 LUT on DRM CRTC"
                );
            }
        } else {
            self.reset(drm, crtc);
        }
    }

    #[cfg(test)]
    const fn from_probed_for_test(
        gamma_lut_property: Option<property::Handle>,
        gamma_size: u32,
    ) -> Self {
        Self {
            gamma_lut_property,
            gamma_size,
            active_blob: None,
            applied_lut: None,
        }
    }
}

/// Negotiated GBM swapchain pixel format and modifier list for a KMS primary plane.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ScanoutFormatSelection {
    fourcc: Fourcc,
    modifiers: Vec<Modifier>,
    use_opaque: bool,
}

/// Cached client framebuffer entry for zero-copy Direct Scanout.
struct ClientFbEntry<T> {
    buffer_id: ClientBufferId,
    wl_buffer: Option<WlBuffer>,
    framebuffer: T,
    last_used_seq: u64,
}

/// Bounded cache of DRM framebuffers exported from fullscreen client DMA-BUFs for Direct Scanout.
///
/// Entries are keyed by the unified [`ClientBufferId`] owned by [`KylverState`], evicted
/// immediately when [`KylverState::take_evicted_client_buffers`] reports a destroyed `wl_buffer`,
/// pruned whenever `!wl_buffer.is_alive()`, and capped at [`MAX_CLIENT_FB_CACHE_ENTRIES`] with LRU
/// replacement.
struct ClientFramebufferCache<T = Arc<GbmFramebuffer>> {
    entries: Vec<ClientFbEntry<T>>,
    max_entries: usize,
    access_seq: u64,
}

impl<T> ClientFramebufferCache<T> {
    fn new(max_entries: usize) -> Self {
        Self {
            entries: Vec::new(),
            max_entries: max_entries.max(1),
            access_seq: 0,
        }
    }

    fn next_seq(&mut self) -> u64 {
        self.access_seq = self.access_seq.wrapping_add(1).max(1);
        self.access_seq
    }

    fn get(&mut self, buffer_id: ClientBufferId) -> Option<&T> {
        let seq = self.next_seq();
        let idx = self
            .entries
            .iter()
            .position(|entry| entry.buffer_id == buffer_id)?;
        self.entries[idx].last_used_seq = seq;
        Some(&self.entries[idx].framebuffer)
    }

    fn insert(&mut self, buffer_id: ClientBufferId, wl_buffer: Option<WlBuffer>, framebuffer: T) {
        let seq = self.next_seq();
        if let Some(existing) = self
            .entries
            .iter_mut()
            .find(|entry| entry.buffer_id == buffer_id)
        {
            existing.wl_buffer = wl_buffer;
            existing.framebuffer = framebuffer;
            existing.last_used_seq = seq;
            return;
        }

        while self.entries.len() >= self.max_entries {
            if let Some((lru_idx, _)) = self
                .entries
                .iter()
                .enumerate()
                .min_by_key(|(_, entry)| entry.last_used_seq)
            {
                let _ = self.entries.swap_remove(lru_idx);
            } else {
                break;
            }
        }

        self.entries.push(ClientFbEntry {
            buffer_id,
            wl_buffer,
            framebuffer,
            last_used_seq: seq,
        });
    }

    /// Evicts entries matching any destroyed [`ClientBufferId`] in `ids`.
    fn evict(&mut self, ids: &[ClientBufferId]) {
        if ids.is_empty() || self.entries.is_empty() {
            return;
        }
        let id_set: HashSet<ClientBufferId> = ids.iter().copied().collect();
        self.entries
            .retain(|entry| !id_set.contains(&entry.buffer_id));
    }

    /// Prunes entries whose tracked `wl_buffer` is no longer alive, returning their
    /// [`ClientBufferId`]s so [`StageBSceneHost`] can also evict them immediately.
    fn prune_dead(&mut self) -> Vec<ClientBufferId> {
        let mut dead_ids = Vec::new();
        self.entries.retain(|entry| {
            if let Some(ref buf) = entry.wl_buffer
                && !buf.is_alive()
            {
                dead_ids.push(entry.buffer_id);
                return false;
            }
            true
        });
        dead_ids
    }

    fn clear(&mut self) {
        self.entries.clear();
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// A single KMS dumb buffer + DRM framebuffer handle for the software-Vulkan CPU fallback path.
struct CpuDumbSlot {
    buffer: DumbBuffer,
    fb: framebuffer::Handle,
    drm_fd: DrmDeviceFd,
}

impl Drop for CpuDumbSlot {
    fn drop(&mut self) {
        if let Err(err) = self.drm_fd.destroy_framebuffer(self.fb) {
            warn!(fb = ?self.fb, error = %err, "failed to destroy CPU fallback DRM framebuffer");
        }
        if let Err(err) = self.drm_fd.destroy_dumb_buffer(self.buffer) {
            warn!(error = %err, "failed to destroy CPU fallback DRM dumb buffer");
        }
    }
}

/// Lazily allocated triple-buffered KMS dumb buffer ring used only when software Vulkan
/// (`!ctx.supports_dmabuf_export()`) or driver DMA-BUF import rejection falls back to CPU readback.
struct CpuDumbRing {
    slots: Vec<CpuDumbSlot>,
    size: (u32, u32),
    cursor: usize,
}

impl CpuDumbRing {
    const fn new() -> Self {
        Self {
            slots: Vec::new(),
            size: (0, 0),
            cursor: 0,
        }
    }

    fn clear(&mut self) {
        self.slots.clear();
        self.size = (0, 0);
        self.cursor = 0;
    }

    fn ensure_allocated(
        &mut self,
        drm_fd: &DrmDeviceFd,
        width: u32,
        height: u32,
    ) -> anyhow::Result<()> {
        if self.size == (width, height) && self.slots.len() == CPU_DUMB_SLOT_COUNT {
            return Ok(());
        }
        self.clear();
        for _ in 0..CPU_DUMB_SLOT_COUNT {
            let buffer = drm_fd
                .create_dumb_buffer((width, height), Fourcc::Xrgb8888, 32)
                .context("failed to create KMS dumb buffer for CPU scanout fallback")?;
            let fb = match ControlDevice::add_framebuffer(drm_fd, &buffer, 24, 32) {
                Ok(fb) => fb,
                Err(err) => {
                    let _ = drm_fd.destroy_dumb_buffer(buffer);
                    return Err(err).context("failed to register KMS dumb framebuffer");
                }
            };
            self.slots.push(CpuDumbSlot {
                buffer,
                fb,
                drm_fd: drm_fd.clone(),
            });
        }
        self.size = (width, height);
        self.cursor = 0;
        Ok(())
    }

    fn acquire_free_slot(
        &mut self,
        busy_a: Option<usize>,
        busy_b: Option<usize>,
    ) -> Option<(usize, &mut CpuDumbSlot)> {
        let idx = select_free_dumb_slot_index(self.slots.len(), self.cursor, busy_a, busy_b)?;
        self.cursor = (idx + 1) % self.slots.len();
        self.slots.get_mut(idx).map(|slot| (idx, slot))
    }
}

/// Owned KMS dumb buffer + DRM `ARGB8888` framebuffer handle backing [`DrmHardwareCursor`].
struct CursorDumbBuffer {
    buffer: DumbBuffer,
    fb: framebuffer::Handle,
    width: u32,
    height: u32,
    drm_fd: DrmDeviceFd,
}

impl Drop for CursorDumbBuffer {
    fn drop(&mut self) {
        if let Err(err) = self.drm_fd.destroy_framebuffer(self.fb) {
            warn!(fb = ?self.fb, error = %err, "failed to destroy hardware cursor DRM framebuffer");
        }
        if let Err(err) = self.drm_fd.destroy_dumb_buffer(self.buffer) {
            warn!(error = %err, "failed to destroy hardware cursor DRM dumb buffer");
        }
    }
}

/// Pure cursor source classification derived from [`CursorImageStatus`] and compositor state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HardwareCursorSource {
    /// Compositor default or named cursor shape using the resolved XCursor/fallback sprite.
    DefaultOrNamed {
        width: u32,
        height: u32,
        hotspot_x: i32,
        hotspot_y: i32,
    },
    /// Cursor intentionally hidden (client requested `Hidden` or pointer is locked).
    Hidden,
    /// Client-provided Wayland `CursorImageStatus::Surface` with inspected bounds and hotspot.
    Surface {
        width: u32,
        height: u32,
        hotspot_x: i32,
        hotspot_y: i32,
        is_argb8888: bool,
        can_upload_to_dumb: bool,
    },
}

/// Pure presentation decision returned by [`plan_hardware_cursor`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HardwareCursorPlan {
    /// Present the pointer on the KMS hardware cursor plane (`DRM_PLANE_TYPE_CURSOR`).
    UseHardware {
        x: i32,
        y: i32,
        hotspot_x: i32,
        hotspot_y: i32,
    },
    /// Hide the hardware cursor plane (cursor is hidden; no software cursor is drawn).
    HideHardware,
    /// Disable any active hardware cursor plane and fall back transparently to software cursor
    /// compositing in [`StageBSceneHost`].
    FallbackSoftware,
}

/// Pure state machine tracking KMS cursor plane availability, activation, and hardware
/// attachment so atomic error fallbacks always emit a disable `PlaneState` until KMS confirms it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct AtomicCursorPlaneTracker {
    available: bool,
    active: bool,
    plane_attached: bool,
}

impl AtomicCursorPlaneTracker {
    const fn is_active(self) -> bool {
        self.available && self.active
    }

    fn mark_ready(&mut self) {
        self.available = true;
        self.active = false;
    }

    fn set_active(&mut self, active: bool) {
        self.active = self.available && active;
    }

    fn disable_after_atomic_error(&mut self) {
        // Keep `plane_attached` intact so the next atomic commit emits `PlaneState { config: None }`
        // and clears the hardware cursor plane cleanly, preventing double cursors.
        self.available = false;
        self.active = false;
    }

    fn mark_atomic_commit_applied(&mut self) {
        self.plane_attached = self.is_active();
    }

    fn reset_after_pause(&mut self) {
        self.active = false;
        self.plane_attached = false;
    }
}

/// Builds the atomic KMS cursor [`PlaneState`] for `tracker` + `handle`.
///
/// Emits `Some(PlaneState { handle, config: Some(...) })` when active,
/// `Some(PlaneState { handle, config: None })` when inactive/disabled while still attached on the
/// CRTC, and `None` once confirmed detached.
fn build_atomic_cursor_plane_state(
    tracker: AtomicCursorPlaneTracker,
    handle: plane::Handle,
    fb_and_size: Option<(framebuffer::Handle, u32, u32)>,
    target_pos: (i32, i32),
    target_hotspot: (i32, i32),
    transform: Transform,
) -> Option<PlaneState<'static>> {
    if tracker.is_active() {
        let (fb, width, height) = fb_and_size?;
        let w_i32 = i32::try_from(width).unwrap_or(64);
        let h_i32 = i32::try_from(height).unwrap_or(64);
        let dst_size = if map_smithay_transform(transform).swaps_axes() {
            (h_i32, w_i32)
        } else {
            (w_i32, h_i32)
        };
        Some(PlaneState {
            handle,
            config: Some(PlaneConfig {
                src: Rectangle::from_size((f64::from(width), f64::from(height)).into()),
                dst: Rectangle::new(
                    (
                        target_pos.0.saturating_sub(target_hotspot.0),
                        target_pos.1.saturating_sub(target_hotspot.1),
                    )
                        .into(),
                    dst_size.into(),
                ),
                transform,
                alpha: 1.0,
                damage_clips: None,
                fb,
                fence: None,
            }),
        })
    } else if tracker.plane_attached {
        Some(PlaneState {
            handle,
            config: None,
        })
    } else {
        None
    }
}

/// Downgrades hardware cursor plane transform support to `[OutputTransform::Normal]` when an atomic
/// commit fails with a non-`Normal` cursor `target_transform`.
///
/// Returns `true` if a non-`Normal` transform was in use and downgraded (allowing the next redraw
/// to pre-rotate the sprite via [`CursorSprite::transformed`] and keep the hardware cursor plane
/// + Direct Scanout active), or `false` if the commit already used `Transform::Normal`.
fn downgrade_cursor_transform_support(
    supported_transforms: &mut Vec<OutputTransform>,
    target_transform: Transform,
) -> bool {
    if target_transform == Transform::Normal {
        return false;
    }
    *supported_transforms = vec![OutputTransform::Normal];
    true
}

/// Computes the cursor plane origin `(x - hotspot_x, y - hotspot_y)` shared by atomic and legacy
/// KMS cursor moves.
const fn cursor_plane_origin(pos: (i32, i32), hotspot: (i32, i32)) -> (i32, i32) {
    (
        pos.0.saturating_sub(hotspot.0),
        pos.1.saturating_sub(hotspot.1),
    )
}

/// Snapshot of the last atomic KMS hardware cursor state committed to the CRTC.
type AtomicCursorAppliedState = (framebuffer::Handle, (i32, i32), (i32, i32), Transform);

/// Returns `true` when an atomic KMS hardware cursor plane has an uncommitted attach/detach
/// transition or a modified `(fb, pos, hotspot, transform)` state that requires a synchronized
/// multi-plane commit instead of a primary-plane-only async page flip.
#[must_use]
fn atomic_cursor_has_pending_update(
    is_legacy: bool,
    tracker: AtomicCursorPlaneTracker,
    current_state: Option<AtomicCursorAppliedState>,
    last_applied: Option<AtomicCursorAppliedState>,
) -> bool {
    if is_legacy {
        return false;
    }
    if tracker.plane_attached != tracker.is_active() {
        return true;
    }
    tracker.is_active() && current_state != last_applied
}

/// Cached KMS property handles on a CRTC cursor plane required for cursor-plane-only atomic
/// position updates (`CRTC_X` and `CRTC_Y`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct DrmCursorPlaneAtomicProps {
    crtc_x: Option<property::Handle>,
    crtc_y: Option<property::Handle>,
}

impl DrmCursorPlaneAtomicProps {
    /// Probes `plane` on `drm` for `"CRTC_X"` and `"CRTC_Y"` property handles.
    fn probe(drm: &impl ControlDevice, plane: plane::Handle) -> Self {
        let Ok(props) = drm.get_properties(plane) else {
            return Self::default();
        };
        let mut out = Self::default();
        for (&handle, _) in props.iter() {
            let Ok(info) = drm.get_property(handle) else {
                continue;
            };
            match info.name().to_bytes() {
                b"CRTC_X" => out.crtc_x = Some(handle),
                b"CRTC_Y" => out.crtc_y = Some(handle),
                _ => {}
            }
        }
        out
    }

    const fn is_supported(self) -> bool {
        self.crtc_x.is_some() && self.crtc_y.is_some()
    }
}

/// Returns `true` when `err` represents a transient kernel `EBUSY` (`errno == 16`) response.
fn is_io_error_busy(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::ResourceBusy || err.raw_os_error() == Some(16)
}

/// Returns `true` when a Smithay [`smithay::backend::drm::DrmError`] wraps a transient kernel
/// `EBUSY` response from `drmModeAtomicCommit` / `drmModePageFlip`.
fn is_drm_error_busy(err: &smithay::backend::drm::DrmError) -> bool {
    matches!(
        err,
        smithay::backend::drm::DrmError::Access(access) if is_io_error_busy(&access.source)
    )
}

/// Submits a cursor-plane-only atomic KMS commit updating only `CRTC_X` and `CRTC_Y` using
/// `AtomicCommitFlags::NONBLOCK` (without `PAGE_FLIP_EVENT` or `ALLOW_MODESET`).
///
/// Precondition: `cursor_plane` is already attached on its CRTC with the target `FB_ID`,
/// dimensions, and transform, so only its screen-space origin `(origin.0, origin.1)` changed.
fn submit_drm_cursor_plane_move(
    drm: &impl ControlDevice,
    cursor_plane: plane::Handle,
    props: DrmCursorPlaneAtomicProps,
    origin: (i32, i32),
) -> std::io::Result<()> {
    let (Some(crtc_x_prop), Some(crtc_y_prop)) = (props.crtc_x, props.crtc_y) else {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "DRM cursor plane is missing CRTC_X/CRTC_Y property handles for cursor-only atomic commit",
        ));
    };
    let mut req = AtomicModeReq::new();
    req.add_property(
        cursor_plane,
        crtc_x_prop,
        property::Value::SignedRange(i64::from(origin.0)),
    );
    req.add_property(
        cursor_plane,
        crtc_y_prop,
        property::Value::SignedRange(i64::from(origin.1)),
    );
    drm.atomic_commit(AtomicCommitFlags::NONBLOCK, req)
}

/// Snapshot of global compositor and input state captured around `handle_drm_input` to decide
/// whether a pointer motion event is eligible for a cursor-plane-only DRM update instead of a
/// full-scene redraw across all enabled outputs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PointerMotionCommitContext {
    /// Whether the handled input event was `PointerMotion` or `PointerMotionAbsolute`.
    is_pointer_motion: bool,
    /// Whether this input event woke one or more sleeping DPMS outputs.
    woke_dpms: bool,
    /// Whether `SsdHoverState` changed visual hover zone or resize icon.
    ssd_hover_changed: bool,
    /// Whether an interactive compositor move/resize grab is active.
    active_grab: bool,
    /// Whether workspace overview mode is active.
    overview_active: bool,
    /// Whether a Wayland drag-and-drop session or drag icon surface is active.
    dnd_active: bool,
    /// Whether a Wayland pointer lock or confinement constraint is active.
    pointer_constraint_active: bool,
    /// Whether `KylverState::needs_redraw` is already set (e.g., cursor sprite/surface change,
    /// focus-follows-mouse focus change, output focus change, or dispatched compositor action).
    state_needs_redraw: bool,
    /// Whether `core.focused_window()` changed during this pointer motion.
    focused_window_changed: bool,
    /// Whether `core.focused_output()` changed during this pointer motion.
    focused_output_changed: bool,
    /// Whether the hardware cursor owner output changed (cross-output pointer transition).
    cursor_owner_output_changed: bool,
    /// Whether a VT switch was queued while handling this event.
    vt_switch_pending: bool,
}

/// Returns `true` when global compositor and input state allows handling a pointer motion event
/// via direct hardware cursor plane updates rather than marking all enabled outputs dirty.
#[must_use]
const fn should_use_cursor_plane_only_commit(ctx: PointerMotionCommitContext) -> bool {
    ctx.is_pointer_motion
        && !ctx.woke_dpms
        && !ctx.ssd_hover_changed
        && !ctx.active_grab
        && !ctx.overview_active
        && !ctx.dnd_active
        && !ctx.pointer_constraint_active
        && !ctx.state_needs_redraw
        && !ctx.focused_window_changed
        && !ctx.focused_output_changed
        && !ctx.cursor_owner_output_changed
        && !ctx.vt_switch_pending
}

/// Per-output cursor and presentation state snapshot captured immediately after
/// [`sync_all_hw_cursors`] to plan whether an output can update via cursor-plane-only DRM commit
/// or must fall back to `needs_redraw = true`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OutputCursorMotionSnapshot {
    /// Whether this output slot is enabled and powered on (`!dpms_off`).
    is_active_output: bool,
    /// Whether this output mirrors another output (mirrored outputs render the cursor in software).
    is_mirror: bool,
    /// Whether this output uses legacy (non-atomic) KMS.
    is_legacy: bool,
    /// Whether the pointer currently belongs to this output (or to its mirror source).
    pointer_on_this_output: bool,
    /// Whether the hardware cursor plane was active on this output BEFORE `sync_all_hw_cursors`.
    was_hw_cursor_active: bool,
    /// Whether the hardware cursor plane is active on this output AFTER `sync_all_hw_cursors`.
    is_hw_cursor_active: bool,
    /// Whether this output still needs its initial modeset commit or has a pending modeset.
    needs_modeset_or_first_frame: bool,
    /// Whether a primary-plane VBlank/page-flip is already in flight on this CRTC.
    vblank_pending: bool,
    /// Whether this output slot already has `needs_redraw = true` scheduled.
    already_needs_redraw: bool,
    /// Whether the atomic cursor plane handle and `CRTC_X`/`CRTC_Y` properties are available.
    atomic_cursor_move_supported: bool,
    /// Atomic cursor plane attachment tracker.
    tracker: AtomicCursorPlaneTracker,
    /// Desired atomic cursor state `(fb, pos, hotspot, transform)` after `sync_all_hw_cursors`.
    current_atomic: Option<AtomicCursorAppliedState>,
    /// Last atomic cursor state confirmed committed to this CRTC.
    last_applied_atomic: Option<AtomicCursorAppliedState>,
}

/// Action to execute on a single DRM output slot for a pure pointer motion event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PointerMotionCommitPlan {
    /// No DRM commit and no scene redraw required on this output (inactive/unaffected output,
    /// legacy cursor ioctl already applied, or physical cursor origin unchanged).
    NoOp,
    /// Submit an atomic cursor-plane-only commit updating `CRTC_X`/`CRTC_Y` to `origin` with
    /// `AtomicCommitFlags::NONBLOCK` (no `PAGE_FLIP_EVENT`, no `needs_redraw`, no `vblank_pending`).
    AtomicCursorPlaneMove { origin: (i32, i32) },
    /// Fall back to marking this output slot dirty (`needs_redraw = true`) so the next full
    /// commit applies the cursor sprite/attach/detach/software-cursor/mirror update or coalesces
    /// the cursor position behind an in-flight `vblank_pending` primary flip.
    FallbackNeedsRedraw,
}

/// Evaluates [`PointerMotionCommitPlan`] for a single DRM output slot when global
/// [`should_use_cursor_plane_only_commit`] returned `true`.
#[must_use]
fn plan_output_cursor_motion_commit(snap: OutputCursorMotionSnapshot) -> PointerMotionCommitPlan {
    if !snap.is_active_output {
        return PointerMotionCommitPlan::NoOp;
    }

    // Mirrored outputs draw the cursor in software onto the mirrored framebuffer; only outputs
    // mirroring the pointer's current output need to redraw.
    if snap.is_mirror {
        return if snap.pointer_on_this_output {
            PointerMotionCommitPlan::FallbackNeedsRedraw
        } else {
            PointerMotionCommitPlan::NoOp
        };
    }

    if snap.is_legacy {
        // On legacy KMS, `sync_all_hw_cursors` already executed `set_cursor2`/`move_cursor` (on
        // the owner output) or `clear_cursor` (on non-owner outputs). Fall back to redraw only if
        // software cursor compositing is active or transitioning to/from hardware cursor so a
        // baked software cursor is never left stale on the primary plane.
        if snap.pointer_on_this_output {
            if snap.was_hw_cursor_active && snap.is_hw_cursor_active {
                return PointerMotionCommitPlan::NoOp;
            }
            return PointerMotionCommitPlan::FallbackNeedsRedraw;
        }
        return PointerMotionCommitPlan::NoOp;
    }

    // Atomic KMS path.
    if !snap.pointer_on_this_output {
        if !snap.was_hw_cursor_active && !snap.is_hw_cursor_active && !snap.tracker.plane_attached {
            return PointerMotionCommitPlan::NoOp;
        }
        return PointerMotionCommitPlan::FallbackNeedsRedraw;
    }

    if !snap.was_hw_cursor_active
        || !snap.is_hw_cursor_active
        || !snap.tracker.plane_attached
        || snap.needs_modeset_or_first_frame
        || !snap.atomic_cursor_move_supported
    {
        return PointerMotionCommitPlan::FallbackNeedsRedraw;
    }

    let (
        Some((cur_fb, cur_pos, cur_hotspot, cur_transform)),
        Some((prev_fb, prev_pos, prev_hotspot, prev_transform)),
    ) = (snap.current_atomic, snap.last_applied_atomic)
    else {
        return PointerMotionCommitPlan::FallbackNeedsRedraw;
    };

    // Sprite double-buffer `FB_ID` swap or plane rotation change requires a full synchronized
    // atomic commit rather than a position-only `CRTC_X`/`CRTC_Y` commit.
    if cur_fb != prev_fb || cur_transform != prev_transform {
        return PointerMotionCommitPlan::FallbackNeedsRedraw;
    }

    let cur_origin = cursor_plane_origin(cur_pos, cur_hotspot);
    let prev_origin = cursor_plane_origin(prev_pos, prev_hotspot);
    if cur_origin == prev_origin {
        return PointerMotionCommitPlan::NoOp;
    }

    // If a primary-plane flip is already in flight on this CRTC or a full redraw is already
    // queued for this turn, avoid a redundant or guaranteed-EBUSY atomic cursor-only commit and
    // coalesce the updated cursor position into the next frame.
    if snap.vblank_pending || snap.already_needs_redraw {
        return PointerMotionCommitPlan::FallbackNeedsRedraw;
    }

    PointerMotionCommitPlan::AtomicCursorPlaneMove { origin: cur_origin }
}

/// Outcome of uploading a named XCursor sprite into [`DrmHardwareCursor`]'s KMS dumb buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NamedCursorUpload {
    /// Sprite fit within [`HardwareCursorCaps`] and was packed into the active KMS dumb buffer.
    Uploaded {
        width: u32,
        height: u32,
        hotspot_x: i32,
        hotspot_y: i32,
    },
    /// Physical cursor sprite exceeded `caps.max_width`/`max_height`; caller MUST fall back to
    /// software cursor compositing rather than clipping or displaying a stale dumb buffer.
    Oversized {
        width: u32,
        height: u32,
        hotspot_x: i32,
        hotspot_y: i32,
    },
    /// Dumb buffer storage was unavailable or mapping failed.
    Unavailable,
}

/// Synchronizes a [`CursorThemeCache`] against `state_generation` and `effective_config`.
///
/// Returns `true` when any previously uploaded KMS cursor image must be invalidated and
/// re-uploaded (either because `(theme, size)` changed or because `state_generation` advanced).
fn sync_cursor_theme_for_generation(
    cursor_theme: &mut CursorThemeCache,
    current_generation: &mut u64,
    state_generation: u64,
    effective_config: (String, u32),
) -> bool {
    if *current_generation == state_generation {
        return false;
    }
    let was_initialized = *current_generation != u64::MAX;
    let reloaded = cursor_theme.reload(effective_config.0, effective_config.1);
    *current_generation = state_generation;
    reloaded || was_initialized
}

/// Pure planning helper evaluating whether a scale-aware named cursor sprite fits in `caps` or
/// must fall back to [`HardwareCursorPlan::FallbackSoftware`], returning the planned action plus
/// the resolved sprite's physical dimensions and hotspot.
#[cfg(test)]
fn plan_named_cursor_for_scale(
    cursor_theme: &mut CursorThemeCache,
    caps: &HardwareCursorCaps,
    icon: CursorIcon,
    scale_120: u32,
    pre_rotate: OutputTransform,
    available: bool,
    pointer_pos: (i32, i32),
) -> (HardwareCursorPlan, (u32, u32, i32, i32)) {
    let base_sprite = cursor_theme.get_for_scale(icon, scale_120).clone();
    let sprite = if pre_rotate == OutputTransform::Normal {
        base_sprite
    } else {
        base_sprite.transformed(pre_rotate)
    };
    let spec = (
        sprite.width,
        sprite.height,
        sprite.hotspot_x,
        sprite.hotspot_y,
    );
    let source = classify_cursor_status(
        &CursorImageStatus::Named(icon),
        false,
        false,
        Some(spec),
        None,
    );
    let plan = plan_hardware_cursor(caps, available, source, pointer_pos);
    (plan, spec)
}

/// KMS hardware cursor plane (`DRM_PLANE_TYPE_CURSOR`) controller with 100% safe double-buffered
/// `DumbBuffer` uploads, scale/rotation-aware `CursorIcon` theme support, per-output activation
/// gating, and transparent software-cursor fallback.
struct DrmHardwareCursor {
    drm_fd: DrmDeviceFd,
    crtc: crtc::Handle,
    cursor_plane: Option<plane::Handle>,
    atomic_move_props: DrmCursorPlaneAtomicProps,
    supported_transforms: Vec<OutputTransform>,
    is_legacy: bool,
    caps: HardwareCursorCaps,
    /// Double-buffered cursor dumb buffers so every cursor shape change swaps to a fresh DRM
    /// `FB_ID` (required for atomic KMS drivers like NVIDIA to notice cursor image updates).
    storage: [Option<CursorDumbBuffer>; 2],
    active_slot: usize,
    cursor_theme: CursorThemeCache,
    cursor_generation: u64,
    uploaded_scale_120: u32,
    uploaded_key: Option<(CursorIcon, u32, OutputTransform)>,
    uploaded_size: (u32, u32),
    uploaded_hotspot: (i32, i32),
    tracker: AtomicCursorPlaneTracker,
    applied_legacy_hotspot: Option<(i32, i32)>,
    last_applied_atomic: Option<AtomicCursorAppliedState>,
    target_pos: (i32, i32),
    target_hotspot: (i32, i32),
    target_transform: Transform,
}

impl DrmHardwareCursor {
    fn new(
        drm_fd: DrmDeviceFd,
        crtc: crtc::Handle,
        cursor_size: smithay::utils::Size<u32, BufferCoords>,
        cursor_plane_info: Option<&PlaneInfo>,
        atomic_move_props: DrmCursorPlaneAtomicProps,
        supported_transforms: Vec<OutputTransform>,
        is_legacy: bool,
    ) -> Self {
        let supports_argb8888 = match cursor_plane_info {
            Some(info) => {
                info.formats.iter().next().is_none()
                    || info.formats.iter().any(|fmt| fmt.code == Fourcc::Argb8888)
            }
            None => cursor_size.w > 0 && cursor_size.h > 0,
        };
        let caps = HardwareCursorCaps {
            max_width: cursor_size.w,
            max_height: cursor_size.h,
            supports_argb8888,
        };
        let mut cursor = Self {
            drm_fd,
            crtc,
            cursor_plane: cursor_plane_info.map(|info| info.handle),
            atomic_move_props,
            supported_transforms,
            is_legacy,
            caps,
            storage: [None, None],
            active_slot: 0,
            cursor_theme: CursorThemeCache::from_env(),
            cursor_generation: u64::MAX,
            uploaded_scale_120: 0,
            uploaded_key: None,
            uploaded_size: (
                u32::try_from(CURSOR_WIDTH.max(1)).unwrap_or(16),
                u32::try_from(CURSOR_HEIGHT.max(1)).unwrap_or(22),
            ),
            uploaded_hotspot: (0, 0),
            tracker: AtomicCursorPlaneTracker::default(),
            applied_legacy_hotspot: None,
            last_applied_atomic: None,
            target_pos: (0, 0),
            target_hotspot: (0, 0),
            target_transform: Transform::Normal,
        };
        cursor.reinitialize();
        cursor
    }

    fn allocate_cursor_slot(&self, buf_w: u32, buf_h: u32) -> Option<CursorDumbBuffer> {
        let buffer = match self
            .drm_fd
            .create_dumb_buffer((buf_w, buf_h), Fourcc::Argb8888, 32)
        {
            Ok(buf) => buf,
            Err(err) => {
                warn!(
                    width = buf_w,
                    height = buf_h,
                    error = %err,
                    "failed to create DRM hardware cursor dumb buffer"
                );
                return None;
            }
        };
        let fb = match ControlDevice::add_framebuffer(&self.drm_fd, &buffer, 32, 32) {
            Ok(fb) => fb,
            Err(err) => {
                warn!(
                    error = %err,
                    "failed to register ARGB8888 DRM framebuffer for hardware cursor"
                );
                let _ = self.drm_fd.destroy_dumb_buffer(buffer);
                return None;
            }
        };
        Some(CursorDumbBuffer {
            buffer,
            fb,
            width: buf_w,
            height: buf_h,
            drm_fd: self.drm_fd.clone(),
        })
    }

    fn upload_named_icon(
        &mut self,
        icon: CursorIcon,
        scale_120: u32,
        pre_rotate: OutputTransform,
    ) -> NamedCursorUpload {
        let key = (icon, scale_120, pre_rotate);
        if self.uploaded_key == Some(key)
            && self.uploaded_scale_120 == scale_120
            && self.storage[self.active_slot].is_some()
        {
            return NamedCursorUpload::Uploaded {
                width: self.uploaded_size.0,
                height: self.uploaded_size.1,
                hotspot_x: self.uploaded_hotspot.0,
                hotspot_y: self.uploaded_hotspot.1,
            };
        }

        let base_sprite = self.cursor_theme.get_for_scale(icon, scale_120).clone();
        let sprite = if pre_rotate == OutputTransform::Normal {
            base_sprite
        } else {
            base_sprite.transformed(pre_rotate)
        };
        if sprite.width > self.caps.max_width || sprite.height > self.caps.max_height {
            return NamedCursorUpload::Oversized {
                width: sprite.width,
                height: sprite.height,
                hotspot_x: sprite.hotspot_x,
                hotspot_y: sprite.hotspot_y,
            };
        }

        let target_slot = if (self.uploaded_key.is_some() || self.tracker.plane_attached)
            && self.storage[1 - self.active_slot].is_some()
        {
            1 - self.active_slot
        } else if self.storage[self.active_slot].is_some() {
            self.active_slot
        } else {
            return NamedCursorUpload::Unavailable;
        };

        let Some(slot) = self.storage[target_slot].as_mut() else {
            return NamedCursorUpload::Unavailable;
        };
        let pitch = slot.buffer.pitch();
        let buf_w = slot.width;
        let buf_h = slot.height;
        let pack_res = match self.drm_fd.map_dumb_buffer(&mut slot.buffer) {
            Ok(mut mapping) => pack_argb8888_premul_cursor(
                &sprite.argb8888_premul,
                sprite.width,
                sprite.height,
                &mut mapping,
                buf_w,
                buf_h,
                pitch,
            ),
            Err(err) => Err(format!("map_dumb_buffer failed: {err}")),
        };
        if let Err(err) = pack_res {
            warn!(
                ?icon,
                scale_120,
                ?pre_rotate,
                error = %err,
                "failed to upload cursor sprite into ARGB8888 dumb buffer"
            );
            return NamedCursorUpload::Unavailable;
        }

        self.active_slot = target_slot;
        self.uploaded_key = Some(key);
        self.uploaded_scale_120 = scale_120;
        self.uploaded_size = (sprite.width, sprite.height);
        self.uploaded_hotspot = (sprite.hotspot_x, sprite.hotspot_y);
        self.applied_legacy_hotspot = None;
        NamedCursorUpload::Uploaded {
            width: sprite.width,
            height: sprite.height,
            hotspot_x: sprite.hotspot_x,
            hotspot_y: sprite.hotspot_y,
        }
    }

    fn reinitialize(&mut self) {
        let prev_atomic_attached = !self.is_legacy && self.tracker.plane_attached;
        self.release();
        self.tracker.plane_attached = prev_atomic_attached;

        let default_sprite = self.cursor_theme.get(CursorIcon::Default).clone();
        let default_probe = HardwareCursorCandidate {
            width: default_sprite.width,
            height: default_sprite.height,
            hotspot_x: default_sprite.hotspot_x,
            hotspot_y: default_sprite.hotspot_y,
            x: 0,
            y: 0,
            visible: true,
            is_argb8888: true,
        };
        if !evaluate_hardware_cursor(&self.caps, &default_probe) {
            debug!(
                caps = ?self.caps,
                "DRM hardware cursor plane unavailable or incompatible with default sprite; using software cursor"
            );
            self.tracker.available = false;
            return;
        }
        if !self.is_legacy && self.cursor_plane.is_none() {
            debug!(
                "atomic DRM surface exposes no DRM_PLANE_TYPE_CURSOR plane; using software cursor"
            );
            self.tracker.available = false;
            return;
        }

        let buf_w = self.caps.max_width;
        let buf_h = self.caps.max_height;
        let Some(slot0) = self.allocate_cursor_slot(buf_w, buf_h) else {
            self.tracker.available = false;
            return;
        };
        let slot1 = self.allocate_cursor_slot(buf_w, buf_h);
        self.storage = [Some(slot0), slot1];
        self.active_slot = 0;

        if !matches!(
            self.upload_named_icon(CursorIcon::Default, 120, OutputTransform::Normal),
            NamedCursorUpload::Uploaded { .. }
        ) {
            self.storage = [None, None];
            self.tracker.available = false;
            return;
        }
        self.tracker.mark_ready();
        self.applied_legacy_hotspot = None;
    }

    fn release(&mut self) {
        if self.is_legacy && self.tracker.plane_attached {
            let _ = legacy_clear_cursor(&self.drm_fd, self.crtc);
        }
        self.storage = [None, None];
        self.active_slot = 0;
        self.cursor_generation = u64::MAX;
        self.uploaded_scale_120 = 0;
        self.uploaded_key = None;
        self.applied_legacy_hotspot = None;
        self.last_applied_atomic = None;
        self.target_transform = Transform::Normal;
        self.tracker.reset_after_pause();
    }

    fn is_available(&self) -> bool {
        self.tracker.available
            && self.storage[self.active_slot].is_some()
            && self.uploaded_key.is_some()
    }

    /// Returns `true` when the KMS hardware cursor plane is actively presenting the pointer so
    /// Direct Scanout remains engaged and software cursor compositing is skipped.
    fn is_active(&self) -> bool {
        self.is_available() && self.tracker.is_active()
    }

    /// Hides the hardware cursor plane cleanly on this output (used on every output that does not
    /// currently contain `state.pointer_location`).
    fn hide(&mut self) {
        self.tracker.set_active(false);
        self.target_transform = Transform::Normal;
        if self.is_legacy && self.tracker.plane_attached {
            if let Err(err) = legacy_clear_cursor(&self.drm_fd, self.crtc) {
                debug!(error = %err, "failed to clear legacy DRM hardware cursor");
            }
            self.tracker.plane_attached = false;
            self.applied_legacy_hotspot = None;
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "per-output hardware cursor sync requires compositor state, SSD hover icon, output ownership flag, logical rect, physical size, scale, and transform"
    )]
    fn sync_for_output(
        &mut self,
        state: &KylverState,
        ssd_cursor: SsdCursorIcon,
        pointer_on_this_output: bool,
        logical_rect: Rect,
        physical_size: (u32, u32),
        scale_120: u32,
        output_transform: OutputTransform,
    ) {
        if sync_cursor_theme_for_generation(
            &mut self.cursor_theme,
            &mut self.cursor_generation,
            state.cursor_generation(),
            state.effective_cursor_config(),
        ) {
            self.uploaded_key = None;
            self.uploaded_scale_120 = 0;
            self.applied_legacy_hotspot = None;
        }

        if !pointer_on_this_output {
            self.hide();
            return;
        }

        let transform_plan = if self.is_legacy {
            PlaneTransformPlan {
                kms_transform: Transform::Normal,
                pre_rotate: output_transform,
            }
        } else {
            resolve_plane_transform_for_buffer(
                OutputTransform::Normal,
                output_transform,
                &self.supported_transforms,
            )
        };

        let session_locked = state.core.is_locked();
        let active_lock_client = session_locked
            .then(|| state.session_lock.active_client_id())
            .flatten();
        let force_default_cursor = if session_locked {
            active_lock_client.is_none()
        } else {
            state.shell.has_visible_overlay_or_launcher() || state.core.is_overview_active()
        };
        let pointer_locked = !session_locked && state.is_pointer_locked();
        let local_x = state.pointer_location.x - f64::from(logical_rect.x);
        let local_y = state.pointer_location.y - f64::from(logical_rect.y);
        let scale = f64::from(scale_120.clamp(60, 480)) / 120.0;
        let pointer_pos =
            map_point_logical_to_physical(local_x, local_y, scale, physical_size, output_transform);

        let ssd_override_icon = (!session_locked
            && !force_default_cursor
            && ssd_cursor != SsdCursorIcon::Default
            && !pointer_obstructed_above_windows(state))
        .then(|| ssd_cursor_to_cursor_icon(ssd_cursor));

        let effective_status = if let Some(icon) = ssd_override_icon {
            CursorImageStatus::Named(icon)
        } else if session_locked {
            match &state.cursor_status {
                CursorImageStatus::Surface(surface) => {
                    let owned_by_locker = active_lock_client.as_ref().is_some_and(|lock_client| {
                        surface.client().is_some_and(|c| c.id() == *lock_client)
                    });
                    if owned_by_locker {
                        state.cursor_status.clone()
                    } else {
                        CursorImageStatus::default_named()
                    }
                }
                other => other.clone(),
            }
        } else {
            state.cursor_status.clone()
        };

        let (named_spec, named_upload_ok) = if force_default_cursor {
            match self.upload_named_icon(CursorIcon::Default, scale_120, transform_plan.pre_rotate)
            {
                NamedCursorUpload::Uploaded {
                    width,
                    height,
                    hotspot_x,
                    hotspot_y,
                } => (Some((width, height, hotspot_x, hotspot_y)), true),
                NamedCursorUpload::Oversized {
                    width,
                    height,
                    hotspot_x,
                    hotspot_y,
                } => (Some((width, height, hotspot_x, hotspot_y)), false),
                NamedCursorUpload::Unavailable => (None, false),
            }
        } else if !pointer_locked && let CursorImageStatus::Named(icon) = effective_status {
            match self.upload_named_icon(icon, scale_120, transform_plan.pre_rotate) {
                NamedCursorUpload::Uploaded {
                    width,
                    height,
                    hotspot_x,
                    hotspot_y,
                } => (Some((width, height, hotspot_x, hotspot_y)), true),
                NamedCursorUpload::Oversized {
                    width,
                    height,
                    hotspot_x,
                    hotspot_y,
                } => (Some((width, height, hotspot_x, hotspot_y)), false),
                NamedCursorUpload::Unavailable => (None, false),
            }
        } else {
            (None, true)
        };

        let surface_info = match effective_status {
            CursorImageStatus::Surface(ref surface) if !force_default_cursor => {
                inspect_cursor_surface_spec(surface)
            }
            _ => None,
        };
        let source = classify_cursor_status(
            &effective_status,
            force_default_cursor,
            pointer_locked,
            named_spec,
            surface_info,
        );
        let plan = plan_hardware_cursor(
            &self.caps,
            self.is_available() && named_upload_ok,
            source,
            pointer_pos,
        );

        match plan {
            HardwareCursorPlan::UseHardware {
                x,
                y,
                hotspot_x,
                hotspot_y,
            } => {
                let effective_hotspot = if transform_plan.kms_transform != Transform::Normal {
                    let (buf_w, buf_h) = self.storage[self.active_slot]
                        .as_ref()
                        .map_or((self.caps.max_width, self.caps.max_height), |s| {
                            (s.width, s.height)
                        });
                    map_buffer_hotspot_for_transform(
                        hotspot_x,
                        hotspot_y,
                        buf_w,
                        buf_h,
                        transform_plan.kms_transform,
                    )
                } else {
                    (hotspot_x, hotspot_y)
                };
                self.target_pos = (x, y);
                self.target_hotspot = effective_hotspot;
                self.target_transform = transform_plan.kms_transform;
                self.tracker.set_active(true);
                if self.is_legacy {
                    if let Some(ref storage) = self.storage[self.active_slot] {
                        let hotspot = effective_hotspot;
                        let needs_set_cursor = !self.tracker.plane_attached
                            || self.applied_legacy_hotspot != Some(hotspot);
                        let set_res = if needs_set_cursor {
                            legacy_set_cursor2(&self.drm_fd, self.crtc, &storage.buffer, hotspot)
                        } else {
                            Ok(())
                        };
                        let move_pos = cursor_plane_origin((x, y), hotspot);
                        let move_res = set_res
                            .and_then(|()| legacy_move_cursor(&self.drm_fd, self.crtc, move_pos));
                        if let Err(err) = move_res {
                            warn!(
                                error = %err,
                                "legacy DRM set_cursor/move_cursor failed; falling back to software cursor"
                            );
                            self.disable_after_error();
                        } else {
                            self.tracker.plane_attached = true;
                            self.applied_legacy_hotspot = Some(hotspot);
                        }
                    } else {
                        self.tracker.set_active(false);
                    }
                }
            }
            HardwareCursorPlan::HideHardware | HardwareCursorPlan::FallbackSoftware => {
                self.hide();
            }
        }
    }

    fn atomic_plane_state(&self) -> Option<PlaneState<'static>> {
        if self.is_legacy {
            return None;
        }
        let handle = self.cursor_plane?;
        let fb_and_size = self.storage[self.active_slot]
            .as_ref()
            .map(|s| (s.fb, s.width, s.height));
        build_atomic_cursor_plane_state(
            self.tracker,
            handle,
            fb_and_size,
            self.target_pos,
            self.target_hotspot,
            self.target_transform,
        )
    }

    fn current_atomic_state(&self) -> Option<AtomicCursorAppliedState> {
        self.storage[self.active_slot].as_ref().map(|s| {
            (
                s.fb,
                self.target_pos,
                self.target_hotspot,
                self.target_transform,
            )
        })
    }

    fn mark_atomic_commit_applied(&mut self) {
        if !self.is_legacy {
            self.tracker.mark_atomic_commit_applied();
            self.last_applied_atomic = if self.tracker.is_active() {
                self.current_atomic_state()
            } else {
                None
            };
        }
    }

    fn has_pending_atomic_update(&self) -> bool {
        atomic_cursor_has_pending_update(
            self.is_legacy,
            self.tracker,
            self.current_atomic_state(),
            self.last_applied_atomic,
        )
    }

    const fn cursor_plane(&self) -> Option<plane::Handle> {
        self.cursor_plane
    }

    const fn atomic_move_props(&self) -> DrmCursorPlaneAtomicProps {
        self.atomic_move_props
    }

    /// Submits a cursor-plane-only atomic `CRTC_X`/`CRTC_Y` update and records it as applied on
    /// success. On failure (including `EBUSY`), leaves `last_applied_atomic` untouched so the
    /// updated cursor position is preserved and committed on the next full frame.
    fn apply_atomic_cursor_plane_move(
        &mut self,
        drm: &impl ControlDevice,
        origin: (i32, i32),
    ) -> std::io::Result<()> {
        let Some(plane) = self.cursor_plane else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "atomic DRM hardware cursor has no cursor plane handle",
            ));
        };
        submit_drm_cursor_plane_move(drm, plane, self.atomic_move_props, origin)?;
        self.mark_atomic_commit_applied();
        Ok(())
    }

    /// Handles an atomic commit failure while the hardware cursor plane was active.
    ///
    /// When the failing commit used a non-`Normal` hardware plane rotation, downgrades
    /// `supported_transforms` to `[OutputTransform::Normal]` while preserving `tracker.available`
    /// so the next redraw pre-rotates the sprite via `CursorSprite::transformed` and keeps HW
    /// cursor + Direct Scanout alive. Returns `true` if downgraded to pre-rotated HW cursor, or
    /// `false` if hardware cursor was permanently disabled via [`Self::disable_after_error`].
    fn handle_atomic_commit_error(&mut self) -> bool {
        if !self.is_legacy
            && downgrade_cursor_transform_support(
                &mut self.supported_transforms,
                self.target_transform,
            )
        {
            self.uploaded_key = None;
            self.uploaded_scale_120 = 0;
            self.target_transform = Transform::Normal;
            // Temporarily deactivate cursor on this immediate retry commit while keeping
            // `tracker.available = true` so the next `sync_for_output` re-uploads a pre-rotated
            // sprite and presents with `Transform::Normal`.
            self.tracker.set_active(false);
            return true;
        }
        self.disable_after_error();
        false
    }

    fn disable_after_error(&mut self) {
        if self.is_legacy {
            if self.tracker.plane_attached {
                let _ = legacy_clear_cursor(&self.drm_fd, self.crtc);
            }
            self.tracker.available = false;
            self.tracker.active = false;
            self.tracker.plane_attached = false;
            self.applied_legacy_hotspot = None;
        } else {
            // Preserve `plane_attached` so the next atomic commit explicitly disables the cursor
            // plane on the CRTC before `mark_atomic_commit_applied()` clears it.
            self.tracker.disable_after_atomic_error();
        }
    }
}

/// Cached DRM framebuffer exported from a promoted shell overlay panel's DMA-BUF.
struct CachedOverlayFb {
    target_generation: u64,
    fb: Arc<GbmFramebuffer>,
    width: u32,
    height: u32,
}

/// Active frame buffer ownership held while queued for or scanning out on the DRM CRTC.
enum PresentedBuffer {
    CompositedGbm {
        _slot: Slot<GbmBuffer>,
    },
    CompositedDumb {
        slot_index: usize,
    },
    DirectScanout {
        _fb: Arc<GbmFramebuffer>,
        _overlay_fbs: Vec<Arc<GbmFramebuffer>>,
        _held_buffer: Option<RendererBuffer>,
    },
}

/// Active or pending DRM CRTC frame bundling framebuffer lifetime ownership, optional atomic
/// `FB_DAMAGE_CLIPS` property blob ownership (destroyed automatically on [`Drop`]), and drained
/// `wp_presentation_feedback` callbacks.
struct PresentedFrame {
    buffer: PresentedBuffer,
    feedbacks: PendingPresentationFeedbacks,
    _damage_clips: Option<PlaneDamageClips>,
}

impl PresentedFrame {
    const fn new(buffer: PresentedBuffer, feedbacks: PendingPresentationFeedbacks) -> Self {
        Self {
            buffer,
            feedbacks,
            _damage_clips: None,
        }
    }

    const fn new_with_damage_clips(
        buffer: PresentedBuffer,
        feedbacks: PendingPresentationFeedbacks,
        damage_clips: Option<PlaneDamageClips>,
    ) -> Self {
        Self {
            buffer,
            feedbacks,
            _damage_clips: damage_clips,
        }
    }

    const fn dumb_slot_index(&self) -> Option<usize> {
        match &self.buffer {
            PresentedBuffer::CompositedDumb { slot_index } => Some(*slot_index),
            PresentedBuffer::CompositedGbm { .. } | PresentedBuffer::DirectScanout { .. } => None,
        }
    }
}

/// Pure evaluation inputs determining whether KMS `VRR_ENABLED` should be active for a frame.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct VrrEvaluationContext {
    mode: VrrMode,
    vrr_capable: bool,
    has_vrr_prop: bool,
    output_active: bool,
    has_fullscreen_surface: bool,
    session_locked: bool,
    overview_active: bool,
    obscured_by_modal: bool,
    workspace_sliding: bool,
    has_active_grab: bool,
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
const fn resolve_desired_vrr(ctx: VrrEvaluationContext) -> bool {
    if !ctx.output_active || !ctx.vrr_capable || !ctx.has_vrr_prop {
        return false;
    }
    match ctx.mode {
        VrrMode::Off => false,
        VrrMode::On => true,
        VrrMode::FullscreenOnly => {
            ctx.has_fullscreen_surface
                && !ctx.session_locked
                && !ctx.overview_active
                && !ctx.obscured_by_modal
                && !ctx.workspace_sliding
                && !ctx.has_active_grab
        }
    }
}

/// Planned atomic KMS VRR transition for the upcoming frame submission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VrrCommitPlan {
    /// Committed CRTC `VRR_ENABLED` state already matches desired state; no toggle needed.
    Unchanged { active: bool },
    /// Desired `VRR_ENABLED` state differs from committed state (or requires resync after reset).
    Toggle { target: bool, require_modeset: bool },
}

/// Prepared VRR state passed into plane submission so seamless flips and `ALLOW_MODESET` fallback
/// retries keep `DrmVrrController` strictly synchronized with committed KMS state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct PreparedVrrCommit {
    target_enabled: bool,
    toggled: bool,
    require_modeset: bool,
}

/// Per-output KMS Variable Refresh Rate (`vrr_capable` / `VRR_ENABLED`) state controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DrmVrrController {
    mode: VrrMode,
    connector_capable: bool,
    vrr_prop: Option<property::Handle>,
    requires_modeset: bool,
    committed_enabled: Option<bool>,
    runtime_disabled_on_error: bool,
    post_flip_idle_cb_ready: bool,
}

impl DrmVrrController {
    fn from_parts(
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

    fn probe(
        drm: &impl ControlDevice,
        drm_surface: &DrmSurface,
        connector: connector::Handle,
        crtc: crtc::Handle,
        connector_vrr_capable: bool,
        mode: VrrMode,
    ) -> Self {
        if drm_surface.is_legacy() {
            return Self::from_parts(mode, false, None, false);
        }
        let vrr_prop = probe_crtc_vrr_enabled_prop(drm, crtc);
        let (surface_capable, requires_modeset) = match drm_surface.vrr_supported(connector) {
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
        };
        let connector_capable = connector_vrr_capable && surface_capable;
        Self::from_parts(mode, connector_capable, vrr_prop, requires_modeset)
    }

    const fn mode(&self) -> VrrMode {
        self.mode
    }

    const fn is_capable(&self) -> bool {
        self.connector_capable && self.vrr_prop.is_some()
    }

    const fn is_active(&self) -> bool {
        self.is_capable() && matches!(self.committed_enabled, Some(true))
    }

    const fn post_flip_idle_cb_ready(&self) -> bool {
        self.is_active() && self.post_flip_idle_cb_ready
    }

    fn on_vblank(&mut self) {
        self.post_flip_idle_cb_ready = self.is_active();
    }

    fn consume_post_flip_idle_cb(&mut self) {
        self.post_flip_idle_cb_ready = false;
    }

    fn set_mode(&mut self, mode: VrrMode) {
        if self.mode != mode {
            self.mode = mode;
            self.runtime_disabled_on_error = false;
        }
    }

    fn refresh_connector_capable(&mut self, capable: bool, requires_modeset: bool) {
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

    const fn desired_enabled(&self, ctx: VrrEvaluationContext) -> bool {
        if self.runtime_disabled_on_error {
            return false;
        }
        resolve_desired_vrr(ctx)
    }

    const fn plan_commit(&self, desired: bool) -> VrrCommitPlan {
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

    fn mark_committed(&mut self, enabled: bool) {
        let active = enabled && self.is_capable();
        self.committed_enabled = Some(active);
        if !active {
            self.post_flip_idle_cb_ready = false;
        }
    }

    fn mark_requires_modeset(&mut self) {
        self.requires_modeset = true;
    }

    fn mark_enable_failed(&mut self) {
        self.runtime_disabled_on_error = true;
        self.committed_enabled = Some(false);
        self.post_flip_idle_cb_ready = false;
    }

    fn reset_committed_state(&mut self) {
        self.committed_enabled = None;
        self.runtime_disabled_on_error = false;
        self.post_flip_idle_cb_ready = false;
    }
}

/// Tracks the one-shot post-flip idle `wl_surface.frame` callback token for asynchronous tearing
/// Direct Scanout flips so the first post-flip idle callback dispatches immediately without
/// allowing repeated empty-damage loops to busy-spin at 100% CPU.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct DrmAsyncFlipIdleCbState {
    post_flip_idle_cb_ready: bool,
}

impl DrmAsyncFlipIdleCbState {
    const fn is_ready(&self) -> bool {
        self.post_flip_idle_cb_ready
    }

    fn on_vblank(&mut self, last_frame_direct_scanout: bool, last_frame_async_flip: bool) {
        self.post_flip_idle_cb_ready = last_frame_direct_scanout && last_frame_async_flip;
    }

    fn consume(&mut self) {
        self.post_flip_idle_cb_ready = false;
    }

    fn reset(&mut self) {
        self.post_flip_idle_cb_ready = false;
    }
}

/// Per-output DRM/KMS runtime state owning its dedicated CRTC, `DrmSurface`, swapchains,
/// hardware cursor, VRR/CTM/gamma/content-type controllers, backdrop blur cache, damage tracker,
/// and VBlank pacing state.
struct DrmOutputSlot {
    output_id: OutputId,
    name: String,
    connector: connector::Handle,
    crtc: crtc::Handle,
    drm_surface: DrmSurface,
    available_modes: Vec<Mode>,
    current_mode: Mode,
    physical_size: Size,
    scale_120: u32,
    transform: u8,
    mirror_of: Option<OutputId>,
    enabled: bool,
    primary_plane_formats: Vec<ScanoutFormatModifier>,
    primary_plane_supported_transforms: Vec<OutputTransform>,
    primary_async_props: DrmPrimaryPlaneAsyncProps,
    primary_fb_damage_clips_prop: Option<property::Handle>,
    primary_plane_has_damage_clips: bool,
    overlay_plane_handles: Vec<plane::Handle>,
    overlay_plane_caps: Vec<OverlayPlaneCaps>,
    overlay_plane_supported_transforms: Vec<Vec<OutputTransform>>,
    active_overlay_planes: Vec<plane::Handle>,
    hw_cursor: DrmHardwareCursor,
    ctm: DrmCtmController,
    gamma: DrmGammaController,
    content_type: DrmContentTypeController,
    dpms_prop: DrmConnectorDpms,
    vrr: DrmVrrController,
    supports_in_fence: bool,
    tearing_policy: TearingPolicy,
    scanout_config: ScanoutFormatSelection,
    gbm_swapchain: Swapchain<GbmAllocator<DrmDeviceFd>>,
    scanout_swapchain: ScanoutSwapchain,
    cpu_dumb_ring: CpuDumbRing,
    cpu_fallback: ScanoutCpuFallback,
    backdrop_blur: BackdropBlurPipeline,
    damage_tracker: OutputDamageTracker,
    current_frame: Option<PresentedFrame>,
    pending_frame: Option<PresentedFrame>,
    last_vblank: Option<LastVBlankSample>,
    vblank_pending: bool,
    scheduler: OutputFrameScheduler,
    busy_retry_at: Option<Instant>,
    dpms_off: bool,
    locked_frame_pending: bool,
    locked_frame_presented: bool,
    /// Whether the currently queued KMS commit rendered a locked (blank or lock-surface) frame
    /// while `core.is_locked()`, promoted on `DrmEvent::VBlank` to
    /// `KylverState::mark_output_locked_frame_presented`.
    session_lock_frame_pending: bool,
    needs_redraw: bool,
    first_frame: bool,
    last_frame_direct_scanout: bool,
    last_frame_async_flip: bool,
    async_flip_idle_cb: DrmAsyncFlipIdleCbState,
    last_direct_scanout_format: Option<ScanoutFormatModifier>,
    rejected_async_flip_formats: HashSet<ScanoutFormatModifier>,
    scanout_stats: DirectScanoutStats,
    shader_ctm: Option<ColorTransformMatrix>,
    has_ctm_color_override: bool,
    last_night_light_sync: Option<(bool, u32)>,
    hw_ctm_failure_logged: bool,
    last_client_frame_cb: Instant,
    pending_overlay_frame_dones: Vec<(PanelId, u32, u32)>,
}

impl DrmOutputSlot {
    /// Returns `true` when this output slot is both logically enabled and powered on (not sleeping
    /// in DPMS off).
    const fn is_active(&self) -> bool {
        self.enabled && !self.dpms_off
    }

    /// Clears per-frame asynchronous tearing state and disarms any pending post-flip idle callback
    /// token.
    fn clear_async_flip_state(&mut self) {
        self.last_frame_async_flip = false;
        self.async_flip_idle_cb.reset();
    }

    /// Returns `true` when this DRM surface and primary plane can submit asynchronous tearing
    /// page flips.
    fn async_flip_capable(&self, caps: DrmAsyncFlipCaps) -> bool {
        let is_legacy = self.drm_surface.is_legacy();
        caps.supports_for_surface(is_legacy)
            && (is_legacy || self.primary_async_props.fb_id.is_some())
    }

    /// Discards any `wp_presentation_feedback` callbacks queued on the pending frame without
    /// releasing the pending framebuffer handle prematurely.
    fn discard_pending_feedbacks(&mut self) {
        if let Some(frame) = self.pending_frame.as_mut() {
            let _ = frame.feedbacks.discard_in_place();
        }
    }

    fn physical_size_u32(&self) -> (u32, u32) {
        (
            u32::try_from(self.physical_size.width.max(1)).unwrap_or(1),
            u32::try_from(self.physical_size.height.max(1)).unwrap_or(1),
        )
    }

    const fn output_transform(&self) -> OutputTransform {
        OutputTransform::from_quarter_turns(self.transform)
    }

    fn scale_f32(&self) -> f32 {
        f32::from(u16::try_from(self.scale_120.clamp(60, 480)).unwrap_or(120)) / 120.0
    }

    fn logical_rect(&self, state: &KylverState) -> Rect {
        state
            .outputs
            .get(self.output_id)
            .map(|managed| managed.logical_rect)
            .unwrap_or_else(|| {
                let (pw, ph) = self.physical_size_u32();
                let logical = logical_output_size(pw, ph, self.scale_120, self.transform);
                Rect::new(0.0, 0.0, logical.width as f32, logical.height as f32)
            })
    }

    fn vrr_evaluation_context(&self, state: &KylverState) -> VrrEvaluationContext {
        let scene_output = self.mirror_of.unwrap_or(self.output_id);
        let has_fullscreen_surface = state.core.has_fullscreen_on_output(scene_output);
        let obscured_by_modal =
            state
                .shell
                .visible_panels_front_to_back()
                .into_iter()
                .any(|panel| {
                    panel.visible
                        && panel.role == PanelRole::Modal
                        && panel_belongs_to_output_drm(panel, state, scene_output)
                });
        VrrEvaluationContext {
            mode: self.vrr.mode(),
            vrr_capable: self.vrr.connector_capable,
            has_vrr_prop: self.vrr.vrr_prop.is_some(),
            output_active: self.is_active(),
            has_fullscreen_surface,
            session_locked: state.core.is_locked(),
            overview_active: state.core.is_overview_active(),
            obscured_by_modal,
            workspace_sliding: state.reconciler.is_workspace_sliding(),
            has_active_grab: state.core.active_grab().is_some(),
        }
    }

    fn desired_vrr(&self, state: &KylverState) -> bool {
        self.vrr.desired_enabled(self.vrr_evaluation_context(state))
    }
}

/// Tracks per-turn non-blocking `wgpu::Device::poll(wgpu::PollType::Poll)` maintenance state on
/// the DRM backend so completed submissions and deferred GPU resource drops are always reclaimed
/// promptly (including across VBlank → idle transitions and when `VulkanFence` /
/// `ExportedFencePair` or zero explicit-sync batches are active) while never double-polling in
/// the same event-loop turn.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct DrmWgpuMaintenance {
    dirty: bool,
    polled_this_turn: bool,
    poll_count: u64,
}

impl DrmWgpuMaintenance {
    const fn new() -> Self {
        Self {
            dirty: false,
            polled_this_turn: false,
            poll_count: 0,
        }
    }

    fn begin_turn(&mut self) {
        self.polled_this_turn = false;
    }

    fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    const fn is_dirty(&self) -> bool {
        self.dirty
    }

    const fn should_poll_post_turn(&self, has_in_flight_batches: bool) -> bool {
        !self.polled_this_turn && (self.dirty || has_in_flight_batches)
    }

    fn record_poll(&mut self, still_has_in_flight_batches: bool) {
        self.dirty = still_has_in_flight_batches;
        self.polled_this_turn = true;
        self.poll_count = self.poll_count.saturating_add(1);
    }

    fn reset(&mut self) {
        self.dirty = false;
        self.polled_this_turn = false;
    }

    /// Reclaims completed explicit-sync batches and guarantees one non-blocking
    /// `wgpu::Device::poll(wgpu::PollType::Poll)` when `!ctx.gpu_lost()`, without double-polling.
    fn run_poll(
        &mut self,
        ctx: &VulkanHostContext,
        explicit_sync: &mut ExplicitSyncPool,
    ) -> ReclaimReport {
        let mut report = explicit_sync.reclaim_completed_with_report(ctx);
        if !report.polled_wgpu && !ctx.gpu_lost() {
            let _ = ctx.device().poll(wgpu::PollType::Poll);
            report.polled_wgpu = true;
        }
        if report.polled_wgpu {
            self.record_poll(explicit_sync.in_flight_batch_count() > 0);
        }
        report
    }

    #[cfg(test)]
    const fn poll_count(&self) -> u64 {
        self.poll_count
    }
}

/// Per-source FD readiness flags populated by `calloop` callbacks during
/// `EventLoop::dispatch()` so the Stage B DRM loop only dispatches subsystems
/// whose file descriptors became readable (plus explicit state-driven fallbacks
/// such as active IPC I/O or due XWayland restart timers).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct DrmLoopReadiness {
    listener: bool,
    wayland: bool,
    xwayland: bool,
    ipc: bool,
}

impl DrmLoopReadiness {
    /// Returns an initial readiness set with every source marked ready so the
    /// first DRM event-loop iteration drains any startup connections/events.
    const fn initial() -> Self {
        Self {
            listener: true,
            wayland: true,
            xwayland: true,
            ipc: true,
        }
    }

    /// Marks the Wayland listening socket FD as readable.
    const fn mark_listener_ready(&mut self) {
        self.listener = true;
    }

    /// Marks the Wayland display poll FD as readable (or a newly accepted client pending).
    const fn mark_wayland_ready(&mut self) {
        self.wayland = true;
    }

    /// Marks the XWayland `calloop` epoll FD as readable.
    const fn mark_xwayland_ready(&mut self) {
        self.xwayland = true;
    }

    /// Marks the control IPC listener FD as readable.
    const fn mark_ipc_ready(&mut self) {
        self.ipc = true;
    }

    /// Takes the accumulated readiness flags for the current turn and resets all
    /// flags to `false` for the next `EventLoop::dispatch()`.
    const fn take(&mut self) -> Self {
        let taken = *self;
        *self = Self {
            listener: false,
            wayland: false,
            xwayland: false,
            ipc: false,
        };
        taken
    }

    /// Returns `true` if the Wayland listening socket should be drained via `accept()`.
    const fn should_accept_wayland(self) -> bool {
        self.listener
    }

    /// Returns `true` if connected Wayland clients should be dispatched (either
    /// because `wayland_poll_fd` fired or because new clients were accepted on
    /// this turn).
    const fn should_dispatch_wayland(self, accepted_new_clients: bool) -> bool {
        self.wayland || accepted_new_clients
    }

    /// Returns `true` if `XWaylandHost::dispatch()` should run on this turn
    /// (FD readable, pending crash restart flag, or scheduled restart timer due).
    const fn should_dispatch_xwayland(self, needs_restart: bool, restart_due: bool) -> bool {
        self.xwayland || needs_restart || restart_due
    }

    /// Returns `true` if `IpcServer::poll()` should run on this turn (listener
    /// FD readable or in-flight non-blocking reader/reply/writer I/O active).
    const fn should_poll_ipc(self, has_active_io: bool) -> bool {
        self.ipc || has_active_io
    }
}

/// Abstraction over a `libinput` device handle for keyboard LED synchronization, allowing
/// deterministic unit testing without physical `/dev/input` hardware.
trait KeyboardLedDevice {
    /// Returns the kernel sysfs device name (e.g. `"event3"`).
    fn sysname(&self) -> &str;

    /// Returns `true` when the device advertises keyboard capability
    /// (`LIBINPUT_DEVICE_CAP_KEYBOARD`).
    fn has_keyboard_capability(&self) -> bool;

    /// Programs the device's physical LEDs to match `leds`.
    fn led_update(&mut self, leds: LibinputLed);
}

impl KeyboardLedDevice for LibinputDevice {
    fn sysname(&self) -> &str {
        Self::sysname(self)
    }

    fn has_keyboard_capability(&self) -> bool {
        self.has_capability(LibinputDeviceCapability::Keyboard)
    }

    fn led_update(&mut self, leds: LibinputLed) {
        Self::led_update(self, leds);
    }
}

/// Converts Smithay's XKB [`LedState`] into the `libinput` [`LibinputLed`] bitmask covering Caps
/// Lock, Num Lock, and Scroll Lock (every LED flag exposed by `libinput`).
fn led_state_to_libinput_leds(led_state: LedState) -> LibinputLed {
    LibinputLed::from(led_state)
}

/// Tracks keyboard-capable `libinput` devices on the DRM backend and synchronizes their physical
/// Caps/Num/Scroll Lock LEDs with Smithay's active XKB [`LedState`].
#[derive(Debug)]
struct KeyboardLedTracker<D> {
    devices: BTreeMap<String, D>,
}

impl<D> Default for KeyboardLedTracker<D> {
    fn default() -> Self {
        Self::new()
    }
}

impl<D> KeyboardLedTracker<D> {
    /// Creates an empty [`KeyboardLedTracker`].
    const fn new() -> Self {
        Self {
            devices: BTreeMap::new(),
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.devices.len()
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.devices.is_empty()
    }

    #[cfg(test)]
    fn get(&self, sysname: &str) -> Option<&D> {
        self.devices.get(sysname)
    }
}

impl<D: KeyboardLedDevice> KeyboardLedTracker<D> {
    /// Tracks `device` if it has keyboard capability (deduplicating by sysname) and immediately
    /// applies `current_led_state` to its physical LEDs.
    ///
    /// Non-keyboard devices are ignored and return `false`.
    fn on_device_added(&mut self, mut device: D, current_led_state: LedState) -> bool {
        if !device.has_keyboard_capability() {
            return false;
        }
        device.led_update(led_state_to_libinput_leds(current_led_state));
        let sysname = device.sysname().to_owned();
        self.devices.insert(sysname, device);
        true
    }

    /// Removes a disconnected device by sysname, returning `true` if it was tracked as a keyboard.
    fn on_device_removed(&mut self, device: &D) -> bool {
        self.devices.remove(device.sysname()).is_some()
    }

    /// Applies `led_state` to every currently tracked keyboard device, returning the number of
    /// devices updated.
    fn apply_led_state(&mut self, led_state: LedState) -> usize {
        let leds = led_state_to_libinput_leds(led_state);
        for device in self.devices.values_mut() {
            device.led_update(leds);
        }
        self.devices.len()
    }

    /// Applies `pending_led_state` across all tracked keyboards when present, returning the number
    /// of updated devices (or `None` if no LED change was pending).
    fn flush_pending(&mut self, pending_led_state: Option<LedState>) -> Option<usize> {
        pending_led_state.map(|led_state| self.apply_led_state(led_state))
    }

    /// Unconditionally re-applies `current_led_state` across every tracked keyboard device after
    /// VT resume (`SessionEvent::ActivateSession`) so physical LEDs stay synchronized even if
    /// another VT modified them while paused.
    fn reapply_on_resume(&mut self, current_led_state: LedState) -> usize {
        self.apply_led_state(current_led_state)
    }
}

/// Manages a single one-shot `calloop::timer::Timer` armed for the earliest deferred output
/// late-latch render deadline (`next_vblank - render_margin`) across all active DRM outputs.
#[derive(Debug, Default)]
struct LateLatchTimer {
    token: Option<RegistrationToken>,
    armed_deadline: Option<Instant>,
}

impl LateLatchTimer {
    const fn new() -> Self {
        Self {
            token: None,
            armed_deadline: None,
        }
    }

    const fn is_armed(&self) -> bool {
        self.token.is_some()
    }

    #[cfg(test)]
    const fn armed_deadline(&self) -> Option<Instant> {
        self.armed_deadline
    }

    fn clear_fired(&mut self) {
        self.token = None;
        self.armed_deadline = None;
    }

    fn disarm<D: 'static>(&mut self, loop_handle: &LoopHandle<'static, D>) {
        if let Some(token) = self.token.take() {
            loop_handle.remove(token);
        }
        self.armed_deadline = None;
    }

    fn sync<D: 'static>(
        &mut self,
        loop_handle: &LoopHandle<'static, D>,
        target_deadline: Option<Instant>,
        on_fire: impl FnMut(&mut D) + 'static,
    ) {
        match target_deadline {
            None => self.disarm(loop_handle),
            Some(deadline) => {
                if self.armed_deadline == Some(deadline) && self.token.is_some() {
                    return;
                }
                self.disarm(loop_handle);
                let mut on_fire = on_fire;
                match loop_handle.insert_source(
                    Timer::from_deadline(deadline),
                    move |_, _, data| {
                        on_fire(data);
                        TimeoutAction::Drop
                    },
                ) {
                    Ok(token) => {
                        self.token = Some(token);
                        self.armed_deadline = Some(deadline);
                    }
                    Err(err) => {
                        warn!(
                            error = %err,
                            "failed to arm DRM late-latch calloop timer; falling back to dispatch timeout"
                        );
                    }
                }
            }
        }
    }
}

struct DrmRuntime {
    state: KylverState,
    display_handle: DisplayHandle,
    loop_handle: LoopHandle<'static, Self>,
    session: LibSeatSession,
    libinput_context: Libinput,
    devices: DeviceRegistry,
    keyboard_leds: KeyboardLedTracker<LibinputDevice>,
    primary_node: DrmNode,
    render_node: DrmNode,
    async_flip_caps: DrmAsyncFlipCaps,
    frame_scheduling_mode_override: Option<FrameSchedulingMode>,
    render_margin_us_override: Option<u32>,
    late_latch_timer: LateLatchTimer,
    crtc_to_output: HashMap<crtc::Handle, OutputId>,
    overflow_connectors: BTreeMap<OutputId, DiscoveredConnector>,

    // Load-bearing drop order: `outputs` (each owning `scanout_swapchain`, `cpu_fallback`,
    // `backdrop_blur`, `drm_surface`, `gbm_swapchain`, `cpu_dumb_ring`, and `hw_cursor`),
    // `explicit_sync`, and `scene` hold Vulkan/`wgpu` and DRM/GBM resources, so they MUST be
    // declared BEFORE `panel_host`, `exporter`, `gbm`, `drm`, and `drm_fd`.
    outputs: BTreeMap<OutputId, DrmOutputSlot>,
    explicit_sync: ExplicitSyncPool,
    pending_release_syncs: PendingReleaseSyncQueue,
    wgpu_maintenance: DrmWgpuMaintenance,
    loop_readiness: DrmLoopReadiness,
    scene: StageBSceneHost,
    panel_host: MemfdPanelHost,
    exporter: GbmFramebufferExporter<DrmDeviceFd>,
    client_fb_cache: ClientFramebufferCache<Arc<GbmFramebuffer>>,
    overlay_fb_cache: HashMap<PanelId, CachedOverlayFb>,
    gbm: GbmDevice<DrmDeviceFd>,
    drm: DrmDevice,
    drm_fd: DrmDeviceFd,
    ipc_server: Option<IpcServer>,
    dbus_bridge: DbusBridge,
    logind: LogindBridge,
    dpms: DpmsController,
    lock_policy: DrmLockPowerPolicy,
    power_button_action: PowerButtonAction,
    last_core_dpms_on: bool,
    locked_frame_submitted: bool,
    consumed_ssd_buttons: HashSet<u32>,
    session_active: bool,
    last_inactive_frame_cb: Instant,
}

impl DrmRuntime {
    fn effective_frame_scheduling_config(&self) -> FrameSchedulingConfig {
        self.state.frame_scheduling_config().with_overrides(
            self.frame_scheduling_mode_override,
            self.render_margin_us_override,
        )
    }

    fn mark_all_enabled_outputs_dirty(&mut self) {
        for slot in self.outputs.values_mut() {
            if slot.is_active() {
                slot.needs_redraw = true;
            }
        }
    }

    fn primary_plane_formats_for_dmabuf(&self) -> Vec<ScanoutFormatModifier> {
        let primary_id = self.state.primary_output().map(|o| o.id);
        primary_id
            .and_then(|id| self.outputs.get(&id))
            .or_else(|| self.outputs.values().find(|s| s.enabled))
            .or_else(|| self.outputs.values().next())
            .map(|slot| slot.primary_plane_formats.clone())
            .unwrap_or_default()
    }
}

fn slot_frame_interval(slot: &DrmOutputSlot) -> Duration {
    let refresh_mhz =
        u32::try_from(mode_refresh_mhz(&slot.current_mode).max(1_000)).unwrap_or(60_000);
    mode_frame_interval(refresh_mhz)
}

fn slot_candidate_wants_async_flip(state: &KylverState, output_id: OutputId) -> bool {
    state
        .core
        .windows_back_to_front_on_output(output_id)
        .into_iter()
        .any(|win| {
            win.fullscreen
                && state
                    .windows
                    .get(&win.id)
                    .and_then(ManagedWindow::wl_surface)
                    .is_some_and(|wl| surface_wants_async_flip(&wl))
        })
}

fn slot_direct_scanout_tearing_active(
    state: &KylverState,
    slot: &DrmOutputSlot,
    async_flip_caps: DrmAsyncFlipCaps,
) -> bool {
    let driver_supports_async_flip = slot.async_flip_capable(async_flip_caps);
    let has_direct_scanout_candidate = slot.mirror_of.is_none()
        && slot.tearing_policy != TearingPolicy::Off
        && driver_supports_async_flip
        && has_potential_direct_scanout_candidate_for_output(
            state,
            slot.output_id,
            slot.logical_rect(state),
        );
    let candidate_wants_async = has_direct_scanout_candidate
        && slot.tearing_policy == TearingPolicy::Fullscreen
        && slot_candidate_wants_async_flip(state, slot.output_id);
    is_direct_scanout_tearing_eligible(
        slot.mirror_of.is_some(),
        state.core.is_locked(),
        driver_supports_async_flip,
        slot.tearing_policy,
        has_direct_scanout_candidate,
        candidate_wants_async,
        slot.last_frame_direct_scanout && slot.last_frame_async_flip,
    )
}

fn slot_bypass_late_latch(
    state: &KylverState,
    slot: &DrmOutputSlot,
    async_flip_caps: DrmAsyncFlipCaps,
) -> bool {
    let direct_scanout_tearing_active =
        slot_direct_scanout_tearing_active(state, slot, async_flip_caps);
    let vrr_active_or_entering = slot.vrr.is_active() || slot.desired_vrr(state);
    LateLatchBypassContext {
        first_frame: slot.first_frame,
        vrr_enabled: vrr_active_or_entering,
        direct_scanout_tearing_active,
        session_lock_pending: state.session_lock.is_output_pending_locked(slot.output_id),
    }
    .should_bypass()
}

/// Runs the Stage B bare-metal TTY DRM/KMS compositor loop until exit (`Mod+Shift+E` or shutdown).
///
/// # Errors
/// Returns an error if `libseat`, primary GPU DRM/GBM/Vulkan initialization, connector mode
/// selection, `libinput`, or the Wayland listening socket fails.
pub fn run(config: CompositorConfig) -> anyhow::Result<()> {
    let signal_watcher = Arc::new(
        ShutdownSignalWatcher::new().context("failed to register POSIX shutdown signal watcher")?,
    );

    let (mut session, session_notifier) = LibSeatSession::new().context(
        "failed to open libseat session (launch from a Linux VT with seatd or systemd-logind)",
    )?;
    let seat_name = session.seat();

    let gpu_path = discover_primary_gpu(&seat_name)?;
    info!(gpu = %gpu_path.display(), seat = %seat_name, "opening primary DRM device");

    let fd = session
        .open(
            &gpu_path,
            OFlags::RDWR | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK,
        )
        .map_err(|err| {
            anyhow::anyhow!("failed to open DRM device {}: {err}", gpu_path.display())
        })?;
    let drm_fd = DrmDeviceFd::new(DeviceFd::from(fd));

    let primary_node = DrmNode::from_path(&gpu_path).map_err(|err| {
        anyhow::anyhow!(
            "failed to resolve DrmNode for {}: {err}",
            gpu_path.display()
        )
    })?;
    let render_node = primary_node
        .node_with_type(NodeType::Render)
        .and_then(Result::ok)
        .unwrap_or(primary_node);
    let primary_node_id = drm_node_id_from_drm_node(primary_node);

    let (mut drm, drm_notifier) =
        DrmDevice::new(drm_fd.clone(), true).context("failed to initialize Smithay DRM device")?;
    let gbm = GbmDevice::new(drm_fd.clone()).context("failed to initialize GBM device")?;
    let async_flip_caps = DrmAsyncFlipCaps::probe(&drm);
    let presentation_clk_id = probe_drm_presentation_clock_id(&drm);
    info!(
        presentation_clk_id,
        atomic_async_flip = async_flip_caps.atomic_async_flip,
        legacy_async_flip = async_flip_caps.legacy_async_flip,
        "probed DRM presentation clock and async page-flip capabilities"
    );

    let saved_monitors = MonitorConfigStore::load_default();
    let discovered = discover_connected_outputs(&drm, true)?;
    if discovered.is_empty() {
        bail!("no connected DRM output found");
    }

    let enabled_candidates = select_crtc_candidates(&discovered, &saved_monitors, &HashSet::new());
    let allocations = allocate_connector_crtcs(&enabled_candidates, &[]);
    if allocations.is_empty() {
        bail!("no connected DRM output with an available CRTC found");
    }
    let allocated_map: HashMap<connector::Handle, crtc::Handle> =
        allocations.iter().copied().collect();

    let vulkan_ctx = VulkanHostContext::new_for_drm_node(Some(primary_node_id))
        .context("failed to initialize Stage B VulkanHostContext for DRM device")?;
    info!(
        adapter = %vulkan_ctx.capabilities().adapter_name,
        primary_node = ?primary_node_id,
        dmabuf_export = vulkan_ctx.supports_dmabuf_export(),
        explicit_sync = vulkan_ctx.supports_explicit_sync(),
        connected_outputs = discovered.len(),
        allocated_crtcs = allocations.len(),
        "initialized Stage B VulkanHostContext for bare-metal multi-CRTC DRM backend"
    );

    // Prefer zero-copy Vulkan DMA-BUF panel targets on hardware Vulkan DRM so panels can both be
    // sampled directly in `SceneCompositor` (`texture_view()`) and promoted onto KMS hardware
    // overlay planes (`exported_dmabuf()`), falling back to `InternalTexture` on software Vulkan.
    let panel_target_mode = if vulkan_ctx.supports_dmabuf_export() {
        PanelTargetMode::DmabufOrPixels
    } else {
        PanelTargetMode::InternalTexture
    };
    let panel_host = MemfdPanelHost::with_target_mode(vulkan_ctx, panel_target_mode);
    let scene = StageBSceneHost::new(panel_host.context())
        .context("failed to initialize StageBSceneHost for DRM backend")?;
    let explicit_sync = ExplicitSyncPool::new(panel_host.context());
    let exporter = GbmFramebufferExporter::new(gbm.clone(), Some(render_node));

    let mut display: Display<KylverState> = crate::backend::create_wayland_display()?;
    let listener = match config.socket_name.as_deref() {
        Some(name) => ListeningSocket::bind(name)
            .with_context(|| format!("failed to bind Wayland socket `{name}`"))?,
        None => ListeningSocket::bind_auto("wayland", 1..33)
            .context("failed to bind automatic Wayland socket")?,
    };
    let socket_name = listener
        .socket_name()
        .and_then(|s| s.to_str())
        .context("bound Wayland socket has non-UTF-8 name")?
        .to_owned();

    let theme_store = match config.user_theme_path.clone() {
        Some(path) => kylver_tokens::ThemeStore::load_from_paths(None, Some(path)),
        None => kylver_tokens::ThemeStore::load_default(),
    };

    let primary_disc = discovered
        .iter()
        .find(|d| allocated_map.contains_key(&d.connector))
        .context("primary allocated DRM connector disappeared during startup")?;
    let primary_saved = saved_monitors
        .get_for_output(&primary_disc.name, non_empty_str(&primary_disc.serial))
        .cloned();
    let (primary_mode, primary_scale_120, primary_transform) =
        resolve_connector_mode_and_scale(primary_disc, primary_saved.as_ref());
    let (primary_w, primary_h) = primary_mode.size();
    let initial_logical_size = logical_output_size(
        u32::from(primary_w),
        u32::from(primary_h),
        primary_scale_120,
        primary_transform,
    );

    let mut state = KylverState::new_with_config_paths(
        display.handle(),
        socket_name.clone(),
        initial_logical_size,
        true,
        config.layouts_dir.as_deref(),
        config.workflows_dir.as_deref(),
        config.active_layout.as_deref(),
        theme_store,
        config.keybinds_path.clone(),
        config.settings_socket_path.clone(),
    )?;
    state.set_presentation_clock_id(presentation_clk_id);

    let mut outputs: BTreeMap<OutputId, DrmOutputSlot> = BTreeMap::new();
    let mut crtc_to_output: HashMap<crtc::Handle, OutputId> = HashMap::new();
    let mut overflow_connectors: BTreeMap<OutputId, DiscoveredConnector> = BTreeMap::new();
    let mut first_configured = false;

    for disc in &discovered {
        let saved_cfg = saved_monitors
            .get_for_output(&disc.name, non_empty_str(&disc.serial))
            .cloned();
        let (mode, scale_120, transform) =
            resolve_connector_mode_and_scale(disc, saved_cfg.as_ref());
        let (x, y) = match saved_cfg.as_ref().and_then(|c| c.x.zip(c.y)) {
            Some(pos) => pos,
            None if !first_configured => (0, 0),
            None => state.outputs.auto_place_origin(),
        };
        let mirror_name = saved_cfg.as_ref().and_then(|c| c.mirror_of.clone());
        let tearing_policy = saved_cfg.as_ref().map_or(TearingPolicy::Off, |c| c.tearing);
        let vrr_mode = saved_cfg.as_ref().map_or(VrrMode::Off, |c| c.vrr);

        let driver_async_capable = async_flip_caps.supports_for_surface(!drm.is_atomic());

        if let Some(&crtc_handle) = allocated_map.get(&disc.connector) {
            let summary = build_output_summary_for_connector(
                disc,
                mode,
                scale_120,
                transform,
                x,
                y,
                true,
                !first_configured,
                mirror_name,
                vrr_mode,
                tearing_policy,
                driver_async_capable,
            );
            let output_id = if !first_configured {
                state.configure_primary_output(summary);
                first_configured = true;
                state
                    .primary_output()
                    .map_or(OutputId::DEFAULT, |out| out.id)
            } else {
                state.add_output(summary)
            };

            match create_drm_output_slot(
                &mut drm,
                &drm_fd,
                &gbm,
                panel_host.context(),
                output_id,
                disc,
                crtc_handle,
                mode,
                scale_120,
                transform,
                state.outputs.get(output_id).and_then(|m| m.mirror_of),
                tearing_policy,
                vrr_mode,
            ) {
                Ok(slot) => {
                    let slot_async_capable = slot.async_flip_capable(async_flip_caps);
                    if let Some(managed) = state.outputs.get_mut(output_id) {
                        managed.info.async_flip_capable = slot_async_capable;
                    }
                    state.set_output_gamma_size(output_id, slot.gamma.gamma_size());
                    let _ = state.set_output_vrr_state(
                        output_id,
                        slot.vrr.is_capable(),
                        slot.vrr.is_active(),
                    );
                    info!(
                        ?output_id,
                        connector = %slot.name,
                        ?crtc_handle,
                        width = slot.physical_size.width,
                        height = slot.physical_size.height,
                        refresh_hz = f64::from(mode_refresh_mhz(&slot.current_mode)) / 1000.0,
                        scale = f64::from(slot.scale_120) / 120.0,
                        transform = slot.transform,
                        in_fence_fd = slot.supports_in_fence,
                        primary_plane_formats = slot.primary_plane_formats.len(),
                        overlay_planes = slot.overlay_plane_caps.len(),
                        hw_cursor = slot.hw_cursor.is_available(),
                        hw_ctm = slot.ctm.supported(),
                        hw_content_type = slot.content_type.supported(),
                        async_flip_capable = slot_async_capable,
                        tearing = ?slot.tearing_policy,
                        vrr_mode = ?slot.vrr.mode(),
                        vrr_capable = slot.vrr.is_capable(),
                        gamma_size = slot.gamma.gamma_size(),
                        edid_make = %disc.make,
                        edid_model = %disc.model,
                        "initialized DRM output slot"
                    );
                    crtc_to_output.insert(crtc_handle, output_id);
                    outputs.insert(output_id, slot);
                }
                Err(err) => {
                    warn!(
                        ?output_id,
                        connector = %disc.name,
                        ?crtc_handle,
                        error = %err,
                        "failed to initialize DRM output slot; leaving disabled"
                    );
                    if let Some(mut info) = state.outputs.get(output_id).map(|m| m.info.clone()) {
                        info.enabled = false;
                        info.vrr_active = false;
                        let _ = state.reconfigure_output(output_id, info);
                    }
                    state.set_output_gamma_size(output_id, 0);
                    overflow_connectors.insert(output_id, disc.clone());
                }
            }
        } else {
            let explicitly_disabled = saved_cfg.as_ref().and_then(|c| c.enabled) == Some(false);
            if !explicitly_disabled {
                warn!(
                    connector = %disc.name,
                    connected_outputs = discovered.len(),
                    allocated_crtcs = allocations.len(),
                    "DRM CRTC starvation: no free CRTC for connected display; leaving disabled in OutputRegistry"
                );
            }
            let summary = build_output_summary_for_connector(
                disc,
                mode,
                scale_120,
                transform,
                x,
                y,
                false,
                false,
                mirror_name,
                vrr_mode,
                tearing_policy,
                driver_async_capable,
            );
            let output_id = state.add_output(summary);
            state.set_output_gamma_size(output_id, 0);
            overflow_connectors.insert(output_id, disc.clone());
        }
    }

    if outputs.is_empty() {
        bail!("failed to initialize any active DRM output surface");
    }

    // Resolve any `mirror_of` targets after all startup outputs are registered.
    for (&output_id, slot) in &mut outputs {
        slot.mirror_of = state.outputs.get(output_id).and_then(|m| m.mirror_of);
    }

    let primary_rect = state
        .primary_output()
        .map(|o| o.logical_rect)
        .unwrap_or_else(|| {
            Rect::new(
                0.0,
                0.0,
                initial_logical_size.width as f32,
                initial_logical_size.height as f32,
            )
        });
    state.place_initial_pointer_at_rect_center(primary_rect);

    let control_socket_path =
        resolve_control_socket_path(config.control_socket.as_deref(), &socket_name);
    let ipc_server = match IpcServer::bind(control_socket_path) {
        Ok(srv) => Some(srv),
        Err(err) => {
            warn!(error = %err, "failed to bind DRM control IPC socket; continuing without kylverctl IPC");
            None
        }
    };

    // Advertise Vulkan-driven zwp_linux_dmabuf_v1 (with KMS SCANOUT preference tranche) and
    // wp_linux_drm_syncobj_manager_v1 for zero-copy explicit-sync clients.
    let initial_dmabuf_formats = state
        .primary_output()
        .and_then(|o| outputs.get(&o.id))
        .or_else(|| outputs.values().next())
        .map(|slot| slot.primary_plane_formats.clone())
        .unwrap_or_default();
    let dmabuf_advertised = state.init_dmabuf_from_vulkan(
        panel_host.context().drm_format_modifiers(),
        Some(&initial_dmabuf_formats),
        Some(render_node.dev_id()),
    );
    let syncobj_status = state.init_drm_syncobj(
        Some(drm_fd.clone()),
        panel_host.context().supports_explicit_sync(),
    );

    let mut xwayland = match XWaylandHost::start(&mut state) {
        Ok(xw) => Some(xw),
        Err(err) => {
            warn!(error = %err, "XWayland disabled; continuing with native Wayland only");
            None
        }
    };

    let mut libinput_context =
        Libinput::new_with_udev(LibinputSessionInterface::from(session.clone()));
    libinput_context
        .udev_assign_seat(&seat_name)
        .map_err(|()| anyhow::anyhow!("failed to assign libinput seat `{seat_name}`"))?;
    let libinput_backend = LibinputInputBackend::new(libinput_context.clone());

    let mut event_loop: EventLoop<DrmRuntime> =
        EventLoop::try_new().context("failed to create calloop EventLoop")?;
    let handle = event_loop.handle();

    // Register runtime `udev` hotplug monitor on `calloop`.
    match UdevBackend::new(&seat_name) {
        Ok(udev_backend) => {
            if let Err(err) = handle.insert_source(udev_backend, |event, (), rt| match event {
                UdevEvent::Changed { device_id } if device_id == rt.primary_node.dev_id() => {
                    info!(
                        device_id,
                        "udev DRM change event on primary GPU; reconciling outputs"
                    );
                    if rt.session_active {
                        reconcile_drm_outputs(rt, true);
                    } else {
                        debug!("deferring udev output reconciliation until session activates");
                    }
                }
                UdevEvent::Changed { device_id } => {
                    debug!(device_id, "ignoring udev change on non-primary DRM node");
                }
                UdevEvent::Added { device_id, path } => {
                    info!(
                        device_id,
                        path = %path.display(),
                        "udev detected secondary DRM device"
                    );
                }
                UdevEvent::Removed { device_id } => {
                    if device_id == rt.primary_node.dev_id() {
                        warn!(
                            device_id,
                            "udev reported removal of primary DRM device; ignoring to avoid crash"
                        );
                    } else {
                        info!(device_id, "udev reported removal of secondary DRM device");
                    }
                }
            }) {
                warn!(error = %err, "failed to insert UdevBackend into calloop; runtime hotplug disabled");
            }
        }
        Err(err) => {
            warn!(error = %err, "failed to initialize UdevBackend; runtime hotplug disabled");
        }
    }

    handle
        .insert_source(session_notifier, |event, (), rt| match event {
            SessionEvent::PauseSession => {
                info!(
                    outputs = rt.outputs.len(),
                    "libseat session paused; releasing cursors, resetting input/CTM/gamma, and suspending libinput + DRM"
                );
                rt.state.reset_input_state_for_session_pause();
                rt.locked_frame_submitted = false;
                let mut pending_overlay_dones = Vec::new();
                let mut paused_vrr_ids: Vec<(OutputId, bool)> = Vec::new();
                for (&output_id, slot) in &mut rt.outputs {
                    slot.hw_cursor.release();
                    slot.ctm.reset(&rt.drm, slot.crtc);
                    slot.gamma.reset(&rt.drm, slot.crtc);
                    slot.content_type.reset(&rt.drm, slot.connector);
                    slot.vrr.reset_committed_state();
                    paused_vrr_ids.push((output_id, slot.vrr.is_capable()));
                    slot.shader_ctm = None;
                    slot.has_ctm_color_override = false;
                    slot.last_night_light_sync = None;
                    slot.vblank_pending = false;
                    slot.scheduler.reset_vblank_phase();
                    slot.busy_retry_at = None;
                    slot.locked_frame_pending = false;
                    slot.locked_frame_presented = false;
                    slot.session_lock_frame_pending = false;
                    slot.last_frame_direct_scanout = false;
                    slot.clear_async_flip_state();
                    slot.last_direct_scanout_format = None;
                    slot.rejected_async_flip_formats.clear();
                    slot.primary_plane_has_damage_clips = false;
                    slot.damage_tracker.invalidate_full();
                    slot.active_overlay_planes.clear();
                    slot.pending_frame = None;
                    slot.current_frame = None;
                    pending_overlay_dones.append(&mut slot.pending_overlay_frame_dones);
                }
                for (output_id, capable) in paused_vrr_ids {
                    let _ = rt.state.set_output_vrr_state(output_id, capable, false);
                }
                rt.late_latch_timer.disarm(&rt.loop_handle);
                flush_overlay_frame_dones(&rt.state, pending_overlay_dones);
                let _ = rt.state.night_light.set_hardware_ctm_active(false);
                rt.libinput_context.suspend();
                rt.drm.pause();
                rt.session_active = false;
                let _ = rt.state.set_session_lock_presentation_paused(true);
                rt.dpms.clear_wake_key_swallow();
                rt.consumed_ssd_buttons.clear();
                rt.overlay_fb_cache.clear();
                rt.state.shell.flush_frame_dones();
                rt.state.rune_surfaces.flush_frame_dones();
            }
            SessionEvent::ActivateSession => {
                info!(
                    "libseat session activated; resuming DRM, reapplying libinput settings, reconciling outputs, and restoring color state"
                );
                rt.locked_frame_submitted = false;
                for slot in rt.outputs.values_mut() {
                    slot.locked_frame_pending = false;
                    slot.locked_frame_presented = false;
                    slot.session_lock_frame_pending = false;
                }
                if let Err(err) = rt.libinput_context.resume() {
                    warn!(?err, "failed to resume libinput");
                }
                drain_pending_libinput_events(rt);
                let input_cfg = rt.state.input_config();
                let reconfigured = rt.devices.reapply_all(&input_cfg);
                debug!(
                    reconfigured,
                    "reapplied input.toml settings across libinput devices after VT resume"
                );
                sync_drm_device_registry(rt);
                if let Err(err) = rt.drm.activate(true) {
                    warn!(error = %err, "failed to reactivate DRM device");
                }
                rt.session_active = true;
                let _ = rt.state.set_session_lock_presentation_paused(false);
                rt.dpms.clear_wake_key_swallow();
                if should_lock_on_vt_return(
                    rt.lock_policy.lock_on_vt_return,
                    rt.state.core.is_locked(),
                ) {
                    info!("lock_on_vt_return enabled; locking session on VT activation before presenting");
                    rt.state.dispatch(Action::LockSession);
                }
                {
                    let mut xkb_runtime = std::mem::take(&mut rt.state.xkb_runtime);
                    let keyboard = rt.state.keyboard.clone();
                    let serial = SERIAL_COUNTER.next_serial();
                    let time_ms = rt.state.elapsed_ms();
                    xkb_runtime.verify_clean_on_resume(&mut rt.state, &keyboard, serial, time_ms);
                    rt.state.xkb_runtime = xkb_runtime;
                }
                reapply_drm_keyboard_leds_on_resume(rt);
                if !rt.state.core.is_dpms_on() {
                    rt.state.dispatch(Action::SetDpms(DpmsMode::On));
                    let _ = rt.state.take_pending_dpms_apply();
                }
                rt.last_core_dpms_on = rt.state.core.is_dpms_on();
                reconcile_drm_outputs(rt, true);

                let _ = rt.logind.request_lid_state_refresh();
                let now = Instant::now();
                let has_external = has_external_connected_display(
                    rt.outputs
                        .values()
                        .filter(|s| s.enabled)
                        .map(|s| s.name.as_str()),
                );
                let keep_internal_clamshell_off = should_keep_internal_clamshell_off(
                    rt.dpms.is_lid_closed(),
                    rt.lock_policy.lid_close_action,
                    has_external,
                );

                rt.consumed_ssd_buttons.clear();
                rt.client_fb_cache.clear();
                rt.overlay_fb_cache.clear();
                let mut pending_overlay_dones = Vec::new();
                let mut resumed_output_power: Vec<(OutputId, bool)> = Vec::new();
                for (&output_id, slot) in &mut rt.outputs {
                    if let Err(err) = slot.drm_surface.reset_state() {
                        warn!(
                            ?output_id,
                            connector = %slot.name,
                            error = %err,
                            "failed to reset DRM surface state on VT resume"
                        );
                    }
                    // Invalidate cached hardware CTM and connector content-type state even when
                    // waking from S3/suspend without a prior `PauseSession` so the next frame
                    // re-programs hardware cleanly.
                    slot.ctm.reset(&rt.drm, slot.crtc);
                    slot.content_type.reset(&rt.drm, slot.connector);
                    slot.vrr.reset_committed_state();
                    slot.shader_ctm = None;
                    slot.has_ctm_color_override = false;
                    slot.pending_frame = None;
                    slot.current_frame = None;
                    slot.last_frame_direct_scanout = false;
                    slot.clear_async_flip_state();
                    slot.last_direct_scanout_format = None;
                    slot.rejected_async_flip_formats.clear();
                    slot.primary_plane_has_damage_clips = false;
                    slot.active_overlay_planes.clear();
                    pending_overlay_dones.append(&mut slot.pending_overlay_frame_dones);
                    slot.scanout_swapchain.clear();
                    slot.gbm_swapchain.reset_buffers();
                    slot.cpu_dumb_ring.clear();
                    slot.backdrop_blur.invalidate();
                    let _ = rt
                        .scene
                        .compositor
                        .evict_cached_backdrops_for_output(slot.output_id.0);
                    slot.damage_tracker.invalidate_full();
                    slot.last_night_light_sync = None;
                    slot.vblank_pending = false;
                    slot.scheduler.reset_vblank_phase();
                    slot.busy_retry_at = None;
                    if slot.enabled {
                        if keep_internal_clamshell_off && is_internal_connector(&slot.name) {
                            let _ = slot.drm_surface.clear();
                            let _ = slot.dpms_prop.set_power(
                                &rt.drm,
                                slot.connector,
                                OutputPowerState::Off,
                            );
                            slot.dpms_off = true;
                            slot.needs_redraw = false;
                            resumed_output_power.push((output_id, false));
                            rt.dpms
                                .mark_output_state(&slot.name, OutputPowerState::Off, now);
                        } else {
                            let _ = slot.dpms_prop.set_power(
                                &rt.drm,
                                slot.connector,
                                OutputPowerState::On,
                            );
                            slot.dpms_off = false;
                            slot.hw_cursor.reinitialize();
                            let active_lut = rt.state.gamma_control.active_lut(output_id).cloned();
                            slot.gamma
                                .reapply_or_reset(&rt.drm, slot.crtc, active_lut.as_ref());
                            slot.needs_redraw = true;
                            slot.first_frame = true;
                            resumed_output_power.push((output_id, true));
                            rt.dpms
                                .mark_output_state(&slot.name, OutputPowerState::On, now);
                        }
                    }
                }
                let resumed_vrr_caps: Vec<(OutputId, bool)> = rt
                    .outputs
                    .iter()
                    .map(|(&id, s)| (id, s.vrr.is_capable()))
                    .collect();
                for (output_id, capable) in resumed_vrr_caps {
                    let _ = rt.state.set_output_vrr_state(output_id, capable, false);
                }
                for (output_id, powered) in resumed_output_power {
                    let _ = rt.state.set_output_powered_for_lock(output_id, powered);
                }
                flush_overlay_frame_dones(&rt.state, pending_overlay_dones);
                let _ = rt.state.update_drm_syncobj_device(rt.drm_fd.clone());
                sync_all_hw_cursors(rt);
                sync_drm_gamma_and_night_light(rt);
            }
        })
        .map_err(|err| anyhow::anyhow!("failed to register libseat notifier: {err}"))?;

    handle
        .insert_source(drm_notifier, |event, meta, rt| match event {
            DrmEvent::VBlank(crtc) => {
                let mut session_lock_presented_output: Option<OutputId> = None;
                if let Some(&output_id) = rt.crtc_to_output.get(&crtc)
                    && let Some(slot) = rt.outputs.get_mut(&output_id)
                {
                    // Promote ONLY this output's queued framebuffer to active scanout, releasing
                    // its previous on-screen buffer back to its `Swapchain` (or releasing its
                    // direct-scanout client `wl_buffer`) strictly after VBlank swap.
                    let mut promoted = slot.pending_frame.take();
                    let pending_feedbacks = promoted
                        .as_mut()
                        .map(|frame| std::mem::take(&mut frame.feedbacks));
                    slot.current_frame = promoted;
                    slot.vblank_pending = false;
                    slot.busy_retry_at = None;
                    promote_locked_frame_on_vblank(
                        &mut slot.locked_frame_pending,
                        &mut slot.locked_frame_presented,
                    );
                    if std::mem::take(&mut slot.session_lock_frame_pending) {
                        session_lock_presented_output = Some(output_id);
                    }
                    let vblank_now = Instant::now();
                    slot.last_client_frame_cb = vblank_now;
                    slot.vrr.on_vblank();
                    slot.async_flip_idle_cb
                        .on_vblank(slot.last_frame_direct_scanout, slot.last_frame_async_flip);
                    let clk_id = rt.state.presentation_clock_id();
                    let (vblank_ts, vblank_seq, has_hw_metadata) =
                        drm_event_metadata_to_timestamp(*meta, clk_id);
                    slot.last_vblank = Some(LastVBlankSample {
                        timestamp: vblank_ts,
                        sequence: vblank_seq,
                    });
                    let frame_interval = slot_frame_interval(slot);
                    let vblank_instant = vblank_instant_from_clock(
                        vblank_now,
                        vblank_ts,
                        current_clock_duration(clk_id),
                        has_hw_metadata,
                        frame_interval,
                    );
                    if slot.scheduler.on_vblank(vblank_instant, frame_interval) {
                        let sched_cfg = rt.state.frame_scheduling_config().with_overrides(
                            rt.frame_scheduling_mode_override,
                            rt.render_margin_us_override,
                        );
                        debug!(
                            ?output_id,
                            connector = %slot.name,
                            missed_vblanks = slot.scheduler.missed_vblanks(),
                            margin_us = slot.scheduler.estimated_margin_us(sched_cfg),
                            headroom_us = slot.scheduler.safety_headroom_us(),
                            "DRM late-latch detected missed VBlank; bumped render safety headroom"
                        );
                    }
                    let refresh =
                        compute_presentation_refresh(frame_interval, slot.vrr.is_active());
                    let overlay_dones = std::mem::take(&mut slot.pending_overlay_frame_dones);
                    let mirror_source = slot.mirror_of;
                    rt.state.record_presented_frame();
                    rt.state
                        .record_output_vblank(output_id, vblank_ts, vblank_seq);
                    if let Some(feedbacks) = pending_feedbacks {
                        if let Some(wl_output) =
                            rt.state.outputs.get(output_id).map(|m| m.wl_output.clone())
                        {
                            let _ = feedbacks.deliver(
                                &wl_output,
                                vblank_ts,
                                refresh,
                                vblank_seq,
                                has_hw_metadata,
                            );
                        } else {
                            let _ = feedbacks.discard();
                        }
                    }
                    send_visible_frame_callbacks_for_output(&rt.state, output_id, mirror_source);
                    flush_overlay_frame_dones(&rt.state, overlay_dones);
                    flush_panel_frame_dones_for_output(&mut rt.state, output_id);
                    rt.wgpu_maintenance.mark_dirty();
                }
                if let Some(presented_output_id) = session_lock_presented_output
                    && rt
                        .state
                        .mark_output_locked_frame_presented(presented_output_id)
                {
                    rt.mark_all_enabled_outputs_dirty();
                }
                sync_drm_locked_frame_submitted(rt);
                if rt.locked_frame_submitted
                    && matches!(
                        rt.logind.sleep_state(),
                        SleepInhibitState::WaitingForLock { .. }
                    )
                {
                    let _ = poll_drm_logind(rt, true, Instant::now());
                }
            }
            DrmEvent::Error(err) => {
                warn!(error = %err, "DRM device error event");
            }
        })
        .map_err(|err| anyhow::anyhow!("failed to register DRM notifier: {err}"))?;

    handle
        .insert_source(libinput_backend, |event, (), rt| {
            handle_drm_input(rt, event);
        })
        .map_err(|err| anyhow::anyhow!("failed to register libinput backend: {err}"))?;

    let listener_poll_fd = listener
        .as_fd()
        .try_clone_to_owned()
        .context("failed to clone Wayland listener poll fd")?;
    handle
        .insert_source(
            Generic::new(listener_poll_fd, Interest::READ, TriggerMode::Level),
            |_, _, rt| {
                rt.loop_readiness.mark_listener_ready();
                Ok(PostAction::Continue)
            },
        )
        .map_err(|err| anyhow::anyhow!("failed to register Wayland listener poll fd: {err}"))?;

    let wayland_poll_fd = display
        .backend()
        .poll_fd()
        .try_clone_to_owned()
        .context("failed to clone Wayland display poll fd")?;
    handle
        .insert_source(
            Generic::new(wayland_poll_fd, Interest::READ, TriggerMode::Level),
            |_, _, rt| {
                rt.loop_readiness.mark_wayland_ready();
                Ok(PostAction::Continue)
            },
        )
        .map_err(|err| anyhow::anyhow!("failed to register Wayland poll fd: {err}"))?;

    if let Some(ref xw) = xwayland {
        let xwayland_poll_fd = xw.poll_fd()?;
        handle
            .insert_source(
                Generic::new(xwayland_poll_fd, Interest::READ, TriggerMode::Level),
                |_, _, rt| {
                    rt.loop_readiness.mark_xwayland_ready();
                    Ok(PostAction::Continue)
                },
            )
            .map_err(|err| anyhow::anyhow!("failed to register XWayland poll fd: {err}"))?;
    }

    if let Some(ref srv) = ipc_server {
        let ipc_poll_fd = srv.poll_fd()?;
        handle
            .insert_source(
                Generic::new(ipc_poll_fd, Interest::READ, TriggerMode::Level),
                |_, _, rt| {
                    rt.loop_readiness.mark_ipc_ready();
                    Ok(PostAction::Continue)
                },
            )
            .map_err(|err| anyhow::anyhow!("failed to register IPC poll fd: {err}"))?;
    }

    let signal_poll_fd = signal_watcher.poll_fd()?;
    let cb_signal_watcher = Arc::clone(&signal_watcher);
    handle
        .insert_source(
            Generic::new(signal_poll_fd, Interest::READ, TriggerMode::Level),
            move |_, _, rt| {
                if let Some(sig) = cb_signal_watcher.drain_signal() {
                    info!(
                        signal = %sig,
                        "received shutdown signal; stopping DRM compositor"
                    );
                    rt.state.should_quit = true;
                }
                Ok(PostAction::Continue)
            },
        )
        .map_err(|err| anyhow::anyhow!("failed to register shutdown signal source: {err}"))?;

    let (dbus_ping, dbus_ping_source) =
        ping::make_ping().context("failed to create D-Bus wakeup ping")?;
    handle
        .insert_source(dbus_ping_source, |(), (), _rt| {})
        .map_err(|err| anyhow::anyhow!("failed to register D-Bus wakeup ping: {err}"))?;
    let dbus_bridge = DbusBridge::try_start_with_waker(
        &state,
        Some(Arc::new(move || {
            dbus_ping.ping();
        })),
    );

    let (logind_ping, logind_ping_source) =
        ping::make_ping().context("failed to create logind wakeup ping")?;
    handle
        .insert_source(logind_ping_source, |(), (), _rt| {})
        .map_err(|err| anyhow::anyhow!("failed to register logind wakeup ping: {err}"))?;
    let logind = LogindBridge::try_start(
        LogindConfig::load_default(),
        Some(Arc::new(move || {
            logind_ping.ping();
        })),
    );

    let external_trust = (config.shell_ownership == ShellOwnershipMode::ExternalSystemd)
        .then(|| ExternalShellTrustConfig::for_current_user(config.shell_binary.as_deref()));

    let session_env = build_session_env(
        &socket_name,
        ipc_server.as_ref().map(IpcServer::socket_path),
        config.enable_keyring,
    );
    let session_env_pairs = session_env.as_pairs();
    let session_env_sync = SessionEnvSync::new();
    let session_env_published = if !state.headless_mode {
        let report = session_env_sync.publish_startup(&session_env);
        debug!(
            systemd_updated = report.systemd_updated,
            dbus_updated = report.dbus_updated,
            "published compositor startup session environment"
        );
        report.systemd_updated
    } else {
        false
    };

    let mut shell_supervisor =
        ShellSupervisor::with_defaults(config.shell_ownership, config.shell_binary.clone());
    let mut locker_supervisor = LockerSupervisor::with_defaults(config.shell_binary.clone());
    state.sync_shell_supervisor_telemetry(
        shell_supervisor.mode(),
        shell_supervisor.status(),
        shell_supervisor.restart_count(),
    );

    if let Some(path) = config.ready_file.as_deref()
        && let Err(err) = crate::write_ready_file(path, &socket_name)
    {
        if let Some(ref mut xw) = xwayland {
            xw.shutdown(&mut state);
        }
        drop(ipc_server);
        drop(listener);
        drop(event_loop);
        if session_env_published {
            let _ = session_env_sync.unset_session_env();
        }
        drop(signal_watcher);
        return Err(err);
    }

    let sd_notify =
        SdNotifyGuard::notify_ready(&format!("kylver DRM compositor listening on {socket_name}"));

    shell_supervisor.start_initial(
        &display.handle(),
        &socket_name,
        &session_env_pairs,
        Instant::now(),
    );
    state.sync_shell_supervisor_telemetry(
        shell_supervisor.mode(),
        shell_supervisor.status(),
        shell_supervisor.restart_count(),
    );

    let active_names: Vec<&str> = outputs.values().map(|s| s.name.as_str()).collect();
    let any_hw_ctm = outputs.values().any(|s| s.ctm.supported());
    info!(
        wayland_display = %socket_name,
        control_socket = ?ipc_server.as_ref().map(IpcServer::socket_path),
        shell_ownership = shell_supervisor.mode().as_str(),
        outputs = ?active_names,
        dmabuf_advertised,
        hw_ctm = any_hw_ctm,
        ?syncobj_status,
        active_layout = %state.layout_registry.active_id(),
        luau_layout_loaded = state.layout_registry.is_plugin_loaded(),
        workflows = ?state.workflow_registry.loaded_ids(),
        "kylver Stage B Vulkan multi-CRTC DRM compositor started (Ctrl+Alt+F1..F12: switch VT, Mod+Return: terminal, Mod+1..5: workspaces, Mod+W: close, Mod+Shift+E: quit)"
    );
    spawn_initial_command(&config.spawn_command, &session_env);

    if config.enable_autostart && !state.headless_mode {
        let systemd_autostart_active = session_env_sync.is_systemd_autostart_active();
        let report =
            AutostartRunner::launch_if_not_systemd_managed(&session_env, systemd_autostart_active);
        debug!(
            skipped_systemd = report.skipped_systemd,
            launched = report.launched_immediate.len(),
            delayed = report.scheduled_delayed.len(),
            failed = report.failed.len(),
            "completed XDG autostart evaluation"
        );
    }

    let lock_policy = DrmLockPowerPolicy::load_default();
    let power_button_action = load_power_button_action_default();
    let mut dpms = DpmsController::with_wake_grace(lock_policy.wake_grace);
    dpms.set_lid_close_action(lock_policy.lid_close_action);
    for slot in outputs.values() {
        dpms.register_output(&slot.name, OutputPowerState::On);
    }
    let last_core_dpms_on = state.core.is_dpms_on();

    let mut rt = DrmRuntime {
        state,
        display_handle: display.handle(),
        loop_handle: handle.clone(),
        session,
        libinput_context,
        devices: DeviceRegistry::new(),
        keyboard_leds: KeyboardLedTracker::new(),
        primary_node,
        render_node,
        async_flip_caps,
        frame_scheduling_mode_override: config.frame_scheduling,
        render_margin_us_override: config.render_margin_us,
        late_latch_timer: LateLatchTimer::new(),
        crtc_to_output,
        overflow_connectors,
        outputs,
        explicit_sync,
        pending_release_syncs: PendingReleaseSyncQueue::new(),
        wgpu_maintenance: DrmWgpuMaintenance::new(),
        loop_readiness: DrmLoopReadiness::initial(),
        scene,
        panel_host,
        exporter,
        client_fb_cache: ClientFramebufferCache::new(MAX_CLIENT_FB_CACHE_ENTRIES),
        overlay_fb_cache: HashMap::new(),
        gbm,
        drm,
        drm_fd,
        ipc_server,
        dbus_bridge,
        logind,
        dpms,
        lock_policy,
        power_button_action,
        last_core_dpms_on,
        locked_frame_submitted: false,
        consumed_ssd_buttons: HashSet::new(),
        session_active: true,
        last_inactive_frame_cb: Instant::now(),
    };
    drain_pending_libinput_events(&mut rt);
    let _ = poll_drm_logind(&mut rt, false, Instant::now());
    flush_pending_drm_keyboard_leds(&mut rt);
    sync_all_hw_cursors(&mut rt);
    sync_drm_gamma_and_night_light(&mut rt);

    let mut clients = Vec::new();
    let mut animating = false;

    if let Some(sig) = signal_watcher.drain_signal() {
        info!(
            signal = %sig,
            "received shutdown signal during startup; stopping DRM compositor"
        );
        rt.state.should_quit = true;
    }

    let loop_result: anyhow::Result<()> = (|| {
        while !rt.state.should_quit {
            rt.wgpu_maintenance.begin_turn();

            let global_scene_work = animating
                || rt.scene.has_active_crossfades()
                || rt.scene.has_active_wallpaper_animation()
                || rt.state.rune_surfaces.has_pending_commits()
                || rt.state.capture.has_work_due()
                || rt.state.has_due_image_copy_captures()
                || rt.scene.capture_readback.in_flight_count() > 0;
            let shell_has_commits = rt.state.shell.has_pending_commits();
            let sched_cfg = rt.effective_frame_scheduling_config();
            let mut any_active_output = false;
            let mut any_render_work = false;
            let loop_now = Instant::now();
            let mut next_busy_retry: Option<Duration> = None;
            let mut any_vblank_pending = false;
            let mut schedule_decisions: Vec<RenderScheduleDecision> =
                Vec::with_capacity(rt.outputs.len());

            let async_flip_caps = rt.async_flip_caps;
            let state_ref = &rt.state;
            for slot in rt.outputs.values_mut() {
                if !slot.is_active() {
                    continue;
                }
                any_active_output = true;
                if slot.vblank_pending {
                    any_vblank_pending = true;
                }
                let slot_panel_work = shell_has_commits
                    && (!slot.last_frame_direct_scanout || !slot.active_overlay_planes.is_empty());
                let slot_work = slot.needs_redraw
                    || slot.first_frame
                    || global_scene_work
                    || slot_panel_work
                    || state_ref
                        .session_lock
                        .is_output_pending_locked(slot.output_id);
                if slot_work {
                    any_render_work = true;
                    if !slot.vblank_pending {
                        if let Some(retry_at) = slot.busy_retry_at
                            && retry_at > loop_now
                        {
                            let remaining = retry_at.saturating_duration_since(loop_now);
                            next_busy_retry =
                                Some(next_busy_retry.map_or(remaining, |prev| prev.min(remaining)));
                        } else {
                            let frame_interval = slot_frame_interval(slot);
                            let bypass = slot_bypass_late_latch(state_ref, slot, async_flip_caps);
                            schedule_decisions.push(slot.scheduler.plan_render_tracked(
                                loop_now,
                                frame_interval,
                                sched_cfg,
                                bypass,
                            ));
                        }
                    }
                } else {
                    slot.scheduler.clear_deferred_target();
                }
            }

            let multi_schedule = aggregate_output_schedule(schedule_decisions);
            let any_ready_work = matches!(multi_schedule, MultiOutputSchedulePlan::RenderNow);
            let late_latch_deadline = if rt.session_active && any_active_output {
                match multi_schedule {
                    MultiOutputSchedulePlan::WaitUntil(deadline) => Some(deadline),
                    MultiOutputSchedulePlan::Idle | MultiOutputSchedulePlan::RenderNow => None,
                }
            } else {
                None
            };
            rt.late_latch_timer
                .sync(&rt.loop_handle, late_latch_deadline, |rt| {
                    rt.late_latch_timer.clear_fired();
                });
            let fallback_late_latch_wait = if rt.late_latch_timer.is_armed() {
                None
            } else {
                late_latch_deadline.map(|deadline| deadline.saturating_duration_since(loop_now))
            };

            let has_pending_wgpu_drain = !any_vblank_pending
                && (rt.explicit_sync.in_flight_batch_count() > 0 || rt.wgpu_maintenance.is_dirty());
            let has_async_wait = rt.state.shell.any_wants_next_frame()
                || rt.state.rune_surfaces.any_wants_next_frame()
                || rt.ipc_server.as_ref().is_some_and(IpcServer::has_active_io)
                || !rt.pending_release_syncs.is_empty()
                || has_pending_wgpu_drain
                || rt.state.clipboard_persistence.has_pending_async_work();
            let base_timeout = if !rt.session_active || !any_active_output {
                if has_async_wait {
                    Duration::from_millis(16)
                } else {
                    Duration::from_millis(500)
                }
            } else if any_ready_work {
                Duration::ZERO
            } else if has_async_wait {
                Duration::from_millis(16)
            } else if any_render_work || any_vblank_pending {
                Duration::from_millis(32)
            } else {
                Duration::from_millis(250)
            };
            let mut wait_timeout = if rt.session_active && any_active_output {
                match rt.state.capture.next_recording_wait() {
                    Some(rec_wait) => base_timeout.min(rec_wait),
                    None => base_timeout,
                }
            } else {
                base_timeout
            };

            if rt.session_active && any_active_output {
                for (&output_id, slot) in &rt.outputs {
                    if !slot.is_active() || slot.vblank_pending {
                        continue;
                    }
                    if has_visible_pending_frame_callbacks_for_output(&rt.state, output_id) {
                        let refresh_mhz = rt
                            .state
                            .outputs
                            .get(output_id)
                            .map_or(60_000, |o| o.info.refresh_mhz);
                        let (unpaced_active, post_flip_ready) = combine_idle_client_frame_cb_pacing(
                            slot.vrr.is_active(),
                            slot.vrr.post_flip_idle_cb_ready(),
                            slot_direct_scanout_tearing_active(&rt.state, slot, rt.async_flip_caps),
                            slot.async_flip_idle_cb.is_ready(),
                        );
                        let remaining = drm_client_frame_callback_wait(
                            refresh_mhz,
                            unpaced_active,
                            post_flip_ready,
                            slot.last_client_frame_cb.elapsed(),
                        );
                        wait_timeout = wait_timeout.min(remaining);
                    }
                }
                if rt.state.has_inactive_pending_frame_callbacks() {
                    let remaining = INACTIVE_WORKSPACE_FRAME_CALLBACK_INTERVAL
                        .saturating_sub(rt.last_inactive_frame_cb.elapsed());
                    wait_timeout = wait_timeout.min(remaining);
                }
            }

            let now = Instant::now();
            wait_timeout = compute_drm_wait_timeout(
                wait_timeout,
                &[
                    next_busy_retry,
                    fallback_late_latch_wait,
                    shell_supervisor.next_wakeup(now),
                    xwayland.as_ref().and_then(|xw| xw.next_wakeup(now)),
                    rt.state.night_light.next_wakeup(now),
                    rt.state.next_idle_deadline(now),
                    rt.state.next_stash_freeze_deadline(now),
                    rt.state.next_key_repeat_deadline(now),
                    rt.logind.next_deadline(now),
                    locker_supervisor.next_deadline(now),
                ],
            );

            event_loop
                .dispatch(Some(wait_timeout), &mut rt)
                .context("DRM calloop dispatch failed")?;

            if rt.state.should_quit {
                break;
            }

            let readiness = rt.loop_readiness.take();

            let mut accepted_new_clients = false;
            if readiness.should_accept_wayland() {
                while let Some(stream) =
                    listener.accept().context("Wayland socket accept failed")?
                {
                    let client_state = classify_accepted_client(
                        &stream,
                        config.shell_ownership,
                        external_trust.as_ref(),
                    );
                    match display
                        .handle()
                        .insert_client(stream, Arc::new(client_state))
                    {
                        Ok(client) => {
                            clients.push(client);
                            accepted_new_clients = true;
                        }
                        Err(err) => warn!(error = %err, "failed to insert Wayland client"),
                    }
                }
            }

            if readiness.should_dispatch_wayland(accepted_new_clients) {
                display
                    .dispatch_clients(&mut rt.state)
                    .context("Wayland client dispatch failed")?;
                register_pending_syncobj_sources(&mut rt);
                register_pending_security_contexts(&mut rt);
            }

            let poll_now = Instant::now();
            if let Some(ref mut xw) = xwayland
                && readiness.should_dispatch_xwayland(
                    rt.state.xwayland_needs_restart,
                    xw.supervisor().is_restart_due(poll_now),
                )
            {
                xw.dispatch(&mut rt.state);
            }
            let _ = rt.state.poll_clipboard_persistence();

            if let Some(ref mut srv) = rt.ipc_server
                && readiness.should_poll_ipc(srv.has_active_io())
                && srv.poll(&mut rt.state)
            {
                rt.mark_all_enabled_outputs_dirty();
            }

            if poll_shell_supervisor(
                &mut shell_supervisor,
                &display.handle(),
                &mut rt.state,
                &socket_name,
                &session_env_pairs,
                true,
            ) {
                rt.loop_readiness.mark_wayland_ready();
                rt.mark_all_enabled_outputs_dirty();
            }

            if rt.dbus_bridge.poll(&mut rt.state) {
                rt.mark_all_enabled_outputs_dirty();
            }

            if rt.state.poll_session_lock() {
                rt.mark_all_enabled_outputs_dirty();
            }
            rt.state.poll_idle_notifications(poll_now);
            if rt.state.poll_key_repeat(poll_now) {
                rt.mark_all_enabled_outputs_dirty();
            }
            sync_drm_locked_frame_submitted(&mut rt);
            let locked_frame_submitted = rt.locked_frame_submitted;
            if poll_drm_logind(&mut rt, locked_frame_submitted, poll_now) {
                rt.mark_all_enabled_outputs_dirty();
            }
            if !matches!(
                locker_supervisor.poll(&mut rt.state, &socket_name, &session_env_pairs, poll_now),
                LockerPollOutcome::Unchanged
            ) {
                rt.mark_all_enabled_outputs_dirty();
            }

            rt.state.poll_plugin_reloads();
            if rt.state.take_pending_device_reconfig() {
                let input_cfg = rt.state.input_config();
                let reconfigured = rt.devices.reapply_all(&input_cfg);
                debug!(
                    reconfigured,
                    "reapplied live input.toml settings across libinput devices"
                );
                sync_drm_device_registry(&mut rt);
            }
            let _ = rt.state.poll_capture_completions();
            if rt.state.tick_stash_suspend(Instant::now()) {
                rt.mark_all_enabled_outputs_dirty();
            }
            if rt.state.tick_night_light() {
                rt.mark_all_enabled_outputs_dirty();
            }
            if rt.session_active {
                flush_pending_drm_keyboard_leds(&mut rt);
                sync_drm_dpms_from_core(&mut rt);
                sync_drm_gamma_and_night_light(&mut rt);
            }
            if !rt.pending_release_syncs.is_empty() {
                let _ = rt.pending_release_syncs.poll_completed();
            }

            let mut pending_output_changes = Vec::new();
            while let Some(change) = rt.state.take_pending_output_change() {
                pending_output_changes.push(change);
            }
            if !pending_output_changes.is_empty() {
                order_pending_output_changes(&mut pending_output_changes);
                for change in &pending_output_changes {
                    apply_drm_output_change(&mut rt, change);
                }
            }

            if rt.state.take_needs_redraw() {
                rt.mark_all_enabled_outputs_dirty();
            }

            let has_active_output = rt.outputs.values().any(DrmOutputSlot::is_active);
            if rt.session_active && has_active_output {
                let any_slot_not_pending = rt
                    .outputs
                    .values()
                    .any(|s| s.is_active() && !s.vblank_pending);
                if any_slot_not_pending {
                    let was_animating = animating;
                    animating = rt.state.tick_animations();
                    let state_needs_redraw = rt.state.take_needs_redraw();
                    if state_needs_redraw || (was_animating && !animating) {
                        rt.mark_all_enabled_outputs_dirty();
                    }
                    let deco_updated = rt.scene.sync_window_decorations(
                        rt.panel_host.context(),
                        rt.panel_host.context_generation(),
                        &mut rt.state,
                    );
                    if deco_updated {
                        rt.wgpu_maintenance.mark_dirty();
                    }
                    let wallpaper_updated = rt.scene.sync_wallpaper(&rt.state);
                    if deco_updated || wallpaper_updated {
                        // Persist one-shot dirty flags onto every active output slot so deferred
                        // late-latch renders never drop decoration or wallpaper updates.
                        rt.mark_all_enabled_outputs_dirty();
                    }
                    let rune_pending = rt.state.rune_surfaces.has_pending_commits();
                    let shell_pending = rt.state.shell.has_pending_commits();
                    let has_crossfades = rt.scene.has_active_crossfades();

                    let render_now = Instant::now();
                    let render_sched_cfg = rt.effective_frame_scheduling_config();
                    let ready_output_ids: Vec<OutputId> = rt
                        .outputs
                        .values()
                        .filter(|slot| {
                            if !slot.is_active() || slot.vblank_pending {
                                return false;
                            }
                            if slot
                                .busy_retry_at
                                .is_some_and(|retry_at| retry_at > render_now)
                            {
                                return false;
                            }
                            let pending_panel_render = shell_pending
                                && (!slot.last_frame_direct_scanout
                                    || !slot.active_overlay_planes.is_empty());
                            let has_work = slot.needs_redraw
                                || animating
                                || pending_panel_render
                                || deco_updated
                                || wallpaper_updated
                                || rune_pending
                                || has_crossfades
                                || slot.first_frame
                                || rt
                                    .state
                                    .session_lock
                                    .is_output_pending_locked(slot.output_id);
                            if !has_work {
                                return false;
                            }
                            let frame_interval = slot_frame_interval(slot);
                            let bypass =
                                slot_bypass_late_latch(&rt.state, slot, rt.async_flip_caps);
                            matches!(
                                slot.scheduler.plan_render(
                                    render_now,
                                    frame_interval,
                                    render_sched_cfg,
                                    bypass,
                                ),
                                RenderScheduleDecision::Immediate
                            )
                        })
                        .map(|slot| slot.output_id)
                        .collect();

                    let rendered_any_output = !ready_output_ids.is_empty();
                    if rendered_any_output {
                        prepare_drm_render_tick(&mut rt);
                        for output_id in ready_output_ids {
                            render_drm_output_frame(&mut rt, output_id);
                        }
                        rt.panel_host.advance_frame();
                        if rt
                            .panel_host
                            .reclaim_idle_renderers(PANEL_RENDERER_IDLE_RECLAIM_FRAMES)
                            > 0
                        {
                            rt.wgpu_maintenance.mark_dirty();
                        }
                        sync_drm_locked_frame_submitted(&mut rt);
                        if rt.locked_frame_submitted
                            && matches!(
                                rt.logind.sleep_state(),
                                SleepInhibitState::WaitingForLock { .. }
                            )
                        {
                            let _ = poll_drm_logind(&mut rt, true, Instant::now());
                        }
                    }

                    // Drain any remaining capture work bypassed by Direct Scanout, `RetryLater`,
                    // or multi-output VBlank skew (O(1) no-op when composited slots already
                    // fulfilled all due captures).
                    let mut ran_post_render_captures = false;
                    if rt.state.capture.has_work_due()
                        || rt.state.has_due_image_copy_captures()
                        || rt.scene.capture_readback.in_flight_count() > 0
                    {
                        let any_hw_cursor_active = rt
                            .outputs
                            .values()
                            .any(|s| s.is_active() && s.hw_cursor.is_active());
                        rt.state.process_wgpu_captures(
                            &mut rt.scene,
                            &mut rt.panel_host,
                            None,
                            !any_hw_cursor_active,
                        );
                        rt.wgpu_maintenance.mark_dirty();
                        ran_post_render_captures = true;
                    }

                    // Signal explicit-sync release points for inactive-workspace commits strictly
                    // AFTER composited renders and offscreen toplevel captures have sampled any
                    // committed buffers so captured Vulkan clients neither race with capture nor
                    // stall on `vkAcquireNextImageKHR`.
                    let had_inactive_sync_commit = rt.state.take_inactive_sync_commit();
                    if rendered_any_output || ran_post_render_captures || had_inactive_sync_commit {
                        signal_inactive_workspace_explicit_sync_points(&rt.state, true);
                    }
                } else if rt.state.has_inactive_sync_commit() {
                    // While all outputs are awaiting VBlank, offscreen capture has not run yet:
                    // signal only uncaptured inactive windows now and preserve
                    // `inactive_sync_commit` when a toplevel capture is active so captured
                    // off-workspace windows are signaled strictly after `process_wgpu_captures`.
                    if !rt.state.has_active_toplevel_captures() {
                        let _ = rt.state.take_inactive_sync_commit();
                    }
                    signal_inactive_workspace_explicit_sync_points(&rt.state, false);
                }

                // Pace empty-damage visible (and actively captured off-workspace) Wayland client
                // `wl_surface.frame` callbacks per output at each output's native refresh rate so
                // mixed-refresh monitors and off-workspace toplevel screencasts never stall.
                let any_vblank_still_pending = rt
                    .outputs
                    .values()
                    .any(|s| s.is_active() && s.vblank_pending);
                if !any_vblank_still_pending {
                    rt.state.shell.flush_frame_dones();
                    rt.state.rune_surfaces.flush_frame_dones();
                }
                let idle_output_ids: Vec<(OutputId, Option<OutputId>)> = rt
                    .outputs
                    .values()
                    .filter(|s| s.is_active() && !s.vblank_pending)
                    .map(|s| (s.output_id, s.mirror_of))
                    .collect();
                for (output_id, mirror_source) in idle_output_ids {
                    let refresh_mhz = rt
                        .state
                        .outputs
                        .get(output_id)
                        .map_or(60_000, |o| o.info.refresh_mhz);
                    let (unpaced_active, post_flip_ready, elapsed) = rt
                        .outputs
                        .get(&output_id)
                        .map_or((false, false, Duration::ZERO), |s| {
                            let (unpaced_active, post_flip_ready) =
                                combine_idle_client_frame_cb_pacing(
                                    s.vrr.is_active(),
                                    s.vrr.post_flip_idle_cb_ready(),
                                    slot_direct_scanout_tearing_active(
                                        &rt.state,
                                        s,
                                        rt.async_flip_caps,
                                    ),
                                    s.async_flip_idle_cb.is_ready(),
                                );
                            (
                                unpaced_active,
                                post_flip_ready,
                                s.last_client_frame_cb.elapsed(),
                            )
                        });
                    if has_visible_pending_frame_callbacks_for_output(&rt.state, output_id)
                        && should_send_idle_client_frame_callbacks(
                            refresh_mhz,
                            unpaced_active,
                            post_flip_ready,
                            elapsed,
                        )
                    {
                        send_visible_frame_callbacks_for_output(
                            &rt.state,
                            output_id,
                            mirror_source,
                        );
                        if let Some(slot) = rt.outputs.get_mut(&output_id) {
                            slot.vrr.consume_post_flip_idle_cb();
                            slot.async_flip_idle_cb.consume();
                            slot.last_client_frame_cb = Instant::now();
                        }
                    }
                }
                if rt.state.has_inactive_pending_frame_callbacks()
                    && rt.last_inactive_frame_cb.elapsed()
                        >= INACTIVE_WORKSPACE_FRAME_CALLBACK_INTERVAL
                {
                    signal_inactive_workspace_explicit_sync_points(&rt.state, false);
                    rt.state.send_inactive_frame_callbacks();
                    rt.last_inactive_frame_cb = Instant::now();
                }
            } else {
                // While switched away to another VT, while all physical outputs are sleeping in
                // DPMS off, or while unplugged (e.g. KVM switch), never leave `kylver-shell` or
                // explicit-sync Wayland clients blocked on pending commits or release timeline points.
                let _ = rt.state.take_inactive_sync_commit();
                signal_all_surface_explicit_sync_points(&rt.state);
                rt.state.ack_headless_shell_frames();
                rt.state.shell.flush_frame_dones();
                rt.state.rune_surfaces.flush_frame_dones();
            }

            let _ = flush_drm_wgpu_maintenance_if_needed(&mut rt);

            rt.state
                .flush_display_clients(&mut display)
                .context("Wayland client flush failed")?;
        }
        Ok(())
    })();

    // Deterministic teardown sequence:
    // 1. Stop XWayland first (suppresses automatic restarts during shutdown).
    if let Some(ref mut xw) = xwayland {
        xw.shutdown(&mut rt.state);
    }
    // 2. Gracefully stop any compositor-owned kylver-shell and built-in locker child processes.
    locker_supervisor.shutdown(Duration::from_secs(2));
    shell_supervisor.shutdown(Duration::from_secs(2));
    // 3. Release cursors, reset hardware CTM & gamma on every CRTC, and signal pending syncs.
    for slot in rt.outputs.values_mut() {
        slot.hw_cursor.release();
        slot.ctm.reset(&rt.drm, slot.crtc);
        slot.gamma.reset(&rt.drm, slot.crtc);
    }
    rt.pending_release_syncs.signal_all_and_clear();
    // 4. Drop control IPC server (flushes pending responses & removes socket) and Wayland listener.
    drop(rt.ipc_server.take());
    drop(listener);
    // 5. Unset exported systemd user session environment keys if published on startup.
    if session_env_published {
        let _ = session_env_sync.unset_session_env();
    }
    // 6. Emit STOPPING=1 via SdNotifyGuard drop.
    drop(sd_notify);
    drop(event_loop);
    drop(signal_watcher);

    info!(wayland_display = %socket_name, "kylver Stage B DRM compositor exited");
    loop_result
}

fn non_empty_str(s: &str) -> Option<&str> {
    let trimmed = s.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn select_crtc_candidates(
    discovered: &[DiscoveredConnector],
    monitor_store: &MonitorConfigStore,
    currently_disabled_connectors: &HashSet<connector::Handle>,
) -> Vec<ConnectorCrtcCandidate> {
    let mut candidates: Vec<ConnectorCrtcCandidate> = discovered
        .iter()
        .filter(|disc| {
            if currently_disabled_connectors.contains(&disc.connector) {
                return false;
            }
            let saved = monitor_store.get_for_output(&disc.name, non_empty_str(&disc.serial));
            saved.and_then(|c| c.enabled) != Some(false)
        })
        .map(DiscoveredConnector::to_candidate)
        .collect();
    if candidates.is_empty()
        && let Some(first) = discovered.first()
    {
        candidates.push(first.to_candidate());
    }
    candidates
}

fn resolve_connector_mode_and_scale(
    disc: &DiscoveredConnector,
    saved_cfg: Option<&SavedMonitorConfig>,
) -> (Mode, u32, u8) {
    let candidates: Vec<DrmModeCandidate> = disc
        .available_modes
        .iter()
        .map(DrmModeCandidate::from_drm_mode)
        .collect();
    let mode = if let Some(preferred_idx) = disc
        .available_modes
        .iter()
        .position(|m| *m == disc.preferred_mode)
    {
        let resolved_idx = resolve_mode_index_with_saved(&candidates, preferred_idx, saved_cfg);
        disc.available_modes
            .get(resolved_idx)
            .copied()
            .unwrap_or(disc.preferred_mode)
    } else {
        saved_cfg
            .and_then(|saved| {
                let (sw, sh) = saved.width.zip(saved.height).or_else(|| {
                    saved.refresh_mhz.map(|_| {
                        let (pw, ph) = disc.preferred_mode.size();
                        (u32::from(pw), u32::from(ph))
                    })
                })?;
                find_matching_drm_mode(&disc.available_modes, sw, sh, saved.refresh_mhz)
            })
            .unwrap_or(disc.preferred_mode)
    };
    let scale_120 = saved_cfg
        .and_then(|c| c.scale_120)
        .filter(|&s| (60..=480).contains(&s))
        .unwrap_or(120);
    let transform = saved_cfg.and_then(|c| c.transform).map_or(0, |t| t % 4);
    (mode, scale_120, transform)
}

#[expect(
    clippy::too_many_arguments,
    reason = "constructs OutputSummary from discovered DRM connector metadata and resolved placement/mode/VRR parameters"
)]
fn build_output_summary_for_connector(
    disc: &DiscoveredConnector,
    mode: Mode,
    scale_120: u32,
    transform: u8,
    x: i32,
    y: i32,
    enabled: bool,
    focused: bool,
    mirror_of: Option<String>,
    vrr: VrrMode,
    tearing: TearingPolicy,
    async_flip_capable: bool,
) -> OutputSummary {
    let (mode_w, mode_h) = mode.size();
    let refresh_mhz = u32::try_from(mode_refresh_mhz(&mode).max(1_000)).unwrap_or(60_000);
    OutputSummary {
        name: disc.name.clone(),
        width: u32::from(mode_w),
        height: u32::from(mode_h),
        refresh_mhz,
        scale_120,
        focused,
        x,
        y,
        transform,
        physical_width_mm: disc.physical_width_mm,
        physical_height_mm: disc.physical_height_mm,
        internal: is_internal_connector(&disc.name),
        make: disc.make.clone(),
        model: disc.model.clone(),
        serial: disc.serial.clone(),
        description: disc.description.clone(),
        mirror_of,
        enabled,
        available_modes: disc.mode_summaries(),
        vrr,
        vrr_capable: disc.vrr_capable,
        vrr_active: false,
        tearing,
        async_flip_capable,
        ..OutputSummary::default()
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "initializes a complete per-output DrmOutputSlot from shared DRM/GBM/Vulkan devices and connector/CRTC metadata"
)]
fn create_drm_output_slot(
    drm: &mut DrmDevice,
    drm_fd: &DrmDeviceFd,
    gbm: &GbmDevice<DrmDeviceFd>,
    vulkan_ctx: &VulkanHostContext,
    output_id: OutputId,
    disc: &DiscoveredConnector,
    crtc_handle: crtc::Handle,
    mode: Mode,
    scale_120: u32,
    transform: u8,
    mirror_of: Option<OutputId>,
    tearing_policy: TearingPolicy,
    vrr_mode: VrrMode,
) -> anyhow::Result<DrmOutputSlot> {
    let (mode_w, mode_h) = mode.size();
    let physical_size = Size::new(i32::from(mode_w), i32::from(mode_h));
    let drm_surface = drm
        .create_surface(crtc_handle, mode, &[disc.connector])
        .with_context(|| {
            format!(
                "failed to create DRM KMS surface for {} on {crtc_handle:?}",
                disc.name
            )
        })?;
    let primary_plane_formats = collect_primary_plane_formats(drm_surface.plane_info());
    let primary_plane_supported_transforms =
        query_plane_supported_transforms(&drm_surface, drm_surface.plane());
    let primary_async_props = if drm_surface.is_legacy() {
        DrmPrimaryPlaneAsyncProps::default()
    } else {
        DrmPrimaryPlaneAsyncProps::probe(&drm_surface, drm_surface.plane())
    };
    let primary_fb_damage_clips_prop = if drm_surface.is_legacy() {
        None
    } else {
        probe_plane_fb_damage_clips_prop(&drm_surface, drm_surface.plane())
    };
    let (overlay_plane_handles, overlay_plane_caps, overlay_plane_supported_transforms) =
        if drm_surface.is_legacy() {
            (Vec::new(), Vec::new(), Vec::new())
        } else {
            let (handles, caps) = extract_overlay_planes(&drm_surface.planes().overlay);
            let transforms = handles
                .iter()
                .map(|&h| query_plane_supported_transforms(&drm_surface, h))
                .collect();
            (handles, caps, transforms)
        };
    let cursor_plane_info = (!drm_surface.is_legacy())
        .then(|| drm_surface.planes().cursor.first().cloned())
        .flatten();
    let cursor_atomic_props = cursor_plane_info
        .as_ref()
        .map(|info| DrmCursorPlaneAtomicProps::probe(&drm_surface, info.handle))
        .unwrap_or_default();
    let cursor_supported_transforms = cursor_plane_info
        .as_ref()
        .map(|info| query_plane_supported_transforms(&drm_surface, info.handle))
        .unwrap_or_else(|| vec![OutputTransform::Normal]);
    let hw_cursor = DrmHardwareCursor::new(
        drm_fd.clone(),
        crtc_handle,
        drm.cursor_size(),
        cursor_plane_info.as_ref(),
        cursor_atomic_props,
        cursor_supported_transforms,
        drm_surface.is_legacy(),
    );
    let ctm = DrmCtmController::probe(drm, crtc_handle);
    let gamma = DrmGammaController::probe(drm, crtc_handle);
    let content_type = DrmContentTypeController::probe(drm, disc.connector);
    let dpms_prop = DrmConnectorDpms::probe(drm, disc.connector);
    let vrr = DrmVrrController::probe(
        drm,
        &drm_surface,
        disc.connector,
        crtc_handle,
        disc.vrr_capable,
        vrr_mode,
    );
    let supports_in_fence = query_primary_plane_in_fence_support(&drm_surface);
    let scanout_config = negotiate_scanout_format(
        &primary_plane_formats,
        vulkan_ctx.drm_format_modifiers(),
        vulkan_ctx.supports_dmabuf_export(),
    );
    let allocator = GbmAllocator::new(
        gbm.clone(),
        GbmBufferFlags::RENDERING | GbmBufferFlags::SCANOUT,
    );
    let gbm_swapchain = Swapchain::new(
        allocator,
        u32::from(mode_w),
        u32::from(mode_h),
        scanout_config.fourcc,
        scanout_config.modifiers.clone(),
    );

    Ok(DrmOutputSlot {
        output_id,
        name: disc.name.clone(),
        connector: disc.connector,
        crtc: crtc_handle,
        drm_surface,
        available_modes: disc.available_modes.clone(),
        current_mode: mode,
        physical_size,
        scale_120,
        transform,
        mirror_of,
        enabled: true,
        primary_plane_formats,
        primary_plane_supported_transforms,
        primary_async_props,
        primary_fb_damage_clips_prop,
        primary_plane_has_damage_clips: false,
        overlay_plane_handles,
        overlay_plane_caps,
        overlay_plane_supported_transforms,
        active_overlay_planes: Vec::new(),
        hw_cursor,
        ctm,
        gamma,
        content_type,
        dpms_prop,
        vrr,
        supports_in_fence,
        tearing_policy,
        scanout_config,
        gbm_swapchain,
        scanout_swapchain: ScanoutSwapchain::new(),
        cpu_dumb_ring: CpuDumbRing::new(),
        cpu_fallback: ScanoutCpuFallback::new(),
        backdrop_blur: BackdropBlurPipeline::new(),
        damage_tracker: OutputDamageTracker::new(),
        current_frame: None,
        pending_frame: None,
        last_vblank: None,
        vblank_pending: false,
        scheduler: OutputFrameScheduler::new(),
        busy_retry_at: None,
        dpms_off: false,
        locked_frame_pending: false,
        locked_frame_presented: false,
        session_lock_frame_pending: false,
        needs_redraw: true,
        first_frame: true,
        last_frame_direct_scanout: false,
        last_frame_async_flip: false,
        async_flip_idle_cb: DrmAsyncFlipIdleCbState::default(),
        last_direct_scanout_format: None,
        rejected_async_flip_formats: HashSet::new(),
        scanout_stats: DirectScanoutStats::new(),
        shader_ctm: None,
        has_ctm_color_override: false,
        last_night_light_sync: None,
        hw_ctm_failure_logged: false,
        last_client_frame_cb: Instant::now(),
        pending_overlay_frame_dones: Vec::new(),
    })
}

/// Reconciliation action for an existing disabled [`DrmOutputSlot`] after CRTC re-allocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DisabledSlotReconcileAction {
    /// Demote the disabled slot into `overflow_connectors` and drop its `DrmSurface` because
    /// another connector claimed its CRTC or this connector was rescued onto a different CRTC.
    DemoteToOverflow,
    /// Re-enable the disabled slot in-place because it was rescued (e.g. last active output
    /// disconnected) and allocated its existing CRTC.
    RescueInPlace,
    /// Keep the disabled slot untouched.
    KeepDisabled,
}

/// Classifies how a disabled [`DrmOutputSlot`] (`connector`, `crtc`) must be reconciled against
/// `allocated_map` produced by [`allocate_connector_crtcs`].
fn classify_disabled_slot_reconcile_action(
    connector: connector::Handle,
    crtc: crtc::Handle,
    allocated_map: &HashMap<connector::Handle, crtc::Handle>,
) -> DisabledSlotReconcileAction {
    let crtc_claimed_by_other = allocated_map
        .iter()
        .any(|(&other_conn, &other_crtc)| other_crtc == crtc && other_conn != connector);
    if crtc_claimed_by_other {
        return DisabledSlotReconcileAction::DemoteToOverflow;
    }
    match allocated_map.get(&connector).copied() {
        Some(assigned_crtc) if assigned_crtc != crtc => {
            DisabledSlotReconcileAction::DemoteToOverflow
        }
        Some(_) => DisabledSlotReconcileAction::RescueInPlace,
        None => DisabledSlotReconcileAction::KeepDisabled,
    }
}

/// Runtime hotplug & post-resume DRM output reconciliation:
/// 1. Probes all connectors via `discover_connected_outputs(&rt.drm, force_probe)` and recomputes
///    CRTC assignments via [`allocate_connector_crtcs`] while preserving active CRTC bindings.
/// 2. Tears down disconnected [`DrmOutputSlot`]s and overflow connectors cleanly.
/// 3. Refreshes mode lists & EDID metadata on existing connected outputs (e.g. KVM/AVR changes)
///    and promotes previously CRTC-starved overflow connectors when CRTCs free up.
/// 4. Initializes newly connected displays using `MonitorConfigStore::get_for_output` (with EDID
///    serial fallback) and `auto_place_origin()`.
/// 5. Syncs `zwlr_output_management_v1`, XWayland scale, pointer clamping, cursors, gamma/Night
///    Light, and shell state snapshots.
fn reconcile_drm_outputs(rt: &mut DrmRuntime, force_probe: bool) {
    let discovered = match discover_connected_outputs(&rt.drm, force_probe) {
        Ok(list) => list,
        Err(err) => {
            warn!(error = %err, "failed to probe DRM connectors during reconciliation");
            return;
        }
    };

    let connected_by_handle: HashMap<connector::Handle, &DiscoveredConnector> = discovered
        .iter()
        .map(|disc| (disc.connector, disc))
        .collect();

    // Existing active `(connector, crtc)` pairs must be preserved first to avoid flicker.
    let existing_bindings: Vec<(connector::Handle, crtc::Handle)> = rt
        .outputs
        .values()
        .filter(|slot| slot.enabled && connected_by_handle.contains_key(&slot.connector))
        .map(|slot| (slot.connector, slot.crtc))
        .collect();
    let disabled_connectors: HashSet<connector::Handle> = rt
        .outputs
        .values()
        .filter(|slot| !slot.enabled && connected_by_handle.contains_key(&slot.connector))
        .map(|slot| slot.connector)
        .collect();
    let candidates =
        select_crtc_candidates(&discovered, &rt.state.monitor_store, &disabled_connectors);
    let allocations = allocate_connector_crtcs(&candidates, &existing_bindings);
    let allocated_map: HashMap<connector::Handle, crtc::Handle> =
        allocations.iter().copied().collect();

    // 1. Tear down disconnected `DrmOutputSlot`s and disconnected overflow connectors.
    let disconnected_slot_ids: Vec<OutputId> = rt
        .outputs
        .iter()
        .filter(|(_, slot)| !connected_by_handle.contains_key(&slot.connector))
        .map(|(&id, _)| id)
        .collect();
    for output_id in disconnected_slot_ids {
        if let Some(mut slot) = rt.outputs.remove(&output_id) {
            info!(
                ?output_id,
                connector = %slot.name,
                crtc = ?slot.crtc,
                "DRM output disconnected; tearing down slot and migrating windows"
            );
            let overlay_dones = std::mem::take(&mut slot.pending_overlay_frame_dones);
            slot.discard_pending_feedbacks();
            slot.hw_cursor.release();
            slot.ctm.reset(&rt.drm, slot.crtc);
            slot.gamma.reset(&rt.drm, slot.crtc);
            slot.content_type.reset(&rt.drm, slot.connector);
            rt.dpms.unregister_output(&slot.name);
            rt.crtc_to_output.remove(&slot.crtc);
            let _ = rt
                .scene
                .compositor
                .evict_cached_backdrops_for_output(output_id.0);
            drop(slot);
            flush_overlay_frame_dones(&rt.state, overlay_dones);
            rt.state.clear_output_vblank(output_id);
            let _ = rt.state.remove_output(output_id);
        }
    }

    let disconnected_overflow_ids: Vec<OutputId> = rt
        .overflow_connectors
        .iter()
        .filter(|(_, disc)| !connected_by_handle.contains_key(&disc.connector))
        .map(|(&id, _)| id)
        .collect();
    for output_id in disconnected_overflow_ids {
        if let Some(disc) = rt.overflow_connectors.remove(&output_id) {
            info!(
                ?output_id,
                connector = %disc.name,
                "disconnected disabled/overflow DRM connector removed"
            );
            let _ = rt.state.remove_output(output_id);
        }
    }

    // 2. Refresh existing connected `DrmOutputSlot`s whose mode list or EDID changed.
    let existing_slot_ids: Vec<OutputId> = rt.outputs.keys().copied().collect();
    for output_id in existing_slot_ids {
        let Some(connector_handle) = rt.outputs.get(&output_id).map(|s| s.connector) else {
            continue;
        };
        let Some(&disc) = connected_by_handle.get(&connector_handle) else {
            continue;
        };
        let (effective_connector_capable, requires_modeset) =
            rt.outputs.get(&output_id).map_or((false, false), |slot| {
                if slot.drm_surface.is_legacy() {
                    (false, false)
                } else {
                    match slot.drm_surface.vrr_supported(disc.connector) {
                        Ok(VrrSupport::Supported) => (disc.vrr_capable, false),
                        Ok(VrrSupport::RequiresModeset) => (disc.vrr_capable, true),
                        Ok(VrrSupport::NotSupported) | Err(_) => (false, false),
                    }
                }
            });
        let vrr_capable_changed = rt
            .outputs
            .get(&output_id)
            .is_some_and(|slot| slot.vrr.connector_capable != effective_connector_capable);
        let needs_mode_refresh = rt.outputs.get(&output_id).is_some_and(|slot| {
            slot.available_modes != disc.available_modes
                || slot.name != disc.name
                || vrr_capable_changed
        });
        let metadata_changed = rt.state.outputs.get(output_id).is_some_and(|managed| {
            managed.info.make != disc.make
                || managed.info.model != disc.model
                || managed.info.serial != disc.serial
                || managed.info.description != disc.description
                || managed.info.physical_width_mm != disc.physical_width_mm
                || managed.info.physical_height_mm != disc.physical_height_mm
        });
        if !needs_mode_refresh && !metadata_changed {
            continue;
        }

        let mut switched_mode: Option<Mode> = None;
        let mut mode_switch_overlay_dones = Vec::new();
        let mut updated_vrr_state: Option<(bool, bool)> = None;
        if let Some(slot) = rt.outputs.get_mut(&output_id) {
            slot.available_modes = disc.available_modes.clone();
            let was_capable = slot.vrr.is_capable();
            slot.vrr
                .refresh_connector_capable(effective_connector_capable, requires_modeset);
            if slot.vrr.is_capable() != was_capable && slot.is_active() {
                slot.needs_redraw = true;
            }
            if slot.enabled && !slot.available_modes.contains(&slot.current_mode) {
                let saved = rt
                    .state
                    .monitor_store
                    .get_for_output(&disc.name, non_empty_str(&disc.serial));
                let (replacement, _, _) = resolve_connector_mode_and_scale(disc, saved);
                match slot.drm_surface.use_mode(replacement) {
                    Ok(()) => {
                        let (w, h) = replacement.size();
                        slot.current_mode = replacement;
                        slot.physical_size = Size::new(i32::from(w), i32::from(h));
                        slot.gbm_swapchain.resize(u32::from(w), u32::from(h));
                        slot.gbm_swapchain.reset_buffers();
                        slot.scanout_swapchain.clear();
                        slot.cpu_dumb_ring.clear();
                        slot.backdrop_blur.invalidate();
                        let _ = rt
                            .scene
                            .compositor
                            .evict_cached_backdrops_for_output(slot.output_id.0);
                        slot.damage_tracker.invalidate_full();
                        slot.primary_plane_has_damage_clips = false;
                        slot.hw_cursor.reinitialize();
                        slot.current_frame = None;
                        slot.pending_frame = None;
                        mode_switch_overlay_dones.append(&mut slot.pending_overlay_frame_dones);
                        slot.vblank_pending = false;
                        slot.scheduler.reset_vblank_phase();
                        slot.vrr.reset_committed_state();
                        slot.last_frame_direct_scanout = false;
                        slot.clear_async_flip_state();
                        slot.last_direct_scanout_format = None;
                        slot.rejected_async_flip_formats.clear();
                        slot.session_lock_frame_pending = false;
                        slot.busy_retry_at = None;
                        slot.first_frame = true;
                        slot.needs_redraw = true;
                        switched_mode = Some(replacement);
                    }
                    Err(err) => {
                        warn!(
                            ?output_id,
                            connector = %slot.name,
                            error = %err,
                            "failed to switch DRM mode after connector EDID/mode refresh"
                        );
                    }
                }
            }
            updated_vrr_state = Some((slot.vrr.is_capable(), slot.vrr.is_active()));
        }
        flush_overlay_frame_dones(&rt.state, mode_switch_overlay_dones);

        if let Some(mut summary) = rt.state.outputs.get(output_id).map(|m| m.info.clone()) {
            summary.available_modes = disc.mode_summaries();
            summary.make = disc.make.clone();
            summary.model = disc.model.clone();
            summary.serial = disc.serial.clone();
            summary.description = disc.description.clone();
            summary.physical_width_mm = disc.physical_width_mm;
            summary.physical_height_mm = disc.physical_height_mm;
            if let Some((capable, active)) = updated_vrr_state {
                summary.vrr_capable = capable;
                summary.vrr_active = active;
            }
            if let Some(mode) = switched_mode {
                let (w, h) = mode.size();
                summary.width = u32::from(w);
                summary.height = u32::from(h);
                summary.refresh_mhz =
                    u32::try_from(mode_refresh_mhz(&mode).max(1_000)).unwrap_or(60_000);
            }
            if let Err(err) = rt.state.reconfigure_output(output_id, summary) {
                warn!(
                    ?output_id,
                    connector = %disc.name,
                    error = %err,
                    "failed to update OutputRegistry after connector mode/EDID refresh"
                );
            }
        }
    }

    // 2b. Reconcile disabled `DrmOutputSlot`s against the new CRTC allocation:
    // - Demote into `overflow_connectors` (dropping its `DrmSurface`) if another connector claimed
    //   its CRTC OR if this connector was rescued onto a *different* CRTC (Step 3 then recreates
    //   it cleanly on the new CRTC).
    // - Re-enable in-place if this disabled slot was rescued (e.g. last active output disconnected)
    //   and allocated its existing `slot.crtc`.
    let mut demote_disabled_slots: Vec<(OutputId, DiscoveredConnector)> = Vec::new();
    let mut rescue_disabled_slots: Vec<OutputId> = Vec::new();
    for (&slot_id, slot) in &rt.outputs {
        if slot.enabled {
            continue;
        }
        match classify_disabled_slot_reconcile_action(slot.connector, slot.crtc, &allocated_map) {
            DisabledSlotReconcileAction::DemoteToOverflow => {
                if let Some(&disc) = connected_by_handle.get(&slot.connector) {
                    demote_disabled_slots.push((slot_id, disc.clone()));
                }
            }
            DisabledSlotReconcileAction::RescueInPlace => {
                rescue_disabled_slots.push(slot_id);
            }
            DisabledSlotReconcileAction::KeepDisabled => {}
        }
    }
    for (slot_id, disc) in demote_disabled_slots {
        if let Some(mut slot) = rt.outputs.remove(&slot_id) {
            let overlay_dones = std::mem::take(&mut slot.pending_overlay_frame_dones);
            slot.hw_cursor.release();
            slot.ctm.reset(&rt.drm, slot.crtc);
            slot.gamma.reset(&rt.drm, slot.crtc);
            rt.dpms.unregister_output(&slot.name);
            rt.crtc_to_output.remove(&slot.crtc);
            drop(slot);
            flush_overlay_frame_dones(&rt.state, overlay_dones);
            rt.state.set_output_gamma_size(slot_id, 0);
            rt.overflow_connectors.insert(slot_id, disc);
        }
    }
    for slot_id in rescue_disabled_slots {
        let mut gamma_size = 0_u32;
        if let Some(slot) = rt.outputs.get_mut(&slot_id) {
            let _ = slot
                .dpms_prop
                .set_power(&rt.drm, slot.connector, OutputPowerState::On);
            slot.enabled = true;
            slot.dpms_off = false;
            slot.session_lock_frame_pending = false;
            slot.hw_cursor.reinitialize();
            slot.current_frame = None;
            slot.pending_frame = None;
            slot.vblank_pending = false;
            slot.scheduler.reset_vblank_phase();
            slot.vrr.reset_committed_state();
            slot.last_frame_direct_scanout = false;
            slot.clear_async_flip_state();
            slot.last_direct_scanout_format = None;
            slot.rejected_async_flip_formats.clear();
            slot.primary_plane_has_damage_clips = false;
            slot.damage_tracker.invalidate_full();
            slot.busy_retry_at = None;
            slot.last_night_light_sync = None;
            slot.first_frame = true;
            slot.needs_redraw = true;
            gamma_size = slot.gamma.gamma_size();
            info!(
                output_id = ?slot_id,
                connector = %slot.name,
                crtc = ?slot.crtc,
                "rescued previously disabled DRM output slot after last active display disconnected"
            );
        }
        let _ = rt.state.set_output_powered_for_lock(slot_id, true);
        if let Some(mut summary) = rt.state.outputs.get(slot_id).map(|m| m.info.clone())
            && !summary.enabled
        {
            summary.enabled = true;
            summary.vrr_active = false;
            if let Err(err) = rt.state.reconfigure_output(slot_id, summary) {
                warn!(
                    output_id = ?slot_id,
                    error = %err,
                    "failed to re-enable rescued DRM output in OutputRegistry"
                );
            }
        }
        rt.state.set_output_gamma_size(slot_id, gamma_size);
    }

    // 3. Promote any overflow connector that now received a free CRTC.
    let promotable_overflows: Vec<(OutputId, crtc::Handle, DiscoveredConnector)> = rt
        .overflow_connectors
        .iter()
        .filter_map(|(&output_id, old_disc)| {
            let disc = connected_by_handle.get(&old_disc.connector).copied()?;
            let crtc_handle = allocated_map.get(&disc.connector).copied()?;
            Some((output_id, crtc_handle, disc.clone()))
        })
        .collect();
    for (output_id, crtc_handle, disc) in promotable_overflows {
        let saved_cfg = rt
            .state
            .monitor_store
            .get_for_output(&disc.name, non_empty_str(&disc.serial))
            .cloned();
        let (mode, scale_120, transform) =
            resolve_connector_mode_and_scale(&disc, saved_cfg.as_ref());
        let (x, y) = saved_cfg
            .as_ref()
            .and_then(|c| c.x.zip(c.y))
            .unwrap_or_else(|| rt.state.outputs.auto_place_origin());
        let mirror_name = saved_cfg.as_ref().and_then(|c| c.mirror_of.clone());
        let tearing_policy = saved_cfg.as_ref().map_or(TearingPolicy::Off, |c| c.tearing);
        let vrr_mode = saved_cfg.as_ref().map_or(VrrMode::Off, |c| c.vrr);
        let driver_async_capable = rt.async_flip_caps.supports_for_surface(!rt.drm.is_atomic());
        let summary = build_output_summary_for_connector(
            &disc,
            mode,
            scale_120,
            transform,
            x,
            y,
            true,
            false,
            mirror_name,
            vrr_mode,
            tearing_policy,
            driver_async_capable,
        );
        match create_drm_output_slot(
            &mut rt.drm,
            &rt.drm_fd,
            &rt.gbm,
            rt.panel_host.context(),
            output_id,
            &disc,
            crtc_handle,
            mode,
            scale_120,
            transform,
            None,
            tearing_policy,
            vrr_mode,
        ) {
            Ok(mut slot) => {
                rt.overflow_connectors.remove(&output_id);
                let mut summary = summary;
                summary.async_flip_capable = slot.async_flip_capable(rt.async_flip_caps);
                if let Err(err) = rt.state.reconfigure_output(output_id, summary) {
                    warn!(?output_id, connector = %disc.name, error = %err, "failed to enable promoted DRM output in OutputRegistry");
                }
                slot.mirror_of = rt.state.outputs.get(output_id).and_then(|m| m.mirror_of);
                rt.state
                    .set_output_gamma_size(output_id, slot.gamma.gamma_size());
                let _ = rt.state.set_output_vrr_state(
                    output_id,
                    slot.vrr.is_capable(),
                    slot.vrr.is_active(),
                );
                let _ = rt.state.set_output_powered_for_lock(output_id, true);
                rt.crtc_to_output.insert(crtc_handle, output_id);
                rt.outputs.insert(output_id, slot);
                info!(
                    ?output_id,
                    connector = %disc.name,
                    ?crtc_handle,
                    "promoted previously CRTC-starved DRM display onto newly available CRTC"
                );
            }
            Err(err) => {
                warn!(
                    ?output_id,
                    connector = %disc.name,
                    ?crtc_handle,
                    error = %err,
                    "failed to promote overflow DRM connector onto free CRTC"
                );
            }
        }
    }

    // 4. Initialize newly connected connectors.
    let known_connectors: HashSet<connector::Handle> = rt
        .outputs
        .values()
        .map(|s| s.connector)
        .chain(rt.overflow_connectors.values().map(|d| d.connector))
        .collect();

    for disc in &discovered {
        if known_connectors.contains(&disc.connector) {
            continue;
        }
        let saved_cfg = rt
            .state
            .monitor_store
            .get_for_output(&disc.name, non_empty_str(&disc.serial))
            .cloned();
        let (mode, scale_120, transform) =
            resolve_connector_mode_and_scale(disc, saved_cfg.as_ref());
        let (x, y) = saved_cfg
            .as_ref()
            .and_then(|c| c.x.zip(c.y))
            .unwrap_or_else(|| rt.state.outputs.auto_place_origin());
        let mirror_name = saved_cfg.as_ref().and_then(|c| c.mirror_of.clone());
        let tearing_policy = saved_cfg.as_ref().map_or(TearingPolicy::Off, |c| c.tearing);
        let vrr_mode = saved_cfg.as_ref().map_or(VrrMode::Off, |c| c.vrr);
        let driver_async_capable = rt.async_flip_caps.supports_for_surface(!rt.drm.is_atomic());

        if let Some(&crtc_handle) = allocated_map.get(&disc.connector) {
            let summary = build_output_summary_for_connector(
                disc,
                mode,
                scale_120,
                transform,
                x,
                y,
                true,
                rt.outputs.is_empty(),
                mirror_name,
                vrr_mode,
                tearing_policy,
                driver_async_capable,
            );
            let output_id = rt.state.add_output(summary);
            match create_drm_output_slot(
                &mut rt.drm,
                &rt.drm_fd,
                &rt.gbm,
                rt.panel_host.context(),
                output_id,
                disc,
                crtc_handle,
                mode,
                scale_120,
                transform,
                rt.state.outputs.get(output_id).and_then(|m| m.mirror_of),
                tearing_policy,
                vrr_mode,
            ) {
                Ok(slot) => {
                    let slot_async_capable = slot.async_flip_capable(rt.async_flip_caps);
                    if let Some(managed) = rt.state.outputs.get_mut(output_id) {
                        managed.info.async_flip_capable = slot_async_capable;
                    }
                    rt.state
                        .set_output_gamma_size(output_id, slot.gamma.gamma_size());
                    let _ = rt.state.set_output_vrr_state(
                        output_id,
                        slot.vrr.is_capable(),
                        slot.vrr.is_active(),
                    );
                    info!(
                        ?output_id,
                        connector = %slot.name,
                        ?crtc_handle,
                        width = slot.physical_size.width,
                        height = slot.physical_size.height,
                        x,
                        y,
                        scale = f64::from(slot.scale_120) / 120.0,
                        vrr_mode = ?slot.vrr.mode(),
                        vrr_capable = slot.vrr.is_capable(),
                        async_flip_capable = slot_async_capable,
                        tearing = ?slot.tearing_policy,
                        gamma_size = slot.gamma.gamma_size(),
                        "hotplugged new DRM output slot"
                    );
                    rt.crtc_to_output.insert(crtc_handle, output_id);
                    rt.outputs.insert(output_id, slot);
                }
                Err(err) => {
                    warn!(
                        ?output_id,
                        connector = %disc.name,
                        ?crtc_handle,
                        error = %err,
                        "failed to initialize hotplugged DRM output; leaving disabled"
                    );
                    if let Some(mut info) = rt.state.outputs.get(output_id).map(|m| m.info.clone())
                    {
                        info.enabled = false;
                        info.vrr_active = false;
                        let _ = rt.state.reconfigure_output(output_id, info);
                    }
                    rt.state.set_output_gamma_size(output_id, 0);
                    rt.overflow_connectors.insert(output_id, disc.clone());
                }
            }
        } else {
            let explicitly_disabled = saved_cfg.as_ref().and_then(|c| c.enabled) == Some(false);
            if !explicitly_disabled {
                warn!(
                    connector = %disc.name,
                    connected_outputs = discovered.len(),
                    allocated_crtcs = allocations.len(),
                    "DRM CRTC starvation on hotplug: leaving overflow display disabled in OutputRegistry"
                );
            }
            let summary = build_output_summary_for_connector(
                disc,
                mode,
                scale_120,
                transform,
                x,
                y,
                false,
                false,
                mirror_name,
                vrr_mode,
                tearing_policy,
                driver_async_capable,
            );
            let output_id = rt.state.add_output(summary);
            rt.state.set_output_gamma_size(output_id, 0);
            rt.overflow_connectors.insert(output_id, disc.clone());
        }
    }

    // 5. Refresh mirror targets, DPMS output registration, output management, XWayland scale,
    //    pointer clamp, cursors, color, and shell snapshots.
    for (&output_id, slot) in &mut rt.outputs {
        slot.mirror_of = rt.state.outputs.get(output_id).and_then(|m| m.mirror_of);
        if slot.enabled {
            let power_state = if slot.dpms_off {
                OutputPowerState::Off
            } else {
                OutputPowerState::On
            };
            rt.dpms.register_output(&slot.name, power_state);
        } else {
            rt.dpms.unregister_output(&slot.name);
        }
        if slot.is_active() {
            slot.needs_redraw = true;
            slot.last_night_light_sync = None;
        }
    }
    if !force_probe && rt.session_active {
        let has_external = has_external_connected_display(
            rt.outputs
                .values()
                .filter(|s| s.enabled)
                .map(|s| s.name.as_str()),
        );
        if should_keep_internal_clamshell_off(
            rt.dpms.is_lid_closed(),
            rt.lock_policy.lid_close_action,
            has_external,
        ) {
            let _ = power_off_drm_slots(rt, true, None, Instant::now());
        }
    }
    rt.state.pointer_location = rt.state.clamp_pointer(rt.state.pointer_location);
    rt.state.sync_cursor_output_membership();
    rt.state.sync_output_management();
    rt.state.sync_xwayland_scale();
    sync_all_hw_cursors(rt);
    sync_drm_gamma_and_night_light(rt);
    rt.state.push_shell_state_snapshot();
}

/// Pure policy check returning `true` when `SessionEvent::ActivateSession` must lock the session
/// before presenting an unlocked frame.
const fn should_lock_on_vt_return(lock_on_vt_return: bool, is_locked: bool) -> bool {
    lock_on_vt_return && !is_locked
}

/// Classifies a Smithay [`InputEvent`] into its [`InputWakeKind`] and optional keyboard tuple
/// `(raw_xkb_keycode, key_state, is_printable)` for DPMS wake and locked wake-keystroke hygiene.
///
/// Only `KeyState::Pressed` and `ButtonState::Pressed` classify as wake-triggering input;
/// `Released` events classify as [`InputWakeKind::Other`] so releasing a key/button held when
/// DPMS engaged never wakes sleeping displays, while still returning keyboard key info so
/// suppressed wake-key releases are matched cleanly.
fn classify_drm_input_wake<B: InputBackend>(
    event: &InputEvent<B>,
    non_shift_mod_held: bool,
) -> (InputWakeKind, Option<(u32, KeyState, bool)>) {
    match event {
        InputEvent::Keyboard { event } => {
            let raw_keycode = event.key_code().raw();
            let evdev = raw_keycode.saturating_sub(8);
            let key_state = event.state();
            let (evdev_kind, is_printable) = classify_evdev_key_wake(evdev, non_shift_mod_held);
            let wake_kind = match key_state {
                KeyState::Pressed => evdev_kind,
                KeyState::Released => InputWakeKind::Other,
            };
            (wake_kind, Some((raw_keycode, key_state, is_printable)))
        }
        InputEvent::PointerButton { event } => match event.state() {
            ButtonState::Pressed => (InputWakeKind::Pointer, None),
            ButtonState::Released => (InputWakeKind::Other, None),
        },
        InputEvent::PointerMotion { .. }
        | InputEvent::PointerMotionAbsolute { .. }
        | InputEvent::PointerAxis { .. }
        | InputEvent::GestureSwipeBegin { .. }
        | InputEvent::GestureSwipeUpdate { .. }
        | InputEvent::GestureSwipeEnd { .. }
        | InputEvent::GesturePinchBegin { .. }
        | InputEvent::GesturePinchUpdate { .. }
        | InputEvent::GesturePinchEnd { .. }
        | InputEvent::GestureHoldBegin { .. }
        | InputEvent::GestureHoldEnd { .. } => (InputWakeKind::Pointer, None),
        InputEvent::TouchDown { .. }
        | InputEvent::TouchMotion { .. }
        | InputEvent::TouchUp { .. }
        | InputEvent::TouchCancel { .. }
        | InputEvent::TouchFrame { .. } => (InputWakeKind::Touch, None),
        InputEvent::TabletToolAxis { .. }
        | InputEvent::TabletToolProximity { .. }
        | InputEvent::TabletToolTip { .. }
        | InputEvent::TabletToolButton { .. } => (InputWakeKind::Tablet, None),
        InputEvent::SwitchToggle { event } => match (event.switch(), event.state()) {
            (Some(Switch::Lid), SwitchState::On) => (InputWakeKind::LidClose, None),
            (Some(Switch::Lid), SwitchState::Off) => (InputWakeKind::LidOpen, None),
            _ => (InputWakeKind::Other, None),
        },
        InputEvent::DeviceAdded { .. }
        | InputEvent::DeviceRemoved { .. }
        | InputEvent::Special { .. } => (InputWakeKind::Other, None),
    }
}

/// Computes the earliest `calloop` wait timeout from `base` and any optional wakeup deadlines
/// (shell supervisor, XWayland, Night Light, `ext-idle-notify-v1`, `logind`, and locker backoff).
#[must_use]
fn compute_drm_wait_timeout(base: Duration, deadlines: &[Option<Duration>]) -> Duration {
    let mut timeout = base;
    for wait in deadlines.iter().flatten() {
        timeout = timeout.min(*wait);
    }
    timeout
}

/// Pure readiness gate deciding whether a locked DRM frame has been submitted across all active
/// outputs so `logind` may release its `"delay"` pre-suspend sleep inhibitor.
///
/// - When `!is_lock_secure`, always returns `false`.
/// - When `is_lock_secure` and at least one output is active, returns `true` iff every active
///   output has submitted a locked frame.
/// - When `is_lock_secure` and zero outputs are active (all outputs sleeping in DPMS off or
///   unplugged), returns `true` because no unlocked framebuffer can be scanned out.
#[must_use]
fn compute_locked_frame_submitted(
    is_lock_secure: bool,
    active_output_flags: impl IntoIterator<Item = bool>,
) -> bool {
    if !is_lock_secure {
        return false;
    }
    let mut any_active = false;
    let mut all_submitted = true;
    for submitted in active_output_flags {
        any_active = true;
        if !submitted {
            all_submitted = false;
        }
    }
    !any_active || all_submitted
}

/// Promotes a queued locked DRM framebuffer (`locked_frame_pending`) to physically presented
/// (`locked_frame_presented`) strictly on `DrmEvent::VBlank`, clearing the pending bit.
fn promote_locked_frame_on_vblank(pending: &mut bool, presented: &mut bool) {
    *presented = *pending;
    *pending = false;
}

/// Synchronizes `rt.locked_frame_submitted` against VBlank-presented per-slot flags and clears
/// stale pending/presented bits whenever the session is unlocked or not yet lock-secure.
fn sync_drm_locked_frame_submitted(rt: &mut DrmRuntime) {
    if !rt.state.core.is_locked() {
        for slot in rt.outputs.values_mut() {
            slot.session_lock_frame_pending = false;
        }
    }
    let is_lock_secure = rt.state.is_session_lock_secure();
    if !is_lock_secure {
        for slot in rt.outputs.values_mut() {
            slot.locked_frame_pending = false;
            slot.locked_frame_presented = false;
        }
        rt.locked_frame_submitted = false;
        return;
    }
    rt.locked_frame_submitted = compute_locked_frame_submitted(
        true,
        rt.outputs
            .values()
            .filter(|slot| slot.is_active())
            .map(|slot| slot.locked_frame_presented),
    );
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
struct PowerButtonConfigEnvelope {
    lock: PowerButtonLockSection,
}

#[derive(Debug, Default, serde::Deserialize)]
#[serde(default)]
struct PowerButtonLockSection {
    power_button_action: PowerButtonAction,
}

fn load_power_button_action_default() -> PowerButtonAction {
    let Some(path) = DrmLockPowerPolicy::default_config_path() else {
        return PowerButtonAction::default();
    };
    if !path.is_file() {
        return PowerButtonAction::default();
    }
    let Ok(raw) = std::fs::read_to_string(&path) else {
        return PowerButtonAction::default();
    };
    toml::from_str::<PowerButtonConfigEnvelope>(&raw)
        .map(|parsed| parsed.lock.power_button_action)
        .unwrap_or_default()
}

/// Action resolved for hardware power/sleep/suspend keys (`KEY_POWER`, `KEY_SLEEP`, `KEY_SUSPEND`)
/// on the DRM backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DrmPowerKeyAction {
    /// Key is not a hardware power/sleep key; process normally.
    None,
    /// Request system suspend via `logind.suspend()`.
    Suspend,
    /// Request system power-off via `logind.power_off()`.
    PowerOff,
    /// Lock the session immediately.
    Lock,
    /// Open or toggle the shell power menu (ignored while locked).
    ShowPowerMenu,
    /// Consume and ignore the hardware power key.
    Ignore,
}

/// Classifies an XKB keycode (evdev + 8) against the configured [`PowerButtonAction`].
///
/// `KEY_SLEEP` (evdev `142` -> XKB `150`) and `KEY_SUSPEND` (evdev `205` -> XKB `213`) always map
/// to [`DrmPowerKeyAction::Suspend`]; `KEY_POWER` (evdev `116` -> XKB `124`) follows
/// `power_button_action`.
#[must_use]
const fn classify_drm_power_key_action(
    raw_xkb_keycode: u32,
    power_button_action: PowerButtonAction,
) -> DrmPowerKeyAction {
    const XKB_KEY_POWER: u32 = 116 + 8;
    const XKB_KEY_SLEEP: u32 = 142 + 8;
    const XKB_KEY_SUSPEND: u32 = 205 + 8;

    match raw_xkb_keycode {
        XKB_KEY_SLEEP | XKB_KEY_SUSPEND => DrmPowerKeyAction::Suspend,
        XKB_KEY_POWER => match power_button_action {
            PowerButtonAction::ShowPowerMenu => DrmPowerKeyAction::ShowPowerMenu,
            PowerButtonAction::Suspend => DrmPowerKeyAction::Suspend,
            PowerButtonAction::Lock => DrmPowerKeyAction::Lock,
            PowerButtonAction::Shutdown => DrmPowerKeyAction::PowerOff,
            PowerButtonAction::Ignore => DrmPowerKeyAction::Ignore,
        },
        _ => DrmPowerKeyAction::None,
    }
}

/// Powers off matching enabled [`DrmOutputSlot`]s (`On -> Off`) by releasing hardware cursor
/// planes, flushing pending overlay/shell/rune `frame_done` acknowledgements, clearing
/// pending/current frames, calling `drm_surface.clear()` (CRTC `ACTIVE=0`) + best-effort
/// connector `"DPMS"` = `3`, and marking `slot.dpms_off = true`.
///
/// When `internal_only` is `true`, only internal panels (`eDP-*`/`LVDS-*`/`DSI-*`) are powered
/// off (clamshell mode) while external outputs remain active. When `target_output` is `Some(name)`,
/// only the connector matching `name` is affected.
fn power_off_drm_slots(
    rt: &mut DrmRuntime,
    internal_only: bool,
    target_output: Option<&str>,
    now: Instant,
) -> bool {
    let mut pending_overlay_dones = Vec::new();
    let mut powered_off_ids = Vec::new();
    let mut powered_off_any = false;

    for (&output_id, slot) in &mut rt.outputs {
        if !slot.enabled || slot.dpms_off {
            continue;
        }
        if internal_only && !is_internal_connector(&slot.name) {
            continue;
        }
        if let Some(target) = target_output
            && slot.name != target
        {
            continue;
        }

        slot.hw_cursor.release();
        pending_overlay_dones.append(&mut slot.pending_overlay_frame_dones);
        slot.current_frame = None;
        slot.pending_frame = None;
        slot.active_overlay_planes.clear();
        slot.last_frame_direct_scanout = false;
        if let Err(err) = slot.drm_surface.clear() {
            warn!(
                ?output_id,
                connector = %slot.name,
                error = %err,
                "failed to clear DRM surface while powering output off for DPMS"
            );
        }
        if let Err(err) = slot
            .dpms_prop
            .set_power(&rt.drm, slot.connector, OutputPowerState::Off)
        {
            debug!(
                ?output_id,
                connector = %slot.name,
                error = %err,
                "best-effort DRM connector DPMS=Off property update failed"
            );
        }
        slot.dpms_off = true;
        slot.vblank_pending = false;
        slot.scheduler.reset_vblank_phase();
        slot.vrr.reset_committed_state();
        slot.clear_async_flip_state();
        slot.last_direct_scanout_format = None;
        slot.primary_plane_has_damage_clips = false;
        slot.damage_tracker.invalidate_full();
        slot.busy_retry_at = None;
        slot.locked_frame_pending = false;
        slot.locked_frame_presented = false;
        slot.session_lock_frame_pending = false;
        slot.needs_redraw = false;
        rt.dpms
            .mark_output_state(&slot.name, OutputPowerState::Off, now);
        powered_off_ids.push(output_id);
        powered_off_any = true;
        info!(
            ?output_id,
            connector = %slot.name,
            internal_only,
            target_output = ?target_output,
            "powered off DRM output slot via DPMS"
        );
    }

    if powered_off_any {
        let mut confirmed_lock = false;
        for output_id in powered_off_ids {
            if let Some(capable) = rt.outputs.get(&output_id).map(|s| s.vrr.is_capable()) {
                let _ = rt.state.set_output_vrr_state(output_id, capable, false);
            }
            if rt.state.set_output_powered_for_lock(output_id, false) {
                confirmed_lock = true;
            }
        }
        if confirmed_lock {
            rt.mark_all_enabled_outputs_dirty();
        }
        flush_overlay_frame_dones(&rt.state, pending_overlay_dones);
        rt.overlay_fb_cache.clear();
        rt.state.shell.flush_frame_dones();
        rt.state.rune_surfaces.flush_frame_dones();
        if !rt.outputs.values().any(DrmOutputSlot::is_active) {
            signal_all_surface_explicit_sync_points(&rt.state);
            rt.state.ack_headless_shell_frames();
        }
        sync_all_hw_cursors(rt);
    }

    powered_off_any
}

/// Wakes sleeping enabled [`DrmOutputSlot`]s (`Off -> On`), setting connector `"DPMS"` = `0`
/// best-effort, resetting `drm_surface` state, reinitializing `hw_cursor`, restoring CTM/gamma
/// state, and scheduling an immediate first-frame commit (`first_frame = true`, `needs_redraw =
/// true`).
///
/// When `wake_kind` is `Some(kind)`, respects clamshell lid suppression via
/// [`DpmsController::connector_eligible_for_wake`] and arms first-wake keystroke swallowing if
/// locked. When `None` (explicit `Action::SetDpms(DpmsMode::On)`), wakes matching sleeping enabled
/// outputs (all non-clamshell outputs when `target_output` is `None`, or only `name` when
/// `Some(name)`).
fn wake_drm_slots(
    rt: &mut DrmRuntime,
    wake_kind: Option<InputWakeKind>,
    target_output: Option<&str>,
    now: Instant,
) -> bool {
    let has_external = has_external_connected_display(
        rt.outputs
            .values()
            .filter(|s| s.enabled)
            .map(|s| s.name.as_str()),
    );
    let keep_internal_clamshell_off = target_output.is_none()
        && should_keep_internal_clamshell_off(
            rt.dpms.is_lid_closed(),
            rt.lock_policy.lid_close_action,
            has_external,
        );
    let mut woken_ids = Vec::new();
    let mut woke_any = false;

    for (&output_id, slot) in &mut rt.outputs {
        if !slot.enabled || !slot.dpms_off {
            continue;
        }
        if let Some(target) = target_output
            && slot.name != target
        {
            continue;
        }
        if keep_internal_clamshell_off && is_internal_connector(&slot.name) {
            continue;
        }
        if let Some(kind) = wake_kind
            && !rt.dpms.connector_eligible_for_wake(&slot.name, kind)
        {
            continue;
        }

        if let Err(err) = slot
            .dpms_prop
            .set_power(&rt.drm, slot.connector, OutputPowerState::On)
        {
            debug!(
                ?output_id,
                connector = %slot.name,
                error = %err,
                "best-effort DRM connector DPMS=On property update failed"
            );
        }
        if let Err(err) = slot.drm_surface.reset_state() {
            warn!(
                ?output_id,
                connector = %slot.name,
                error = %err,
                "failed to reset DRM surface state during DPMS wake"
            );
        }
        slot.dpms_off = false;
        slot.vblank_pending = false;
        slot.scheduler.reset_vblank_phase();
        slot.vrr.reset_committed_state();
        slot.busy_retry_at = None;
        slot.locked_frame_pending = false;
        slot.locked_frame_presented = false;
        slot.session_lock_frame_pending = false;
        slot.current_frame = None;
        slot.pending_frame = None;
        slot.active_overlay_planes.clear();
        slot.last_frame_direct_scanout = false;
        slot.clear_async_flip_state();
        slot.last_direct_scanout_format = None;
        slot.rejected_async_flip_formats.clear();
        slot.primary_plane_has_damage_clips = false;
        slot.damage_tracker.invalidate_full();
        slot.hw_cursor.reinitialize();
        slot.ctm.reset(&rt.drm, slot.crtc);
        slot.content_type.reset(&rt.drm, slot.connector);
        let active_lut = rt.state.gamma_control.active_lut(output_id).cloned();
        slot.gamma
            .reapply_or_reset(&rt.drm, slot.crtc, active_lut.as_ref());
        slot.last_night_light_sync = None;
        slot.first_frame = true;
        slot.needs_redraw = true;
        rt.dpms
            .mark_output_state(&slot.name, OutputPowerState::On, now);
        woken_ids.push(output_id);
        woke_any = true;
        info!(
            ?output_id,
            connector = %slot.name,
            ?wake_kind,
            target_output = ?target_output,
            "woke DRM output slot from DPMS off"
        );
    }

    if woke_any {
        for output_id in woken_ids {
            let _ = rt.state.set_output_powered_for_lock(output_id, true);
        }
        if wake_kind.is_some() {
            rt.dpms.record_wake(now, rt.state.core.is_locked());
        } else {
            rt.dpms.clear_wake_key_swallow();
        }
        sync_all_hw_cursors(rt);
        sync_drm_gamma_and_night_light(rt);
    }

    woke_any
}

/// Synchronizes hardware DRM output DPMS state by flushing `state.take_pending_dpms_apply()`
/// (including optional per-output targeting from `kylver_shell_manager_v1::set_dpms` or
/// `ControlRequest::Dpms`) as well as any direct `core.is_dpms_on()` changes.
fn sync_drm_dpms_from_core(rt: &mut DrmRuntime) {
    let now = Instant::now();
    if let Some((powered, target_output)) = rt.state.take_pending_dpms_apply() {
        rt.last_core_dpms_on = rt.state.core.is_dpms_on();
        if powered {
            let _ = wake_drm_slots(rt, None, target_output.as_deref(), now);
        } else {
            let _ = power_off_drm_slots(rt, false, target_output.as_deref(), now);
        }
        return;
    }

    let core_dpms_on = rt.state.core.is_dpms_on();
    if core_dpms_on == rt.last_core_dpms_on {
        return;
    }
    rt.last_core_dpms_on = core_dpms_on;
    if core_dpms_on {
        let _ = wake_drm_slots(rt, None, None, now);
    } else {
        let _ = power_off_drm_slots(rt, false, None, now);
    }
}

/// Polls [`LogindBridge`] and immediately reconciles any authoritative `LidClosed` updates
/// delivered by `org.freedesktop.login1.Manager`.
fn poll_drm_logind(rt: &mut DrmRuntime, frame_submitted_while_locked: bool, now: Instant) -> bool {
    let outcome = rt
        .logind
        .poll(&mut rt.state, frame_submitted_while_locked, now);
    if let Some(lid_update) = outcome.lid_update {
        handle_logind_lid_update(rt, lid_update, now);
    }
    outcome.handled_any
}

/// Applies an authoritative `org.freedesktop.login1.Manager.LidClosed` update (or loss of
/// `logind` monitoring) to [`DpmsController`] and the active DRM outputs.
fn handle_logind_lid_update(rt: &mut DrmRuntime, update: LogindLidUpdate, now: Instant) {
    let transition = match update {
        LogindLidUpdate::Synced(closed) => {
            rt.dpms.apply_lid_state(LidStateSource::LogindSync, closed)
        }
        LogindLidUpdate::Changed(closed) => rt
            .dpms
            .apply_lid_state(LidStateSource::LogindSignal, closed),
        LogindLidUpdate::Unavailable => {
            rt.dpms.clear_logind_lid_authority();
            return;
        }
    };
    if !rt.session_active {
        debug!(
            ?update,
            ?transition,
            "recorded logind lid-state update while DRM session is inactive"
        );
        return;
    }
    apply_lid_state_transition(rt, transition, now);
}

/// Applies a fallback `libinput` `Switch::Lid` toggle (`On` = closed, `Off` = open).
///
/// Ignored when `systemd-logind` `LidClosed` monitoring is authoritative, or when the reported
/// state matches the currently recorded lid state.
fn handle_lid_switch_toggle(rt: &mut DrmRuntime, lid_closed: bool, now: Instant) {
    let transition = rt
        .dpms
        .apply_lid_state(LidStateSource::LibinputFallback, lid_closed);
    if transition == LidStateTransition::Unchanged {
        debug!(
            lid_closed,
            logind_authoritative = rt.dpms.is_logind_lid_authoritative(),
            "ignoring libinput Switch::Lid toggle (superseded by logind or unchanged)"
        );
        return;
    }
    apply_lid_state_transition(rt, transition, now);
}

/// Executes DRM output DPMS and power-policy side effects for a reconciled [`LidStateTransition`].
fn apply_lid_state_transition(rt: &mut DrmRuntime, transition: LidStateTransition, now: Instant) {
    match transition {
        LidStateTransition::Unchanged => {}
        LidStateTransition::Opened => {
            info!("laptop lid opened; waking sleeping DRM outputs");
            let _ = wake_drm_slots(rt, Some(InputWakeKind::LidOpen), None, now);
            if !rt.state.core.is_dpms_on() {
                rt.state.dispatch(Action::SetDpms(DpmsMode::On));
                let _ = rt.state.take_pending_dpms_apply();
                rt.last_core_dpms_on = rt.state.core.is_dpms_on();
            }
            rt.mark_all_enabled_outputs_dirty();
        }
        LidStateTransition::SyncedClosed => {
            let has_external = has_external_connected_display(
                rt.outputs
                    .values()
                    .filter(|s| s.enabled)
                    .map(|s| s.name.as_str()),
            );
            if should_keep_internal_clamshell_off(
                true,
                rt.lock_policy.lid_close_action,
                has_external,
            ) {
                info!(
                    configured = rt.lock_policy.lid_close_action.as_str(),
                    has_external,
                    "authoritative logind LidClosed=true synced; applying clamshell internal panel power-off"
                );
                if power_off_drm_slots(rt, true, None, now) {
                    rt.mark_all_enabled_outputs_dirty();
                }
            } else {
                debug!(
                    configured = rt.lock_policy.lid_close_action.as_str(),
                    has_external,
                    "authoritative logind LidClosed=true synced without external clamshell target; preserving current power state"
                );
            }
        }
        LidStateTransition::Closed => {
            let has_external = has_external_connected_display(
                rt.outputs
                    .values()
                    .filter(|s| s.enabled)
                    .map(|s| s.name.as_str()),
            );
            let outcome = evaluate_lid_close_policy(rt.lock_policy.lid_close_action, has_external);
            info!(
                configured = rt.lock_policy.lid_close_action.as_str(),
                has_external,
                ?outcome,
                "laptop lid closed; applying lid-close power policy"
            );

            match outcome {
                LidCloseOutcome::DisableInternalPanel => {
                    let _ = power_off_drm_slots(rt, true, None, now);
                }
                LidCloseOutcome::LockOnly => {
                    if !rt.state.core.is_locked() {
                        rt.state.dispatch(Action::LockSession);
                    }
                    let _ = power_off_drm_slots(rt, true, None, now);
                    if !rt.outputs.values().any(DrmOutputSlot::is_active)
                        && rt.state.core.is_dpms_on()
                    {
                        rt.state.dispatch(Action::SetDpms(DpmsMode::Off));
                        let _ = rt.state.take_pending_dpms_apply();
                        rt.last_core_dpms_on = rt.state.core.is_dpms_on();
                    }
                    rt.mark_all_enabled_outputs_dirty();
                }
                LidCloseOutcome::LockAndSuspend => {
                    if !rt.state.core.is_locked() {
                        rt.state.dispatch(Action::LockSession);
                    }
                    let _ = power_off_drm_slots(rt, false, None, now);
                    if rt.state.core.is_dpms_on() {
                        rt.state.dispatch(Action::SetDpms(DpmsMode::Off));
                        let _ = rt.state.take_pending_dpms_apply();
                        rt.last_core_dpms_on = rt.state.core.is_dpms_on();
                    }
                    if !rt.logind.suspend() {
                        debug!("lid-close LockAndSuspend requested while LogindBridge is offline");
                    }
                }
                LidCloseOutcome::Ignore => {}
            }
        }
    }
}

/// Returns the enabled, powered-on independent [`OutputId`] currently containing
/// `rt.state.pointer_location`, without allocating.
fn current_cursor_owner_output(rt: &DrmRuntime) -> Option<OutputId> {
    select_cursor_owner_output_iter(
        rt.outputs.values().map(|slot| {
            (
                slot.output_id,
                slot.logical_rect(&rt.state),
                slot.is_active(),
                slot.mirror_of.is_some(),
            )
        }),
        rt.state.pointer_location,
    )
}

/// Synchronizes hardware cursor planes across all DRM output slots so ONLY the single enabled,
/// powered-on independent output containing `rt.state.pointer_location` activates its hardware
/// cursor plane while every other output cleanly hides its cursor plane.
///
/// Returns the resolved cursor owner [`OutputId`] (if any).
fn sync_all_hw_cursors(rt: &mut DrmRuntime) -> Option<OutputId> {
    let ssd_icon = rt.scene.ssd_hover.cursor_icon();
    let owner_id = current_cursor_owner_output(rt);

    for slot in rt.outputs.values_mut() {
        if !slot.is_active() {
            slot.hw_cursor.hide();
            continue;
        }
        let pointer_on_this_output = owner_id == Some(slot.output_id);
        let logical_rect = slot.logical_rect(&rt.state);
        let phys_size = slot.physical_size_u32();
        let scale_120 = slot.scale_120;
        let output_transform = slot.output_transform();
        slot.hw_cursor.sync_for_output(
            &rt.state,
            ssd_icon,
            pointer_on_this_output,
            logical_rect,
            phys_size,
            scale_120,
            output_transform,
        );
    }
    owner_id
}

/// Applies cursor-plane-only DRM updates across output slots for a pure pointer motion event,
/// falling back to `slot.needs_redraw = true` on any slot whose cursor plane cannot be updated
/// independently (sprite `FB_ID` swap, rotation change, software cursor, mirrored output, active
/// `vblank_pending`, or atomic commit `EBUSY`/error).
fn apply_cursor_plane_only_pointer_motion(
    rt: &mut DrmRuntime,
    owner_output: Option<OutputId>,
    prev_owner_output: Option<OutputId>,
    prev_owner_was_hw_active: bool,
    prev_other_hw_cursor_active: bool,
) {
    if prev_other_hw_cursor_active {
        rt.mark_all_enabled_outputs_dirty();
        return;
    }

    for (&output_id, slot) in &mut rt.outputs {
        let is_mirror = slot.mirror_of.is_some();
        let pointer_on_this_output = if is_mirror {
            owner_output.is_some() && slot.mirror_of == owner_output
        } else {
            owner_output == Some(output_id)
        };
        let was_hw_cursor_active =
            !is_mirror && prev_owner_output == Some(output_id) && prev_owner_was_hw_active;
        let snap = OutputCursorMotionSnapshot {
            is_active_output: slot.is_active(),
            is_mirror,
            is_legacy: slot.drm_surface.is_legacy(),
            pointer_on_this_output,
            was_hw_cursor_active,
            is_hw_cursor_active: slot.hw_cursor.is_active(),
            needs_modeset_or_first_frame: slot.first_frame || slot.drm_surface.commit_pending(),
            vblank_pending: slot.vblank_pending,
            already_needs_redraw: slot.needs_redraw,
            atomic_cursor_move_supported: slot.hw_cursor.cursor_plane().is_some()
                && slot.hw_cursor.atomic_move_props().is_supported(),
            tracker: slot.hw_cursor.tracker,
            current_atomic: slot.hw_cursor.current_atomic_state(),
            last_applied_atomic: slot.hw_cursor.last_applied_atomic,
        };
        match plan_output_cursor_motion_commit(snap) {
            PointerMotionCommitPlan::NoOp => {}
            PointerMotionCommitPlan::AtomicCursorPlaneMove { origin } => {
                if let Err(err) = slot
                    .hw_cursor
                    .apply_atomic_cursor_plane_move(&rt.drm, origin)
                {
                    debug!(
                        ?output_id,
                        connector = %slot.name,
                        ?origin,
                        ebusy = is_io_error_busy(&err),
                        error = %err,
                        "cursor-plane-only DRM atomic commit failed; falling back to output redraw"
                    );
                    slot.needs_redraw = true;
                }
            }
            PointerMotionCommitPlan::FallbackNeedsRedraw => {
                slot.needs_redraw = true;
            }
        }
    }
}

/// Synchronizes tracked `libinput` device summaries, per-device scroll multipliers, and output
/// mappings from [`DrmRuntime::devices`] into [`KylverState`].
fn sync_drm_device_registry(rt: &mut DrmRuntime) {
    let summaries = rt.devices.summaries();
    let mut scroll_factors = HashMap::with_capacity(summaries.len());
    let mut mapped_outputs = HashMap::new();
    for summary in &summaries {
        scroll_factors.insert(
            summary.sysname.clone(),
            rt.devices.scroll_factor_for_sysname(&summary.sysname),
        );
        if let Some(output) = rt.devices.mapped_output_for_sysname(&summary.sysname) {
            mapped_outputs.insert(summary.sysname.clone(), output.to_owned());
        }
    }
    rt.state
        .sync_device_registry_state(summaries, scroll_factors, mapped_outputs);
}

/// Extracts [`InputDeviceContext`] (`sysname`, `scroll_factor`, `mapped_output`) for a
/// `libinput`-originated [`InputEvent`] from [`DeviceRegistry`].
fn extract_drm_device_context(
    devices: &DeviceRegistry,
    event: &InputEvent<LibinputInputBackend>,
) -> Option<InputDeviceContext> {
    let device = match event {
        InputEvent::Keyboard { event } => InputEventTrait::device(event),
        InputEvent::PointerMotion { event } => InputEventTrait::device(event),
        InputEvent::PointerMotionAbsolute { event } => InputEventTrait::device(event),
        InputEvent::PointerButton { event } => InputEventTrait::device(event),
        InputEvent::PointerAxis { event } => InputEventTrait::device(event),
        InputEvent::GestureSwipeBegin { event } => InputEventTrait::device(event),
        InputEvent::GestureSwipeUpdate { event } => InputEventTrait::device(event),
        InputEvent::GestureSwipeEnd { event } => InputEventTrait::device(event),
        InputEvent::GesturePinchBegin { event } => InputEventTrait::device(event),
        InputEvent::GesturePinchUpdate { event } => InputEventTrait::device(event),
        InputEvent::GesturePinchEnd { event } => InputEventTrait::device(event),
        InputEvent::GestureHoldBegin { event } => InputEventTrait::device(event),
        InputEvent::GestureHoldEnd { event } => InputEventTrait::device(event),
        InputEvent::TouchDown { event } => InputEventTrait::device(event),
        InputEvent::TouchMotion { event } => InputEventTrait::device(event),
        InputEvent::TouchUp { event } => InputEventTrait::device(event),
        InputEvent::TouchCancel { event } => InputEventTrait::device(event),
        InputEvent::TouchFrame { event } => InputEventTrait::device(event),
        InputEvent::TabletToolAxis { event } => InputEventTrait::device(event),
        InputEvent::TabletToolProximity { event } => InputEventTrait::device(event),
        InputEvent::TabletToolTip { event } => InputEventTrait::device(event),
        InputEvent::TabletToolButton { event } => InputEventTrait::device(event),
        InputEvent::SwitchToggle { event } => InputEventTrait::device(event),
        InputEvent::DeviceAdded { .. }
        | InputEvent::DeviceRemoved { .. }
        | InputEvent::Special { .. } => return None,
    };
    let sysname = device.sysname();
    Some(InputDeviceContext {
        sysname: Some(sysname.to_owned()),
        scroll_factor: devices.scroll_factor_for_sysname(sysname),
        mapped_output: devices
            .mapped_output_for_sysname(sysname)
            .map(str::to_owned),
    })
}

/// Dispatches and drains queued `libinput` device and switch events placed in `libinput`'s
/// userspace ring buffer by `udev_assign_seat` or `Libinput::resume()` without making the epoll
/// fd readable.
fn drain_pending_libinput_events(rt: &mut DrmRuntime) {
    if let Err(err) = rt.libinput_context.dispatch() {
        warn!(error = %err, "failed to dispatch pending libinput events");
        return;
    }
    let pending: Vec<LibinputEvent> = (&mut rt.libinput_context).collect();
    for event in pending {
        match event {
            LibinputEvent::Device(LibinputDeviceEvent::Added(ev)) => {
                handle_drm_input(
                    rt,
                    InputEvent::DeviceAdded {
                        device: LibinputEventTrait::device(&ev),
                    },
                );
            }
            LibinputEvent::Device(LibinputDeviceEvent::Removed(ev)) => {
                handle_drm_input(
                    rt,
                    InputEvent::DeviceRemoved {
                        device: LibinputEventTrait::device(&ev),
                    },
                );
            }
            LibinputEvent::Switch(LibinputSwitchEvent::Toggle(ev)) => {
                handle_drm_input(rt, InputEvent::SwitchToggle { event: ev });
            }
            _ => {}
        }
    }
}

fn flush_pending_drm_keyboard_leds(rt: &mut DrmRuntime) {
    let pending = rt.state.take_pending_led_state();
    if let Some(updated) = rt.keyboard_leds.flush_pending(pending) {
        debug!(
            led_state = ?pending,
            updated,
            "applied pending XKB LED state to libinput keyboard devices"
        );
    }
}

fn reapply_drm_keyboard_leds_on_resume(rt: &mut DrmRuntime) {
    let _ = rt.state.take_pending_led_state();
    let led_state = rt.state.current_led_state();
    let updated = rt.keyboard_leds.reapply_on_resume(led_state);
    debug!(
        ?led_state,
        updated, "reapplied XKB LED state across libinput keyboard devices after VT resume"
    );
}

fn handle_drm_input(rt: &mut DrmRuntime, event: InputEvent<LibinputInputBackend>) {
    const BTN_LEFT: u32 = 0x110;

    let event = match event {
        InputEvent::DeviceAdded { device } => {
            let input_cfg = rt.state.input_config();
            let led_state = rt.state.current_led_state();
            let summary = rt.devices.on_device_added(device.clone(), &input_cfg);
            let led_synced = rt.keyboard_leds.on_device_added(device, led_state);
            debug!(
                sysname = %summary.sysname,
                name = %summary.name,
                kind = %summary.kind,
                led_synced,
                "registered hotplugged libinput device"
            );
            sync_drm_device_registry(rt);
            return;
        }
        InputEvent::DeviceRemoved { device } => {
            let sysname = device.sysname().to_owned();
            let removed = rt.devices.on_device_removed(&device);
            let led_removed = rt.keyboard_leds.on_device_removed(&device);
            debug!(
                sysname = %sysname,
                removed,
                led_removed,
                "removed disconnected libinput device"
            );
            sync_drm_device_registry(rt);
            return;
        }
        other => other,
    };

    let now = Instant::now();
    if let InputEvent::SwitchToggle { ref event } = event
        && SwitchToggleEvent::switch(event) == Some(Switch::Lid)
    {
        handle_lid_switch_toggle(rt, SwitchToggleEvent::state(event) == SwitchState::On, now);
        return;
    }

    let non_shift_mod_held =
        rt.state.modifiers.ctrl || rt.state.modifiers.alt || rt.state.modifiers.logo;
    let (wake_kind, key_info) = classify_drm_input_wake(&event, non_shift_mod_held);

    // Handle hardware sleep/suspend/power keys (`XF86Sleep`, `XF86Suspend`, `XF86PowerOff`)
    // directly before DPMS wake or client forwarding, also suppressing their matching releases.
    if let Some((raw_keycode, key_state, _)) = key_info {
        let power_action = classify_drm_power_key_action(raw_keycode, rt.power_button_action);
        if power_action != DrmPowerKeyAction::None {
            if key_state == KeyState::Released {
                return;
            }
            match power_action {
                DrmPowerKeyAction::None => {}
                DrmPowerKeyAction::Suspend => {
                    info!(
                        raw_keycode,
                        "hardware sleep/suspend key pressed; requesting logind Suspend"
                    );
                    let _ = rt.logind.suspend();
                    return;
                }
                DrmPowerKeyAction::PowerOff => {
                    info!(
                        raw_keycode,
                        "hardware power button pressed; requesting logind PowerOff"
                    );
                    let _ = rt.logind.power_off();
                    return;
                }
                DrmPowerKeyAction::Lock => {
                    info!(
                        raw_keycode,
                        "hardware power button pressed; locking session"
                    );
                    if !rt.state.core.is_locked() {
                        rt.state.dispatch(Action::LockSession);
                    }
                    rt.mark_all_enabled_outputs_dirty();
                    return;
                }
                DrmPowerKeyAction::ShowPowerMenu => {
                    if rt.state.core.is_locked() {
                        return;
                    }
                    if rt.state.shell.is_connected() {
                        let seq = rt.state.shell.next_command_seq();
                        rt.state
                            .shell
                            .send_shell_command(seq, "kylver.power", "toggle", "[]");
                        rt.mark_all_enabled_outputs_dirty();
                    }
                    return;
                }
                DrmPowerKeyAction::Ignore => {
                    return;
                }
            }
        }
    }

    // Swallow the matching release of a previously swallowed locked wake keystroke.
    if let Some((raw_keycode, KeyState::Released, _)) = key_info
        && rt.dpms.take_swallowed_wake_keycode(raw_keycode)
    {
        return;
    }

    // Wake sleeping wake-eligible outputs on qualifying user input.
    let mut woke_dpms = false;
    if rt.dpms.should_wake_on_input(wake_kind) {
        let woke = wake_drm_slots(rt, Some(wake_kind), None, now);
        woke_dpms = woke;
        if woke && !rt.state.core.is_dpms_on() {
            rt.state.dispatch(Action::SetDpms(DpmsMode::On));
            let _ = rt.state.take_pending_dpms_apply();
            rt.last_core_dpms_on = rt.state.core.is_dpms_on();
        }
    }

    // When waking while locked, consume the very first wake keystroke (unless an explicit
    // printable character arrived at or after `dpms_wake_grace`).
    if let Some((raw_keycode, KeyState::Pressed, is_printable)) = key_info
        && rt.dpms.has_pending_wake_key_swallow()
        && rt.dpms.evaluate_wake_key_press(
            rt.state.core.is_locked(),
            is_printable,
            now,
            raw_keycode,
        )
    {
        debug!(
            raw_keycode,
            is_printable, "swallowed first DPMS wake keystroke while session locked"
        );
        return;
    }

    if let InputEvent::PointerButton { ref event } = event {
        let button = event.button_code();
        let btn_state = event.state();

        if btn_state == ButtonState::Released && rt.consumed_ssd_buttons.remove(&button) {
            if rt.state.core.active_grab().is_some() {
                rt.state.dispatch(Action::EndGrab);
            }
            let _ = rt.scene.ssd_hover.update_from_pointer_with_policy(
                &rt.state,
                rt.state.pointer_location.x as f32,
                rt.state.pointer_location.y as f32,
                rt.scene.ssd_negotiation(),
            );
            rt.mark_all_enabled_outputs_dirty();
            return;
        }

        let mod_held = rt.state.modifiers.alt || rt.state.modifiers.logo;
        if btn_state == ButtonState::Pressed
            && !mod_held
            && rt.state.core.active_grab().is_none()
            && !rt.state.pointer.is_grabbed()
            && !pointer_obstructed_above_windows(&rt.state)
        {
            let px = rt.state.pointer_location.x as f32;
            let py = rt.state.pointer_location.y as f32;
            let is_left = button == BTN_LEFT;
            if let SsdPointerOutcome::HandledAction {
                window_id,
                action,
                close_window,
                ..
            } = route_ssd_button_press_with_policy(
                &rt.state,
                px,
                py,
                is_left,
                rt.scene.ssd_negotiation(),
            ) {
                rt.consumed_ssd_buttons.insert(button);
                if close_window {
                    let _ = rt.state.close_window(window_id);
                } else if let Some(act) = action {
                    rt.state.dispatch(act);
                }
                let _ = rt.scene.ssd_hover.update_from_pointer_with_policy(
                    &rt.state,
                    px,
                    py,
                    rt.scene.ssd_negotiation(),
                );
                rt.mark_all_enabled_outputs_dirty();
                return;
            }
        }
    }

    let is_pointer_motion = matches!(
        event,
        InputEvent::PointerMotion { .. } | InputEvent::PointerMotionAbsolute { .. }
    );
    let prev_focused_window = rt.state.core.focused_window();
    let prev_focused_output = rt.state.core.focused_output();
    let (prev_cursor_owner, prev_owner_was_hw_active, prev_other_hw_cursor_active) =
        if is_pointer_motion {
            let owner = current_cursor_owner_output(rt);
            let owner_active = owner
                .and_then(|id| rt.outputs.get(&id))
                .is_some_and(|slot| slot.hw_cursor.is_active());
            let other_active = rt
                .outputs
                .iter()
                .any(|(&id, slot)| Some(id) != owner && slot.hw_cursor.is_active());
            (owner, owner_active, other_active)
        } else {
            (None, false, false)
        };

    let device_ctx = extract_drm_device_context(&rt.devices, &event);
    rt.state
        .handle_input_event_with_device_context::<LibinputInputBackend>(event, device_ctx.as_ref());
    flush_pending_drm_keyboard_leds(rt);
    let ssd_hover_changed = if rt.state.core.is_locked()
        || rt.state.core.active_grab().is_some()
        || rt.state.has_popup_grab()
        || rt.state.dnd_active
        || pointer_obstructed_above_windows(&rt.state)
    {
        rt.scene.ssd_hover.clear()
    } else {
        rt.scene.ssd_hover.update_from_pointer_with_policy(
            &rt.state,
            rt.state.pointer_location.x as f32,
            rt.state.pointer_location.y as f32,
            rt.scene.ssd_negotiation(),
        )
    };
    let next_cursor_owner = sync_all_hw_cursors(rt);
    let pending_vt = rt.state.take_pending_vt_switch();
    if let Some(vt) = pending_vt {
        info!(vt, "switching virtual terminal via libseat");
        if let Err(err) = rt.session.change_vt(vt) {
            warn!(vt, error = %err, "failed to switch virtual terminal");
        }
    }

    let commit_ctx = PointerMotionCommitContext {
        is_pointer_motion,
        woke_dpms,
        ssd_hover_changed,
        active_grab: rt.state.core.active_grab().is_some(),
        overview_active: rt.state.core.is_overview_active(),
        dnd_active: rt.state.dnd_active || rt.state.dnd_icon.is_some(),
        pointer_constraint_active: rt.state.has_active_pointer_constraint(),
        state_needs_redraw: rt.state.needs_redraw,
        focused_window_changed: rt.state.core.focused_window() != prev_focused_window,
        focused_output_changed: rt.state.core.focused_output() != prev_focused_output,
        cursor_owner_output_changed: prev_cursor_owner != next_cursor_owner,
        vt_switch_pending: pending_vt.is_some(),
    };

    if should_use_cursor_plane_only_commit(commit_ctx) {
        apply_cursor_plane_only_pointer_motion(
            rt,
            next_cursor_owner,
            prev_cursor_owner,
            prev_owner_was_hw_active,
            prev_other_hw_cursor_active,
        );
    } else {
        rt.mark_all_enabled_outputs_dirty();
    }
}

fn drm_frame_interval(refresh_mhz: u32) -> Duration {
    let hz_milli = u64::from(refresh_mhz.max(1_000));
    Duration::from_micros((1_000_000_000 / hz_milli).max(1_000))
}

/// Combines VRR and Direct Scanout asynchronous tearing state into `(unpaced_present_active,
/// post_flip_immediate_available)` for idle `wl_surface.frame` callback pacing.
#[must_use]
const fn combine_idle_client_frame_cb_pacing(
    vrr_active: bool,
    vrr_post_flip_ready: bool,
    direct_scanout_tearing_active: bool,
    async_flip_post_flip_ready: bool,
) -> (bool, bool) {
    let unpaced_present_active = vrr_active || direct_scanout_tearing_active;
    let post_flip_immediate_available = (vrr_active && vrr_post_flip_ready)
        || (direct_scanout_tearing_active && async_flip_post_flip_ready);
    (unpaced_present_active, post_flip_immediate_available)
}

/// Returns the minimum wait interval before delivering idle/empty-damage `wl_surface.frame`
/// callbacks on an output with no in-flight page flip (`!vblank_pending`).
///
/// Damaged frames always deliver `wl_surface.frame` callbacks immediately upon flip completion in
/// `DrmEvent::VBlank`. When VRR or Direct Scanout asynchronous tearing is active, the first
/// post-flip idle callback is also permitted immediately (`post_flip_immediate_available == true`),
/// while repeated empty-damage-only loops without an intervening flip are rate-limited to
/// `drm_frame_interval(refresh_mhz)` so idle `requestAnimationFrame` loops (GTK/Qt/Chromium/
/// Electron) never busy-spin at 100% CPU.
#[must_use]
fn drm_client_frame_callback_interval(
    refresh_mhz: u32,
    unpaced_present_active: bool,
    post_flip_immediate_available: bool,
) -> Duration {
    if unpaced_present_active && post_flip_immediate_available {
        Duration::ZERO
    } else {
        drm_frame_interval(refresh_mhz)
    }
}

/// Computes the remaining sleep duration before idle `wl_surface.frame` callbacks are due on an
/// output with no in-flight page flip (`!vblank_pending`).
#[must_use]
fn drm_client_frame_callback_wait(
    refresh_mhz: u32,
    unpaced_present_active: bool,
    post_flip_immediate_available: bool,
    elapsed_since_last_cb: Duration,
) -> Duration {
    drm_client_frame_callback_interval(
        refresh_mhz,
        unpaced_present_active,
        post_flip_immediate_available,
    )
    .saturating_sub(elapsed_since_last_cb)
}

/// Returns `true` when idle `wl_surface.frame` callbacks should be delivered on an output with
/// no in-flight page flip (`!vblank_pending`).
#[must_use]
fn should_send_idle_client_frame_callbacks(
    refresh_mhz: u32,
    unpaced_present_active: bool,
    post_flip_immediate_available: bool,
    elapsed_since_last_cb: Duration,
) -> bool {
    (unpaced_present_active && post_flip_immediate_available)
        || elapsed_since_last_cb >= drm_frame_interval(refresh_mhz)
}

fn register_pending_syncobj_sources(rt: &mut DrmRuntime) {
    let sources = rt.state.take_pending_syncobj_sources();
    for (client, source) in sources {
        let handle = rt.loop_handle.clone();
        if let Err(err) = handle.insert_source(source, move |(), &mut (), rt| {
            let dh = rt.display_handle.clone();
            if let Some(client_state) = client.get_data::<ClientState>() {
                client_state
                    .compositor_state
                    .blocker_cleared(&mut rt.state, &dh);
            } else if let Some(xw_state) = client.get_data::<XWaylandClientData>() {
                xw_state
                    .compositor_state
                    .blocker_cleared(&mut rt.state, &dh);
            }
            register_pending_syncobj_sources(rt);
            Ok(())
        }) {
            warn!(error = %err, "failed to insert DRM syncobj blocker source into calloop");
        }
    }
}

fn register_pending_security_contexts(rt: &mut DrmRuntime) {
    let pending = rt.state.take_pending_security_contexts();
    for source in pending {
        let handle = rt.loop_handle.clone();
        let context = source.context().clone();
        let cb_context = context.clone();
        if let Err(err) = handle.insert_source(source, move |stream, &mut (), rt| {
            if accept_sandboxed_client(&rt.display_handle, stream, &cb_context).is_some() {
                rt.loop_readiness.mark_wayland_ready();
            }
        }) {
            warn!(
                sandbox_engine = ?context.sandbox_engine,
                app_id = ?context.app_id,
                instance_id = ?context.instance_id,
                error = %err,
                "failed to insert wp_security_context_v1 listener source into DRM calloop"
            );
        }
    }
}

/// Applies queued `zwlr_gamma_control_v1` updates via each slot's [`DrmGammaController`] and
/// arbitrates per-output Night Light hardware CTM vs GPU shader fallback across all enabled slots.
fn sync_drm_gamma_and_night_light(rt: &mut DrmRuntime) {
    let resumed_outputs: HashSet<OutputId> = rt
        .state
        .gamma_control
        .take_night_light_resume_needed()
        .into_iter()
        .collect();
    let kelvin = rt.state.night_light.effective_kelvin();
    let mut any_hw_ctm_active = false;

    let slot_ids: Vec<OutputId> = rt.outputs.keys().copied().collect();
    for output_id in slot_ids {
        let pending_gamma = rt.state.take_pending_gamma_update_for(output_id);
        let gamma_owner_active = rt.state.gamma_control.has_active_lut(output_id);
        let Some(slot) = rt.outputs.get_mut(&output_id) else {
            continue;
        };
        if !slot.is_active() {
            continue;
        }

        let mut force_resync = resumed_outputs.contains(&output_id);
        if let Some(update) = pending_gamma {
            if let Err(err) = slot.gamma.apply_pending_update(&rt.drm, slot.crtc, update) {
                warn!(
                    ?output_id,
                    connector = %slot.name,
                    crtc = ?slot.crtc,
                    error = %err,
                    "failed to apply zwlr_gamma_control_v1 LUT update to DRM CRTC"
                );
            }
            force_resync = true;
            slot.needs_redraw = true;
        }

        let sync_key = (gamma_owner_active, kelvin);
        if force_resync || slot.last_night_light_sync != Some(sync_key) {
            slot.last_night_light_sync = Some(sync_key);
            let applied = apply_output_color_plan(
                &rt.drm,
                slot.crtc,
                &mut slot.ctm,
                output_id,
                gamma_owner_active,
                kelvin,
                &mut slot.hw_ctm_failure_logged,
            );
            let prev_shader = slot.shader_ctm;
            let prev_override = slot.has_ctm_color_override;
            slot.shader_ctm = applied.plan.shader_ctm;
            slot.has_ctm_color_override = applied.plan.has_ctm_color_override;
            if force_resync
                || slot.shader_ctm != prev_shader
                || slot.has_ctm_color_override != prev_override
            {
                slot.needs_redraw = true;
            }
            any_hw_ctm_active |= applied.hardware_ctm_active;
        } else {
            any_hw_ctm_active |= slot.ctm.is_active();
        }
    }

    if rt
        .state
        .night_light
        .set_hardware_ctm_active(any_hw_ctm_active)
    {
        rt.state.push_shell_state_snapshot();
    }
}

fn surface_tree_has_frame_callbacks(surface: &WlSurface) -> bool {
    let found = Cell::new(false);
    with_surface_tree_downward(
        surface,
        (),
        |_, _, &()| TraversalAction::DoChildren(()),
        |_surf, states, &()| {
            if !states
                .cached_state
                .get::<SurfaceAttributes>()
                .current()
                .frame_callbacks
                .is_empty()
            {
                found.set(true);
            }
        },
        |_, _, &()| !found.get(),
    );
    found.get()
}

fn send_frames_surface_tree(surface: &WlSurface, time: u32) {
    with_surface_tree_downward(
        surface,
        (),
        |_, _, &()| TraversalAction::DoChildren(()),
        |_surf, states, &()| {
            for callback in states
                .cached_state
                .get::<SurfaceAttributes>()
                .current()
                .frame_callbacks
                .drain(..)
            {
                callback.done(time);
            }
        },
        |_, _, &()| true,
    );
}

fn override_redirect_belongs_to_output(
    state: &KylverState,
    or_win: &smithay::xwayland::X11Surface,
    output_id: OutputId,
) -> bool {
    if state.core.outputs().len() <= 1 {
        return true;
    }
    let geo = state.x11_surface_logical_rect(or_win);
    let cx = f64::from(geo.x) + f64::from(geo.width.max(1.0)) * 0.5;
    let cy = f64::from(geo.y) + f64::from(geo.height.max(1.0)) * 0.5;
    match state.output_at_point((cx, cy).into()) {
        Some(out) => out.id == output_id,
        None => state.primary_output().is_some_and(|p| p.id == output_id),
    }
}

fn pointer_belongs_to_output(state: &KylverState, output_id: OutputId) -> bool {
    match state.output_at_point(state.pointer_location) {
        Some(out) => out.id == output_id,
        None => state.primary_output().is_some_and(|p| p.id == output_id),
    }
}

/// Returns `true` if `win_id` is currently targeted by an active toplevel capture session, is NOT
/// already on `output_id`'s active workspace, and belongs to `output_id` (falling back to the
/// primary output when its owning output is disabled or mirrored).
fn captured_off_workspace_window_belongs_to_output(
    state: &KylverState,
    win_id: WindowId,
    output_id: OutputId,
) -> bool {
    if !state.is_window_actively_captured(win_id) {
        return false;
    }
    if let Some(win) = state.core.window(win_id)
        && state
            .core
            .output(output_id)
            .is_some_and(|out| out.is_independent() && out.active_workspace == win.workspace)
    {
        return false;
    }
    let target_output = state
        .core
        .output_for_window(win_id)
        .filter(|&oid| {
            state
                .outputs
                .get(oid)
                .is_some_and(ManagedOutput::is_independent)
        })
        .or_else(|| state.primary_output().map(|out| out.id));
    target_output == Some(output_id)
}

/// Returns `true` if any visible or actively captured Wayland surface associated with `output_id`
/// currently has pending `wl_surface.frame` callbacks waiting to be signaled.
fn has_visible_pending_frame_callbacks_for_output(
    state: &KylverState,
    output_id: OutputId,
) -> bool {
    for win in state.core.windows_back_to_front_on_output(output_id) {
        if let Some(window) = state.windows.get(&win.id)
            && let Some(wl) = window.wl_surface()
        {
            if surface_tree_has_frame_callbacks(&wl) {
                return true;
            }
            if window.as_wayland().is_some() {
                for (popup, _loc) in PopupManager::popups_for_surface(&wl) {
                    if surface_tree_has_frame_callbacks(popup.wl_surface()) {
                        return true;
                    }
                }
            }
        }
    }
    if state.has_active_toplevel_captures() {
        for (&win_id, window) in &state.windows {
            if !captured_off_workspace_window_belongs_to_output(state, win_id, output_id) {
                continue;
            }
            if let Some(wl) = window.wl_surface() {
                if surface_tree_has_frame_callbacks(&wl) {
                    return true;
                }
                if window.as_wayland().is_some() {
                    for (popup, _loc) in PopupManager::popups_for_surface(&wl) {
                        if surface_tree_has_frame_callbacks(popup.wl_surface()) {
                            return true;
                        }
                    }
                }
            }
        }
    }
    for or_win in &state.override_redirect_windows {
        if override_redirect_belongs_to_output(state, or_win, output_id)
            && let Some(wl) = or_win.wl_surface()
            && surface_tree_has_frame_callbacks(&wl)
        {
            return true;
        }
    }
    if pointer_belongs_to_output(state, output_id) {
        if let CursorImageStatus::Surface(ref cursor_surface) = state.cursor_status
            && surface_tree_has_frame_callbacks(cursor_surface)
        {
            return true;
        }
        if let Some(ref dnd_icon) = state.dnd_icon
            && surface_tree_has_frame_callbacks(&dnd_icon.surface)
        {
            return true;
        }
    }
    if !state.core.is_locked() {
        let ime_popups = if state.core.outputs().len() > 1 {
            state.ime.visible_popups_for_output(output_id)
        } else {
            state.ime.visible_popups()
        };
        for popup in ime_popups {
            if surface_tree_has_frame_callbacks(popup.surface.wl_surface()) {
                return true;
            }
        }
    }
    false
}

/// Sends `wl_surface.frame` callbacks strictly for surfaces visible on `output_id` (plus any
/// off-workspace toplevels assigned to `output_id` that are actively being captured), allowing
/// mixed-refresh outputs (e.g. `144 Hz` + `60 Hz`) to pace clients independently on each CRTC's
/// own VBlank without throttling active toplevel screencasts.
fn send_visible_frame_callbacks_for_output(
    state: &KylverState,
    output_id: OutputId,
    mirror_source: Option<OutputId>,
) {
    // Mirrored outputs let their independent source output pace client frame callbacks unless
    // the source is no longer registered.
    if let Some(src_id) = mirror_source
        && state.outputs.get(src_id).is_some_and(|o| o.enabled)
    {
        return;
    }

    let time_ms = u32::try_from(state.start_time.elapsed().as_millis()).unwrap_or(u32::MAX);
    for win in state.core.windows_back_to_front_on_output(output_id) {
        if let Some(window) = state.windows.get(&win.id)
            && let Some(wl) = window.wl_surface()
        {
            send_frames_surface_tree(&wl, time_ms);
            if window.as_wayland().is_some() {
                for (popup, _loc) in PopupManager::popups_for_surface(&wl) {
                    send_frames_surface_tree(popup.wl_surface(), time_ms);
                }
            }
        }
    }
    if state.has_active_toplevel_captures() {
        for (&win_id, window) in &state.windows {
            if !captured_off_workspace_window_belongs_to_output(state, win_id, output_id) {
                continue;
            }
            if let Some(wl) = window.wl_surface() {
                send_frames_surface_tree(&wl, time_ms);
                if window.as_wayland().is_some() {
                    for (popup, _loc) in PopupManager::popups_for_surface(&wl) {
                        send_frames_surface_tree(popup.wl_surface(), time_ms);
                    }
                }
            }
        }
    }
    for or_win in &state.override_redirect_windows {
        if override_redirect_belongs_to_output(state, or_win, output_id)
            && let Some(wl) = or_win.wl_surface()
        {
            send_frames_surface_tree(&wl, time_ms);
        }
    }
    if pointer_belongs_to_output(state, output_id) {
        if let CursorImageStatus::Surface(ref cursor_surface) = state.cursor_status {
            send_frames_surface_tree(cursor_surface, time_ms);
        }
        if let Some(ref dnd_icon) = state.dnd_icon {
            send_frames_surface_tree(&dnd_icon.surface, time_ms);
        }
    }
    if !state.core.is_locked() {
        let ime_popups = if state.core.outputs().len() > 1 {
            state.ime.visible_popups_for_output(output_id)
        } else {
            state.ime.visible_popups()
        };
        for popup in ime_popups {
            send_frames_surface_tree(popup.surface.wl_surface(), time_ms);
        }
    }
}

/// Emits deferred `kylver_shell_panel_v1.frame_done` acknowledgements for promoted KMS overlay
/// panels that are still alive, preventing shell clients from stalling when a pending VBlank is
/// cancelled or completed.
fn flush_overlay_frame_dones(state: &KylverState, dones: Vec<(PanelId, u32, u32)>) {
    for (panel_id, slot_idx, frame_seq) in dones {
        if let Some(panel) = state.shell.panel(panel_id)
            && panel.resource.is_alive()
        {
            panel.resource.frame_done(slot_idx, frame_seq);
        }
    }
}

/// Flushes deferred `kylver_shell_panel_v1.frame_done` and rune-surface acknowledgements after
/// `output_id` completes its VBlank swap.
fn flush_panel_frame_dones_for_output(state: &mut KylverState, _output_id: OutputId) {
    state.shell.flush_frame_dones();
    state.rune_surfaces.flush_frame_dones();
}

/// Evicts destroyed Wayland client buffers, dead client framebuffers, and removed shell/rune
/// panels from DRM and Stage B GPU caches. Returns `true` if any GPU-backed cache entry was
/// removed so deferred `wgpu-core` drops are reclaimed promptly.
fn drain_drm_evictions(rt: &mut DrmRuntime) -> bool {
    let mut evicted_any = false;

    let evicted = rt.state.take_evicted_client_buffers();
    if !evicted.is_empty() {
        rt.scene.evict_client_buffers(&evicted);
        rt.client_fb_cache.evict(&evicted);
        evicted_any = true;
    }

    let dead_ids = rt.client_fb_cache.prune_dead();
    if !dead_ids.is_empty() {
        rt.scene.evict_client_buffers(&dead_ids);
        evicted_any = true;
    }

    for removed_id in rt
        .state
        .shell
        .take_removed_panel_ids()
        .into_iter()
        .chain(rt.state.rune_surfaces.take_removed_panel_ids())
    {
        let _ = rt.panel_host.unregister_panel(removed_id);
        let _ = rt
            .scene
            .compositor
            .evict_texture(SceneTextureKey::ShellPanel(removed_id));
        rt.overlay_fb_cache.remove(&removed_id);
        evicted_any = true;
    }

    rt.overlay_fb_cache
        .retain(|panel_id, _| rt.panel_host.panel(*panel_id).is_some());

    evicted_any
}

/// Runs one non-blocking `wgpu` + explicit-sync maintenance pass (reclaiming completed semaphores,
/// Vulkan fences, `wgpu-core` submission trackers, deferred GPU drops, and client release syncs)
/// without blocking VSync or double-polling.
fn maintain_drm_wgpu_and_sync(rt: &mut DrmRuntime) -> ReclaimReport {
    let report = rt
        .wgpu_maintenance
        .run_poll(rt.panel_host.context(), &mut rt.explicit_sync);
    if !rt.pending_release_syncs.is_empty() {
        let _ = rt.pending_release_syncs.poll_completed();
    }
    report
}

/// Flushes deferred `wgpu` maintenance at the end of a DRM event-loop turn when VBlank completed,
/// GPU resources were evicted while idle, or explicit-sync batches remain in flight and
/// [`prepare_drm_render_tick`] did not already poll this turn.
fn flush_drm_wgpu_maintenance_if_needed(rt: &mut DrmRuntime) -> Option<ReclaimReport> {
    if drain_drm_evictions(rt) {
        rt.wgpu_maintenance.mark_dirty();
    }
    if rt
        .wgpu_maintenance
        .should_poll_post_turn(rt.explicit_sync.in_flight_batch_count() > 0)
    {
        Some(maintain_drm_wgpu_and_sync(rt))
    } else {
        None
    }
}

/// Shared per-tick maintenance executed once before rendering any ready DRM output slots.
fn prepare_drm_render_tick(rt: &mut DrmRuntime) {
    if rt.panel_host.gpu_lost() {
        recover_drm_gpu_lost(rt);
    }

    // Evict destroyed client buffers and closed panels BEFORE running the tick's single
    // non-blocking `wgpu::Device::poll(PollType::Poll)` so deferred `wgpu-core` drops are
    // reclaimed immediately on the same tick.
    let _ = drain_drm_evictions(rt);
    let _ = maintain_drm_wgpu_and_sync(rt);
    sync_all_hw_cursors(rt);
}

fn render_drm_output_frame(rt: &mut DrmRuntime, output_id: OutputId) {
    let render_started_at = Instant::now();
    let Some(mut slot) = rt.outputs.remove(&output_id) else {
        return;
    };
    if !slot.is_active() {
        rt.outputs.insert(output_id, slot);
        return;
    }

    let logical_rect = slot.logical_rect(&rt.state);
    let output_transform = slot.output_transform();
    let scale = slot.scale_f32();
    let pointer_on_this_output =
        slot.mirror_of.is_none() && pointer_belongs_to_output(&rt.state, output_id);

    // Sync DRM connector "content type" InfoFrame property (deduplicated: 0 ioctls on steady
    // frames; degrades cleanly to a no-op when unsupported).
    let content_type_output = slot.mirror_of.unwrap_or(output_id);
    let active_content_type = rt.state.active_output_content_type(content_type_output);
    if let Err(err) = slot
        .content_type
        .apply(&rt.drm, slot.connector, active_content_type)
    {
        debug!(
            ?output_id,
            connector = %slot.name,
            ?active_content_type,
            error = %err,
            "failed to update DRM connector content type property"
        );
    }

    // 1. Evaluate desired KMS VRR state for this output (deduplicated across frames; cleanly
    //    toggles VRR_ENABLED on atomic commits for both Direct Scanout and composited flips).
    let desired_vrr = slot.desired_vrr(&rt.state);

    // 2. Evaluate zero-copy Direct Scanout & multi-plane KMS overlay eligibility (independent
    //    non-mirrored outputs only). NEVER engage direct scanout while the session is locked.
    let decision = if rt.state.core.is_locked() {
        MultiPlaneScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::SessionLocked,
        }
    } else if slot.mirror_of.is_none()
        && has_potential_direct_scanout_candidate_for_output(&rt.state, output_id, logical_rect)
    {
        let caps = OutputScanoutCaps {
            output_size: slot.physical_size,
            scale,
            transform: output_transform,
            primary_plane_formats: slot.primary_plane_formats.clone(),
            supports_explicit_sync: slot.supports_in_fence && rt.explicit_sync.is_explicit(),
            has_hardware_cursor: slot.hw_cursor.is_active(),
            has_ctm_color_override: slot.has_ctm_color_override,
            supports_async_flip: slot.async_flip_capable(rt.async_flip_caps),
            tearing_policy: slot.tearing_policy,
        };
        evaluate_drm_multi_plane_scanout(
            &rt.state,
            &rt.scene,
            &rt.panel_host,
            output_id,
            logical_rect,
            pointer_on_this_output,
            &caps,
            &slot.overlay_plane_caps,
        )
    } else {
        MultiPlaneScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::NotFullscreen,
        }
    };
    slot.scanout_stats.record_multi_plane(&decision);
    rt.scene.scanout_stats.record_multi_plane(&decision);

    // 3. Direct Scanout Fast Path (0 wgpu composite passes, 0 blur passes).
    if !rt.state.core.is_locked()
        && let MultiPlaneScanoutDecision::DirectScanout {
            window_id,
            buffer_id,
            format,
            overlays,
            allow_async_flip,
        } = decision
    {
        match try_direct_scanout_frame_for_slot(
            rt,
            &mut slot,
            window_id,
            ClientBufferId(buffer_id),
            format,
            &overlays,
            allow_async_flip,
            desired_vrr,
            pointer_on_this_output,
            render_started_at,
        ) {
            Ok(()) => {
                slot.last_frame_direct_scanout = true;
                let (vrr_capable, vrr_active) = (slot.vrr.is_capable(), slot.vrr.is_active());
                rt.outputs.insert(output_id, slot);
                let _ = rt
                    .state
                    .set_output_vrr_state(output_id, vrr_capable, vrr_active);
                return;
            }
            Err(fallback_reason) => {
                slot.scanout_stats.record_fallback(fallback_reason);
                rt.scene.scanout_stats.record_fallback(fallback_reason);
            }
        }
    }

    // Either Direct Scanout was not eligible or the fast path fell back at runtime; ensure shell
    // panel updates are never suppressed on composited frames.
    slot.last_frame_direct_scanout = false;
    slot.clear_async_flip_state();
    slot.last_direct_scanout_format = None;

    // 4. Composited Path: single-pass Vulkan/wgpu render into pre-imported GBM ScanoutSlot (with
    //    transparent CPU dumb-buffer fallback on software Vulkan).
    let mut need_gpu_lost_recovery = false;
    let mut handled = false;

    if rt.panel_host.context().supports_dmabuf_export() {
        match render_composited_dmabuf_frame_for_slot(
            rt,
            &mut slot,
            logical_rect,
            pointer_on_this_output,
            desired_vrr,
            render_started_at,
        ) {
            Ok(()) => {
                handled = true;
            }
            Err(CompositedFrameError::DeviceLost) => {
                need_gpu_lost_recovery = true;
                handled = true;
            }
            Err(CompositedFrameError::FallbackToCpu(reason)) => {
                warn!(
                    ?output_id,
                    connector = %slot.name,
                    reason = %reason,
                    "DMA-BUF scanout slot path unavailable; falling back to CPU dumb-buffer scanout"
                );
            }
            Err(CompositedFrameError::Busy) => {
                debug!(
                    ?output_id,
                    connector = %slot.name,
                    "DRM commit returned EBUSY; keeping output dirty for short backoff retry"
                );
                slot.busy_retry_at = Some(Instant::now() + DRM_EBUSY_RETRY_DELAY);
                slot.needs_redraw = true;
                handled = true;
            }
            Err(CompositedFrameError::RetryLater(reason)) => {
                warn!(
                    ?output_id,
                    connector = %slot.name,
                    reason = %reason,
                    "failed to render composited DRM DMA-BUF frame"
                );
                slot.needs_redraw = false;
                handled = true;
            }
        }
    }

    if !handled
        && let Err(err) = render_composited_cpu_fallback_frame_for_slot(
            rt,
            &mut slot,
            logical_rect,
            pointer_on_this_output,
            desired_vrr,
            render_started_at,
        )
    {
        if matches!(err, GpuError::DeviceLost) {
            need_gpu_lost_recovery = true;
        } else {
            warn!(
                ?output_id,
                connector = %slot.name,
                error = %err,
                "failed to render DRM CPU-fallback frame"
            );
            slot.needs_redraw = false;
        }
    }

    let (vrr_capable, vrr_active) = (slot.vrr.is_capable(), slot.vrr.is_active());
    rt.outputs.insert(output_id, slot);
    let _ = rt
        .state
        .set_output_vrr_state(output_id, vrr_capable, vrr_active);
    if need_gpu_lost_recovery {
        recover_drm_gpu_lost(rt);
    }
}

enum CompositedFrameError {
    DeviceLost,
    FallbackToCpu(String),
    Busy,
    RetryLater(String),
}

/// Independent KMS runtime conditions governing whether a Direct Scanout frame may attempt a
/// primary-plane-only asynchronous tearing page flip (`DRM_MODE_PAGE_FLIP_ASYNC`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DrmAsyncFlipAttemptArgs {
    allow_async_flip: bool,
    first_frame: bool,
    commit_pending: bool,
    surface_is_active: bool,
    vrr_enabled: bool,
    primary_kms_transform: Transform,
    has_new_overlays: bool,
    has_active_overlays: bool,
    cursor_has_pending_atomic_update: bool,
    primary_plane_has_damage_clips: bool,
    driver_supports_async_flip: bool,
    last_frame_direct_scanout: bool,
    last_direct_scanout_format: Option<ScanoutFormatModifier>,
    current_format: ScanoutFormatModifier,
    format_rejected_for_async_flip: bool,
}

/// Evaluates all runtime DRM/KMS safety guards before attempting a primary-plane-only asynchronous
/// tearing page flip.
///
/// Requires steady-state Direct Scanout (`last_frame_direct_scanout` with matching `(fourcc,
/// modifier)` and cleared `FB_DAMAGE_CLIPS`) because KMS atomic async commits reject format,
/// modifier, plane-property, or overlay transitions.
#[must_use]
fn can_attempt_drm_async_flip(args: DrmAsyncFlipAttemptArgs) -> bool {
    args.allow_async_flip
        && !args.first_frame
        && !args.commit_pending
        && args.surface_is_active
        && !args.vrr_enabled
        && matches!(args.primary_kms_transform, Transform::Normal)
        && !args.has_new_overlays
        && !args.has_active_overlays
        && !args.cursor_has_pending_atomic_update
        && !args.primary_plane_has_damage_clips
        && args.driver_supports_async_flip
        && args.last_frame_direct_scanout
        && args.last_direct_scanout_format == Some(args.current_format)
        && !args.format_rejected_for_async_flip
}

/// Returns `true` when an async page-flip rejection error indicates a persistent driver/modifier
/// incompatibility (such as `EINVAL` or `EOPNOTSUPP`) rather than a transient `EBUSY` timing race.
#[must_use]
fn should_blacklist_async_flip_format(err: &std::io::Error) -> bool {
    !is_io_error_busy(err) && err.kind() != std::io::ErrorKind::WouldBlock
}

#[expect(
    clippy::too_many_arguments,
    reason = "Direct Scanout submission forwards runtime, output slot, candidate buffer, overlays, async-flip/VRR flags, pointer membership, and render timestamp"
)]
fn try_direct_scanout_frame_for_slot(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    window_id: WindowId,
    buffer_id: ClientBufferId,
    format: ScanoutFormatModifier,
    overlays: &[OverlayPlaneAssignment],
    allow_async_flip: bool,
    desired_vrr: bool,
    pointer_on_this_output: bool,
    render_started_at: Instant,
) -> Result<(), DirectScanoutFallbackReason> {
    if !overlays.is_empty() && slot.drm_surface.is_legacy() {
        return Err(DirectScanoutFallbackReason::ObstructedByOverlay(
            OverlayBlockerKind::HudOrOsd,
        ));
    }

    let Some(wl_surface) = rt
        .state
        .windows
        .get(&window_id)
        .and_then(|w| w.wl_surface())
    else {
        return Err(DirectScanoutFallbackReason::NoCandidate);
    };
    let Some(surface_info) = inspect_surface_scanout_info(&wl_surface) else {
        return Err(DirectScanoutFallbackReason::NoCandidate);
    };
    let output_transform = slot.output_transform();
    let primary_transform_plan = resolve_plane_transform_for_buffer(
        surface_info.buffer_transform,
        output_transform,
        &slot.primary_plane_supported_transforms,
    );
    if primary_transform_plan.pre_rotate != OutputTransform::Normal {
        return Err(DirectScanoutFallbackReason::TransformMismatch);
    }

    let Some((wl_buffer, held_buffer)) = extract_committed_wayland_buffer(&wl_surface) else {
        return Err(DirectScanoutFallbackReason::NoCandidate);
    };
    if get_dmabuf(&wl_buffer).is_err() {
        return Err(DirectScanoutFallbackReason::UnsupportedFormatOrModifier);
    }

    // Export or reuse the DRM framebuffer handle for this client DMA-BUF.
    let fb = if let Some(cached) = rt.client_fb_cache.get(buffer_id) {
        Arc::clone(cached)
    } else {
        let export_buf = ExportBuffer::Wayland(&wl_buffer);
        let exported = rt
            .exporter
            .add_framebuffer(&rt.drm_fd, export_buf, false)
            .ok()
            .flatten()
            .or_else(|| {
                rt.exporter
                    .add_framebuffer(&rt.drm_fd, ExportBuffer::Wayland(&wl_buffer), true)
                    .ok()
                    .flatten()
            });
        let Some(gbm_fb) = exported else {
            debug!(
                ?window_id,
                ?buffer_id,
                fourcc = format_args!("{:#010x}", format.fourcc),
                modifier = format_args!("{:#x}", format.modifier),
                "Direct Scanout client framebuffer export failed; falling back to compositing"
            );
            return Err(DirectScanoutFallbackReason::UnsupportedFormatOrModifier);
        };
        let fb_arc = Arc::new(gbm_fb);
        rt.client_fb_cache
            .insert(buffer_id, Some(wl_buffer), Arc::clone(&fb_arc));
        fb_arc
    };

    // Export optional explicit-sync acquire `IN_FENCE_FD` for atomic KMS.
    let sync_points = surface_sync_points(&wl_surface);
    let acquire_fence = if sync_points.acquire_point.is_some() {
        if !slot.supports_in_fence {
            debug!(
                ?window_id,
                "Direct Scanout client attached acquire sync point without atomic IN_FENCE_FD; falling back to compositing"
            );
            return Err(DirectScanoutFallbackReason::ExplicitSyncUnavailable);
        }
        match sync_points.export_acquire_sync_file() {
            Ok(fd) => fd,
            Err(err) => {
                debug!(
                    ?window_id,
                    error = %err,
                    "Direct Scanout acquire sync_file export failed; falling back to compositing"
                );
                return Err(DirectScanoutFallbackReason::ExplicitSyncUnavailable);
            }
        }
    } else {
        None
    };

    // Prepare promoted hardware KMS overlay planes (if any). Any failure cleanly falls back to the
    // single-pass `wgpu` Composited Path on this exact frame.
    let mut held_overlay_fbs: Vec<Arc<GbmFramebuffer>> = Vec::with_capacity(overlays.len());
    let mut assigned_overlay_handles: Vec<plane::Handle> = Vec::with_capacity(overlays.len());
    let mut overlay_plane_configs: Vec<(plane::Handle, PlaneConfig<'static>)> =
        Vec::with_capacity(overlays.len());
    let mut queued_overlay_dones: Vec<(PanelId, u32, u32)> = Vec::new();

    for assignment in overlays {
        let panel_id = PanelId(assignment.panel_id);
        let Some(&overlay_handle) = slot.overlay_plane_handles.get(assignment.plane_index) else {
            return Err(DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::HudOrOsd,
            ));
        };
        let overlay_supported_transforms = slot
            .overlay_plane_supported_transforms
            .get(assignment.plane_index)
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let overlay_transform_plan = resolve_plane_transform_for_buffer(
            OutputTransform::Normal,
            output_transform,
            overlay_supported_transforms,
        );
        if overlay_transform_plan.pre_rotate != OutputTransform::Normal {
            // Overlay plane lacks hardware rotation support for this rotated output; fall back to
            // `SceneCompositor` pre-rotation.
            return Err(DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::HudOrOsd,
            ));
        }

        // Synchronize panel registration/resize/ring attachment and ingest any pending commit on
        // the promoted overlay panel without losing `pending_commit` if ingest fails before
        // same-frame composited fallback.
        let panel_sync = rt.state.shell.panel_mut(panel_id).map(|rec| {
            (
                rec.panel_key.clone(),
                rec.geometry.width.max(1),
                rec.geometry.height.max(1),
                rec.pending_ring.take(),
                rec.pending_commit,
            )
        });
        let Some((panel_key, width, height, pending_ring, pending_commit)) = panel_sync else {
            return Err(DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::HudOrOsd,
            ));
        };

        if rt.panel_host.panel(panel_id).is_none()
            && let Err(err) = rt
                .panel_host
                .register_panel(panel_id, panel_key, width, height)
        {
            debug!(
                ?panel_id,
                error = %err,
                "promoted overlay panel registration failed; falling back to compositing"
            );
            if let Some(ring) = pending_ring
                && let Some(rec) = rt.state.shell.panel_mut(panel_id)
            {
                rec.pending_ring = Some(ring);
            }
            return Err(DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::HudOrOsd,
            ));
        }

        if let Some(surface) = rt.panel_host.panel(panel_id)
            && (surface.width() != width || surface.height() != height)
        {
            if let Err(err) = rt.panel_host.resize(panel_id, width, height) {
                debug!(
                    ?panel_id,
                    width,
                    height,
                    error = %err,
                    "promoted overlay panel resize failed; falling back to compositing"
                );
                if let Some(ring) = pending_ring
                    && let Some(rec) = rt.state.shell.panel_mut(panel_id)
                {
                    rec.pending_ring = Some(ring);
                }
                return Err(DirectScanoutFallbackReason::ObstructedByOverlay(
                    OverlayBlockerKind::HudOrOsd,
                ));
            }
            rt.overlay_fb_cache.remove(&panel_id);
        }

        if let Some(ring) = pending_ring
            && let Err(err) = rt.panel_host.attach_ring(panel_id, ring)
        {
            debug!(
                ?panel_id,
                error = %err,
                "promoted overlay panel ring attach failed; falling back to compositing"
            );
            return Err(DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::HudOrOsd,
            ));
        }

        if let Some(commit) = pending_commit {
            let superseded_commits: Vec<_> = rt
                .state
                .shell
                .panel_mut(panel_id)
                .map(|rec| std::mem::take(&mut rec.superseded_atlas_commits))
                .unwrap_or_default();
            let mut synced_superseded = Vec::with_capacity(superseded_commits.len());
            for superseded in superseded_commits {
                if let Err(err) = rt.panel_host.queue_commit(panel_id, superseded) {
                    debug!(
                        ?panel_id,
                        frame_seq = superseded.frame_seq,
                        error = %err,
                        "skipping faulty superseded overlay panel atlas commit"
                    );
                    if let Some(rec) = rt.state.shell.panel(panel_id)
                        && rec.resource.is_alive()
                    {
                        rec.resource
                            .frame_done(superseded.slot_idx, superseded.frame_seq);
                    }
                } else {
                    synced_superseded.push(superseded);
                }
            }
            if let Err(err) = rt.panel_host.ingest_commit(panel_id, &commit) {
                debug!(
                    ?panel_id,
                    error = %err,
                    "promoted overlay panel commit ingest failed; falling back to compositing"
                );
                if let Some(rec) = rt.state.shell.panel(panel_id)
                    && rec.resource.is_alive()
                {
                    for superseded in synced_superseded {
                        rec.resource
                            .frame_done(superseded.slot_idx, superseded.frame_seq);
                    }
                }
                return Err(DirectScanoutFallbackReason::ObstructedByOverlay(
                    OverlayBlockerKind::HudOrOsd,
                ));
            }
            if let Some(rec) = rt.state.shell.panel_mut(panel_id) {
                rec.pending_commit = None;
                rec.last_frame_seq = Some(commit.frame_seq);
            }
            for superseded in synced_superseded {
                queued_overlay_dones.push((panel_id, superseded.slot_idx, superseded.frame_seq));
            }
            queued_overlay_dones.push((panel_id, commit.slot_idx, commit.frame_seq));
        }

        let Some((overlay_fb, src_w, src_h)) = ensure_panel_overlay_framebuffer(
            &rt.drm_fd,
            &rt.gbm,
            rt.render_node,
            &rt.panel_host,
            &mut rt.overlay_fb_cache,
            panel_id,
        ) else {
            debug!(
                ?panel_id,
                plane_index = assignment.plane_index,
                "overlay panel DMA-BUF framebuffer export failed; falling back to compositing"
            );
            for (pid, slot_idx, frame_seq) in queued_overlay_dones {
                rt.state.shell.queue_frame_done(pid, slot_idx, frame_seq);
            }
            return Err(DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::HudOrOsd,
            ));
        };

        let Some(dst_rect) = rect_to_physical_i32(assignment.dst_rect) else {
            for (pid, slot_idx, frame_seq) in queued_overlay_dones {
                rt.state.shell.queue_frame_done(pid, slot_idx, frame_seq);
            }
            return Err(DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::HudOrOsd,
            ));
        };
        let overlay_fb_handle: framebuffer::Handle = *overlay_fb.as_ref().as_ref();
        held_overlay_fbs.push(overlay_fb);
        assigned_overlay_handles.push(overlay_handle);
        overlay_plane_configs.push((
            overlay_handle,
            PlaneConfig {
                src: Rectangle::from_size((f64::from(src_w), f64::from(src_h)).into()),
                dst: dst_rect,
                transform: overlay_transform_plan.kms_transform,
                alpha: 1.0,
                damage_clips: None,
                fb: overlay_fb_handle,
                fence: None,
            },
        ));
    }

    let fb_handle: framebuffer::Handle = *fb.as_ref().as_ref();
    let cursor_was_active = slot.hw_cursor.is_active();
    let vrr_commit = prepare_slot_vrr_for_commit(slot, desired_vrr);
    let can_attempt_async_flip = can_attempt_drm_async_flip(DrmAsyncFlipAttemptArgs {
        allow_async_flip,
        first_frame: slot.first_frame,
        commit_pending: slot.drm_surface.commit_pending() || vrr_commit.toggled,
        surface_is_active: slot.drm_surface.is_active(),
        vrr_enabled: slot.vrr.is_active() || vrr_commit.target_enabled,
        primary_kms_transform: primary_transform_plan.kms_transform,
        has_new_overlays: !overlays.is_empty(),
        has_active_overlays: !slot.active_overlay_planes.is_empty(),
        cursor_has_pending_atomic_update: slot.hw_cursor.has_pending_atomic_update(),
        primary_plane_has_damage_clips: slot.primary_plane_has_damage_clips,
        driver_supports_async_flip: slot.async_flip_capable(rt.async_flip_caps),
        last_frame_direct_scanout: slot.last_frame_direct_scanout,
        last_direct_scanout_format: slot.last_direct_scanout_format,
        current_format: format,
        format_rejected_for_async_flip: slot.rejected_async_flip_formats.contains(&format),
    });

    let mut was_async_flip = false;
    let queue_res = if can_attempt_async_flip {
        match submit_drm_async_page_flip(
            &rt.drm,
            slot.drm_surface.is_legacy(),
            slot.crtc,
            slot.drm_surface.plane(),
            slot.primary_async_props,
            fb_handle,
            acquire_fence.as_ref().map(AsFd::as_fd),
        ) {
            Ok(()) => {
                was_async_flip = true;
                Ok(())
            }
            Err(err) => {
                if should_blacklist_async_flip_format(&err) {
                    slot.rejected_async_flip_formats.insert(format);
                }
                debug!(
                    ?window_id,
                    connector = %slot.name,
                    fb = ?fb_handle,
                    fourcc = format_args!("{:#010x}", format.fourcc),
                    modifier = format_args!("{:#x}", format.modifier),
                    error = %err,
                    "DRM async page flip rejected; retrying synchronized page flip on same frame"
                );
                let output_size = slot.physical_size_u32();
                let cursor_state = slot.hw_cursor.atomic_plane_state();
                queue_direct_scanout_planes(
                    &slot.drm_surface,
                    &mut slot.vrr,
                    vrr_commit,
                    output_size,
                    fb_handle,
                    primary_transform_plan.kms_transform,
                    acquire_fence.as_ref().map(AsFd::as_fd),
                    None,
                    overlay_plane_configs,
                    &slot.active_overlay_planes,
                    &assigned_overlay_handles,
                    cursor_state,
                    slot.first_frame,
                )
            }
        }
    } else {
        let output_size = slot.physical_size_u32();
        let cursor_state = slot.hw_cursor.atomic_plane_state();
        queue_direct_scanout_planes(
            &slot.drm_surface,
            &mut slot.vrr,
            vrr_commit,
            output_size,
            fb_handle,
            primary_transform_plan.kms_transform,
            acquire_fence.as_ref().map(AsFd::as_fd),
            None,
            overlay_plane_configs,
            &slot.active_overlay_planes,
            &assigned_overlay_handles,
            cursor_state,
            slot.first_frame,
        )
    };
    if let Err(err) = queue_res {
        debug!(
            ?window_id,
            connector = %slot.name,
            fb = ?fb_handle,
            overlay_count = overlays.len(),
            error = %err,
            "Direct Scanout DRM queue failed; falling back to compositing on same frame"
        );
        for (pid, slot_idx, frame_seq) in queued_overlay_dones {
            rt.state.shell.queue_frame_done(pid, slot_idx, frame_seq);
        }
        let busy = is_drm_error_busy(&err);
        if overlays.is_empty() && cursor_was_active && !busy {
            if slot.hw_cursor.handle_atomic_commit_error() {
                debug!(
                    connector = %slot.name,
                    ?output_transform,
                    "hardware cursor plane rejected rotated atomic commit during Direct Scanout; downgraded cursor to pre-rotated sprite"
                );
            }
            return Err(DirectScanoutFallbackReason::SoftwareCursorActive);
        }
        if !overlays.is_empty() {
            if !busy && output_transform != OutputTransform::Normal {
                for assignment in overlays {
                    if let Some(supported) = slot
                        .overlay_plane_supported_transforms
                        .get_mut(assignment.plane_index)
                    {
                        supported.retain(|&t| t != output_transform);
                    }
                }
                debug!(
                    connector = %slot.name,
                    ?output_transform,
                    overlay_count = overlays.len(),
                    "cached rejected non-Normal transform on DRM overlay planes to prevent per-frame atomic commit failures"
                );
            }
            return Err(DirectScanoutFallbackReason::ObstructedByOverlay(
                OverlayBlockerKind::HudOrOsd,
            ));
        }
        if !busy && primary_transform_plan.kms_transform != Transform::Normal {
            slot.primary_plane_supported_transforms
                .retain(|&t| t != output_transform);
        }
        return Err(DirectScanoutFallbackReason::UnsupportedFormatOrModifier);
    }

    // Consume the snapshotted sync points now that Direct Scanout succeeded so they are never
    // re-waited on a future composited frame.
    let _ = take_surface_sync_points(&wl_surface);

    let feedbacks = PendingPresentationFeedbacks::collect_for_output(
        &rt.state,
        slot.output_id,
        slot.mirror_of,
        pointer_on_this_output,
        true,
        was_async_flip,
    );

    slot.pending_overlay_frame_dones
        .extend(queued_overlay_dones);
    slot.active_overlay_planes = assigned_overlay_handles;
    if !was_async_flip {
        slot.hw_cursor.mark_atomic_commit_applied();
        slot.primary_plane_has_damage_clips = false;
    }
    // Direct Scanout bypasses our composited swapchain, so reset composited damage history and
    // swapchain buffer ages for a clean full redraw whenever returning to compositing.
    slot.damage_tracker.invalidate_full();
    slot.pending_frame = Some(PresentedFrame::new(
        PresentedBuffer::DirectScanout {
            _fb: fb,
            _overlay_fbs: held_overlay_fbs,
            _held_buffer: held_buffer,
        },
        feedbacks,
    ));
    slot.vblank_pending = true;
    slot.last_frame_async_flip = was_async_flip;
    slot.async_flip_idle_cb.reset();
    slot.last_direct_scanout_format = Some(format);
    let frame_interval = slot_frame_interval(slot);
    let sched_cfg = rt.effective_frame_scheduling_config();
    slot.scheduler.record_frame_submitted(
        render_started_at,
        Instant::now(),
        frame_interval,
        sched_cfg,
        was_async_flip || slot.vrr.is_active(),
        true,
    );
    slot.busy_retry_at = None;
    slot.first_frame = false;
    slot.locked_frame_pending = false;
    slot.session_lock_frame_pending = false;
    slot.needs_redraw = false;
    Ok(())
}

fn render_composited_dmabuf_frame_for_slot(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    logical_rect: Rect,
    pointer_on_this_output: bool,
    desired_vrr: bool,
    render_started_at: Instant,
) -> Result<(), CompositedFrameError> {
    let gbm_slot = slot
        .gbm_swapchain
        .acquire()
        .map_err(|err| {
            CompositedFrameError::FallbackToCpu(format!("GBM swapchain acquire failed: {err}"))
        })?
        .ok_or_else(|| {
            CompositedFrameError::RetryLater("all GBM scanout swapchain slots are busy".to_owned())
        })?;

    let fb_handle = ensure_slot_framebuffer(
        &gbm_slot,
        &rt.exporter,
        &rt.drm_fd,
        slot.scanout_config.use_opaque,
    )
    .map_err(|err| {
        CompositedFrameError::FallbackToCpu(format!("GBM slot framebuffer export failed: {err}"))
    })?;
    let slot_key = u64::from(u32::from(fb_handle));

    let output_u32 = slot.physical_size_u32();
    let needs_import = slot
        .scanout_swapchain
        .get_slot(slot_key)
        .is_none_or(|s| s.width() != output_u32.0 || s.height() != output_u32.1);
    if needs_import {
        slot.damage_tracker.invalidate_slot(slot_key);
    }
    let scanout_slot = if needs_import {
        let dmabuf = gbm_slot.export().map_err(|err| {
            CompositedFrameError::FallbackToCpu(format!("GBM slot DMA-BUF export failed: {err}"))
        })?;
        match import_dmabuf_into_scanout_swapchain(
            &mut slot.scanout_swapchain,
            rt.panel_host.context(),
            slot_key,
            &dmabuf,
        ) {
            Ok(s) => s,
            Err(GpuError::DeviceLost) => return Err(CompositedFrameError::DeviceLost),
            Err(err) => {
                return Err(CompositedFrameError::FallbackToCpu(format!(
                    "ScanoutSwapchain import failed: {err}"
                )));
            }
        }
    } else {
        slot.scanout_swapchain.get_slot(slot_key).ok_or_else(|| {
            CompositedFrameError::FallbackToCpu(
                "ScanoutSwapchain slot missing after presence check".to_owned(),
            )
        })?
    };

    // Collect committed client explicit-sync timeline points for surfaces visible on this output
    // and import their acquire `SYNC_FD`s into pooled semaphores staged directly onto the single
    // `wgpu::Queue::submit` call below (eliminating the separate pre-scene `vkQueueSubmit`).
    let scene_output_id = slot.mirror_of.unwrap_or(slot.output_id);
    let client_syncs = collect_composited_explicit_sync_points_for_output(
        &rt.state,
        scene_output_id,
        pointer_on_this_output,
    );
    let has_client_release_points = client_syncs.iter().any(|pts| pts.release_point.is_some());

    // Check capture work before encoding so steady-state composited frames (the 99.9% case)
    // merge scanout + client DMA-BUF barriers into 1 pre-scene and 1 post-scene CommandEncoder
    // (3 encoders total instead of 5) AND attach acquire wait + release signal semaphores onto
    // ONE `wgpu::Queue::submit` call (1 `vkQueueSubmit` instead of 3–4)!
    let is_primary_capture_slot = rt
        .state
        .primary_output()
        .is_some_and(|p| p.id == slot.output_id);
    let has_slot_screencopy = rt
        .state
        .capture
        .has_pending_screencopy_for_output(slot.output_id)
        || rt
            .state
            .has_due_image_copy_captures_for_output(slot.output_id);
    let had_capture_work = has_slot_screencopy
        || (is_primary_capture_slot
            && (rt.state.capture.has_work_due()
                || rt.state.has_due_image_copy_captures()
                || rt.scene.capture_readback.in_flight_count() > 0));

    let need_release_sync =
        rt.explicit_sync.is_explicit() && (has_client_release_points || slot.supports_in_fence);
    let acquire_waits = match prepare_composited_acquire_waits(&mut rt.explicit_sync, &client_syncs)
    {
        Ok(waits) => waits,
        Err(GpuError::DeviceLost) => {
            signal_all_client_releases(&client_syncs);
            return Err(CompositedFrameError::DeviceLost);
        }
        Err(err) => {
            warn!(
                error = %err,
                "failed to import composited explicit-sync acquire waits; continuing frame"
            );
            Vec::new()
        }
    };
    let release_signal = if !had_capture_work && need_release_sync {
        match rt.explicit_sync.prepare_release_sync() {
            Ok(handle) => Some(handle),
            Err(GpuError::DeviceLost) => {
                for handle in acquire_waits {
                    rt.explicit_sync.cancel_acquire(handle);
                }
                signal_all_client_releases(&client_syncs);
                return Err(CompositedFrameError::DeviceLost);
            }
            Err(err) => {
                warn!(
                    error = %err,
                    "prepare_release_sync failed; will fall back to device poll before KMS flip"
                );
                None
            }
        }
    } else {
        None
    };

    // `slot_key` is a widened `u32` DRM framebuffer handle (`<= u32::MAX < u64::MAX`), so it
    // never collides with `StageBSceneHost`'s reserved `u64::MAX` intermediate blur source ID.
    let scanout_source_key = Some((slot_key, scanout_slot.generation()));
    let include_cursor = if slot.hw_cursor.is_active() {
        false
    } else if slot.mirror_of.is_some() {
        true
    } else {
        pointer_on_this_output
    };

    // Single-pass Stage B scene composite using this slot's own `BackdropBlurPipeline` so
    // mixed-resolution outputs never thrash blur scratch targets.
    let output_transform = OutputTransform::from_quarter_turns(slot.transform);
    let output_scale =
        f32::from(u16::try_from(slot.scale_120.clamp(60, 480)).unwrap_or(120)) / 120.0;
    let target_spec = OutputRenderTargetSpec {
        output_id: slot.output_id,
        logical_rect,
        physical_size: output_u32,
        scale: output_scale,
        transform: output_transform,
        mirror_source: slot.mirror_of,
        color_matrix: slot.shader_ctm.map(|ctm| ctm.to_f32_array()),
    };
    let mut sync_outcome = StageBExplicitSyncOutcome::NotSignaled;
    let mut damage_plan: Option<OutputFrameDamagePlan> = None;
    std::mem::swap(&mut rt.scene.backdrop_blur, &mut slot.backdrop_blur);
    let render_res = rt.scene.render_output_frame_into_view_with_scanout(
        &mut rt.state,
        &mut rt.panel_host,
        scanout_slot.view(),
        Some(scanout_slot.texture()),
        scanout_slot.format(),
        target_spec,
        StageBRenderOptions {
            include_cursor,
            exclude_capture_ui: false,
            only_window: None,
            target_source_key: scanout_source_key,
        },
        StageBScanoutSubmission {
            acquire_slot: Some(scanout_slot),
            release_slot: (!had_capture_work).then_some(scanout_slot),
            explicit_sync: Some(StageBExplicitSyncBatch {
                pool: &mut rt.explicit_sync,
                waits: acquire_waits,
                signal: release_signal,
                outcome: &mut sync_outcome,
            }),
            damage: Some(StageBDamageHook {
                tracker: &slot.damage_tracker,
                slot_key,
                plan_out: &mut damage_plan,
            }),
        },
    );
    std::mem::swap(&mut rt.scene.backdrop_blur, &mut slot.backdrop_blur);
    rt.wgpu_maintenance.mark_dirty();
    if let Err(err) = render_res {
        slot.damage_tracker.invalidate_full();
        return Err(match err {
            GpuError::DeviceLost => {
                signal_all_client_releases(&client_syncs);
                CompositedFrameError::DeviceLost
            }
            other => {
                // `render_output_frame_into_view_with_scanout` may have already submitted
                // `scene_cmd` (sampling client DMA-BUFs) before explicit-sync export failed; wait
                // for GPU completion so clients cannot reuse buffers while the GPU is still
                // reading them.
                let _ = rt.panel_host.context().device().poll(wgpu::PollType::Wait {
                    submission_index: None,
                    timeout: None,
                });
                signal_all_client_releases(&client_syncs);
                CompositedFrameError::RetryLater(format!("Stage B scene render failed: {other}"))
            }
        });
    }

    // Run due screenshots / screencopy / async recordings while the rendered scanout texture is
    // still owned by our Vulkan queue so zero-re-render reuse works cleanly, then release for KMS
    // (batching the post-capture release signal semaphore onto the scanout release submit).
    if had_capture_work {
        let rendered_target = (scanout_slot.supports_copy_src()
            || scanout_slot.supports_sampling())
        .then(|| (scanout_slot.texture(), scanout_slot.format(), output_u32));
        rt.state.process_wgpu_captures_for_output(
            &mut rt.scene,
            &mut rt.panel_host,
            Some(slot.output_id),
            rendered_target,
            include_cursor,
            is_primary_capture_slot,
        );
        if rendered_target.is_some() {
            // Ensure wgpu's layout tracker returns the slot to COLOR_ATTACHMENT_OPTIMAL if a
            // COPY_SRC or TEXTURE_BINDING capture pass transitioned its Vulkan layout.
            restore_color_attachment_layout(rt.panel_host.context(), scanout_slot.view());
        }
        let post_capture_release = encode_scanout_release(rt.panel_host.context(), scanout_slot);
        let post_capture_signal = if need_release_sync {
            match rt.explicit_sync.prepare_release_sync() {
                Ok(handle) => Some(handle),
                Err(GpuError::DeviceLost) => {
                    signal_all_client_releases(&client_syncs);
                    return Err(CompositedFrameError::DeviceLost);
                }
                Err(err) => {
                    warn!(
                        error = %err,
                        "post-capture prepare_release_sync failed; falling back to device poll"
                    );
                    None
                }
            }
        } else {
            None
        };

        if let Some(sig_handle) = post_capture_signal {
            let requested_signal = !sig_handle.is_noop();
            match rt.explicit_sync.submit_wgpu_with_sync(
                rt.panel_host.context(),
                post_capture_release,
                Vec::new(),
                Some(sig_handle),
            ) {
                Ok(res) => {
                    sync_outcome = match res.release_sync_fd {
                        Some(fd) => StageBExplicitSyncOutcome::SyncFd(fd),
                        None if requested_signal => StageBExplicitSyncOutcome::AlreadySignaled,
                        None => StageBExplicitSyncOutcome::NotSignaled,
                    };
                }
                Err(GpuError::DeviceLost) => {
                    slot.damage_tracker.invalidate_full();
                    signal_all_client_releases(&client_syncs);
                    return Err(CompositedFrameError::DeviceLost);
                }
                Err(err) => {
                    warn!(
                        error = %err,
                        "post-capture staged release sync submit failed; waiting for GPU before retrying frame"
                    );
                    slot.damage_tracker.invalidate_full();
                    // `scene_cmd` was already submitted on the GPU and may still be sampling
                    // client DMA-BUFs; wait for GPU completion before signaling client releases.
                    let _ = rt.panel_host.context().device().poll(wgpu::PollType::Wait {
                        submission_index: None,
                        timeout: None,
                    });
                    signal_all_client_releases(&client_syncs);
                    return Err(CompositedFrameError::RetryLater(format!(
                        "post-capture scanout release submit failed: {err}"
                    )));
                }
            }
        } else if let Some(post_capture_release) = post_capture_release {
            let _ = rt
                .panel_host
                .context()
                .queue()
                .submit([post_capture_release]);
        }
    }

    // Bridge the single exported completion `SYNC_FD` back into each composited client's explicit
    // release timeline point via `PendingReleaseSyncQueue` (non-blocking) AND reuse it directly as
    // KMS `IN_FENCE_FD` (zero extra `vkQueueSubmit`s!), falling back cleanly to
    // `wgpu::Device::poll(Wait)` whenever explicit sync or `IN_FENCE_FD` is unavailable.
    let in_fence = match sync_outcome {
        StageBExplicitSyncOutcome::SyncFd(master_fd) => {
            attach_release_sync_fd_to_clients(
                &mut rt.pending_release_syncs,
                client_syncs,
                &master_fd,
            );
            if slot.supports_in_fence {
                Some(master_fd)
            } else {
                let _ = rt.panel_host.context().device().poll(wgpu::PollType::Wait {
                    submission_index: None,
                    timeout: None,
                });
                None
            }
        }
        StageBExplicitSyncOutcome::AlreadySignaled => {
            signal_all_client_releases(&client_syncs);
            None
        }
        StageBExplicitSyncOutcome::NotSignaled => {
            let _ = rt.panel_host.context().device().poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            });
            signal_all_client_releases(&client_syncs);
            None
        }
    };

    // `StageBSceneHost` already pre-rotated pixels into `output_transform`, so the residual
    // primary plane KMS transform resolves to `Transform::Normal` (no double rotation).
    let primary_plan = resolve_plane_transform_for_buffer(
        output_transform,
        output_transform,
        &slot.primary_plane_supported_transforms,
    );
    let feedbacks = PendingPresentationFeedbacks::collect_for_output(
        &rt.state,
        slot.output_id,
        slot.mirror_of,
        pointer_on_this_output,
        false,
        false,
    );
    // Attach atomic `FB_DAMAGE_CLIPS` property blob on steady-state partial updates when the
    // primary plane advertises the property; modeset / first-frame / VRR-toggle / full-screen
    // commits pass `None` so Smithay explicitly clears `FB_DAMAGE_CLIPS` to `Blob(0)`.
    let vrr_unchanged = matches!(
        slot.vrr.plan_commit(desired_vrr),
        VrrCommitPlan::Unchanged { .. }
    );
    let scanout_clips = (!slot.first_frame && !slot.drm_surface.commit_pending() && vrr_unchanged)
        .then(|| {
            damage_plan
                .as_ref()
                .and_then(|plan| plan.scanout_damage_clips.as_deref())
        })
        .flatten();
    let damage_clips_blob = build_primary_plane_damage_clips(
        &rt.drm_fd,
        slot.drm_surface.is_legacy(),
        slot.primary_fb_damage_clips_prop.is_some(),
        output_u32,
        scanout_clips,
    );
    let cursor_failed = queue_composited_planes(
        &slot.drm_surface,
        &slot.name,
        &mut slot.vrr,
        desired_vrr,
        output_u32,
        fb_handle,
        primary_plan.kms_transform,
        in_fence.as_ref().map(AsFd::as_fd),
        damage_clips_blob.as_ref().map(PlaneDamageClips::blob),
        &slot.active_overlay_planes,
        &mut slot.hw_cursor,
        slot.first_frame,
    )
    .map_err(|err| {
        // Conservatively reset damage history on failed/EBUSY commits so the rendered swapchain
        // slot cannot desynchronize buffer ages or scanout state on retry.
        slot.damage_tracker.invalidate_full();
        if is_drm_error_busy(&err) {
            CompositedFrameError::Busy
        } else {
            CompositedFrameError::RetryLater(format!(
                "DRM commit/page_flip failed for composited GBM frame: {err}"
            ))
        }
    })?;

    slot.primary_plane_has_damage_clips = damage_clips_blob.is_some();
    if let Some(plan) = damage_plan {
        slot.damage_tracker.commit(plan.pending_commit);
    } else {
        slot.damage_tracker.invalidate_full();
    }
    slot.active_overlay_planes.clear();
    slot.gbm_swapchain.submitted(&gbm_slot);
    slot.pending_frame = Some(PresentedFrame::new_with_damage_clips(
        PresentedBuffer::CompositedGbm { _slot: gbm_slot },
        feedbacks,
        damage_clips_blob,
    ));
    slot.vblank_pending = true;
    slot.clear_async_flip_state();
    let frame_interval = slot_frame_interval(slot);
    let sched_cfg = rt.effective_frame_scheduling_config();
    slot.scheduler.record_frame_submitted(
        render_started_at,
        Instant::now(),
        frame_interval,
        sched_cfg,
        slot.vrr.is_active(),
        false,
    );
    slot.busy_retry_at = None;
    slot.first_frame = false;
    slot.locked_frame_pending = rt.state.is_session_lock_secure();
    slot.session_lock_frame_pending = rt.state.core.is_locked();
    slot.needs_redraw = cursor_failed;
    Ok(())
}

fn render_composited_cpu_fallback_frame_for_slot(
    rt: &mut DrmRuntime,
    slot: &mut DrmOutputSlot,
    logical_rect: Rect,
    pointer_on_this_output: bool,
    desired_vrr: bool,
    render_started_at: Instant,
) -> Result<(), GpuError> {
    let (out_w, out_h) = slot.physical_size_u32();
    slot.cpu_dumb_ring
        .ensure_allocated(&rt.drm_fd, out_w, out_h)
        .map_err(|err| GpuError::ScanoutTarget(err.to_string()))?;

    let busy_a = slot
        .current_frame
        .as_ref()
        .and_then(PresentedFrame::dumb_slot_index);
    let busy_b = slot
        .pending_frame
        .as_ref()
        .and_then(PresentedFrame::dumb_slot_index);
    let Some((slot_index, dumb_slot)) = slot.cpu_dumb_ring.acquire_free_slot(busy_a, busy_b) else {
        return Err(GpuError::ScanoutTarget(
            "all CPU fallback KMS dumb buffer slots are busy".to_owned(),
        ));
    };

    let format = wgpu::TextureFormat::Bgra8Unorm;
    let _ = slot
        .cpu_fallback
        .ensure_target(rt.panel_host.context(), out_w, out_h, format)?;
    let (target_tex, target_view) = match (
        slot.cpu_fallback.target_texture(),
        slot.cpu_fallback.target_view(),
    ) {
        (Some(tex), Some(view)) => (tex, view),
        _ => {
            return Err(GpuError::ScanoutTarget(
                "CPU fallback render target missing after ensure_target".to_owned(),
            ));
        }
    };

    let scene_output_id = slot.mirror_of.unwrap_or(slot.output_id);
    let client_syncs = collect_composited_explicit_sync_points_for_output(
        &rt.state,
        scene_output_id,
        pointer_on_this_output,
    );
    let acquire_waits = match prepare_composited_acquire_waits(&mut rt.explicit_sync, &client_syncs)
    {
        Ok(waits) => waits,
        Err(GpuError::DeviceLost) => {
            signal_all_client_releases(&client_syncs);
            return Err(GpuError::DeviceLost);
        }
        Err(err) => {
            warn!(
                error = %err,
                "failed to import CPU-fallback explicit-sync acquire waits; continuing frame"
            );
            Vec::new()
        }
    };

    let include_cursor = if slot.hw_cursor.is_active() {
        false
    } else if slot.mirror_of.is_some() {
        true
    } else {
        pointer_on_this_output
    };
    let output_transform = OutputTransform::from_quarter_turns(slot.transform);
    let output_scale =
        f32::from(u16::try_from(slot.scale_120.clamp(60, 480)).unwrap_or(120)) / 120.0;
    let target_spec = OutputRenderTargetSpec {
        output_id: slot.output_id,
        logical_rect,
        physical_size: (out_w, out_h),
        scale: output_scale,
        transform: output_transform,
        mirror_source: slot.mirror_of,
        color_matrix: slot.shader_ctm.map(|ctm| ctm.to_f32_array()),
    };
    let mut sync_outcome = StageBExplicitSyncOutcome::NotSignaled;
    std::mem::swap(&mut rt.scene.backdrop_blur, &mut slot.backdrop_blur);
    let render_res = rt.scene.render_output_frame_into_view_with_scanout(
        &mut rt.state,
        &mut rt.panel_host,
        target_view,
        Some(target_tex),
        format,
        target_spec,
        StageBRenderOptions {
            include_cursor,
            exclude_capture_ui: false,
            only_window: None,
            target_source_key: None,
        },
        StageBScanoutSubmission {
            acquire_slot: None,
            release_slot: None,
            explicit_sync: Some(StageBExplicitSyncBatch {
                pool: &mut rt.explicit_sync,
                waits: acquire_waits,
                signal: None,
                outcome: &mut sync_outcome,
            }),
            damage: None,
        },
    );
    std::mem::swap(&mut rt.scene.backdrop_blur, &mut slot.backdrop_blur);
    if let Err(err) = render_res {
        if !matches!(err, GpuError::DeviceLost) {
            let _ = rt.panel_host.context().device().poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            });
        }
        signal_all_client_releases(&client_syncs);
        return Err(err);
    }

    let is_primary_capture_slot = rt
        .state
        .primary_output()
        .is_some_and(|p| p.id == slot.output_id);
    let has_slot_screencopy = rt
        .state
        .capture
        .has_pending_screencopy_for_output(slot.output_id)
        || rt
            .state
            .has_due_image_copy_captures_for_output(slot.output_id);
    if has_slot_screencopy
        || (is_primary_capture_slot
            && (rt.state.capture.has_work_due()
                || rt.state.has_due_image_copy_captures()
                || rt.scene.capture_readback.in_flight_count() > 0))
    {
        rt.state.process_wgpu_captures_for_output(
            &mut rt.scene,
            &mut rt.panel_host,
            Some(slot.output_id),
            Some((target_tex, format, (out_w, out_h))),
            include_cursor,
            is_primary_capture_slot,
        );
    }

    let xrgb_pixels = match slot
        .cpu_fallback
        .readback_for_fourcc(rt.panel_host.context(), DRM_FORMAT_XRGB8888)
    {
        Ok(pixels) => pixels,
        Err(err) => {
            if !matches!(err, GpuError::DeviceLost) {
                let _ = rt.panel_host.context().device().poll(wgpu::PollType::Wait {
                    submission_index: None,
                    timeout: None,
                });
            }
            signal_all_client_releases(&client_syncs);
            return Err(err);
        }
    };

    // Readback waited for GPU completion; bridge or signal client release timeline points cleanly.
    attach_composited_release_syncs(
        rt.panel_host.context(),
        &mut rt.explicit_sync,
        &mut rt.pending_release_syncs,
        client_syncs,
    )?;

    let pitch = dumb_slot.buffer.pitch();
    let fb_handle = dumb_slot.fb;
    {
        let mut mapping = rt
            .drm_fd
            .map_dumb_buffer(&mut dumb_slot.buffer)
            .map_err(|err| GpuError::ScanoutTarget(format!("map_dumb_buffer failed: {err}")))?;
        copy_packed_pixels_to_strided(&xrgb_pixels, out_w, out_h, &mut mapping, pitch)?;
    }

    let primary_plan = resolve_plane_transform_for_buffer(
        output_transform,
        output_transform,
        &slot.primary_plane_supported_transforms,
    );
    let feedbacks = PendingPresentationFeedbacks::collect_for_output(
        &rt.state,
        slot.output_id,
        slot.mirror_of,
        pointer_on_this_output,
        false,
        false,
    );
    let cursor_failed = match queue_composited_planes(
        &slot.drm_surface,
        &slot.name,
        &mut slot.vrr,
        desired_vrr,
        (out_w, out_h),
        fb_handle,
        primary_plan.kms_transform,
        None,
        None,
        &slot.active_overlay_planes,
        &mut slot.hw_cursor,
        slot.first_frame,
    ) {
        Ok(failed) => failed,
        Err(err) if is_drm_error_busy(&err) => {
            debug!(
                connector = %slot.name,
                "DRM CPU-fallback commit returned EBUSY; keeping output dirty for short backoff retry"
            );
            slot.busy_retry_at = Some(Instant::now() + DRM_EBUSY_RETRY_DELAY);
            slot.needs_redraw = true;
            return Ok(());
        }
        Err(err) => {
            return Err(GpuError::ScanoutTarget(format!(
                "DRM commit/page_flip failed for CPU fallback: {err}"
            )));
        }
    };

    slot.primary_plane_has_damage_clips = false;
    slot.damage_tracker.invalidate_full();
    slot.active_overlay_planes.clear();
    slot.pending_frame = Some(PresentedFrame::new(
        PresentedBuffer::CompositedDumb { slot_index },
        feedbacks,
    ));
    slot.vblank_pending = true;
    slot.clear_async_flip_state();
    let frame_interval = slot_frame_interval(slot);
    let sched_cfg = rt.effective_frame_scheduling_config();
    slot.scheduler.record_frame_submitted(
        render_started_at,
        Instant::now(),
        frame_interval,
        sched_cfg,
        slot.vrr.is_active(),
        false,
    );
    slot.busy_retry_at = None;
    slot.first_frame = false;
    slot.locked_frame_pending = rt.state.is_session_lock_secure();
    slot.session_lock_frame_pending = rt.state.core.is_locked();
    slot.needs_redraw = cursor_failed;
    rt.wgpu_maintenance.mark_dirty();
    Ok(())
}

/// Full Stage B `GPU_LOST` recovery sequence: tears down all old Vulkan/`wgpu` resources across
/// every [`DrmOutputSlot`] before recreating `VulkanHostContext`, rebuilds `ExplicitSyncPool`,
/// re-advertises Vulkan DMA-BUF formats, resets GBM buffers, and notifies `kylver-shell` to
/// re-upload full `R8` glyph atlases.
fn recover_drm_gpu_lost(rt: &mut DrmRuntime) {
    warn!(
        "GPU_LOST detected on DRM backend; running full Stage B Vulkan recovery across all outputs"
    );
    rt.pending_release_syncs.signal_all_and_clear();
    rt.explicit_sync.reset_for_gpu_lost();
    rt.client_fb_cache.clear();
    rt.overlay_fb_cache.clear();
    let mut reset_vrr_ids: Vec<(OutputId, bool)> = Vec::new();
    for (&output_id, slot) in &mut rt.outputs {
        slot.discard_pending_feedbacks();
        slot.scanout_swapchain.clear();
        slot.cpu_fallback.clear();
        slot.backdrop_blur.invalidate();
        // Preserve `slot.active_overlay_planes` and `slot.primary_plane_has_damage_clips` so the
        // next atomic commit disables any overlay planes still active on the CRTC and performs a
        // synchronous flip that explicitly clears any pre-`GPU_LOST` `FB_DAMAGE_CLIPS` to `0`.
        slot.gbm_swapchain.reset_buffers();
        slot.damage_tracker.invalidate_full();
        slot.last_frame_direct_scanout = false;
        slot.clear_async_flip_state();
        slot.last_direct_scanout_format = None;
        slot.rejected_async_flip_formats.clear();
        slot.scheduler.reset_vblank_phase();
        slot.vrr.reset_committed_state();
        reset_vrr_ids.push((output_id, slot.vrr.is_capable()));
    }
    for (output_id, capable) in reset_vrr_ids {
        let _ = rt.state.set_output_vrr_state(output_id, capable, false);
    }

    if let Err(err) = rt.scene.reset_for_gpu_lost(&mut rt.panel_host) {
        warn!(error = %err, "failed to recreate VulkanHostContext / StageBSceneHost after GPU_LOST");
        return;
    }

    rt.explicit_sync = ExplicitSyncPool::new(rt.panel_host.context());
    rt.wgpu_maintenance.reset();
    let primary_formats = rt.primary_plane_formats_for_dmabuf();
    let _ = rt.state.init_dmabuf_from_vulkan(
        rt.panel_host.context().drm_format_modifiers(),
        Some(&primary_formats),
        Some(rt.render_node.dev_id()),
    );
    let _ = rt.state.update_drm_syncobj_device(rt.drm_fd.clone());
    rt.state.shell.send_gpu_reset();
    rt.state.rune_surfaces.send_gpu_reset();
    rt.mark_all_enabled_outputs_dirty();
    info!("Stage B DRM GPU_LOST recovery completed");
}

/// Collects and consumes committed [`SurfaceSyncPoints`] across live client surfaces sampled
/// during a composited DRM frame for `output_id` (windows on that output, subsurfaces,
/// `xdg_popup`s, override-redirect windows, and cursor/DnD icon when the pointer is on it).
fn collect_composited_explicit_sync_points_for_output(
    state: &KylverState,
    output_id: OutputId,
    include_pointer_surfaces: bool,
) -> Vec<SurfaceSyncPoints> {
    let mut visited: HashSet<ObjectId> = HashSet::new();
    let mut root_surfaces: Vec<WlSurface> = Vec::new();

    for win in state.core.windows_back_to_front_on_output(output_id) {
        if let Some(managed) = state.windows.get(&win.id) {
            if let Some(surface) = managed.wl_surface() {
                root_surfaces.push(surface);
            }
            if let ManagedWindow::Wayland(toplevel) = managed {
                for (popup, _) in PopupManager::popups_for_surface(toplevel.wl_surface()) {
                    root_surfaces.push(popup.wl_surface().clone());
                }
            }
        }
    }

    for or_win in &state.override_redirect_windows {
        if or_win.alive()
            && override_redirect_belongs_to_output(state, or_win, output_id)
            && let Some(surface) = or_win.wl_surface()
        {
            root_surfaces.push(surface);
        }
    }

    if include_pointer_surfaces {
        if let Some(ref dnd_icon) = state.dnd_icon
            && dnd_icon.surface.alive()
        {
            root_surfaces.push(dnd_icon.surface.clone());
        }

        if let CursorImageStatus::Surface(ref cursor_surface) = state.cursor_status
            && cursor_surface.alive()
        {
            root_surfaces.push(cursor_surface.clone());
        }
    }

    if !state.core.is_locked() {
        let ime_popups = if state.core.outputs().len() > 1 {
            state.ime.visible_popups_for_output(output_id)
        } else {
            state.ime.visible_popups()
        };
        for popup in ime_popups {
            if popup.surface.wl_surface().alive() {
                root_surfaces.push(popup.surface.wl_surface().clone());
            }
        }
    }

    collect_sync_points_from_roots(&root_surfaces, &mut visited)
}

/// Collects and consumes committed [`SurfaceSyncPoints`] across all live client surfaces sampled
/// during a composited DRM frame (retained for unit tests).
#[cfg(test)]
fn collect_composited_explicit_sync_points(state: &KylverState) -> Vec<SurfaceSyncPoints> {
    let mut visited: HashSet<ObjectId> = HashSet::new();
    let mut root_surfaces: Vec<WlSurface> = Vec::new();

    for win in state.core.windows_back_to_front() {
        if let Some(managed) = state.windows.get(&win.id) {
            if let Some(surface) = managed.wl_surface() {
                root_surfaces.push(surface);
            }
            if let ManagedWindow::Wayland(toplevel) = managed {
                for (popup, _) in PopupManager::popups_for_surface(toplevel.wl_surface()) {
                    root_surfaces.push(popup.wl_surface().clone());
                }
            }
        }
    }

    for or_win in &state.override_redirect_windows {
        if or_win.alive()
            && let Some(surface) = or_win.wl_surface()
        {
            root_surfaces.push(surface);
        }
    }

    if let Some(ref dnd_icon) = state.dnd_icon
        && dnd_icon.surface.alive()
    {
        root_surfaces.push(dnd_icon.surface.clone());
    }

    if let CursorImageStatus::Surface(ref cursor_surface) = state.cursor_status
        && cursor_surface.alive()
    {
        root_surfaces.push(cursor_surface.clone());
    }

    collect_sync_points_from_roots(&root_surfaces, &mut visited)
}

fn collect_sync_points_from_roots(
    root_surfaces: &[WlSurface],
    visited: &mut HashSet<ObjectId>,
) -> Vec<SurfaceSyncPoints> {
    let mut sync_points = Vec::new();
    for root in root_surfaces {
        with_surface_tree_downward(
            root,
            (),
            |_, _, ()| TraversalAction::DoChildren(()),
            |surf, states, ()| {
                if visited.insert(surf.id()) {
                    let points = take_surface_sync_points_from_states(states);
                    if !points.is_empty() {
                        sync_points.push(points);
                    }
                }
            },
            |_, _, ()| true,
        );
    }
    sync_points
}

/// Collects root surfaces (and popups) for inactive-workspace windows partitioned into
/// `(regular_inactive_roots, stashed_roots)`.
///
/// When `include_actively_captured` is `false`, actively captured off-workspace windows are
/// skipped so their release timeline points remain unsignaled until offscreen capture has sampled
/// their committed buffers.
fn collect_inactive_workspace_explicit_sync_roots_partitioned(
    state: &KylverState,
    include_actively_captured: bool,
) -> (Vec<WlSurface>, Vec<WlSurface>) {
    let mut regular_roots: Vec<WlSurface> = Vec::new();
    let mut stashed_roots: Vec<WlSurface> = Vec::new();
    for (&win_id, managed) in &state.windows {
        if include_actively_captured {
            if state.is_window_visible(win_id) {
                continue;
            }
        } else if state.should_pace_window_actively(win_id) {
            continue;
        }
        let target = if state.core.is_window_stashed(win_id) {
            &mut stashed_roots
        } else {
            &mut regular_roots
        };
        if let Some(surface) = managed.wl_surface() {
            target.push(surface);
        }
        if let ManagedWindow::Wayland(toplevel) = managed {
            for (popup, _) in PopupManager::popups_for_surface(toplevel.wl_surface()) {
                target.push(popup.wl_surface().clone());
            }
        }
    }
    (regular_roots, stashed_roots)
}

/// Collects root surfaces (and popups) for inactive-workspace windows whose explicit-sync
/// release points should be signaled.
#[cfg(test)]
fn collect_inactive_workspace_explicit_sync_roots(
    state: &KylverState,
    include_actively_captured: bool,
) -> Vec<WlSurface> {
    let (mut regular_roots, stashed_roots) =
        collect_inactive_workspace_explicit_sync_roots_partitioned(
            state,
            include_actively_captured,
        );
    regular_roots.extend(stashed_roots);
    regular_roots
}

/// Immediately drains and signals explicit-sync release points committed by windows on inactive
/// workspaces across all outputs (which are not composited this frame but still receive
/// `wl_surface.frame` callbacks and present Vulkan swapchain images), preventing off-screen
/// Vulkan/GPUI clients from stalling or timing out on `vkAcquireNextImageKHR`.
fn signal_inactive_workspace_explicit_sync_points(
    state: &KylverState,
    include_actively_captured: bool,
) {
    let (regular_roots, stashed_roots) = collect_inactive_workspace_explicit_sync_roots_partitioned(
        state,
        include_actively_captured,
    );
    signal_surface_tree_explicit_sync_points(&regular_roots);
    signal_surface_tree_release_points_preserving_acquire(&stashed_roots);
}

fn signal_surface_tree_release_points_preserving_acquire(roots: &[WlSurface]) {
    if roots.is_empty() {
        return;
    }
    let mut visited: HashSet<ObjectId> = HashSet::new();
    let mut release_points = Vec::new();
    for root in roots {
        with_surface_tree_downward(
            root,
            (),
            |_, _, ()| TraversalAction::DoChildren(()),
            |surf, states, ()| {
                if visited.insert(surf.id())
                    && let Some(release_point) =
                        take_release_point_preserving_acquire_from_states(states)
                {
                    release_points.push(release_point);
                }
            },
            |_, _, ()| true,
        );
    }
    for release_point in release_points {
        if let Err(err) = release_point.signal() {
            warn!(
                error = %err,
                "failed to signal stashed-window explicit-sync release timeline point"
            );
        }
    }
}

/// Immediately drains and signals all committed explicit-sync release points across all windows
/// while the DRM session is paused on another VT so background Vulkan clients never stall.
fn signal_all_surface_explicit_sync_points(state: &KylverState) {
    let mut roots: Vec<WlSurface> = Vec::new();
    for managed in state.windows.values() {
        if let Some(surface) = managed.wl_surface() {
            roots.push(surface);
        }
        if let ManagedWindow::Wayland(toplevel) = managed {
            for (popup, _) in PopupManager::popups_for_surface(toplevel.wl_surface()) {
                roots.push(popup.wl_surface().clone());
            }
        }
    }
    signal_surface_tree_explicit_sync_points(&roots);
}

fn signal_surface_tree_explicit_sync_points(roots: &[WlSurface]) {
    if roots.is_empty() {
        return;
    }
    let mut visited: HashSet<ObjectId> = HashSet::new();
    let mut pending: Vec<SurfaceSyncPoints> = Vec::new();
    for root in roots {
        with_surface_tree_downward(
            root,
            (),
            |_, _, ()| TraversalAction::DoChildren(()),
            |surf, states, ()| {
                if visited.insert(surf.id()) {
                    let pts = take_surface_sync_points_from_states(states);
                    if pts.release_point.is_some() {
                        pending.push(pts);
                    }
                }
            },
            |_, _, ()| true,
        );
    }
    signal_all_client_releases(&pending);
}

/// Imports every client acquire timeline point's `SYNC_FD` into pooled `explicit_sync` semaphores
/// ready to be staged directly onto the frame's `wgpu::Queue::submit` call.
fn prepare_composited_acquire_waits(
    explicit_sync: &mut ExplicitSyncPool,
    client_syncs: &[SurfaceSyncPoints],
) -> Result<Vec<AcquireSyncHandle>, GpuError> {
    if client_syncs.is_empty() || !explicit_sync.is_explicit() {
        return Ok(Vec::new());
    }

    let mut waits: Vec<AcquireSyncHandle> = Vec::new();
    for points in client_syncs {
        if points.acquire_point.is_none() {
            continue;
        }
        match points.export_acquire_sync_file() {
            Ok(Some(acquire_fd)) => match explicit_sync.import_acquire_sync_fd(acquire_fd) {
                Ok(handle) => {
                    if !handle.is_noop() {
                        waits.push(handle);
                    }
                }
                Err(err) => {
                    for handle in waits {
                        explicit_sync.cancel_acquire(handle);
                    }
                    return Err(err);
                }
            },
            Ok(None) => {}
            Err(err) => {
                debug!(
                    error = %err,
                    "failed to export client acquire sync_file for composited DRM frame"
                );
            }
        }
    }

    Ok(waits)
}

/// Duplicates `master_fd` and attaches it to every client surface's explicit-sync release timeline
/// point via `PendingReleaseSyncQueue` (non-blocking), falling back to immediate signaling per
/// surface if `dup` or syncobj import fails.
fn attach_release_sync_fd_to_clients(
    pending_release_syncs: &mut PendingReleaseSyncQueue,
    client_syncs: Vec<SurfaceSyncPoints>,
    master_fd: &OwnedFd,
) {
    for points in client_syncs {
        let Some(release_point) = points.release_point.as_ref() else {
            continue;
        };
        let dup_fd = match fcntl_dupfd_cloexec(master_fd, 0) {
            Ok(fd) => fd,
            Err(err) => {
                warn!(
                    error = %err,
                    "failed to dup release SYNC_FD; signaling client release point directly"
                );
                let _ = release_point.signal();
                continue;
            }
        };
        if let Err(err) =
            pending_release_syncs.enqueue_release_sync_file(release_point.clone(), dup_fd)
        {
            warn!(
                error = %err,
                "failed to attach release SYNC_FD to client timeline point; signaling directly"
            );
            let _ = release_point.signal();
        }
    }
}

/// Signals a compositor release semaphore after compositing and attaches the resulting `SYNC_FD` to
/// every client surface's release timeline point via `PendingReleaseSyncQueue` (never blocking).
fn attach_composited_release_syncs(
    ctx: &VulkanHostContext,
    explicit_sync: &mut ExplicitSyncPool,
    pending_release_syncs: &mut PendingReleaseSyncQueue,
    client_syncs: Vec<SurfaceSyncPoints>,
) -> Result<(), GpuError> {
    let release_targets: Vec<SurfaceSyncPoints> = client_syncs
        .into_iter()
        .filter(|pts| pts.release_point.is_some())
        .collect();
    if release_targets.is_empty() {
        return Ok(());
    }

    if !explicit_sync.is_explicit() {
        let _ = ctx.device().poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: None,
        });
        signal_all_client_releases(&release_targets);
        return Ok(());
    }

    let release_handle = match explicit_sync.prepare_release_sync() {
        Ok(handle) => handle,
        Err(err) => {
            if matches!(err, GpuError::DeviceLost) {
                signal_all_client_releases(&release_targets);
                return Err(GpuError::DeviceLost);
            }
            warn!(
                error = %err,
                "prepare_release_sync failed; falling back to device poll before signaling client releases"
            );
            let _ = ctx.device().poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            });
            signal_all_client_releases(&release_targets);
            return Ok(());
        }
    };

    let exported_fd = match explicit_sync.submit_wait_and_signal_batch(
        ctx,
        &[],
        Some(&release_handle),
    ) {
        Ok(fd) => fd,
        Err(err) => {
            explicit_sync.cancel_release(release_handle);
            if matches!(err, GpuError::DeviceLost) {
                signal_all_client_releases(&release_targets);
                return Err(GpuError::DeviceLost);
            }
            warn!(
                error = %err,
                "submit_wait_and_signal_batch (release) failed; falling back to device poll before signaling client releases"
            );
            let _ = ctx.device().poll(wgpu::PollType::Wait {
                submission_index: None,
                timeout: None,
            });
            signal_all_client_releases(&release_targets);
            return Ok(());
        }
    };

    let Some(master_fd) = exported_fd else {
        // Already signaled (`fd == -1`); signal all client release points immediately.
        signal_all_client_releases(&release_targets);
        return Ok(());
    };

    attach_release_sync_fd_to_clients(pending_release_syncs, release_targets, &master_fd);

    Ok(())
}

fn signal_all_client_releases(client_syncs: &[SurfaceSyncPoints]) {
    for points in client_syncs {
        if let Err(err) = points.signal_release() {
            warn!(
                error = %err,
                "failed to signal client explicit-sync release point"
            );
        }
    }
}

/// Returns `true` if an interactive above-window shell panel (`Overlay` / `Top` / `Bar`), X11
/// override-redirect window, or native `xdg_popup` lies beneath the current logical pointer
/// position (in which case pointer clicks must target that overlay rather than window SSD chrome).
fn pointer_obstructed_above_windows(state: &KylverState) -> bool {
    if state.core.is_overview_active() || state.has_active_pointer_constraint() {
        return true;
    }
    let px = state.pointer_location.x;
    let py = state.pointer_location.y;

    // 1. Above-window visible shell panels (excluding click-through HUDs), hit-tested in each
    //    panel's owning output-local coordinate space (mirroring `KylverState::panel_at_layer`).
    if crate::ssd_input::has_obstructing_panel_at(state, px, py) {
        return true;
    }

    // 2. X11 override-redirect windows (menus, tooltips, dropdowns).
    if crate::ssd_input::has_override_redirect_at(state, px, py) {
        return true;
    }

    // 3. Native Wayland `xdg_popup` trees (peek before computing insets so popup-free frames
    //    incur zero allocations).
    for &win_id in state.core.window_order() {
        let Some(win) = state.core.window(win_id) else {
            continue;
        };
        if !state.core.is_workspace_visible(win.workspace) {
            continue;
        }
        let Some(ManagedWindow::Wayland(toplevel)) = state.windows.get(&win_id) else {
            continue;
        };
        let mut popups = PopupManager::popups_for_surface(toplevel.wl_surface()).peekable();
        if popups.peek().is_none() {
            continue;
        }
        let (pose, offset_x, offset_y) =
            state
                .reconciler
                .visual_pose_ref(win_id)
                .unwrap_or((&win.desired_pose, 0.0, 0.0));
        let mut pose_rect = pose.rect;
        pose_rect.x += offset_x;
        pose_rect.y += offset_y;
        let insets = crate::ssd_input::window_content_insets(
            state,
            win_id,
            kylver_ssd::SsdNegotiationPolicy::default(),
        );
        let content_rect = insets.content_rect(pose_rect);
        let win_origin_x = content_rect.x.round() as i32;
        let win_origin_y = content_rect.y.round() as i32;
        for (popup, popup_loc) in popups {
            let popup_geo_loc = popup.geometry().loc;
            let popup_origin_x = f64::from(win_origin_x + popup_loc.x - popup_geo_loc.x);
            let popup_origin_y = f64::from(win_origin_y + popup_loc.y - popup_geo_loc.y);
            let rel: Point<f64, Logical> = (px - popup_origin_x, py - popup_origin_y).into();
            if under_from_surface_tree(popup.wl_surface(), rel, (0, 0), WindowSurfaceType::ALL)
                .is_some()
            {
                return true;
            }
        }
    }

    false
}

fn ensure_slot_framebuffer(
    slot: &Slot<GbmBuffer>,
    exporter: &GbmFramebufferExporter<DrmDeviceFd>,
    drm_fd: &DrmDeviceFd,
    use_opaque: bool,
) -> anyhow::Result<framebuffer::Handle> {
    if let Some(fb) = slot.userdata().get::<GbmFramebuffer>() {
        return Ok(*fb.as_ref());
    }
    let fb = exporter
        .add_framebuffer(drm_fd, ExportBuffer::Allocator(slot), use_opaque)
        .map_err(|err| anyhow::anyhow!("GbmFramebufferExporter::add_framebuffer failed: {err}"))?
        .context("GbmFramebufferExporter returned None for allocated GBM buffer")?;
    let handle = *fb.as_ref();
    slot.userdata().insert_if_missing(|| fb);
    Ok(handle)
}

fn import_dmabuf_into_scanout_swapchain<'a>(
    swapchain: &'a mut ScanoutSwapchain,
    ctx: &VulkanHostContext,
    slot_key: u64,
    dmabuf: &Dmabuf,
) -> Result<&'a kylver_gpu::ScanoutSlot, GpuError> {
    let size = dmabuf.size();
    let width = u32::try_from(size.w.max(0)).unwrap_or(0);
    let height = u32::try_from(size.h.max(0)).unwrap_or(0);
    let fmt = dmabuf.format();
    let fourcc = fmt.code as u32;
    let modifier = u64::from(fmt.modifier);

    let mut planes: Vec<DmabufPlaneDesc<'_>> = Vec::with_capacity(MAX_DMABUF_PLANES);
    for ((fd, offset), stride) in dmabuf
        .handles()
        .zip(dmabuf.offsets())
        .zip(dmabuf.strides())
        .take(MAX_DMABUF_PLANES)
    {
        planes.push(DmabufPlaneDesc { fd, offset, stride });
    }

    let desc = ScanoutDmabufDesc {
        width,
        height,
        fourcc,
        modifier,
        planes: &planes,
    };
    swapchain.import_slot(ctx, slot_key, &desc)
}

fn restore_color_attachment_layout(ctx: &VulkanHostContext, view: &wgpu::TextureView) {
    let mut encoder = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("kylver-scanout-restore-color-layout"),
        });
    {
        let _pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("kylver-scanout-restore-color-pass"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Load,
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
    }
    let _ = ctx.queue().submit([encoder.finish()]);
}

/// Minimal surface commit/VRR abstraction enabling deterministic unit tests of
/// [`prepare_vrr_for_commit`], [`submit_planes_with_vrr_fallback`], and cursor-retry VRR
/// re-preparation without physical DRM hardware.
trait DrmVrrSurfaceOps<'a> {
    type Error: std::fmt::Display;

    fn commit_pending(&self) -> bool;
    fn use_vrr(&self, enabled: bool) -> Result<(), Self::Error>;
    fn commit_planes(&self, planes: Vec<PlaneState<'a>>) -> Result<(), Self::Error>;
    fn page_flip_planes(&self, planes: Vec<PlaneState<'a>>) -> Result<(), Self::Error>;
    fn is_busy(err: &Self::Error) -> bool;
}

impl<'a> DrmVrrSurfaceOps<'a> for DrmSurface {
    type Error = smithay::backend::drm::DrmError;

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
fn prepare_vrr_for_commit<'a, S: DrmVrrSurfaceOps<'a>>(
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
        } => match surface.use_vrr(target) {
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
        },
    }
}

fn prepare_slot_vrr_for_commit(slot: &mut DrmOutputSlot, desired: bool) -> PreparedVrrCommit {
    prepare_vrr_for_commit(&slot.drm_surface, &slot.name, &mut slot.vrr, desired)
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
fn submit_planes_with_vrr_fallback<'a, S: DrmVrrSurfaceOps<'a>>(
    surface: &S,
    vrr: &mut DrmVrrController,
    vrr_commit: PreparedVrrCommit,
    first_frame: bool,
    build_planes: impl Fn() -> Vec<PlaneState<'a>>,
) -> Result<(), S::Error> {
    let use_modeset = first_frame || vrr_commit.require_modeset || surface.commit_pending();
    if use_modeset {
        match surface.commit_planes(build_planes()) {
            Ok(()) => {
                vrr.mark_committed(vrr_commit.target_enabled);
                return Ok(());
            }
            Err(err) if vrr_commit.toggled && vrr_commit.target_enabled && !S::is_busy(&err) => {
                debug!(
                    error = %err,
                    "DRM atomic commit with VRR_ENABLED=1 failed even with ALLOW_MODESET; testing VRR_ENABLED=0 fallback"
                );
                let _ = surface.use_vrr(false);
                let fallback_res = if first_frame || surface.commit_pending() {
                    surface.commit_planes(build_planes())
                } else {
                    surface.page_flip_planes(build_planes())
                };
                if fallback_res.is_ok() {
                    vrr.mark_enable_failed();
                }
                return fallback_res;
            }
            Err(err) => return Err(err),
        }
    }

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
                    let _ = surface.use_vrr(false);
                    let fallback_res = if surface.commit_pending() {
                        surface.commit_planes(build_planes())
                    } else {
                        surface.page_flip_planes(build_planes())
                    };
                    if fallback_res.is_ok() {
                        vrr.mark_enable_failed();
                    }
                    fallback_res
                }
                Err(modeset_err) => Err(modeset_err),
            }
        }
        Err(err) => Err(err),
    }
}

/// Probes whether `plane` advertises the atomic KMS `"FB_DAMAGE_CLIPS"` property handle.
///
/// Falls back cleanly to `None` when the DRM driver or plane does not expose `"FB_DAMAGE_CLIPS"`.
#[must_use]
fn probe_plane_fb_damage_clips_prop(
    drm: &impl ControlDevice,
    plane: plane::Handle,
) -> Option<property::Handle> {
    let props = drm.get_properties(plane).ok()?;
    for (&handle, _) in props.iter() {
        let Ok(info) = drm.get_property(handle) else {
            continue;
        };
        if info.name().to_bytes() == b"FB_DAMAGE_CLIPS" {
            return Some(handle);
        }
    }
    None
}

/// Builds a kernel `FB_DAMAGE_CLIPS` property blob wrapped in RAII [`PlaneDamageClips`] when
/// `supports_fb_damage_clips` is `true` and `clips` contains non-empty physical rectangles.
///
/// Returns `None` on legacy KMS, unsupported planes, empty/full-frame updates, or kernel blob
/// allocation errors so the commit cleanly resets `FB_DAMAGE_CLIPS` to `0` without failing.
fn build_primary_plane_damage_clips(
    drm_fd: &DrmDeviceFd,
    is_legacy: bool,
    supports_fb_damage_clips: bool,
    output_size: (u32, u32),
    clips: Option<&[PhysicalRect]>,
) -> Option<PlaneDamageClips> {
    if is_legacy || !supports_fb_damage_clips {
        return None;
    }
    let rects = clips?;
    if rects.is_empty() {
        return None;
    }
    let w_i32 = i32::try_from(output_size.0).ok()?;
    let h_i32 = i32::try_from(output_size.1).ok()?;
    if w_i32 <= 0 || h_i32 <= 0 {
        return None;
    }
    let src = Rectangle::from_size((f64::from(w_i32), f64::from(h_i32)).into());
    let dst = Rectangle::from_size((w_i32, h_i32).into());
    let smithay_rects = rects.iter().filter_map(|r| {
        let x = i32::try_from(r.x).ok()?;
        let y = i32::try_from(r.y).ok()?;
        let w = i32::try_from(r.width).ok()?;
        let h = i32::try_from(r.height).ok()?;
        (w > 0 && h > 0).then_some(Rectangle::new((x, y).into(), (w, h).into()))
    });
    match PlaneDamageClips::from_damage(drm_fd, src, dst, smithay_rects) {
        Ok(blob) => blob,
        Err(err) => {
            debug!(
                error = %err,
                "DRM create_property_blob for FB_DAMAGE_CLIPS failed; falling back to full-frame KMS commit"
            );
            None
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "atomic KMS multi-plane commit needs primary FB/transform/fence/damage clips, VRR state, overlay plane configs, previously active overlay planes to disable, cursor plane state, and modeset flag"
)]
fn queue_direct_scanout_planes<'a>(
    drm_surface: &DrmSurface,
    vrr: &mut DrmVrrController,
    vrr_commit: PreparedVrrCommit,
    output_size: (u32, u32),
    primary_fb: framebuffer::Handle,
    primary_transform: Transform,
    primary_fence: Option<BorrowedFd<'a>>,
    primary_damage_clips: Option<property::Value<'a>>,
    overlay_plane_configs: Vec<(plane::Handle, PlaneConfig<'static>)>,
    previously_active_overlays: &[plane::Handle],
    assigned_overlay_handles: &[plane::Handle],
    cursor_plane_state: Option<PlaneState<'static>>,
    first_frame: bool,
) -> Result<(), smithay::backend::drm::DrmError> {
    let size_i32 = (
        i32::try_from(output_size.0).unwrap_or(1),
        i32::try_from(output_size.1).unwrap_or(1),
    );
    let build_planes = || {
        let mut planes: Vec<PlaneState<'a>> = Vec::with_capacity(
            1 + overlay_plane_configs.len() + previously_active_overlays.len() + 1,
        );
        planes.push(PlaneState {
            handle: drm_surface.plane(),
            config: Some(PlaneConfig {
                src: Rectangle::from_size(size_i32.into()).to_f64(),
                dst: Rectangle::from_size(size_i32.into()),
                transform: primary_transform,
                alpha: 1.0,
                damage_clips: primary_damage_clips,
                fb: primary_fb,
                fence: primary_fence,
            }),
        });

        if !drm_surface.is_legacy() {
            for (handle, config) in &overlay_plane_configs {
                planes.push(PlaneState {
                    handle: *handle,
                    config: Some(config.clone()),
                });
            }
            for &prev_handle in previously_active_overlays {
                if !assigned_overlay_handles.contains(&prev_handle) {
                    planes.push(PlaneState {
                        handle: prev_handle,
                        config: None,
                    });
                }
            }
            if let Some(ref cursor_state) = cursor_plane_state {
                planes.push(cursor_state.clone());
            }
        }
        planes
    };

    submit_planes_with_vrr_fallback(drm_surface, vrr, vrr_commit, first_frame, build_planes)
}

/// Queues a composited primary plane framebuffer together with optional atomic `FB_DAMAGE_CLIPS`,
/// disables for any previously active overlay planes, and the current hardware cursor plane state.
///
/// Re-prepares VRR from `desired_vrr` prior to any cursor-disabled retry so an unrelated cursor
/// atomic-commit rejection never reuses a stale `PreparedVrrCommit` or loses `VRR_ENABLED`.
///
/// Returns `Ok(true)` if the atomic cursor plane rejected the commit and was disabled (caller
/// should schedule a redraw so the software cursor appears immediately on the next frame).
#[expect(
    clippy::too_many_arguments,
    reason = "composited plane submission forwards primary surface, connector name, VRR controller, desired VRR, size, FB, transform, fence, damage clips, active overlays, cursor, and modeset flag"
)]
fn queue_composited_planes<'a>(
    drm_surface: &DrmSurface,
    connector_name: &str,
    vrr: &mut DrmVrrController,
    desired_vrr: bool,
    output_size: (u32, u32),
    primary_fb: framebuffer::Handle,
    primary_transform: Transform,
    primary_fence: Option<BorrowedFd<'a>>,
    primary_damage_clips: Option<property::Value<'a>>,
    previously_active_overlays: &[plane::Handle],
    hw_cursor: &mut DrmHardwareCursor,
    first_frame: bool,
) -> Result<bool, smithay::backend::drm::DrmError> {
    let cursor_active = hw_cursor.is_active();
    let vrr_commit = prepare_vrr_for_commit(drm_surface, connector_name, vrr, desired_vrr);
    let res = queue_direct_scanout_planes(
        drm_surface,
        vrr,
        vrr_commit,
        output_size,
        primary_fb,
        primary_transform,
        primary_fence,
        primary_damage_clips,
        Vec::new(),
        previously_active_overlays,
        &[],
        hw_cursor.atomic_plane_state(),
        first_frame,
    );
    match res {
        Ok(()) => {
            hw_cursor.mark_atomic_commit_applied();
            Ok(false)
        }
        Err(err) if cursor_active && !drm_surface.is_legacy() && !is_drm_error_busy(&err) => {
            let downgraded_rotation = hw_cursor.handle_atomic_commit_error();
            if downgraded_rotation {
                warn!(
                    error = %err,
                    "DRM atomic commit with rotated hardware cursor plane failed; downgrading cursor to pre-rotated sprite"
                );
            } else {
                warn!(
                    error = %err,
                    "DRM atomic commit with hardware cursor plane failed; falling back to software cursor"
                );
            }
            let disable_cursor = hw_cursor.atomic_plane_state();
            let retry_vrr_commit =
                prepare_vrr_for_commit(drm_surface, connector_name, vrr, desired_vrr);
            queue_direct_scanout_planes(
                drm_surface,
                vrr,
                retry_vrr_commit,
                output_size,
                primary_fb,
                primary_transform,
                primary_fence,
                primary_damage_clips,
                Vec::new(),
                previously_active_overlays,
                &[],
                disable_cursor,
                first_frame,
            )?;
            hw_cursor.mark_atomic_commit_applied();
            Ok(true)
        }
        Err(err) => Err(err),
    }
}

/// Packs straight RGBA8 cursor pixels (`src_w × src_h`) into a `dst_w × dst_h` little-endian
/// premultiplied `DRM_FORMAT_ARGB8888` (`[B, G, R, A]`) buffer with row stride `dst_pitch` bytes.
///
/// Pixels outside the bounded sprite area `(0..src_w, 0..src_h)` are guaranteed transparent
/// (`[0, 0, 0, 0]`).
/// Packs an already premultiplied little-endian `ARGB8888` (`[B, G, R, A]`) cursor sprite into a
/// zero-cleared KMS cursor dumb buffer.
fn pack_argb8888_premul_cursor(
    src_bgra: &[u8],
    src_w: u32,
    src_h: u32,
    dst: &mut [u8],
    dst_w: u32,
    dst_h: u32,
    dst_pitch: u32,
) -> Result<(), String> {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return Err("cursor dimensions must be non-zero".to_owned());
    }
    if src_w > dst_w || src_h > dst_h {
        return Err(format!(
            "cursor sprite ({src_w}x{src_h}) exceeds cursor buffer ({dst_w}x{dst_h})"
        ));
    }
    let min_pitch = dst_w
        .checked_mul(4)
        .ok_or_else(|| "cursor row pitch overflow".to_owned())?;
    if dst_pitch < min_pitch {
        return Err(format!(
            "cursor dumb buffer pitch ({dst_pitch}) is smaller than minimum ({min_pitch})"
        ));
    }
    let src_len = (src_w as usize)
        .checked_mul(src_h as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "cursor source size overflow".to_owned())?;
    if src_bgra.len() < src_len {
        return Err(format!(
            "cursor source ARGB8888 buffer too short: {} < {src_len}",
            src_bgra.len()
        ));
    }
    let dst_len = (dst_pitch as usize)
        .checked_mul(dst_h as usize)
        .ok_or_else(|| "cursor destination size overflow".to_owned())?;
    if dst.len() < dst_len {
        return Err(format!(
            "cursor destination buffer too short: {} < {dst_len}",
            dst.len()
        ));
    }

    dst[..dst_len].fill(0);

    let src_stride = (src_w as usize) * 4;
    let dst_stride = dst_pitch as usize;
    for y in 0..(src_h as usize) {
        let src_row = &src_bgra[y * src_stride..(y + 1) * src_stride];
        let dst_row = &mut dst[y * dst_stride..y * dst_stride + src_stride];
        dst_row.copy_from_slice(src_row);
    }
    Ok(())
}

/// Packs straight-alpha `RGBA8` pixels into a zero-cleared premultiplied `ARGB8888` cursor buffer
/// (retained for unit tests).
#[cfg(test)]
fn pack_rgba_to_argb8888_cursor(
    src_rgba: &[u8],
    src_w: u32,
    src_h: u32,
    dst: &mut [u8],
    dst_w: u32,
    dst_h: u32,
    dst_pitch: u32,
) -> Result<(), String> {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return Err("cursor dimensions must be non-zero".to_owned());
    }
    if src_w > dst_w || src_h > dst_h {
        return Err(format!(
            "cursor sprite ({src_w}x{src_h}) exceeds cursor buffer ({dst_w}x{dst_h})"
        ));
    }
    let min_pitch = dst_w
        .checked_mul(4)
        .ok_or_else(|| "cursor row pitch overflow".to_owned())?;
    if dst_pitch < min_pitch {
        return Err(format!(
            "cursor dumb buffer pitch ({dst_pitch}) is smaller than minimum ({min_pitch})"
        ));
    }
    let src_len = (src_w as usize)
        .checked_mul(src_h as usize)
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| "cursor source size overflow".to_owned())?;
    if src_rgba.len() < src_len {
        return Err(format!(
            "cursor source RGBA buffer too short: {} < {src_len}",
            src_rgba.len()
        ));
    }
    let dst_len = (dst_pitch as usize)
        .checked_mul(dst_h as usize)
        .ok_or_else(|| "cursor destination size overflow".to_owned())?;
    if dst.len() < dst_len {
        return Err(format!(
            "cursor destination buffer too short: {} < {dst_len}",
            dst.len()
        ));
    }

    dst[..dst_len].fill(0);

    let src_stride = (src_w as usize) * 4;
    let dst_stride = dst_pitch as usize;
    for y in 0..(src_h as usize) {
        let src_row = &src_rgba[y * src_stride..(y + 1) * src_stride];
        let dst_row = &mut dst[y * dst_stride..y * dst_stride + src_stride];
        for x in 0..(src_w as usize) {
            let offset = x * 4;
            let r = src_row[offset];
            let g = src_row[offset + 1];
            let b = src_row[offset + 2];
            let a = src_row[offset + 3];
            let pr = ((u16::from(r) * u16::from(a) + 127) / 255) as u8;
            let pg = ((u16::from(g) * u16::from(a) + 127) / 255) as u8;
            let pb = ((u16::from(b) * u16::from(a) + 127) / 255) as u8;
            dst_row[offset] = pb;
            dst_row[offset + 1] = pg;
            dst_row[offset + 2] = pr;
            dst_row[offset + 3] = a;
        }
    }
    Ok(())
}

fn classify_cursor_status(
    status: &CursorImageStatus,
    force_default_cursor: bool,
    pointer_locked: bool,
    named_spec: Option<(u32, u32, i32, i32)>,
    surface_info: Option<(u32, u32, i32, i32, bool, bool)>,
) -> HardwareCursorSource {
    let default_dims = (
        u32::try_from(CURSOR_WIDTH.max(1)).unwrap_or(16),
        u32::try_from(CURSOR_HEIGHT.max(1)).unwrap_or(22),
        0,
        0,
    );
    if force_default_cursor {
        let (width, height, hotspot_x, hotspot_y) = named_spec.unwrap_or(default_dims);
        return HardwareCursorSource::DefaultOrNamed {
            width,
            height,
            hotspot_x,
            hotspot_y,
        };
    }
    if pointer_locked {
        return HardwareCursorSource::Hidden;
    }
    match status {
        CursorImageStatus::Hidden => HardwareCursorSource::Hidden,
        CursorImageStatus::Named(_) => {
            let (width, height, hotspot_x, hotspot_y) = named_spec.unwrap_or(default_dims);
            HardwareCursorSource::DefaultOrNamed {
                width,
                height,
                hotspot_x,
                hotspot_y,
            }
        }
        CursorImageStatus::Surface(_) => match surface_info {
            Some((width, height, hotspot_x, hotspot_y, is_argb8888, can_upload_to_dumb)) => {
                HardwareCursorSource::Surface {
                    width,
                    height,
                    hotspot_x,
                    hotspot_y,
                    is_argb8888,
                    can_upload_to_dumb,
                }
            }
            None => HardwareCursorSource::Surface {
                width: 0,
                height: 0,
                hotspot_x: 0,
                hotspot_y: 0,
                is_argb8888: false,
                can_upload_to_dumb: false,
            },
        },
    }
}

fn plan_hardware_cursor(
    caps: &HardwareCursorCaps,
    available: bool,
    source: HardwareCursorSource,
    pointer_pos: (i32, i32),
) -> HardwareCursorPlan {
    match source {
        HardwareCursorSource::Hidden => HardwareCursorPlan::HideHardware,
        HardwareCursorSource::DefaultOrNamed {
            width,
            height,
            hotspot_x,
            hotspot_y,
        } => {
            if !available {
                return HardwareCursorPlan::FallbackSoftware;
            }
            let candidate = HardwareCursorCandidate {
                width,
                height,
                hotspot_x,
                hotspot_y,
                x: pointer_pos.0,
                y: pointer_pos.1,
                visible: true,
                is_argb8888: true,
            };
            if evaluate_hardware_cursor(caps, &candidate) {
                HardwareCursorPlan::UseHardware {
                    x: pointer_pos.0,
                    y: pointer_pos.1,
                    hotspot_x,
                    hotspot_y,
                }
            } else {
                HardwareCursorPlan::FallbackSoftware
            }
        }
        HardwareCursorSource::Surface {
            width,
            height,
            hotspot_x,
            hotspot_y,
            is_argb8888,
            can_upload_to_dumb,
        } => {
            if !available || !can_upload_to_dumb {
                return HardwareCursorPlan::FallbackSoftware;
            }
            let candidate = HardwareCursorCandidate {
                width,
                height,
                hotspot_x,
                hotspot_y,
                x: pointer_pos.0,
                y: pointer_pos.1,
                visible: true,
                is_argb8888,
            };
            if evaluate_hardware_cursor(caps, &candidate) {
                HardwareCursorPlan::UseHardware {
                    x: pointer_pos.0,
                    y: pointer_pos.1,
                    hotspot_x,
                    hotspot_y,
                }
            } else {
                HardwareCursorPlan::FallbackSoftware
            }
        }
    }
}

fn inspect_cursor_surface_spec(surface: &WlSurface) -> Option<(u32, u32, i32, i32, bool, bool)> {
    if !surface.alive() {
        return None;
    }
    let hotspot = with_states(surface, |states| {
        states
            .data_map
            .get::<CursorImageSurfaceData>()
            .map(|data| data.lock().map(|g| g.hotspot).unwrap_or_default())
            .unwrap_or_default()
    });
    let size =
        with_renderer_surface_state(surface, |rs| rs.surface_size().or_else(|| rs.buffer_size()))
            .flatten()?;
    let width = u32::try_from(size.w.max(0)).unwrap_or(0);
    let height = u32::try_from(size.h.max(0)).unwrap_or(0);
    // Custom Wayland client cursor surfaces (which may use DMA-BUF, subsurfaces, or client SHM
    // mappings) transparently fall back to software compositing in `StageBSceneHost` so `drm.rs`
    // stays 100% safe Rust without raw SHM pointer reads.
    Some((width, height, hotspot.x, hotspot.y, true, false))
}

#[expect(
    deprecated,
    reason = "legacy non-atomic KMS fallback when the DRM driver does not expose atomic cursor planes"
)]
fn legacy_set_cursor2(
    drm_fd: &DrmDeviceFd,
    crtc: crtc::Handle,
    buffer: &DumbBuffer,
    hotspot: (i32, i32),
) -> std::io::Result<()> {
    ControlDevice::set_cursor2(drm_fd, crtc, Some(buffer), hotspot)
}

#[expect(
    deprecated,
    reason = "legacy non-atomic KMS fallback when the DRM driver does not expose atomic cursor planes"
)]
fn legacy_move_cursor(
    drm_fd: &DrmDeviceFd,
    crtc: crtc::Handle,
    pos: (i32, i32),
) -> std::io::Result<()> {
    ControlDevice::move_cursor(drm_fd, crtc, pos)
}

#[expect(
    deprecated,
    reason = "legacy non-atomic KMS fallback when the DRM driver does not expose atomic cursor planes"
)]
fn legacy_clear_cursor(drm_fd: &DrmDeviceFd, crtc: crtc::Handle) -> std::io::Result<()> {
    ControlDevice::set_cursor2(drm_fd, crtc, Option::<&DumbBuffer>::None, (0, 0))
}

/// Cheap O(N) pre-check before running full Direct Scanout evaluation for `output_id`: returns
/// `true` only when at least one window on `output_id`'s active workspace covers `logical_rect`
/// and no global compositor mode (overview, workspace slide, active grab) precludes scanout.
fn has_potential_direct_scanout_candidate_for_output(
    state: &KylverState,
    output_id: OutputId,
    logical_rect: Rect,
) -> bool {
    if state.core.is_locked() {
        return false;
    }
    if state.core.is_overview_active()
        || state.reconciler.is_workspace_sliding()
        || state.core.active_grab().is_some()
    {
        return false;
    }
    if state.core.has_fullscreen_on_output(output_id) {
        return true;
    }
    state
        .core
        .windows_back_to_front_on_output(output_id)
        .into_iter()
        .any(|win| {
            let pose = state
                .visual_pose(win.id)
                .unwrap_or_else(|| win.desired_pose.clone());
            (pose.rect.x - logical_rect.x).abs() <= 2.0
                && (pose.rect.y - logical_rect.y).abs() <= 2.0
                && (pose.rect.width - logical_rect.width).abs() <= 2.0
                && (pose.rect.height - logical_rect.height).abs() <= 2.0
        })
}

fn panel_belongs_to_output_drm(
    panel: &ShellPanelRecord,
    state: &KylverState,
    output_id: OutputId,
) -> bool {
    if state.core.outputs().len() <= 1 {
        return true;
    }
    if let Some(pinned_id) = panel.output_id {
        return pinned_id == output_id;
    }
    match panel.output_name.as_deref() {
        Some(pname) => state
            .core
            .output(output_id)
            .is_some_and(|out| out.name == pname),
        None => state.core.focused_output() == output_id,
    }
}

/// Evaluates zero-copy primary + multi-plane KMS overlay scanout for `output_id` using real
/// per-output scale, physical transform, and CTM override status.
#[expect(
    clippy::too_many_arguments,
    reason = "per-output multi-plane scanout evaluator needs state, scene, panel host, output ID/rect, cursor ownership, output caps, and overlay plane caps"
)]
fn evaluate_drm_multi_plane_scanout(
    state: &KylverState,
    scene: &StageBSceneHost,
    panel_host: &MemfdPanelHost,
    output_id: OutputId,
    logical_rect: Rect,
    pointer_on_this_output: bool,
    caps: &OutputScanoutCaps,
    overlay_planes: &[OverlayPlaneCaps],
) -> MultiPlaneScanoutDecision {
    if state.core.is_locked() {
        return MultiPlaneScanoutDecision::Composite {
            reason: DirectScanoutFallbackReason::SessionLocked,
        };
    }

    let mut candidates = Vec::new();
    let mut blockers = Vec::new();
    let mut promotable_overlays = Vec::new();

    let has_fullscreen = state.core.has_fullscreen_on_output(output_id);
    let origin_x = logical_rect.x;
    let origin_y = logical_rect.y;

    if state.capture.has_work_due()
        || state.capture.is_recording()
        || state.has_active_image_copy_captures()
        || state.image_capture.has_in_flight_frames()
    {
        blockers.push(OverlayBlocker {
            kind: OverlayBlockerKind::CaptureInProgress,
            rect: caps.output_rect(),
            visible: true,
            blur_px: 0,
            opacity_u8: u8::MAX,
        });
    }

    if state.core.active_grab().is_some()
        || scene.has_active_crossfades()
        || state.core.is_overview_active()
        || state.reconciler.is_workspace_sliding()
    {
        blockers.push(OverlayBlocker {
            kind: OverlayBlockerKind::ActiveDragOrCrossfade,
            rect: Rect::default(),
            visible: true,
            blur_px: 0,
            opacity_u8: u8::MAX,
        });
    }

    for panel in state.shell.visible_panels_front_to_back() {
        if !panel_belongs_to_output_drm(panel, state, output_id) {
            continue;
        }
        let hidden_by_fullscreen =
            has_fullscreen && matches!(panel.layer, PanelLayer::Bar | PanelLayer::Top);
        let behind_windows = matches!(panel.layer, PanelLayer::Background | PanelLayer::Bottom);
        if hidden_by_fullscreen || behind_windows {
            continue;
        }
        let kind = classify_shell_panel_blocker(panel);
        let phys_rect = logical_to_physical_scanout_rect(panel_geometry_rect(panel), caps);
        // Visible Rune shell panels composite at full quad alpha (1.0) so foreground
        // text/icons/scrim stay rendered even when glass metadata reports `opacity_u8 == 0`
        // and `blur_px == 0`. Clamp blocker opacity to at least 1 so direct scanout never
        // bypasses a visible panel.
        let blocker_opacity = if panel.visible {
            panel.last_glass.opacity_u8.max(1)
        } else {
            panel.last_glass.opacity_u8
        };
        blockers.push(OverlayBlocker {
            kind,
            rect: phys_rect,
            visible: panel.visible,
            blur_px: panel.last_glass.blur_px,
            opacity_u8: blocker_opacity,
        });

        if panel.visible
            && matches!(
                kind,
                OverlayBlockerKind::HudOrOsd | OverlayBlockerKind::NotificationToast
            )
        {
            let exported = panel_host
                .panel(panel.id)
                .and_then(MemfdPanelSurface::exported_dmabuf);
            let (has_dmabuf, format) = match exported {
                Some(dmabuf) => (
                    true,
                    ScanoutFormatModifier::new(dmabuf.fourcc, dmabuf.modifier),
                ),
                None => (false, ScanoutFormatModifier::new(0, DRM_FORMAT_MOD_INVALID)),
            };
            promotable_overlays.push(OverlayPromotionCandidate {
                panel_id: panel.id.0,
                kind,
                rect: phys_rect,
                blur_px: panel.last_glass.blur_px,
                opacity_u8: blocker_opacity,
                format,
                has_dmabuf,
            });
        }
    }

    for or_win in &state.override_redirect_windows {
        if !or_win.alive() || !override_redirect_belongs_to_output(state, or_win, output_id) {
            continue;
        }
        let geo = state.x11_surface_logical_rect(or_win);
        if geo.width > 0.0 && geo.height > 0.0 {
            let local_rect = Rect::new(geo.x - origin_x, geo.y - origin_y, geo.width, geo.height);
            blockers.push(OverlayBlocker {
                kind: OverlayBlockerKind::ShellPanel,
                rect: logical_to_physical_scanout_rect(local_rect, caps),
                visible: true,
                blur_px: 0,
                opacity_u8: u8::MAX,
            });
        }
    }

    if !state.core.is_locked() {
        let multi_output = state.core.outputs().len() > 1;
        let ime_popups = if multi_output {
            state.ime.visible_popups_for_output(output_id)
        } else {
            state.ime.visible_popups()
        };
        for popup in ime_popups {
            let popup_size = resolve_committed_surface_size(
                popup.surface.wl_surface(),
                state.track_renderer_buffers,
                None,
            );
            let (w, h) = popup_size.map_or((1, 1), |sz| (sz.width.max(1), sz.height.max(1)));
            let local_rect = Rect::new(
                popup.origin.x as f32,
                popup.origin.y as f32,
                w as f32,
                h as f32,
            );
            blockers.push(OverlayBlocker {
                kind: OverlayBlockerKind::ShellPanel,
                rect: logical_to_physical_scanout_rect(local_rect, caps),
                visible: true,
                blur_px: 0,
                opacity_u8: u8::MAX,
            });
        }
    }

    if pointer_on_this_output {
        let force_default_cursor = state.shell.has_visible_overlay_or_launcher();
        let cursor_hidden = !force_default_cursor
            && (state.is_pointer_locked()
                || matches!(state.cursor_status, CursorImageStatus::Hidden));
        if !cursor_hidden {
            let local_cursor = Rect::new(
                state.pointer_location.x as f32 - origin_x,
                state.pointer_location.y as f32 - origin_y,
                CURSOR_WIDTH as f32,
                CURSOR_HEIGHT as f32,
            );
            blockers.push(OverlayBlocker {
                kind: OverlayBlockerKind::SoftwareCursor,
                rect: logical_to_physical_scanout_rect(local_cursor, caps),
                visible: true,
                blur_px: 0,
                opacity_u8: u8::MAX,
            });
        }
    }

    if state.last_visual_bell().is_some() && state.visual_bell_alpha(Instant::now()) > 0.0 {
        blockers.push(OverlayBlocker {
            kind: OverlayBlockerKind::BackdropScrim,
            rect: caps.output_rect(),
            visible: true,
            blur_px: 0,
            opacity_u8: u8::MAX,
        });
    }

    let mut ordered: Vec<(WindowId, WindowPose)> = state
        .core
        .windows_back_to_front_on_output(output_id)
        .into_iter()
        .map(|win| {
            let pose = state
                .visual_pose(win.id)
                .unwrap_or_else(|| win.desired_pose.clone());
            (win.id, pose)
        })
        .collect();
    ordered.sort_by_key(|(id, pose)| (state.effective_modal_z_index(*id, pose.z_index), *id));

    let mut pushed_modal_blocker = false;
    for (win_id, pose) in ordered {
        if !pushed_modal_blocker
            && (state.has_active_modal_child(win_id) || state.modal_windows.contains(&win_id))
        {
            blockers.push(OverlayBlocker {
                kind: OverlayBlockerKind::BackdropScrim,
                rect: caps.output_rect(),
                visible: true,
                blur_px: 0,
                opacity_u8: u8::MAX,
            });
            pushed_modal_blocker = true;
        }
        let Some(managed) = state.windows.get(&win_id) else {
            continue;
        };
        let Some(wl_surface) = managed.wl_surface() else {
            continue;
        };
        let Some(info) = inspect_surface_scanout_info(&wl_surface) else {
            continue;
        };
        let Some(buffer_id) = state.lookup_client_buffer_id(&info.wl_buffer) else {
            continue;
        };
        let ssd_spec =
            build_ssd_window_spec_with_policy(state, win_id, None, scene.ssd_negotiation());
        let has_ssd = ssd_spec.is_some_and(|spec| spec.style != DecorationStyle::None);
        let has_popups = match managed {
            ManagedWindow::Wayland(toplevel) => {
                PopupManager::popups_for_surface(toplevel.wl_surface())
                    .next()
                    .is_some()
            }
            ManagedWindow::X11(_) => false,
        };
        let has_subsurfaces = surface_has_subsurfaces(&wl_surface);
        let has_animation = scene.has_active_crossfades()
            || state.core.grabbed_window() == Some(win_id)
            || state.core.window(win_id).is_some_and(|w| {
                let dp = &w.desired_pose;
                (dp.rect.x - pose.rect.x).abs() > 0.5
                    || (dp.rect.y - pose.rect.y).abs() > 0.5
                    || (dp.rect.width - pose.rect.width).abs() > 0.5
                    || (dp.rect.height - pose.rect.height).abs() > 0.5
            });
        let requires_explicit_sync = surface_sync_points(&wl_surface).acquire_point.is_some();
        let local_rect = Rect::new(
            pose.rect.x - origin_x,
            pose.rect.y - origin_y,
            pose.rect.width,
            pose.rect.height,
        );

        candidates.push(ScanoutCandidateSurface {
            window_id: win_id,
            buffer_id: buffer_id.0,
            rect: logical_to_physical_scanout_rect(local_rect, caps),
            scale: pose.scale,
            rotation: pose.rotation,
            opacity: pose.opacity,
            is_opaque: info.is_opaque,
            fourcc: info.fourcc,
            modifier: info.modifier,
            buffer_transform: info.buffer_transform,
            has_ssd,
            has_subsurfaces_or_popups: has_popups || has_subsurfaces,
            has_active_animation_or_crossfade: has_animation,
            requires_explicit_sync,
            wants_async_flip: surface_wants_async_flip(&wl_surface),
        });
    }

    evaluate_multi_plane_scanout(
        caps,
        overlay_planes,
        &candidates,
        &blockers,
        &promotable_overlays,
    )
}

fn classify_shell_panel_blocker(panel: &ShellPanelRecord) -> OverlayBlockerKind {
    match panel.panel_key.as_str() {
        CAPTURE_OVERLAY_PANEL_KEY | CAPTURE_HUD_PANEL_KEY => OverlayBlockerKind::CaptureOverlay,
        _ => match panel.role {
            PanelRole::Notification => OverlayBlockerKind::NotificationToast,
            PanelRole::Hud => OverlayBlockerKind::HudOrOsd,
            PanelRole::Modal => OverlayBlockerKind::BackdropScrim,
            _ => OverlayBlockerKind::ShellPanel,
        },
    }
}

fn panel_geometry_rect(panel: &ShellPanelRecord) -> Rect {
    Rect::new(
        panel.geometry.x as f32,
        panel.geometry.y as f32,
        panel.geometry.width as f32,
        panel.geometry.height as f32,
    )
}

fn scale_rect(rect: Rect, scale: f32) -> Rect {
    Rect::new(
        rect.x * scale,
        rect.y * scale,
        rect.width * scale,
        rect.height * scale,
    )
}

fn logical_to_physical_scanout_rect(local_rect: Rect, caps: &OutputScanoutCaps) -> Rect {
    let scale = if caps.scale.is_finite() && caps.scale > 0.0 {
        caps.scale
    } else {
        1.0
    };
    let scaled = scale_rect(local_rect, scale);
    let pw = caps.output_size.width.max(0) as f32;
    let ph = caps.output_size.height.max(0) as f32;

    match caps.transform {
        OutputTransform::Normal => scaled,
        OutputTransform::Rotate90 => Rect::new(
            scaled.y,
            ph - scaled.x - scaled.width,
            scaled.height,
            scaled.width,
        ),
        OutputTransform::Rotate180 => Rect::new(
            pw - scaled.x - scaled.width,
            ph - scaled.y - scaled.height,
            scaled.width,
            scaled.height,
        ),
        OutputTransform::Rotate270 => Rect::new(
            pw - scaled.y - scaled.height,
            scaled.x,
            scaled.height,
            scaled.width,
        ),
        OutputTransform::Flipped => Rect::new(
            pw - scaled.x - scaled.width,
            scaled.y,
            scaled.width,
            scaled.height,
        ),
        OutputTransform::Flipped90 => Rect::new(scaled.y, scaled.x, scaled.height, scaled.width),
        OutputTransform::Flipped180 => Rect::new(
            scaled.x,
            ph - scaled.y - scaled.height,
            scaled.width,
            scaled.height,
        ),
        OutputTransform::Flipped270 => Rect::new(
            pw - scaled.y - scaled.height,
            ph - scaled.x - scaled.width,
            scaled.height,
            scaled.width,
        ),
    }
}

fn rect_to_physical_i32(rect: Rect) -> Option<Rectangle<i32, smithay::utils::Physical>> {
    if !(rect.x.is_finite()
        && rect.y.is_finite()
        && rect.width.is_finite()
        && rect.height.is_finite())
    {
        return None;
    }
    let w = rect.width.round() as i32;
    let h = rect.height.round() as i32;
    if w <= 0 || h <= 0 {
        return None;
    }
    Some(Rectangle::new(
        (rect.x.round() as i32, rect.y.round() as i32).into(),
        (w, h).into(),
    ))
}

struct SurfaceScanoutInfo {
    wl_buffer: WlBuffer,
    fourcc: u32,
    modifier: u64,
    buffer_transform: OutputTransform,
    is_opaque: bool,
}

fn inspect_surface_scanout_info(surface: &WlSurface) -> Option<SurfaceScanoutInfo> {
    let (wl_buffer, buffer_transform, is_opaque) = if let Some(Some(info)) =
        with_renderer_surface_state(surface, |rs| {
            let buffer = rs.buffer()?;
            let wl_buffer: WlBuffer = (**buffer).clone();
            let dst = rs.surface_size().or_else(|| rs.buffer_size())?;
            let is_opaque = rs.opaque_regions().is_some_and(|regions| {
                regions
                    .iter()
                    .any(|r| r.loc.x <= 0 && r.loc.y <= 0 && r.size.w >= dst.w && r.size.h >= dst.h)
            });
            Some((
                wl_buffer,
                map_smithay_transform(rs.buffer_transform()),
                is_opaque,
            ))
        }) {
        info
    } else {
        with_states(surface, |states| {
            let mut guard = states.cached_state.get::<SurfaceAttributes>();
            let attrs = guard.current();
            let BufferAssignment::NewBuffer(ref wl_buffer) = *attrs.buffer.as_ref()? else {
                return None;
            };
            Some((
                wl_buffer.clone(),
                map_smithay_transform(attrs.buffer_transform.into()),
                false,
            ))
        })?
    };

    let dmabuf = get_dmabuf(&wl_buffer).ok()?;
    let fmt = dmabuf.format();
    let fourcc = fmt.code as u32;
    let modifier = u64::from(fmt.modifier);
    let format_opaque = fourcc_to_client_format(fourcc).is_some_and(|f| f.is_opaque);
    Some(SurfaceScanoutInfo {
        wl_buffer,
        fourcc,
        modifier,
        buffer_transform,
        is_opaque: is_opaque || format_opaque,
    })
}

const fn map_smithay_transform(transform: Transform) -> OutputTransform {
    match transform {
        Transform::Normal => OutputTransform::Normal,
        Transform::_90 => OutputTransform::Rotate90,
        Transform::_180 => OutputTransform::Rotate180,
        Transform::_270 => OutputTransform::Rotate270,
        Transform::Flipped => OutputTransform::Flipped,
        Transform::Flipped90 => OutputTransform::Flipped90,
        Transform::Flipped180 => OutputTransform::Flipped180,
        Transform::Flipped270 => OutputTransform::Flipped270,
    }
}

fn surface_has_subsurfaces(root: &WlSurface) -> bool {
    let root_id = root.id();
    let found = Cell::new(false);
    with_surface_tree_downward(
        root,
        (),
        |_, _, ()| TraversalAction::DoChildren(()),
        |surf, _, ()| {
            if surf.id() != root_id {
                found.set(true);
            }
        },
        |_, _, ()| !found.get(),
    );
    found.get()
}

fn ensure_panel_overlay_framebuffer(
    drm_fd: &DrmDeviceFd,
    gbm: &GbmDevice<DrmDeviceFd>,
    render_node: DrmNode,
    panel_host: &MemfdPanelHost,
    cache: &mut HashMap<PanelId, CachedOverlayFb>,
    panel_id: PanelId,
) -> Option<(Arc<GbmFramebuffer>, u32, u32)> {
    let panel = panel_host.panel(panel_id)?;
    let generation = panel.target_generation();
    if let Some(cached) = cache.get(&panel_id)
        && cached.target_generation == generation
    {
        return Some((Arc::clone(&cached.fb), cached.width, cached.height));
    }

    let exported = panel.exported_dmabuf()?;
    let dmabuf = smithay_dmabuf_from_exported(exported, render_node)?;
    let gbm_fb = framebuffer_from_dmabuf(drm_fd, gbm, &dmabuf, false, true).ok()?;
    let fb_arc = Arc::new(gbm_fb);
    cache.insert(
        panel_id,
        CachedOverlayFb {
            target_generation: generation,
            fb: Arc::clone(&fb_arc),
            width: exported.width,
            height: exported.height,
        },
    );
    Some((fb_arc, exported.width, exported.height))
}

fn smithay_dmabuf_from_exported(exported: &ExportedDmabuf, node: DrmNode) -> Option<Dmabuf> {
    let fourcc = Fourcc::try_from(exported.fourcc).ok()?;
    let modifier = Modifier::from(exported.modifier);
    let w = i32::try_from(exported.width).ok()?;
    let h = i32::try_from(exported.height).ok()?;
    if w <= 0 || h <= 0 {
        return None;
    }
    let dup_fd = fcntl_dupfd_cloexec(&exported.fd, 0).ok()?;
    let mut builder = Dmabuf::builder((w, h), fourcc, modifier, DmabufFlags::empty());
    builder.set_node(node);
    if !builder.add_plane(dup_fd, 0, exported.offset, exported.stride) {
        return None;
    }
    builder.build()
}

fn extract_committed_wayland_buffer(
    surface: &WlSurface,
) -> Option<(WlBuffer, Option<RendererBuffer>)> {
    if let Some(Some(pair)) = with_renderer_surface_state(surface, |rs| {
        let held = rs.buffer()?.clone();
        let wl_buf: WlBuffer = (*held).clone();
        Some((wl_buf, Some(held)))
    }) {
        return Some(pair);
    }

    with_states(surface, |states| {
        let mut guard = states.cached_state.get::<SurfaceAttributes>();
        let attrs = guard.current();
        let BufferAssignment::NewBuffer(ref wl_buf) = *attrs.buffer.as_ref()? else {
            return None;
        };
        Some((wl_buf.clone(), None))
    })
}

fn collect_primary_plane_formats(plane_info: &PlaneInfo) -> Vec<ScanoutFormatModifier> {
    plane_info
        .formats
        .iter()
        .map(|fmt| ScanoutFormatModifier::new(fmt.code as u32, u64::from(fmt.modifier)))
        .collect()
}

/// Returns `true` if `fourcc` carries an alpha channel suitable for KMS overlay blending.
const fn fourcc_has_alpha(fourcc: u32) -> bool {
    matches!(
        fourcc,
        DRM_FORMAT_ARGB8888 | DRM_FORMAT_ABGR8888 | DRM_FORMAT_ARGB2101010 | DRM_FORMAT_ABGR2101010
    )
}

/// Builds an [`OverlayPlaneCaps`] descriptor from a plane's index and supported DRM formats.
fn build_overlay_plane_caps(
    plane_index: usize,
    formats: Vec<ScanoutFormatModifier>,
) -> OverlayPlaneCaps {
    let supports_alpha = formats.iter().any(|fmt| {
        fourcc_has_alpha(fmt.fourcc)
            || Fourcc::try_from(fmt.fourcc).is_ok_and(|code| {
                matches!(
                    code,
                    Fourcc::Argb8888
                        | Fourcc::Abgr8888
                        | Fourcc::Rgba8888
                        | Fourcc::Bgra8888
                        | Fourcc::Argb2101010
                        | Fourcc::Abgr2101010
                        | Fourcc::Rgba1010102
                        | Fourcc::Bgra1010102
                        | Fourcc::Argb16161616f
                        | Fourcc::Abgr16161616f
                )
            })
    });
    OverlayPlaneCaps {
        plane_index,
        formats,
        supports_alpha,
    }
}

/// Extracts hardware overlay plane handles and [`OverlayPlaneCaps`] from `DrmSurface::planes().overlay`.
fn extract_overlay_planes(planes: &[PlaneInfo]) -> (Vec<plane::Handle>, Vec<OverlayPlaneCaps>) {
    let mut handles = Vec::with_capacity(planes.len());
    let mut caps = Vec::with_capacity(planes.len());
    for (idx, plane_info) in planes.iter().enumerate() {
        let formats = collect_primary_plane_formats(plane_info);
        handles.push(plane_info.handle);
        caps.push(build_overlay_plane_caps(idx, formats));
    }
    (handles, caps)
}

fn query_primary_plane_in_fence_support(drm_surface: &DrmSurface) -> bool {
    if drm_surface.is_legacy() {
        return false;
    }
    let has_syncobj_cap = drm_surface
        .get_driver_capability(DriverCapability::SyncObj)
        .is_ok_and(|val| val != 0);
    if !has_syncobj_cap {
        return false;
    }
    let Ok(props) = drm_surface.get_properties(drm_surface.plane()) else {
        return false;
    };
    let (prop_handles, _) = props.as_props_and_values();
    prop_handles.iter().any(|&handle| {
        drm_surface
            .get_property(handle)
            .ok()
            .and_then(|info| info.name().to_str().ok().map(str::to_owned))
            .is_some_and(|name| name == "IN_FENCE_FD")
    })
}

/// Probes whether `plane` exposes a mutable DRM `"rotation"` bitmask property for hardware KMS
/// plane rotation.
///
/// Legacy KMS surfaces and planes lacking a mutable `"rotation"` bitmask property return only
/// `[OutputTransform::Normal]` so callers fall back to pre-rotating in [`StageBSceneHost`] or
/// [`CursorSprite::transformed`] instead of triggering Smithay's `Error::UnknownProperty`.
fn query_plane_supported_transforms(
    drm_surface: &DrmSurface,
    plane: plane::Handle,
) -> Vec<OutputTransform> {
    if drm_surface.is_legacy() {
        return vec![OutputTransform::Normal];
    }
    let Ok(props) = drm_surface.get_properties(plane) else {
        return vec![OutputTransform::Normal];
    };
    let (prop_handles, _) = props.as_props_and_values();
    let has_rotation = prop_handles.iter().any(|&handle| {
        drm_surface.get_property(handle).ok().is_some_and(|info| {
            info.name().to_bytes() == b"rotation"
                && info.mutable()
                && matches!(info.value_type(), property::ValueType::Bitmask)
        })
    });
    if has_rotation {
        vec![
            OutputTransform::Normal,
            OutputTransform::Rotate90,
            OutputTransform::Rotate180,
            OutputTransform::Rotate270,
        ]
    } else {
        vec![OutputTransform::Normal]
    }
}

/// Extracts a Smithay-free [`DrmNodeId`] (`major`, `minor`) from a Smithay [`DrmNode`].
fn drm_node_id_from_drm_node(node: DrmNode) -> DrmNodeId {
    DrmNodeId::new(i64::from(node.major()), i64::from(node.minor()))
}

/// Extracts a Smithay-free [`DrmNodeId`] (`major`, `minor`) from a raw Linux `dev_t` (`st_rdev`).
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "pure helper kept alongside drm_node_id_from_drm_node for rdev-based probing and unit tests"
    )
)]
fn drm_node_id_from_rdev(dev_id: u64) -> DrmNodeId {
    DrmNodeId::new(i64::from(dev_major(dev_id)), i64::from(dev_minor(dev_id)))
}

/// Returns the opaque counterpart of an alpha DRM FourCC (e.g. `AR24 -> XR24`, `AB24 -> XB24`).
const fn opaque_fourcc(fourcc: Fourcc) -> Fourcc {
    match fourcc {
        Fourcc::Argb8888 => Fourcc::Xrgb8888,
        Fourcc::Abgr8888 => Fourcc::Xbgr8888,
        other => other,
    }
}

/// Returns the pair of DRM FourCCs sharing the same underlying Vulkan 8-bit format (`B8G8R8A8` or
/// `R8G8B8A8`).
const fn fourcc_family_codes(fourcc: Fourcc) -> [u32; 2] {
    match fourcc {
        Fourcc::Argb8888 | Fourcc::Xrgb8888 => [DRM_FORMAT_XRGB8888, DRM_FORMAT_ARGB8888],
        Fourcc::Abgr8888 | Fourcc::Xbgr8888 => [DRM_FORMAT_XBGR8888, DRM_FORMAT_ABGR8888],
        other => [other as u32, other as u32],
    }
}

/// Linux DRM format modifier vendor prefix for Intel (`DRM_FORMAT_MOD_VENDOR_INTEL`).
const DRM_FORMAT_MOD_VENDOR_INTEL: u64 = 0x01;

/// Encodes an Intel DRM format modifier (`fourcc_mod_code(INTEL, val)` from `drm_fourcc.h`).
const fn intel_drm_modifier(val: u64) -> u64 {
    (DRM_FORMAT_MOD_VENDOR_INTEL << 56) | (val & 0x00ff_ffff_ffff_ffff)
}

const I915_FORMAT_MOD_Y_TILED_CCS: u64 = intel_drm_modifier(4);
const I915_FORMAT_MOD_YF_TILED_CCS: u64 = intel_drm_modifier(5);
const I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS: u64 = intel_drm_modifier(6);
const I915_FORMAT_MOD_Y_TILED_GEN12_MC_CCS: u64 = intel_drm_modifier(7);
const I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS_CC: u64 = intel_drm_modifier(8);
const I915_FORMAT_MOD_4_TILED_DG2_RC_CCS: u64 = intel_drm_modifier(10);
const I915_FORMAT_MOD_4_TILED_DG2_MC_CCS: u64 = intel_drm_modifier(11);
const I915_FORMAT_MOD_4_TILED_DG2_RC_CCS_CC: u64 = intel_drm_modifier(12);
const I915_FORMAT_MOD_4_TILED_MTL_RC_CCS: u64 = intel_drm_modifier(13);
const I915_FORMAT_MOD_4_TILED_MTL_MC_CCS: u64 = intel_drm_modifier(14);
const I915_FORMAT_MOD_4_TILED_MTL_RC_CCS_CC: u64 = intel_drm_modifier(15);
const I915_FORMAT_MOD_4_TILED_LNL_CCS: u64 = intel_drm_modifier(16);
const I915_FORMAT_MOD_4_TILED_BMG_CCS: u64 = intel_drm_modifier(17);

/// Returns `true` if `modifier` is an Intel i915/Xe Color Control Surface (CCS) compressed DRM
/// format modifier.
///
/// Intel CCS modifiers consume extra display-engine bandwidth and DDB blocks; allocating
/// compositor scanout swapchains with CCS can starve multi-monitor setups and leave a third
/// monitor black on Intel iGPUs (matching upstream niri `e261b641`).
///
/// `drm-fourcc 2.2.0` only defines named `Modifier` variants for `I915_y_tiled_ccs`,
/// `I915_y_tiled_gen12_rc_ccs`, and `I915_y_tiled_gen12_mc_ccs`, mapping newer Gen12+/DG2/MTL/
/// LNL/BMG CCS codes to `Modifier::Unrecognized(u64)`. Matching the canonical `drm_fourcc.h`
/// `u64` codes covers every Intel CCS modifier while preserving non-CCS Intel tiling modifiers
/// (`X_TILED`, `Y_TILED`, `Yf_TILED`, `4_TILED`), other vendors (AMD/NVIDIA/etc.), and `LINEAR`.
const fn is_intel_ccs_modifier(modifier: u64) -> bool {
    matches!(
        modifier,
        I915_FORMAT_MOD_Y_TILED_CCS
            | I915_FORMAT_MOD_YF_TILED_CCS
            | I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS
            | I915_FORMAT_MOD_Y_TILED_GEN12_MC_CCS
            | I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS_CC
            | I915_FORMAT_MOD_4_TILED_DG2_RC_CCS
            | I915_FORMAT_MOD_4_TILED_DG2_MC_CCS
            | I915_FORMAT_MOD_4_TILED_DG2_RC_CCS_CC
            | I915_FORMAT_MOD_4_TILED_MTL_RC_CCS
            | I915_FORMAT_MOD_4_TILED_MTL_MC_CCS
            | I915_FORMAT_MOD_4_TILED_MTL_RC_CCS_CC
            | I915_FORMAT_MOD_4_TILED_LNL_CCS
            | I915_FORMAT_MOD_4_TILED_BMG_CCS
    )
}

/// Pure DRM/GBM scanout swapchain format and modifier negotiation across KMS primary plane
/// capabilities and Vulkan renderable `(fourcc, modifier)` pairs.
///
/// Excludes Intel i915/Xe CCS compressed modifiers from the preferred scanout swapchain set so
/// multi-monitor Intel iGPU setups do not exhaust display-engine bandwidth; falls back to CCS
/// modifiers only in the degenerate case where no preferred FourCC shares any non-CCS modifier.
fn negotiate_scanout_format(
    primary_plane_formats: &[ScanoutFormatModifier],
    vulkan_modifiers: &[DrmFormatModifier],
    supports_dmabuf_export: bool,
) -> ScanoutFormatSelection {
    if !supports_dmabuf_export {
        for fourcc in PREFERRED_SCANOUT_FOURCCS {
            let code = fourcc as u32;
            let opaque_code = opaque_fourcc(fourcc) as u32;
            let exact = primary_plane_formats.iter().any(|f| f.fourcc == code);
            let opaque_match = primary_plane_formats
                .iter()
                .any(|f| f.fourcc == opaque_code);
            if exact || opaque_match {
                return ScanoutFormatSelection {
                    fourcc,
                    modifiers: vec![Modifier::Linear, Modifier::Invalid],
                    use_opaque: !exact,
                };
            }
        }
        return ScanoutFormatSelection {
            fourcc: Fourcc::Xrgb8888,
            modifiers: vec![Modifier::Linear, Modifier::Invalid],
            use_opaque: false,
        };
    }

    let mut ccs_only_fallback: Option<ScanoutFormatSelection> = None;

    for fourcc in PREFERRED_SCANOUT_FOURCCS {
        let code = fourcc as u32;
        let opaque_code = opaque_fourcc(fourcc) as u32;
        let family = fourcc_family_codes(fourcc);

        let exact_plane_supported = primary_plane_formats.iter().any(|f| f.fourcc == code);
        let plane_mods: Vec<u64> = {
            let mut mods = Vec::new();
            for f in primary_plane_formats {
                if (f.fourcc == code || f.fourcc == opaque_code) && !mods.contains(&f.modifier) {
                    mods.push(f.modifier);
                }
            }
            mods
        };
        if plane_mods.is_empty() {
            continue;
        }

        let vk_renderable_mods: Vec<u64> = {
            let mut mods = Vec::new();
            for f in vulkan_modifiers {
                if f.renderable && family.contains(&f.fourcc) && !mods.contains(&f.modifier) {
                    mods.push(f.modifier);
                }
            }
            mods
        };
        if vk_renderable_mods.is_empty() {
            continue;
        }

        let mut intersected: Vec<u64> = plane_mods
            .iter()
            .copied()
            .filter(|m| vk_renderable_mods.contains(m))
            .collect();

        // Special case matching Smithay's GbmBufferedSurface: if one side only exposes implicit
        // `DRM_FORMAT_MOD_INVALID` and the other supports explicit `DRM_FORMAT_MOD_LINEAR`, allow
        // implicit GBM allocation.
        if intersected.is_empty() {
            let plane_only_invalid =
                plane_mods.len() == 1 && plane_mods[0] == DRM_FORMAT_MOD_INVALID;
            let vk_has_linear = vk_renderable_mods.contains(&DRM_FORMAT_MOD_LINEAR);
            let vk_only_invalid =
                vk_renderable_mods.len() == 1 && vk_renderable_mods[0] == DRM_FORMAT_MOD_INVALID;
            let plane_has_linear = plane_mods.contains(&DRM_FORMAT_MOD_LINEAR);
            if (plane_only_invalid && vk_has_linear) || (vk_only_invalid && plane_has_linear) {
                intersected.push(DRM_FORMAT_MOD_INVALID);
            }
        }

        if intersected.is_empty() {
            continue;
        }

        let mut non_ccs: Vec<u64> = intersected
            .iter()
            .copied()
            .filter(|&m| !is_intel_ccs_modifier(m))
            .collect();

        if non_ccs.is_empty() {
            if ccs_only_fallback.is_none() {
                intersected.sort_by_key(|&m| match m {
                    DRM_FORMAT_MOD_INVALID => 2_u8,
                    DRM_FORMAT_MOD_LINEAR => 1_u8,
                    _ => 0_u8,
                });
                ccs_only_fallback = Some(ScanoutFormatSelection {
                    fourcc,
                    modifiers: intersected.into_iter().map(Modifier::from).collect(),
                    use_opaque: !exact_plane_supported,
                });
            }
            continue;
        }

        // Order explicit non-CCS tiled/compressed modifiers first, LINEAR second, INVALID last.
        non_ccs.sort_by_key(|&m| match m {
            DRM_FORMAT_MOD_INVALID => 2_u8,
            DRM_FORMAT_MOD_LINEAR => 1_u8,
            _ => 0_u8,
        });

        return ScanoutFormatSelection {
            fourcc,
            modifiers: non_ccs.into_iter().map(Modifier::from).collect(),
            use_opaque: !exact_plane_supported,
        };
    }

    if let Some(fallback) = ccs_only_fallback {
        debug!(
            fourcc = ?fallback.fourcc,
            modifier_count = fallback.modifiers.len(),
            "no non-CCS scanout modifier overlap found; falling back to Intel CCS modifiers"
        );
        return fallback;
    }

    ScanoutFormatSelection {
        fourcc: Fourcc::Xrgb8888,
        modifiers: vec![Modifier::Linear, Modifier::Invalid],
        use_opaque: false,
    }
}

/// Pure round-robin slot selector for [`CpuDumbRing`], skipping any slot currently displayed on
/// the CRTC (`busy_a`) or pending the next VBlank flip (`busy_b`).
fn select_free_dumb_slot_index(
    slot_count: usize,
    cursor: usize,
    busy_a: Option<usize>,
    busy_b: Option<usize>,
) -> Option<usize> {
    if slot_count == 0 {
        return None;
    }
    for offset in 0..slot_count {
        let idx = (cursor + offset) % slot_count;
        if busy_a != Some(idx) && busy_b != Some(idx) {
            return Some(idx);
        }
    }
    None
}

fn discover_primary_gpu(seat: &str) -> anyhow::Result<PathBuf> {
    if let Ok(Some(path)) = udev::primary_gpu(seat) {
        return Ok(path);
    }

    let mut cards: Vec<PathBuf> = std::fs::read_dir(Path::new("/dev/dri"))
        .context("failed to inspect /dev/dri for DRM cards")?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|name| name.starts_with("card"))
        })
        .collect();
    cards.sort();
    cards
        .into_iter()
        .next()
        .context("no DRM card found under /dev/dri")
}

/// Reads and decodes the `"EDID"` property blob on `connector`, returning `None` when the blob is
/// absent, empty, or fails EDID v1.3/v1.4 validation.
fn read_connector_edid(
    drm: &impl ControlDevice,
    connector: connector::Handle,
) -> Option<ParsedEdid> {
    let props = drm.get_properties(connector).ok()?;
    for (&prop_handle, &raw_value) in props.iter() {
        let Ok(info) = drm.get_property(prop_handle) else {
            continue;
        };
        if info.name().to_bytes() != b"EDID"
            || !matches!(info.value_type(), property::ValueType::Blob)
        {
            continue;
        }
        if raw_value == 0 {
            return None;
        }
        match drm.get_property_blob(raw_value) {
            Ok(bytes) => match parse_edid(&bytes) {
                Ok(parsed) => return Some(parsed),
                Err(err) => {
                    debug!(
                        ?connector,
                        blob = raw_value,
                        error = %err,
                        "ignoring unparseable DRM connector EDID blob"
                    );
                    return None;
                }
            },
            Err(err) => {
                debug!(
                    ?connector,
                    blob = raw_value,
                    error = %err,
                    "failed to read DRM connector EDID property blob"
                );
                return None;
            }
        }
    }
    None
}

/// Collects every CRTC handle eligible to drive `conn` across its encoders, placing the currently
/// active encoder's CRTC first when present so initial allocation avoids unnecessary modesets.
fn collect_connector_possible_crtcs(
    drm: &DrmDevice,
    resources: &smithay::reexports::drm::control::ResourceHandles,
    conn: &connector::Info,
) -> Vec<crtc::Handle> {
    let mut crtcs = Vec::new();
    if let Some(enc_handle) = conn.current_encoder()
        && let Ok(enc) = drm.get_encoder(enc_handle)
        && let Some(active_crtc) = enc.crtc()
    {
        crtcs.push(active_crtc);
    }

    for &enc_handle in conn.encoders() {
        let Ok(enc) = drm.get_encoder(enc_handle) else {
            continue;
        };
        for crtc_handle in resources.filter_crtcs(enc.possible_crtcs()) {
            if !crtcs.contains(&crtc_handle) {
                crtcs.push(crtc_handle);
            }
        }
    }
    crtcs
}

/// Returns `true` if a connector's `(property_name, raw_value)` pairs include the DRM
/// `"non-desktop"` property with a non-zero value (such as VR headsets intended for DRM leasing
/// rather than desktop compositing).
fn is_non_desktop_connector_props<'a>(props: impl IntoIterator<Item = (&'a [u8], u64)>) -> bool {
    props
        .into_iter()
        .any(|(name, value)| name == b"non-desktop" && value != 0)
}

/// Probes `connector` for the DRM `"non-desktop"` property and returns `true` when its value is
/// non-zero (e.g. VR headsets that must not be configured as desktop monitors).
fn connector_is_non_desktop(drm: &impl ControlDevice, connector: connector::Handle) -> bool {
    let Ok(props) = drm.get_properties(connector) else {
        return false;
    };
    props.iter().any(|(&prop_handle, &raw_value)| {
        let Ok(info) = drm.get_property(prop_handle) else {
            return false;
        };
        is_non_desktop_connector_props([(info.name().to_bytes(), raw_value)])
    })
}

/// Returns `true` if a connector's `(property_name, raw_value)` pairs include the DRM
/// `"vrr_capable"` property with a non-zero value.
fn is_vrr_capable_connector_props<'a>(props: impl IntoIterator<Item = (&'a [u8], u64)>) -> bool {
    props
        .into_iter()
        .any(|(name, value)| name == b"vrr_capable" && value != 0)
}

/// Probes `connector` for the read-only DRM `"vrr_capable"` property, returning `false` cleanly
/// when the driver or connector does not expose it.
fn connector_is_vrr_capable(drm: &impl ControlDevice, connector: connector::Handle) -> bool {
    let Ok(props) = drm.get_properties(connector) else {
        return false;
    };
    props.iter().any(|(&prop_handle, &raw_value)| {
        let Ok(info) = drm.get_property(prop_handle) else {
            return false;
        };
        is_vrr_capable_connector_props([(info.name().to_bytes(), raw_value)])
    })
}

/// Probes `crtc` for a mutable `"VRR_ENABLED"` KMS property handle, returning `None` cleanly on
/// drivers or CRTCs that do not expose it.
fn probe_crtc_vrr_enabled_prop(
    drm: &impl ControlDevice,
    crtc: crtc::Handle,
) -> Option<property::Handle> {
    let Ok(props) = drm.get_properties(crtc) else {
        return None;
    };
    for (&prop_handle, _) in props.iter() {
        let Ok(info) = drm.get_property(prop_handle) else {
            continue;
        };
        if info.name().to_bytes() == b"VRR_ENABLED" && info.mutable() {
            return Some(prop_handle);
        }
    }
    None
}

/// Discovers all currently connected desktop DRM connectors with at least one valid mode,
/// skipping `"non-desktop"` connectors (e.g. VR headsets), decoding EDID metadata, and
/// enumerating each connector's eligible CRTC handles.
fn discover_connected_outputs(
    drm: &DrmDevice,
    probe: bool,
) -> anyhow::Result<Vec<DiscoveredConnector>> {
    let resources = drm
        .resource_handles()
        .context("failed to query DRM resource handles")?;

    let mut discovered = Vec::new();
    for &conn_handle in resources.connectors() {
        let Ok(conn) = drm.get_connector(conn_handle, probe) else {
            continue;
        };
        if conn.state() != connector::State::Connected || conn.modes().is_empty() {
            continue;
        }
        let name = format!("{}-{}", conn.interface().as_str(), conn.interface_id());
        if connector_is_non_desktop(drm, conn_handle) {
            debug!(
                connector = ?conn_handle,
                name = %name,
                "skipping non-desktop DRM connector (e.g. VR headset)"
            );
            continue;
        }
        let Some(preferred_mode) = select_best_mode(conn.modes()) else {
            continue;
        };
        let possible_crtcs = collect_connector_possible_crtcs(drm, &resources, &conn);
        if possible_crtcs.is_empty() {
            warn!(
                connector = ?conn_handle,
                name = %name,
                "connected DRM connector reports zero eligible CRTCs; skipping"
            );
            continue;
        }

        let edid = read_connector_edid(drm, conn_handle);
        let conn_mm = conn.size().unwrap_or((0, 0));
        let (physical_width_mm, physical_height_mm) = if conn_mm.0 > 0 && conn_mm.1 > 0 {
            conn_mm
        } else {
            edid.as_ref().map_or((0, 0), |parsed| parsed.physical_mm)
        };
        let (make, model, serial, description) = match edid {
            Some(parsed) => {
                let description = parsed.description_with_connector(&name);
                (parsed.make, parsed.model, parsed.serial, description)
            }
            None => (String::new(), String::new(), String::new(), name.clone()),
        };
        let vrr_capable = connector_is_vrr_capable(drm, conn_handle);

        discovered.push(DiscoveredConnector {
            connector: conn_handle,
            name,
            available_modes: conn.modes().to_vec(),
            preferred_mode,
            possible_crtcs,
            physical_width_mm,
            physical_height_mm,
            make,
            model,
            serial,
            description,
            vrr_capable,
        });
    }

    Ok(discovered)
}

/// Pure DRM display mode descriptor consumed by default mode selection, `monitors.toml`
/// matching, and deduplicated `OutputModeSummary` generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DrmModeCandidate {
    width: u16,
    height: u16,
    refresh_mhz: i32,
    preferred: bool,
    interlaced: bool,
}

impl DrmModeCandidate {
    fn from_drm_mode(mode: &Mode) -> Self {
        let (width, height) = mode.size();
        Self {
            width,
            height,
            refresh_mhz: mode_refresh_mhz(mode),
            preferred: mode.mode_type().contains(ModeTypeFlags::PREFERRED),
            interlaced: mode.flags().contains(ModeFlags::INTERLACE),
        }
    }
}

fn compute_mode_refresh_mhz(
    clock_khz: u32,
    htotal: u16,
    vtotal: u16,
    vscan: u16,
    vrefresh: u32,
    interlaced: bool,
    doublescan: bool,
) -> i32 {
    let htotal = u64::from(htotal);
    let vtotal = u64::from(vtotal);
    let clock_khz = u64::from(clock_khz);
    if htotal > 0 && vtotal > 0 && clock_khz > 0 {
        let denom = htotal * vtotal;
        let mut refresh = (clock_khz * 1_000_000 + denom / 2) / denom;
        if interlaced {
            refresh = refresh.saturating_mul(2);
        }
        if doublescan {
            refresh /= 2;
        }
        if vscan > 1 {
            refresh /= u64::from(vscan);
        }
        refresh.clamp(1_000, i32::MAX as u64) as i32
    } else {
        i32::try_from(vrefresh)
            .unwrap_or(60)
            .max(1)
            .saturating_mul(1_000)
    }
}

fn select_best_mode_index(modes: &[DrmModeCandidate]) -> Option<usize> {
    if modes.is_empty() {
        return None;
    }

    let has_non_zero = modes.iter().any(|m| m.width > 0 && m.height > 0);
    let valid = |m: &&DrmModeCandidate| !has_non_zero || (m.width > 0 && m.height > 0);

    // 1. Determine the connector's native resolution:
    //    - Prefer the resolution of an EDID `PREFERRED` mode (preferring progressive over
    //      interlaced, then largest pixel area if multiple PREFERRED entries exist).
    //    - Fall back to the highest-resolution progressive mode (or highest-resolution mode
    //      overall when only interlaced modes exist) if EDID flags no PREFERRED mode.
    let native_size = modes
        .iter()
        .enumerate()
        .filter(|(_, m)| valid(m) && m.preferred)
        .max_by_key(|&(idx, m)| {
            (
                !m.interlaced,
                u64::from(m.width) * u64::from(m.height),
                m.width,
                m.height,
                m.refresh_mhz,
                std::cmp::Reverse(idx),
            )
        })
        .or_else(|| {
            modes
                .iter()
                .enumerate()
                .filter(|(_, m)| valid(m))
                .max_by_key(|&(idx, m)| {
                    (
                        !m.interlaced,
                        u64::from(m.width) * u64::from(m.height),
                        m.width,
                        m.height,
                        m.refresh_mhz,
                        std::cmp::Reverse(idx),
                    )
                })
        })
        .map(|(_, m)| (m.width, m.height))?;

    // 2. Among all modes at the native resolution, prefer progressive scanout and the highest
    //    vertical refresh rate (e.g. 240 Hz > 144 Hz > 120 Hz > 60 Hz), breaking exact ties by
    //    EDID PREFERRED flag and original DRM mode order.
    modes
        .iter()
        .enumerate()
        .filter(|(_, m)| (m.width, m.height) == native_size)
        .max_by_key(|&(idx, m)| {
            (
                !m.interlaced,
                m.refresh_mhz,
                m.preferred,
                std::cmp::Reverse(idx),
            )
        })
        .map(|(idx, _)| idx)
}

fn select_matching_mode_index(
    modes: &[DrmModeCandidate],
    width: u32,
    height: u32,
    refresh_mhz: Option<u32>,
) -> Option<usize> {
    let matching: Vec<(usize, &DrmModeCandidate)> = modes
        .iter()
        .enumerate()
        .filter(|(_, m)| u32::from(m.width) == width && u32::from(m.height) == height)
        .collect();
    if matching.is_empty() {
        return None;
    }

    // Prefer progressive scanout whenever any progressive mode exists at the requested resolution.
    let has_progressive = matching.iter().any(|(_, m)| !m.interlaced);
    let eligible = matching
        .into_iter()
        .filter(|(_, m)| !has_progressive || !m.interlaced);

    if let Some(target_mhz) = refresh_mhz {
        let target = i64::from(target_mhz);
        eligible
            .min_by_key(|&(idx, m)| ((i64::from(m.refresh_mhz) - target).abs(), !m.preferred, idx))
            .map(|(idx, _)| idx)
    } else {
        eligible
            .max_by_key(|&(idx, m)| (m.refresh_mhz, m.preferred, std::cmp::Reverse(idx)))
            .map(|(idx, _)| idx)
    }
}

fn resolve_mode_index_with_saved(
    modes: &[DrmModeCandidate],
    preferred_idx: usize,
    saved_cfg: Option<&SavedMonitorConfig>,
) -> usize {
    let Some(saved) = saved_cfg else {
        return preferred_idx;
    };

    if let Some((sw, sh)) = saved.width.zip(saved.height)
        && let Some(idx) = select_matching_mode_index(modes, sw, sh, saved.refresh_mhz)
    {
        return idx;
    }

    if saved.width.is_none()
        && saved.height.is_none()
        && let Some(target_refresh) = saved.refresh_mhz
        && let Some(pref) = modes.get(preferred_idx)
        && let Some(idx) = select_matching_mode_index(
            modes,
            u32::from(pref.width),
            u32::from(pref.height),
            Some(target_refresh),
        )
    {
        return idx;
    }

    preferred_idx
}

fn build_mode_summaries(
    candidates: &[DrmModeCandidate],
    preferred: DrmModeCandidate,
) -> Vec<OutputModeSummary> {
    let progressive_resolutions: HashSet<(u16, u16)> = candidates
        .iter()
        .filter(|m| m.width > 0 && m.height > 0 && !m.interlaced)
        .map(|m| (m.width, m.height))
        .collect();

    let mut seen: HashSet<(u32, u32, u32)> = HashSet::with_capacity(candidates.len());
    let mut summaries = Vec::with_capacity(candidates.len());

    for candidate in candidates {
        if candidate.width == 0 || candidate.height == 0 {
            continue;
        }
        if candidate.interlaced
            && progressive_resolutions.contains(&(candidate.width, candidate.height))
        {
            continue;
        }
        let width = u32::from(candidate.width);
        let height = u32::from(candidate.height);
        let refresh_mhz = u32::try_from(candidate.refresh_mhz.max(1_000)).unwrap_or(60_000);
        if seen.insert((width, height, refresh_mhz)) {
            summaries.push(OutputModeSummary {
                width,
                height,
                refresh_mhz,
            });
        }
    }

    let native_w = u32::from(preferred.width);
    let native_h = u32::from(preferred.height);
    let preferred_refresh = u32::try_from(preferred.refresh_mhz.max(1_000)).unwrap_or(60_000);

    summaries.sort_by(|a, b| {
        let a_native = a.width == native_w && a.height == native_h;
        let b_native = b.width == native_w && b.height == native_h;
        let a_pref = a_native && a.refresh_mhz == preferred_refresh;
        let b_pref = b_native && b.refresh_mhz == preferred_refresh;
        let area_a = u64::from(a.width) * u64::from(a.height);
        let area_b = u64::from(b.width) * u64::from(b.height);

        b_native
            .cmp(&a_native)
            .then_with(|| b_pref.cmp(&a_pref))
            .then_with(|| area_b.cmp(&area_a))
            .then_with(|| b.width.cmp(&a.width))
            .then_with(|| b.height.cmp(&a.height))
            .then_with(|| b.refresh_mhz.cmp(&a.refresh_mhz))
    });

    summaries
}

fn select_best_mode(modes: &[Mode]) -> Option<Mode> {
    let candidates: Vec<DrmModeCandidate> =
        modes.iter().map(DrmModeCandidate::from_drm_mode).collect();
    select_best_mode_index(&candidates).and_then(|idx| modes.get(idx).copied())
}

fn mode_refresh_mhz(mode: &Mode) -> i32 {
    let flags = mode.flags();
    compute_mode_refresh_mhz(
        mode.clock(),
        mode.hsync().2,
        mode.vsync().2,
        mode.vscan(),
        mode.vrefresh(),
        flags.contains(ModeFlags::INTERLACE),
        flags.contains(ModeFlags::DBLSCAN),
    )
}

fn find_matching_drm_mode(
    modes: &[Mode],
    width: u32,
    height: u32,
    refresh_mhz: Option<u32>,
) -> Option<Mode> {
    let candidates: Vec<DrmModeCandidate> =
        modes.iter().map(DrmModeCandidate::from_drm_mode).collect();
    select_matching_mode_index(&candidates, width, height, refresh_mhz)
        .and_then(|idx| modes.get(idx).copied())
}

/// Pure snapshot of a managed output slot inspected by [`plan_drm_output_change_dispatch`].
#[derive(Debug, Clone, PartialEq, Eq)]
struct DrmOutputDispatchSlot {
    output_id: OutputId,
    name: String,
    has_crtc_slot: bool,
    enabled: bool,
    scale_120: u32,
    transform: u8,
    mirror_of: Option<OutputId>,
}

/// Pure transition plan produced by [`plan_drm_output_change_dispatch`] for a single
/// [`PendingOutputChange`].
#[derive(Debug, Clone, PartialEq, Eq)]
enum DrmOutputChangeDispatchPlan {
    /// Target connector name is no longer registered.
    UnknownOutput,
    /// Target is currently in `overflow_connectors` (CRTC-starved) and requested enable; trigger
    /// CRTC reconciliation to claim any freed CRTC.
    PromoteOverflow { output_id: OutputId },
    /// Target is currently in `overflow_connectors` and remains disabled (no hardware action).
    KeepOverflowDisabled { output_id: OutputId },
    /// Target owns a [`DrmOutputSlot`] and transitions to the planned state without disturbing
    /// sibling outputs.
    UpdateSlot {
        output_id: OutputId,
        disable_crtc: bool,
        enable_crtc: bool,
        scale_120: u32,
        transform: u8,
        mirror_of: Option<OutputId>,
        tearing_policy: TearingPolicy,
    },
}

/// Resolves a [`PendingOutputChange`] against the current output set into a deterministic
/// [`DrmOutputChangeDispatchPlan`] targeting strictly the matching [`OutputId`].
fn plan_drm_output_change_dispatch(
    slots: &[DrmOutputDispatchSlot],
    change: &PendingOutputChange,
) -> DrmOutputChangeDispatchPlan {
    let Some(target) = slots.iter().find(|slot| slot.name == change.name) else {
        return DrmOutputChangeDispatchPlan::UnknownOutput;
    };
    if !target.has_crtc_slot {
        return if change.enabled {
            DrmOutputChangeDispatchPlan::PromoteOverflow {
                output_id: target.output_id,
            }
        } else {
            DrmOutputChangeDispatchPlan::KeepOverflowDisabled {
                output_id: target.output_id,
            }
        };
    }

    let resolved_mirror = change.mirror_of.as_deref().and_then(|mirror_name| {
        slots
            .iter()
            .find(|slot| slot.name == mirror_name && slot.output_id != target.output_id)
            .map(|slot| slot.output_id)
    });
    DrmOutputChangeDispatchPlan::UpdateSlot {
        output_id: target.output_id,
        disable_crtc: target.enabled && !change.enabled,
        enable_crtc: !target.enabled && change.enabled,
        scale_120: change.scale_120.clamp(60, 480),
        transform: change.transform % 4,
        mirror_of: if change.enabled {
            resolved_mirror
        } else {
            None
        },
        tearing_policy: change.tearing,
    }
}

/// Orders a batch of queued [`PendingOutputChange`] requests so CRTC disables (`!enabled`)
/// execute before CRTC enables (`enabled`) while preserving relative order within each group.
///
/// Prevents transient CRTC exhaustion when an atomic layout update simultaneously disables a
/// higher-`OutputId` active head and enables a lower-`OutputId` CRTC-starved overflow head.
fn order_pending_output_changes(changes: &mut [PendingOutputChange]) {
    changes.sort_by_key(|change| change.enabled);
}

fn apply_drm_output_change(rt: &mut DrmRuntime, change: &PendingOutputChange) {
    let dispatch_slots: Vec<DrmOutputDispatchSlot> = rt
        .state
        .outputs
        .iter()
        .map(|managed| {
            let slot = rt.outputs.get(&managed.id);
            DrmOutputDispatchSlot {
                output_id: managed.id,
                name: managed.info.name.clone(),
                has_crtc_slot: slot.is_some(),
                enabled: slot.is_some_and(|s| s.enabled),
                scale_120: slot.map_or(managed.info.scale_120, |s| s.scale_120),
                transform: slot.map_or(managed.info.transform, |s| s.transform),
                mirror_of: slot.and_then(|s| s.mirror_of),
            }
        })
        .collect();

    let plan = plan_drm_output_change_dispatch(&dispatch_slots, change);
    let (
        target_id,
        disable_crtc,
        enable_crtc,
        target_scale_120,
        target_transform,
        target_mirror,
        target_tearing_policy,
    ) = match plan {
        DrmOutputChangeDispatchPlan::UnknownOutput => {
            warn!(
                connector = %change.name,
                "ignoring PendingOutputChange for unknown DRM connector"
            );
            return;
        }
        DrmOutputChangeDispatchPlan::PromoteOverflow { output_id } => {
            info!(
                ?output_id,
                connector = %change.name,
                "attempting CRTC reconciliation to enable CRTC-starved DRM output"
            );
            reconcile_drm_outputs(rt, false);
            if !rt.outputs.contains_key(&output_id) {
                warn!(
                    ?output_id,
                    connector = %change.name,
                    "no free CRTC available to enable overflow DRM connector; keeping disabled"
                );
                if let Some(mut summary) = rt.state.outputs.get(output_id).map(|m| m.info.clone())
                    && summary.enabled
                {
                    summary.enabled = false;
                    let _ = rt.state.reconfigure_output(output_id, summary);
                }
                return;
            }
            let mirror_id = rt.state.outputs.get(output_id).and_then(|m| m.mirror_of);
            (
                output_id,
                false,
                true,
                change.scale_120.clamp(60, 480),
                change.transform % 4,
                mirror_id,
                change.tearing,
            )
        }
        DrmOutputChangeDispatchPlan::KeepOverflowDisabled { output_id } => {
            debug!(
                ?output_id,
                connector = %change.name,
                "overflow DRM connector remains disabled"
            );
            return;
        }
        DrmOutputChangeDispatchPlan::UpdateSlot {
            output_id,
            disable_crtc,
            enable_crtc,
            scale_120,
            transform,
            mirror_of,
            tearing_policy,
        } => (
            output_id,
            disable_crtc,
            enable_crtc,
            scale_120,
            transform,
            mirror_of,
            tearing_policy,
        ),
    };

    let mut mode_switched = false;
    let mut actual_mode_info: Option<(u32, u32, u32)> = None;
    let mut clear_overlay_cache = false;
    let mut pending_overlay_dones = Vec::new();
    let mut disabled_vrr_capable: Option<bool> = None;

    if let Some(slot) = rt.outputs.get_mut(&target_id) {
        if disable_crtc {
            slot.hw_cursor.release();
            slot.ctm.reset(&rt.drm, slot.crtc);
            slot.gamma.reset(&rt.drm, slot.crtc);
            slot.content_type.reset(&rt.drm, slot.connector);
            let _ = slot.drm_surface.use_vrr(false);
            slot.vrr.set_mode(change.vrr);
            slot.vrr.reset_committed_state();
            disabled_vrr_capable = Some(slot.vrr.is_capable());
            slot.current_frame = None;
            slot.pending_frame = None;
            slot.vblank_pending = false;
            slot.scheduler.reset_vblank_phase();
            slot.busy_retry_at = None;
            slot.active_overlay_planes.clear();
            pending_overlay_dones.append(&mut slot.pending_overlay_frame_dones);
            slot.last_frame_direct_scanout = false;
            slot.clear_async_flip_state();
            slot.last_direct_scanout_format = None;
            slot.rejected_async_flip_formats.clear();
            slot.tearing_policy = target_tearing_policy;
            slot.backdrop_blur.invalidate();
            let _ = rt
                .scene
                .compositor
                .evict_cached_backdrops_for_output(slot.output_id.0);
            if let Err(err) = slot.drm_surface.clear() {
                warn!(
                    output_id = ?target_id,
                    connector = %slot.name,
                    error = %err,
                    "failed to clear/power off DRM surface while disabling output slot"
                );
            }
            let _ = slot
                .dpms_prop
                .set_power(&rt.drm, slot.connector, OutputPowerState::Off);
            slot.enabled = false;
            slot.dpms_off = false;
            slot.session_lock_frame_pending = false;
            slot.mirror_of = None;
            slot.needs_redraw = false;
            slot.primary_plane_has_damage_clips = false;
            slot.damage_tracker.invalidate_full();
            slot.last_night_light_sync = None;
            rt.dpms.unregister_output(&slot.name);
            clear_overlay_cache = true;
            info!(
                output_id = ?target_id,
                connector = %slot.name,
                crtc = ?slot.crtc,
                "disabled DRM output slot"
            );
        } else {
            if enable_crtc {
                let _ = slot
                    .dpms_prop
                    .set_power(&rt.drm, slot.connector, OutputPowerState::On);
                slot.enabled = true;
                slot.dpms_off = false;
                slot.session_lock_frame_pending = false;
                slot.hw_cursor.reinitialize();
                slot.first_frame = true;
                slot.vblank_pending = false;
                slot.scheduler.reset_vblank_phase();
                slot.vrr.reset_committed_state();
                slot.clear_async_flip_state();
                slot.busy_retry_at = None;
                slot.current_frame = None;
                slot.pending_frame = None;
                rt.dpms.register_output(&slot.name, OutputPowerState::On);
            }

            let target_mode = find_matching_drm_mode(
                &slot.available_modes,
                change.width,
                change.height,
                Some(change.refresh_mhz),
            );
            match target_mode {
                Some(new_mode) if new_mode != slot.current_mode => {
                    match slot.drm_surface.use_mode(new_mode) {
                        Ok(()) => {
                            slot.current_mode = new_mode;
                            mode_switched = true;
                        }
                        Err(err) => {
                            warn!(
                                output_id = ?target_id,
                                connector = %slot.name,
                                error = %err,
                                "failed to switch DRM display mode; keeping current mode"
                            );
                        }
                    }
                }
                Some(_) => {}
                None => {
                    warn!(
                        output_id = ?target_id,
                        connector = %slot.name,
                        width = change.width,
                        height = change.height,
                        refresh_mhz = change.refresh_mhz,
                        "requested DRM mode unavailable; keeping current mode"
                    );
                }
            }

            let (phys_w, phys_h) = slot.current_mode.size();
            let actual_w = u32::from(phys_w);
            let actual_h = u32::from(phys_h);
            let actual_refresh = u32::try_from(mode_refresh_mhz(&slot.current_mode).max(1_000))
                .unwrap_or(change.refresh_mhz);
            actual_mode_info = Some((actual_w, actual_h, actual_refresh));

            let new_phys_size = Size::new(i32::from(phys_w), i32::from(phys_h));
            let size_changed = slot.physical_size != new_phys_size;
            let scale_or_transform_changed =
                slot.scale_120 != target_scale_120 || slot.transform != target_transform;

            if slot.tearing_policy != target_tearing_policy {
                slot.tearing_policy = target_tearing_policy;
                slot.rejected_async_flip_formats.clear();
            }
            slot.scale_120 = target_scale_120;
            slot.transform = target_transform;
            slot.mirror_of = target_mirror;
            slot.vrr.set_mode(change.vrr);
            slot.last_frame_direct_scanout = false;
            slot.clear_async_flip_state();
            slot.last_direct_scanout_format = None;

            if mode_switched || size_changed || enable_crtc {
                slot.physical_size = new_phys_size;
                slot.gbm_swapchain.resize(actual_w, actual_h);
                slot.gbm_swapchain.reset_buffers();
                slot.scanout_swapchain.clear();
                slot.cpu_dumb_ring.clear();
                slot.backdrop_blur.invalidate();
                let _ = rt
                    .scene
                    .compositor
                    .evict_cached_backdrops_for_output(slot.output_id.0);
                slot.damage_tracker.invalidate_full();
                slot.primary_plane_has_damage_clips = false;
                slot.hw_cursor.reinitialize();
                slot.current_frame = None;
                slot.pending_frame = None;
                pending_overlay_dones.append(&mut slot.pending_overlay_frame_dones);
                slot.vblank_pending = false;
                slot.scheduler.reset_vblank_phase();
                slot.vrr.reset_committed_state();
                slot.session_lock_frame_pending = false;
                slot.busy_retry_at = None;
                slot.first_frame = true;
                slot.rejected_async_flip_formats.clear();
                clear_overlay_cache = true;
            } else if scale_or_transform_changed {
                slot.backdrop_blur.invalidate();
                let _ = rt
                    .scene
                    .compositor
                    .evict_cached_backdrops_for_output(slot.output_id.0);
                slot.damage_tracker.invalidate_full();
            }

            slot.last_night_light_sync = None;
            if slot.is_active() {
                slot.needs_redraw = true;
            }
        }
    }

    if let Some(capable) = disabled_vrr_capable {
        let _ = rt.state.set_output_vrr_state(target_id, capable, false);
    }

    flush_overlay_frame_dones(&rt.state, pending_overlay_dones);
    if enable_crtc {
        let _ = rt.state.set_output_powered_for_lock(target_id, true);
    }

    if clear_overlay_cache {
        rt.overlay_fb_cache.clear();
    }

    // Reconcile `OutputRegistry` if the actual hardware mode differed from the requested values.
    if let Some((actual_w, actual_h, actual_refresh)) = actual_mode_info
        && let Some(current_info) = rt.state.outputs.get(target_id).map(|m| m.info.clone())
        && (current_info.width != actual_w
            || current_info.height != actual_h
            || current_info.refresh_mhz != actual_refresh)
    {
        let mut reconciled = current_info;
        reconciled.width = actual_w;
        reconciled.height = actual_h;
        reconciled.refresh_mhz = actual_refresh;
        if let Err(err) = rt.state.reconfigure_output(target_id, reconciled) {
            warn!(
                output_id = ?target_id,
                connector = %change.name,
                error = %err,
                "failed to reconcile actual DRM mode with OutputRegistry"
            );
        }
    }

    // Keep every slot's `mirror_of` consistent with `OutputRegistry` (e.g. if disabling the target
    // automatically unmirrored a sibling output).
    for (&slot_id, slot) in &mut rt.outputs {
        let registry_mirror = rt.state.outputs.get(slot_id).and_then(|m| m.mirror_of);
        if slot.mirror_of != registry_mirror {
            slot.mirror_of = registry_mirror;
            slot.damage_tracker.invalidate_full();
            if slot.is_active() {
                slot.needs_redraw = true;
            }
        }
    }

    rt.state.pointer_location = rt.state.clamp_pointer(rt.state.pointer_location);
    rt.state.sync_cursor_output_membership();
    sync_all_hw_cursors(rt);
    sync_drm_gamma_and_night_light(rt);
    let scale = f64::from(target_scale_120) / 120.0;
    info!(
        output_id = ?target_id,
        connector = %change.name,
        enabled = change.enabled,
        scale,
        transform = target_transform,
        mode_switched,
        "applied live DRM monitor settings"
    );
}

#[cfg(test)]
mod tests {
    use std::{
        num::NonZeroU32,
        time::{Duration, Instant},
    };

    use kylver_gpu::{
        ClientBufferId, DRM_FORMAT_ABGR8888, DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_INVALID,
        DRM_FORMAT_MOD_LINEAR, DRM_FORMAT_XBGR8888, DRM_FORMAT_XRGB8888, DrmFormatModifier,
        DrmNodeId, HardwareCursorCaps, OverlayPlaneCaps, ScanoutFormatModifier,
    };
    use kylver_protocol::ipc::VrrMode;
    use smithay::{
        backend::allocator::{Fourcc, Modifier},
        input::{
            keyboard::LedState,
            pointer::{CursorIcon, CursorImageStatus},
        },
        reexports::{
            drm::control::{framebuffer, plane, property},
            input::Led as LibinputLed,
            rustix::fs::makedev,
        },
    };

    use super::{
        AtomicCursorPlaneTracker, ClientFramebufferCache, HardwareCursorPlan, HardwareCursorSource,
        I915_FORMAT_MOD_4_TILED_BMG_CCS, I915_FORMAT_MOD_4_TILED_DG2_MC_CCS,
        I915_FORMAT_MOD_4_TILED_DG2_RC_CCS, I915_FORMAT_MOD_4_TILED_DG2_RC_CCS_CC,
        I915_FORMAT_MOD_4_TILED_LNL_CCS, I915_FORMAT_MOD_4_TILED_MTL_MC_CCS,
        I915_FORMAT_MOD_4_TILED_MTL_RC_CCS, I915_FORMAT_MOD_4_TILED_MTL_RC_CCS_CC,
        I915_FORMAT_MOD_Y_TILED_CCS, I915_FORMAT_MOD_Y_TILED_GEN12_MC_CCS,
        I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS, I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS_CC,
        I915_FORMAT_MOD_YF_TILED_CCS, KeyboardLedDevice, KeyboardLedTracker,
        ScanoutFormatSelection, build_atomic_cursor_plane_state, build_overlay_plane_caps,
        classify_cursor_status, collect_composited_explicit_sync_points, connector_is_non_desktop,
        cursor_plane_origin, drm_frame_interval, drm_node_id_from_rdev, intel_drm_modifier,
        is_intel_ccs_modifier, is_non_desktop_connector_props, led_state_to_libinput_leds,
        negotiate_scanout_format, pack_rgba_to_argb8888_cursor, plan_hardware_cursor,
        select_free_dumb_slot_index,
    };
    use crate::backend::scene::{CURSOR_HEIGHT, CURSOR_WIDTH, default_cursor_rgba};

    #[test]
    fn drm_node_id_extraction_decodes_primary_and_render_rdevs() {
        let card0 = makedev(226, 0);
        assert_eq!(drm_node_id_from_rdev(card0), DrmNodeId::new(226, 0));

        let render128 = makedev(226, 128);
        assert_eq!(drm_node_id_from_rdev(render128), DrmNodeId::new(226, 128));

        let card1 = makedev(226, 1);
        assert_eq!(drm_node_id_from_rdev(card1), DrmNodeId::new(226, 1));
    }

    #[test]
    fn negotiate_scanout_format_intersects_plane_and_vulkan_renderable_modifiers() {
        let tiled_mod: u64 = 0x0200_0000_0000_0001;
        let sample_only_mod: u64 = 0x0200_0000_0000_0002;

        let plane_formats = vec![
            ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
            ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, tiled_mod),
            ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, sample_only_mod),
        ];
        let vulkan_mods = vec![
            DrmFormatModifier {
                fourcc: DRM_FORMAT_XRGB8888,
                modifier: DRM_FORMAT_MOD_LINEAR,
                sampleable: true,
                renderable: true,
            },
            DrmFormatModifier {
                fourcc: DRM_FORMAT_XRGB8888,
                modifier: tiled_mod,
                sampleable: true,
                renderable: true,
            },
            DrmFormatModifier {
                fourcc: DRM_FORMAT_XRGB8888,
                modifier: sample_only_mod,
                sampleable: true,
                renderable: false,
            },
        ];

        let selected = negotiate_scanout_format(&plane_formats, &vulkan_mods, true);
        assert_eq!(
            selected,
            ScanoutFormatSelection {
                fourcc: Fourcc::Xrgb8888,
                // Explicit tiled modifier must sort ahead of LINEAR; non-renderable modifier
                // must be excluded.
                modifiers: vec![Modifier::from(tiled_mod), Modifier::Linear],
                use_opaque: false,
            }
        );
    }

    #[test]
    fn negotiate_scanout_format_handles_implicit_and_software_fallbacks() {
        // Plane exposes only implicit DRM_FORMAT_MOD_INVALID while Vulkan exposes LINEAR.
        let plane_implicit = vec![ScanoutFormatModifier::new(
            DRM_FORMAT_XBGR8888,
            DRM_FORMAT_MOD_INVALID,
        )];
        let vk_linear = vec![DrmFormatModifier {
            fourcc: DRM_FORMAT_XBGR8888,
            modifier: DRM_FORMAT_MOD_LINEAR,
            sampleable: true,
            renderable: true,
        }];
        let selected_implicit = negotiate_scanout_format(&plane_implicit, &vk_linear, true);
        assert_eq!(
            selected_implicit,
            ScanoutFormatSelection {
                fourcc: Fourcc::Xbgr8888,
                modifiers: vec![Modifier::Invalid],
                use_opaque: false,
            }
        );

        // Software Vulkan (`supports_dmabuf_export = false`) selects first supported FourCC with
        // Linear/Invalid fallback even when Vulkan modifier list is empty.
        let plane_argb = vec![ScanoutFormatModifier::new(
            DRM_FORMAT_ARGB8888,
            DRM_FORMAT_MOD_LINEAR,
        )];
        let selected_sw = negotiate_scanout_format(&plane_argb, &[], false);
        assert_eq!(
            selected_sw,
            ScanoutFormatSelection {
                fourcc: Fourcc::Argb8888,
                modifiers: vec![Modifier::Linear, Modifier::Invalid],
                use_opaque: false,
            }
        );

        // Empty plane format table degrades cleanly to Xrgb8888 Linear/Invalid.
        let selected_empty = negotiate_scanout_format(&[], &[], true);
        assert_eq!(
            selected_empty,
            ScanoutFormatSelection {
                fourcc: Fourcc::Xrgb8888,
                modifiers: vec![Modifier::Linear, Modifier::Invalid],
                use_opaque: false,
            }
        );
    }

    #[test]
    fn is_intel_ccs_modifier_matches_all_intel_ccs_codes_and_preserves_others() {
        // Named drm-fourcc 2.2.0 Intel CCS variants match our canonical u64 constants.
        assert_eq!(
            u64::from(Modifier::I915_y_tiled_ccs),
            I915_FORMAT_MOD_Y_TILED_CCS
        );
        assert_eq!(
            u64::from(Modifier::I915_y_tiled_gen12_rc_ccs),
            I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS
        );
        assert_eq!(
            u64::from(Modifier::I915_y_tiled_gen12_mc_ccs),
            I915_FORMAT_MOD_Y_TILED_GEN12_MC_CCS
        );

        let all_intel_ccs = [
            I915_FORMAT_MOD_Y_TILED_CCS,
            I915_FORMAT_MOD_YF_TILED_CCS,
            I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS,
            I915_FORMAT_MOD_Y_TILED_GEN12_MC_CCS,
            I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS_CC,
            I915_FORMAT_MOD_4_TILED_DG2_RC_CCS,
            I915_FORMAT_MOD_4_TILED_DG2_MC_CCS,
            I915_FORMAT_MOD_4_TILED_DG2_RC_CCS_CC,
            I915_FORMAT_MOD_4_TILED_MTL_RC_CCS,
            I915_FORMAT_MOD_4_TILED_MTL_MC_CCS,
            I915_FORMAT_MOD_4_TILED_MTL_RC_CCS_CC,
            I915_FORMAT_MOD_4_TILED_LNL_CCS,
            I915_FORMAT_MOD_4_TILED_BMG_CCS,
        ];
        for modifier in all_intel_ccs {
            assert!(
                is_intel_ccs_modifier(modifier),
                "expected Intel CCS modifier {modifier:#018x} to be filtered"
            );
        }

        // Non-CCS Intel tiling modifiers, Linear/Invalid, and other vendors must be preserved.
        let i915_yf_tiled = intel_drm_modifier(3);
        let i915_4_tiled = intel_drm_modifier(9);
        let amd_same_low_bits: u64 = 0x0200_0000_0000_0004;
        let preserved = [
            DRM_FORMAT_MOD_LINEAR,
            DRM_FORMAT_MOD_INVALID,
            u64::from(Modifier::I915_x_tiled),
            u64::from(Modifier::I915_y_tiled),
            i915_yf_tiled,
            i915_4_tiled,
            amd_same_low_bits,
            u64::from(Modifier::Nvidia_16bx2_block_four_gob),
            u64::from(Modifier::Nvidia_tegra_tiled),
            u64::from(Modifier::Broadcom_uif),
            u64::from(Modifier::Qcom_compressed),
        ];
        for modifier in preserved {
            assert!(
                !is_intel_ccs_modifier(modifier),
                "expected non-Intel-CCS modifier {modifier:#018x} to be preserved"
            );
        }
    }

    #[test]
    fn negotiate_scanout_format_filters_intel_ccs_modifiers_preserving_tiled_and_linear() {
        let i915_4_tiled = intel_drm_modifier(9);
        let shared_mods = [
            DRM_FORMAT_MOD_LINEAR,
            u64::from(Modifier::I915_y_tiled_ccs),
            I915_FORMAT_MOD_YF_TILED_CCS,
            u64::from(Modifier::I915_y_tiled_gen12_rc_ccs),
            u64::from(Modifier::I915_y_tiled_gen12_mc_ccs),
            I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS_CC,
            I915_FORMAT_MOD_4_TILED_DG2_RC_CCS,
            I915_FORMAT_MOD_4_TILED_MTL_RC_CCS_CC,
            I915_FORMAT_MOD_4_TILED_LNL_CCS,
            I915_FORMAT_MOD_4_TILED_BMG_CCS,
            u64::from(Modifier::I915_x_tiled),
            u64::from(Modifier::I915_y_tiled),
            i915_4_tiled,
        ];

        let plane_formats: Vec<ScanoutFormatModifier> = shared_mods
            .iter()
            .map(|&m| ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, m))
            .collect();
        let vulkan_mods: Vec<DrmFormatModifier> = shared_mods
            .iter()
            .map(|&m| DrmFormatModifier {
                fourcc: DRM_FORMAT_XRGB8888,
                modifier: m,
                sampleable: true,
                renderable: true,
            })
            .collect();

        let selected = negotiate_scanout_format(&plane_formats, &vulkan_mods, true);
        assert_eq!(
            selected,
            ScanoutFormatSelection {
                fourcc: Fourcc::Xrgb8888,
                modifiers: vec![
                    Modifier::I915_x_tiled,
                    Modifier::I915_y_tiled,
                    Modifier::from(i915_4_tiled),
                    Modifier::Linear,
                ],
                use_opaque: false,
            }
        );
    }

    #[test]
    fn negotiate_scanout_format_prefers_non_ccs_fourcc_and_falls_back_when_only_ccs_exists() {
        // When the first preferred FourCC (Xrgb8888) only intersects on CCS while a later
        // preferred FourCC (Xbgr8888) has non-CCS overlap, prefer the non-CCS FourCC.
        let plane_mixed = vec![
            ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS),
            ScanoutFormatModifier::new(DRM_FORMAT_XBGR8888, u64::from(Modifier::I915_y_tiled)),
            ScanoutFormatModifier::new(DRM_FORMAT_XBGR8888, DRM_FORMAT_MOD_LINEAR),
        ];
        let vk_mixed = vec![
            DrmFormatModifier {
                fourcc: DRM_FORMAT_XRGB8888,
                modifier: I915_FORMAT_MOD_Y_TILED_GEN12_RC_CCS,
                sampleable: true,
                renderable: true,
            },
            DrmFormatModifier {
                fourcc: DRM_FORMAT_XBGR8888,
                modifier: u64::from(Modifier::I915_y_tiled),
                sampleable: true,
                renderable: true,
            },
            DrmFormatModifier {
                fourcc: DRM_FORMAT_XBGR8888,
                modifier: DRM_FORMAT_MOD_LINEAR,
                sampleable: true,
                renderable: true,
            },
        ];
        let selected_non_ccs = negotiate_scanout_format(&plane_mixed, &vk_mixed, true);
        assert_eq!(
            selected_non_ccs,
            ScanoutFormatSelection {
                fourcc: Fourcc::Xbgr8888,
                modifiers: vec![Modifier::I915_y_tiled, Modifier::Linear],
                use_opaque: false,
            }
        );

        // Degenerate edge case: if every preferred FourCC ONLY shares Intel CCS modifiers, fall
        // back to the first preferred FourCC's CCS modifiers rather than leaving zero modifiers.
        let plane_ccs_only = vec![ScanoutFormatModifier::new(
            DRM_FORMAT_XRGB8888,
            I915_FORMAT_MOD_4_TILED_MTL_RC_CCS,
        )];
        let vk_ccs_only = vec![DrmFormatModifier {
            fourcc: DRM_FORMAT_XRGB8888,
            modifier: I915_FORMAT_MOD_4_TILED_MTL_RC_CCS,
            sampleable: true,
            renderable: true,
        }];
        let selected_ccs_fallback = negotiate_scanout_format(&plane_ccs_only, &vk_ccs_only, true);
        assert_eq!(
            selected_ccs_fallback,
            ScanoutFormatSelection {
                fourcc: Fourcc::Xrgb8888,
                modifiers: vec![Modifier::from(I915_FORMAT_MOD_4_TILED_MTL_RC_CCS)],
                use_opaque: false,
            }
        );

        // Non-Intel vendor modifiers (AMD/NVIDIA) are preserved unchanged.
        let amd_tiled: u64 = 0x0200_0000_0000_0004;
        let nv_tiled = u64::from(Modifier::Nvidia_16bx2_block_four_gob);
        let plane_other_vendors = vec![
            ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, amd_tiled),
            ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, nv_tiled),
            ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
        ];
        let vk_other_vendors = vec![
            DrmFormatModifier {
                fourcc: DRM_FORMAT_XRGB8888,
                modifier: amd_tiled,
                sampleable: true,
                renderable: true,
            },
            DrmFormatModifier {
                fourcc: DRM_FORMAT_XRGB8888,
                modifier: nv_tiled,
                sampleable: true,
                renderable: true,
            },
            DrmFormatModifier {
                fourcc: DRM_FORMAT_XRGB8888,
                modifier: DRM_FORMAT_MOD_LINEAR,
                sampleable: true,
                renderable: true,
            },
        ];
        let selected_vendors =
            negotiate_scanout_format(&plane_other_vendors, &vk_other_vendors, true);
        assert_eq!(
            selected_vendors,
            ScanoutFormatSelection {
                fourcc: Fourcc::Xrgb8888,
                modifiers: vec![
                    Modifier::from(amd_tiled),
                    Modifier::Nvidia_16bx2_block_four_gob,
                    Modifier::Linear,
                ],
                use_opaque: false,
            }
        );
    }

    #[test]
    fn is_non_desktop_connector_props_detects_non_zero_property_and_ignores_others() {
        // Explicit non-desktop = 1 (VR headset / HMD) must be skipped.
        assert!(is_non_desktop_connector_props([(
            b"non-desktop".as_slice(),
            1
        )]));
        // Any non-zero value is treated as non-desktop.
        assert!(is_non_desktop_connector_props([
            (b"DPMS".as_slice(), 0),
            (b"non-desktop".as_slice(), 2),
            (b"EDID".as_slice(), 42),
        ]));

        // Desktop display with non-desktop = 0 must NOT be skipped.
        assert!(!is_non_desktop_connector_props([(
            b"non-desktop".as_slice(),
            0
        )]));
        assert!(!is_non_desktop_connector_props([
            (b"DPMS".as_slice(), 3),
            (b"non-desktop".as_slice(), 0),
            (b"CRTC_ID".as_slice(), 51),
        ]));

        // Missing non-desktop property or empty list defaults to desktop display.
        assert!(!is_non_desktop_connector_props([]));
        assert!(!is_non_desktop_connector_props([
            (b"DPMS".as_slice(), 1),
            (b"EDID".as_slice(), 99),
            (b"Content Type".as_slice(), 1),
        ]));

        // Exact property name match only (ignore casing / underscore / prefix variants).
        assert!(!is_non_desktop_connector_props([
            (b"NON-DESKTOP".as_slice(), 1),
            (b"non_desktop".as_slice(), 1),
            (b"non-desktop-extra".as_slice(), 1),
        ]));

        // Unreadable DRM connector properties fail closed to desktop (`false`) without panicking.
        let fake_drm = FakeGammaDrmDevice::new();
        let conn = smithay::reexports::drm::control::connector::Handle::from(
            NonZeroU32::new(77).expect("non-zero connector handle"),
        );
        assert!(!connector_is_non_desktop(&fake_drm, conn));
    }

    #[test]
    fn client_framebuffer_cache_evicts_by_unified_buffer_id_and_enforces_lru_cap() {
        let mut cache: ClientFramebufferCache<u32> = ClientFramebufferCache::new(3);
        assert!(cache.is_empty());

        cache.insert(ClientBufferId(10), None, 1001);
        cache.insert(ClientBufferId(20), None, 1002);
        cache.insert(ClientBufferId(30), None, 1003);
        assert_eq!(cache.len(), 3);

        // Touch entry 10 so entry 20 becomes LRU.
        assert_eq!(cache.get(ClientBufferId(10)), Some(&1001));

        // Inserting a 4th entry must evict LRU entry 20.
        cache.insert(ClientBufferId(40), None, 1004);
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.get(ClientBufferId(20)), None);
        assert_eq!(cache.get(ClientBufferId(10)), Some(&1001));
        assert_eq!(cache.get(ClientBufferId(30)), Some(&1003));
        assert_eq!(cache.get(ClientBufferId(40)), Some(&1004));

        // Evicting by unified ClientBufferId removes matching entries cleanly.
        cache.evict(&[ClientBufferId(30), ClientBufferId(999)]);
        assert_eq!(cache.len(), 2);
        assert_eq!(cache.get(ClientBufferId(10)), Some(&1001));
        assert_eq!(cache.get(ClientBufferId(30)), None);
        assert_eq!(cache.get(ClientBufferId(40)), Some(&1004));

        cache.evict(&[ClientBufferId(10)]);
        assert_eq!(cache.len(), 1);
        assert_eq!(cache.get(ClientBufferId(10)), None);
        assert_eq!(cache.get(ClientBufferId(40)), Some(&1004));

        cache.clear();
        assert!(cache.is_empty());
    }

    #[test]
    fn select_free_dumb_slot_index_skips_active_and_pending_vblank_slots() {
        assert_eq!(select_free_dumb_slot_index(3, 0, Some(0), Some(1)), Some(2));
        assert_eq!(select_free_dumb_slot_index(3, 1, Some(1), Some(2)), Some(0));
        assert_eq!(select_free_dumb_slot_index(2, 0, Some(0), Some(1)), None);
        assert_eq!(select_free_dumb_slot_index(0, 0, None, None), None);
    }

    #[test]
    fn drm_frame_interval_matches_refresh_rate_and_clamps_floor() {
        let hz_60 = drm_frame_interval(60_000);
        assert_eq!(hz_60, Duration::from_micros(16_666));

        let hz_144 = drm_frame_interval(144_050);
        assert_eq!(hz_144, Duration::from_micros(6_942));

        // Zero or tiny refresh rate clamps cleanly to 1 Hz (never divides by zero).
        let clamped = drm_frame_interval(0);
        assert_eq!(clamped, Duration::from_secs(1));
    }

    #[test]
    fn argb8888_cursor_packing_bounds_default_sprite_in_64x64_with_transparent_surround() {
        let sprite = default_cursor_rgba();
        let src_w = u32::try_from(CURSOR_WIDTH).expect("positive cursor width");
        let src_h = u32::try_from(CURSOR_HEIGHT).expect("positive cursor height");
        let dst_w = 64_u32;
        let dst_h = 64_u32;
        // Include extra row padding (stride = 320 > 64 * 4 = 256) to verify pitch handling.
        let dst_pitch = 320_u32;
        let mut dst = vec![0xAA_u8; (dst_pitch * dst_h) as usize];

        pack_rgba_to_argb8888_cursor(&sprite, src_w, src_h, &mut dst, dst_w, dst_h, dst_pitch)
            .expect("pack default 16x22 pointer sprite into 64x64 ARGB8888 cursor buffer");

        // Top-left pixel (0, 0) of default cursor is the dark outline RGBA(11, 14, 20, 255) ->
        // little-endian ARGB8888 [B=20, G=14, R=11, A=255].
        assert_eq!(&dst[0..4], &[20, 14, 11, 255]);

        // Every pixel strictly outside the 16x22 sprite bounds inside the 64x64 buffer must be
        // cleared to fully transparent [0, 0, 0, 0].
        for y in 0..dst_h {
            for x in 0..dst_w {
                if x >= src_w || y >= src_h {
                    let off = (y * dst_pitch + x * 4) as usize;
                    assert_eq!(
                        &dst[off..off + 4],
                        &[0, 0, 0, 0],
                        "pixel ({x}, {y}) outside {src_w}x{src_h} sprite must be transparent"
                    );
                }
            }
        }

        // Verify premultiplied RGBA -> ARGB8888 conversion on semi-transparent pixels.
        let semi_rgba = [255_u8, 100, 50, 128];
        let mut small_dst = vec![0xFF_u8; 4 * 4 * 4];
        pack_rgba_to_argb8888_cursor(&semi_rgba, 1, 1, &mut small_dst, 4, 4, 16)
            .expect("pack semi-transparent 1x1 pixel");
        let expected_r = ((255_u16 * 128 + 127) / 255) as u8;
        let expected_g = ((100_u16 * 128 + 127) / 255) as u8;
        let expected_b = ((50_u16 * 128 + 127) / 255) as u8;
        assert_eq!(&small_dst[0..4], &[expected_b, expected_g, expected_r, 128]);
        assert_eq!(&small_dst[4..8], &[0, 0, 0, 0]);

        // Oversized sprite exceeding 64x64 cursor buffer must fail cleanly without panic.
        let oversized = vec![0_u8; (65 * 16 * 4) as usize];
        assert!(
            pack_rgba_to_argb8888_cursor(&oversized, 65, 16, &mut dst, dst_w, dst_h, dst_pitch)
                .is_err()
        );
    }

    #[test]
    fn hardware_cursor_policy_handles_default_named_hidden_and_surface_fallback() {
        let caps = HardwareCursorCaps {
            max_width: 64,
            max_height: 64,
            supports_argb8888: true,
        };

        // 1. Default / Named cursor -> uses hardware cursor plane with exact sprite hotspot.
        let default_status = CursorImageStatus::default_named();
        let default_src = classify_cursor_status(&default_status, false, false, None, None);
        assert_eq!(
            default_src,
            HardwareCursorSource::DefaultOrNamed {
                width: 16,
                height: 22,
                hotspot_x: 0,
                hotspot_y: 0,
            }
        );
        assert_eq!(
            plan_hardware_cursor(&caps, true, default_src, (640, 360)),
            HardwareCursorPlan::UseHardware {
                x: 640,
                y: 360,
                hotspot_x: 0,
                hotspot_y: 0,
            }
        );

        let named_pointer = CursorImageStatus::Named(CursorIcon::Pointer);
        let named_src =
            classify_cursor_status(&named_pointer, false, false, Some((24, 24, 7, 5)), None);
        assert_eq!(
            plan_hardware_cursor(&caps, true, named_src, (100, 200)),
            HardwareCursorPlan::UseHardware {
                x: 100,
                y: 200,
                hotspot_x: 7,
                hotspot_y: 5,
            }
        );

        // 2. Hidden cursor (or locked pointer) -> hides hardware cursor plane cleanly.
        let hidden_src =
            classify_cursor_status(&CursorImageStatus::Hidden, false, false, None, None);
        assert_eq!(hidden_src, HardwareCursorSource::Hidden);
        assert_eq!(
            plan_hardware_cursor(&caps, true, hidden_src, (640, 360)),
            HardwareCursorPlan::HideHardware
        );
        let locked_src = classify_cursor_status(&default_status, false, true, None, None);
        assert_eq!(
            plan_hardware_cursor(&caps, true, locked_src, (640, 360)),
            HardwareCursorPlan::HideHardware
        );

        // Visible shell launcher/overlay overrides hidden/locked cursor back to default HW cursor.
        let forced_default_src =
            classify_cursor_status(&CursorImageStatus::Hidden, true, true, None, None);
        assert_eq!(
            plan_hardware_cursor(&caps, true, forced_default_src, (320, 240)),
            HardwareCursorPlan::UseHardware {
                x: 320,
                y: 240,
                hotspot_x: 0,
                hotspot_y: 0,
            }
        );

        // 3. Custom Wayland Surface exceeding hardware cursor size -> FallbackSoftware.
        let oversized_surface = HardwareCursorSource::Surface {
            width: 128,
            height: 128,
            hotspot_x: 4,
            hotspot_y: 4,
            is_argb8888: true,
            can_upload_to_dumb: true,
        };
        assert_eq!(
            plan_hardware_cursor(&caps, true, oversized_surface, (500, 500)),
            HardwareCursorPlan::FallbackSoftware
        );

        // Unuploadable custom Surface (e.g. client DMA-BUF / subsurface tree) -> FallbackSoftware.
        let client_surface_fallback = HardwareCursorSource::Surface {
            width: 32,
            height: 32,
            hotspot_x: 2,
            hotspot_y: 2,
            is_argb8888: true,
            can_upload_to_dumb: false,
        };
        assert_eq!(
            plan_hardware_cursor(&caps, true, client_surface_fallback, (500, 500)),
            HardwareCursorPlan::FallbackSoftware
        );

        // Uploadable in-bounds ARGB8888 Surface -> UseHardware with surface hotspot.
        let uploadable_surface = HardwareCursorSource::Surface {
            width: 32,
            height: 32,
            hotspot_x: 4,
            hotspot_y: 6,
            is_argb8888: true,
            can_upload_to_dumb: true,
        };
        assert_eq!(
            plan_hardware_cursor(&caps, true, uploadable_surface, (500, 500)),
            HardwareCursorPlan::UseHardware {
                x: 500,
                y: 500,
                hotspot_x: 4,
                hotspot_y: 6,
            }
        );

        // 4. Hardware cursor unavailable (after DRM error) -> FallbackSoftware.
        assert_eq!(
            plan_hardware_cursor(&caps, false, default_src, (640, 360)),
            HardwareCursorPlan::FallbackSoftware
        );
    }

    #[test]
    fn overlay_plane_caps_extraction_detects_alpha_and_opaque_only_planes() {
        let alpha_formats = vec![
            ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
            ScanoutFormatModifier::new(DRM_FORMAT_ARGB8888, DRM_FORMAT_MOD_LINEAR),
            ScanoutFormatModifier::new(DRM_FORMAT_ABGR8888, DRM_FORMAT_MOD_LINEAR),
        ];
        let alpha_plane = build_overlay_plane_caps(0, alpha_formats.clone());
        assert_eq!(
            alpha_plane,
            OverlayPlaneCaps {
                plane_index: 0,
                formats: alpha_formats,
                supports_alpha: true,
            }
        );

        let opaque_formats = vec![
            ScanoutFormatModifier::new(DRM_FORMAT_XRGB8888, DRM_FORMAT_MOD_LINEAR),
            ScanoutFormatModifier::new(DRM_FORMAT_XBGR8888, DRM_FORMAT_MOD_LINEAR),
        ];
        let opaque_plane = build_overlay_plane_caps(1, opaque_formats.clone());
        assert_eq!(
            opaque_plane,
            OverlayPlaneCaps {
                plane_index: 1,
                formats: opaque_formats,
                supports_alpha: false,
            }
        );
    }

    #[test]
    fn atomic_cursor_error_fallback_emits_disable_plane_state_until_commit_applied() {
        let cursor_handle = plane::Handle::from(NonZeroU32::new(41).expect("non-zero plane"));
        let cursor_fb = framebuffer::Handle::from(NonZeroU32::new(77).expect("non-zero fb"));
        let mut tracker = AtomicCursorPlaneTracker::default();
        tracker.mark_ready();
        tracker.set_active(true);

        // Initial active commit attaches the cursor plane at `(pos - hotspot)`.
        let active_state = build_atomic_cursor_plane_state(
            tracker,
            cursor_handle,
            Some((cursor_fb, 64, 64)),
            (200, 150),
            (4, 6),
            smithay::utils::Transform::Normal,
        )
        .expect("active cursor must produce PlaneState");
        let cfg = active_state.config.expect("active cursor config");
        assert_eq!(cfg.dst.loc.x, 196);
        assert_eq!(cfg.dst.loc.y, 144);
        assert_eq!(cursor_plane_origin((200, 150), (4, 6)), (196, 144));
        tracker.mark_atomic_commit_applied();
        assert!(tracker.plane_attached);

        // On atomic cursor error, `disable_after_atomic_error` disables HW cursor availability
        // while keeping `plane_attached == true` so the next atomic commit emits `config: None`.
        tracker.disable_after_atomic_error();
        assert!(!tracker.is_active());
        assert!(tracker.plane_attached);

        let disable_state = build_atomic_cursor_plane_state(
            tracker,
            cursor_handle,
            Some((cursor_fb, 64, 64)),
            (200, 150),
            (4, 6),
            smithay::utils::Transform::Normal,
        )
        .expect("error fallback must still emit a disable PlaneState to prevent double cursors");
        assert_eq!(disable_state.handle, cursor_handle);
        assert!(disable_state.config.is_none());

        // Only after KMS accepts the disable commit does `plane_attached` clear.
        tracker.mark_atomic_commit_applied();
        assert!(!tracker.plane_attached);
        assert!(
            build_atomic_cursor_plane_state(
                tracker,
                cursor_handle,
                Some((cursor_fb, 64, 64)),
                (200, 150),
                (4, 6),
                smithay::utils::Transform::Normal,
            )
            .is_none()
        );
    }

    #[test]
    fn collect_composited_explicit_sync_points_traverses_window_subsurfaces_and_cursor_without_deadlock()
     {
        use std::os::unix::net::UnixStream;
        use std::sync::Arc;

        use kylver_core::Size;
        use smithay::reexports::wayland_server::Display;
        use wayland_client::{
            Connection, Dispatch, QueueHandle,
            protocol::{
                wl_compositor::{self, WlCompositor},
                wl_registry::{self, WlRegistry},
                wl_subcompositor::{self, WlSubcompositor},
                wl_subsurface::{self, WlSubsurface},
                wl_surface::{self, WlSurface as ClientWlSurface},
            },
        };
        use wayland_protocols::xdg::shell::client::{
            xdg_surface::{self, XdgSurface},
            xdg_toplevel::{self, XdgToplevel},
            xdg_wm_base::{self, XdgWmBase},
        };

        use crate::state::{ClientState, KylverState};

        #[derive(Default)]
        struct TestClient {
            compositor: Option<WlCompositor>,
            subcompositor: Option<WlSubcompositor>,
            wm_base: Option<XdgWmBase>,
        }

        impl Dispatch<WlRegistry, ()> for TestClient {
            fn event(
                state: &mut Self,
                registry: &WlRegistry,
                event: wl_registry::Event,
                (): &(),
                _conn: &Connection,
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
                            state.compositor = Some(registry.bind::<WlCompositor, _, _>(
                                name,
                                version.min(5),
                                qh,
                                (),
                            ));
                        }
                        "wl_subcompositor" => {
                            state.subcompositor = Some(registry.bind::<WlSubcompositor, _, _>(
                                name,
                                version.min(1),
                                qh,
                                (),
                            ));
                        }
                        "xdg_wm_base" => {
                            state.wm_base = Some(registry.bind::<XdgWmBase, _, _>(
                                name,
                                version.min(5),
                                qh,
                                (),
                            ));
                        }
                        _ => {}
                    }
                }
            }
        }

        impl Dispatch<WlCompositor, ()> for TestClient {
            fn event(
                _: &mut Self,
                _: &WlCompositor,
                _: wl_compositor::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<WlSubcompositor, ()> for TestClient {
            fn event(
                _: &mut Self,
                _: &WlSubcompositor,
                _: wl_subcompositor::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<ClientWlSurface, ()> for TestClient {
            fn event(
                _: &mut Self,
                _: &ClientWlSurface,
                _: wl_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<WlSubsurface, ()> for TestClient {
            fn event(
                _: &mut Self,
                _: &WlSubsurface,
                _: wl_subsurface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<XdgWmBase, ()> for TestClient {
            fn event(
                _: &mut Self,
                wm_base: &XdgWmBase,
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

        impl Dispatch<XdgSurface, ()> for TestClient {
            fn event(
                _: &mut Self,
                surface: &XdgSurface,
                event: xdg_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = event {
                    surface.ack_configure(serial);
                }
            }
        }

        impl Dispatch<XdgToplevel, ()> for TestClient {
            fn event(
                _: &mut Self,
                _: &XdgToplevel,
                _: xdg_toplevel::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        let mut display: Display<KylverState> = Display::new().expect("create Display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-drm-syncobj-test".to_owned(),
            Size::new(1920, 1080),
            true,
            None,
            None,
            None,
        )
        .expect("create KylverState");

        let (server_sock, client_sock) = UnixStream::pair().expect("UnixStream::pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::default()))
            .expect("insert test Wayland client");

        let conn = Connection::from_socket(client_sock).expect("client Connection");
        let mut queue = conn.new_event_queue::<TestClient>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut client = TestClient::default();

        for _ in 0..8 {
            conn.flush().expect("client flush");
            display
                .dispatch_clients(&mut state)
                .expect("server dispatch");
            display.flush_clients().expect("server flush");
            if let Some(guard) = conn.prepare_read() {
                let _ = guard.read();
            }
            queue
                .dispatch_pending(&mut client)
                .expect("client dispatch");
            if client.compositor.is_some()
                && client.subcompositor.is_some()
                && client.wm_base.is_some()
            {
                break;
            }
        }

        let compositor = client.compositor.as_ref().expect("wl_compositor bound");
        let subcompositor = client
            .subcompositor
            .as_ref()
            .expect("wl_subcompositor bound");
        let wm_base = client.wm_base.as_ref().expect("xdg_wm_base bound");

        let root_surface = compositor.create_surface(&qh, ());
        let child_surface = compositor.create_surface(&qh, ());
        let _subsurface = subcompositor.get_subsurface(&child_surface, &root_surface, &qh, ());
        let xdg_surface = wm_base.get_xdg_surface(&root_surface, &qh, ());
        let _toplevel = xdg_surface.get_toplevel(&qh, ());
        child_surface.commit();
        root_surface.commit();

        for _ in 0..4 {
            conn.flush().expect("client flush");
            display
                .dispatch_clients(&mut state)
                .expect("server dispatch");
            display.flush_clients().expect("server flush");
            if let Some(guard) = conn.prepare_read() {
                let _ = guard.read();
            }
            queue
                .dispatch_pending(&mut client)
                .expect("client dispatch");
        }

        assert_eq!(
            state.windows.len(),
            1,
            "client xdg_toplevel must be registered before collecting DRM sync points"
        );
        let server_surface = state
            .windows
            .values()
            .next()
            .and_then(|win| win.wl_surface())
            .expect("mapped toplevel server WlSurface");
        state.cursor_status = CursorImageStatus::Surface(server_surface);

        // Must traverse the window root surface, its child subsurface, and the cursor surface
        // without re-entering Smithay's per-surface `SurfaceData` mutex.
        let points = collect_composited_explicit_sync_points(&state);
        assert!(points.is_empty());
    }

    fn test_connector(id: u32) -> smithay::reexports::drm::control::connector::Handle {
        smithay::reexports::drm::control::connector::Handle::from(
            NonZeroU32::new(id).expect("non-zero connector"),
        )
    }

    fn test_crtc(id: u32) -> smithay::reexports::drm::control::crtc::Handle {
        smithay::reexports::drm::control::crtc::Handle::from(
            NonZeroU32::new(id).expect("non-zero crtc"),
        )
    }

    #[test]
    fn allocate_connector_crtcs_matches_overlapping_mst_dock_and_handles_starvation() {
        use std::collections::HashSet;

        use super::{ConnectorCrtcCandidate, allocate_connector_crtcs};

        let c1 = test_crtc(10);
        let c2 = test_crtc(20);
        let c3 = test_crtc(30);
        let dp1 = test_connector(101);
        let dp2 = test_connector(102);
        let dp3 = test_connector(103);
        let dp4 = test_connector(104);

        // Overlapping 3-monitor MST hub constraints where naive greedy allocation would assign
        // `dp1 -> c1` and then fail to match `dp2` (which only accepts `c1`). Kuhn's augmenting
        // path must reshuffle `dp1 -> c2`, `dp2 -> c1`, `dp3 -> c3`.
        let mst_three = vec![
            ConnectorCrtcCandidate {
                connector: dp1,
                name: "DP-1".to_owned(),
                possible_crtcs: vec![c1, c2],
            },
            ConnectorCrtcCandidate {
                connector: dp2,
                name: "DP-2".to_owned(),
                possible_crtcs: vec![c1],
            },
            ConnectorCrtcCandidate {
                connector: dp3,
                name: "DP-3".to_owned(),
                possible_crtcs: vec![c2, c3],
            },
        ];

        let matched_three = allocate_connector_crtcs(&mst_three, &[]);
        assert_eq!(matched_three.len(), 3);
        let assigned_crtcs: HashSet<_> = matched_three.iter().map(|&(_, crtc)| crtc).collect();
        assert_eq!(
            assigned_crtcs.len(),
            3,
            "every monitor must get a distinct CRTC"
        );
        assert!(matched_three.contains(&(dp1, c2)));
        assert!(matched_three.contains(&(dp2, c1)));
        assert!(matched_three.contains(&(dp3, c3)));

        // Adding a 4th connected monitor on a 3-CRTC GPU must allocate 3 distinct CRTCs and leave
        // the overflow 4th connector unmatched so the caller registers it disabled.
        let mut mst_four = mst_three;
        mst_four.push(ConnectorCrtcCandidate {
            connector: dp4,
            name: "DP-4".to_owned(),
            possible_crtcs: vec![c1, c2, c3],
        });
        let matched_four = allocate_connector_crtcs(&mst_four, &[]);
        assert_eq!(matched_four.len(), 3);
        assert!(
            matched_four.iter().all(|&(conn, _)| conn != dp4),
            "4th overflow monitor must remain unassigned under 3-CRTC starvation"
        );
    }

    #[test]
    fn allocate_connector_crtcs_preserves_existing_bindings_during_hotplug_without_flicker() {
        use super::{ConnectorCrtcCandidate, allocate_connector_crtcs};

        let c1 = test_crtc(1);
        let c2 = test_crtc(2);
        let edp1 = test_connector(11);
        let dp1 = test_connector(12);
        let hdmi1 = test_connector(13);

        // `eDP-1` is already active on `c1`. When `DP-1` (accepting [c1, c2]) and `HDMI-A-1`
        // (accepting only [c1]) are hotplugged, `eDP-1` MUST keep `c1` (zero flicker), `DP-1`
        // takes `c2`, and `HDMI-A-1` cannot evict locked `eDP-1`.
        let candidates = vec![
            ConnectorCrtcCandidate {
                connector: edp1,
                name: "eDP-1".to_owned(),
                possible_crtcs: vec![c1, c2],
            },
            ConnectorCrtcCandidate {
                connector: dp1,
                name: "DP-1".to_owned(),
                possible_crtcs: vec![c1, c2],
            },
            ConnectorCrtcCandidate {
                connector: hdmi1,
                name: "HDMI-A-1".to_owned(),
                possible_crtcs: vec![c1],
            },
        ];

        let existing = vec![(edp1, c1)];
        let after_hotplug = allocate_connector_crtcs(&candidates, &existing);
        assert_eq!(after_hotplug, vec![(edp1, c1), (dp1, c2)]);

        // Once `eDP-1` is unplugged, `c1` is freed for `HDMI-A-1` while `DP-1` remains locked on
        // `c2` with zero modeset/flicker.
        let after_unplug_candidates = vec![candidates[1].clone(), candidates[2].clone()];
        let after_unplug = allocate_connector_crtcs(&after_unplug_candidates, &after_hotplug);
        assert_eq!(after_unplug, vec![(dp1, c2), (hdmi1, c1)]);
    }

    #[test]
    fn multi_output_hardware_cursor_activates_strictly_on_pointer_containing_output() {
        use kylver_core::{OutputId, Rect};
        use smithay::utils::{Logical, Point, Transform};

        use super::{map_point_logical_to_physical, select_cursor_owner_output};

        let out_left = OutputId(1);
        let out_right = OutputId(2);
        let out_mirror = OutputId(3);
        let out_disabled = OutputId(4);

        let outputs = vec![
            (out_left, Rect::new(0.0, 0.0, 1920.0, 1080.0), true, false),
            (
                out_right,
                Rect::new(1920.0, 0.0, 1280.0, 720.0),
                true,
                false,
            ),
            // Mirrored output overlaps left output rect but must never steal HW cursor ownership.
            (out_mirror, Rect::new(0.0, 0.0, 1920.0, 1080.0), true, true),
            (
                out_disabled,
                Rect::new(3200.0, 0.0, 1920.0, 1080.0),
                false,
                false,
            ),
        ];

        let left_plane = plane::Handle::from(NonZeroU32::new(51).expect("left cursor plane"));
        let right_plane = plane::Handle::from(NonZeroU32::new(52).expect("right cursor plane"));
        let left_fb = framebuffer::Handle::from(NonZeroU32::new(81).expect("left fb"));
        let right_fb = framebuffer::Handle::from(NonZeroU32::new(82).expect("right fb"));

        let mut left_tracker = AtomicCursorPlaneTracker::default();
        left_tracker.mark_ready();
        let mut right_tracker = AtomicCursorPlaneTracker::default();
        right_tracker.mark_ready();

        // Pointer starts on left output (scale 1.0) -> left owns cursor, right stays hidden.
        let p_left = Point::<f64, Logical>::from((500.0, 300.0));
        assert_eq!(select_cursor_owner_output(&outputs, p_left), Some(out_left));
        left_tracker.set_active(true);
        right_tracker.set_active(false);

        let left_active = build_atomic_cursor_plane_state(
            left_tracker,
            left_plane,
            Some((left_fb, 64, 64)),
            map_point_logical_to_physical(
                500.0,
                300.0,
                1.0,
                (1920, 1080),
                kylver_gpu::OutputTransform::Normal,
            ),
            (0, 0),
            Transform::Normal,
        )
        .expect("left output cursor plane must activate");
        assert!(left_active.config.is_some());
        assert!(
            build_atomic_cursor_plane_state(
                right_tracker,
                right_plane,
                Some((right_fb, 64, 64)),
                (0, 0),
                (0, 0),
                Transform::Normal,
            )
            .is_none(),
            "right output cursor plane must stay detached while pointer is on left output"
        );
        left_tracker.mark_atomic_commit_applied();
        assert!(left_tracker.plane_attached);

        // Pointer crosses onto right output (origin x=1920, 150% scale => 1920x1080 physical).
        let p_right = Point::<f64, Logical>::from((2120.0, 100.0));
        assert_eq!(
            select_cursor_owner_output(&outputs, p_right),
            Some(out_right)
        );
        left_tracker.set_active(false);
        right_tracker.set_active(true);

        // Left output MUST emit a disable PlaneState (`config: None`) to avoid a ghost cursor!
        let left_disable = build_atomic_cursor_plane_state(
            left_tracker,
            left_plane,
            Some((left_fb, 64, 64)),
            (500, 300),
            (0, 0),
            Transform::Normal,
        )
        .expect("left output must emit disable PlaneState when pointer leaves");
        assert!(left_disable.config.is_none());
        left_tracker.mark_atomic_commit_applied();
        assert!(!left_tracker.plane_attached);

        // Right output activates at local `(2120 - 1920) * 1.5 = 300`, `100 * 1.5 = 150`.
        let right_phys = map_point_logical_to_physical(
            p_right.x - 1920.0,
            p_right.y,
            1.5,
            (1920, 1080),
            kylver_gpu::OutputTransform::Normal,
        );
        assert_eq!(right_phys, (300, 150));
        let right_active = build_atomic_cursor_plane_state(
            right_tracker,
            right_plane,
            Some((right_fb, 64, 64)),
            right_phys,
            (6, 8),
            Transform::Normal,
        )
        .expect("right output cursor plane must activate");
        let cfg = right_active.config.expect("right cursor config");
        assert_eq!(cfg.dst.loc.x, 294);
        assert_eq!(cfg.dst.loc.y, 142);

        // Pointer over disabled output space returns None.
        assert_eq!(
            select_cursor_owner_output(&outputs, Point::<f64, Logical>::from((3300.0, 200.0))),
            None
        );
    }

    #[derive(Default)]
    struct FakeGammaDrmState {
        next_blob_id: u64,
        live_blobs: std::collections::HashSet<u64>,
        created_blobs: Vec<(u64, usize)>,
        destroyed_blobs: Vec<u64>,
        set_prop_calls: Vec<(u32, u32, u64)>,
        legacy_set_gamma_calls: Vec<(u32, usize, u16)>,
        fail_set_property: bool,
        fail_legacy_set_gamma: bool,
    }

    struct FakeGammaDrmDevice {
        dummy_fd: std::fs::File,
        state: std::cell::RefCell<FakeGammaDrmState>,
    }

    impl FakeGammaDrmDevice {
        fn new() -> Self {
            Self {
                dummy_fd: std::fs::File::open("/dev/null").expect("open /dev/null for mock DRM fd"),
                state: std::cell::RefCell::new(FakeGammaDrmState {
                    next_blob_id: 200,
                    ..FakeGammaDrmState::default()
                }),
            }
        }
    }

    impl std::os::unix::io::AsFd for FakeGammaDrmDevice {
        fn as_fd(&self) -> std::os::unix::io::BorrowedFd<'_> {
            self.dummy_fd.as_fd()
        }
    }

    impl smithay::reexports::drm::Device for FakeGammaDrmDevice {}

    impl smithay::reexports::drm::control::Device for FakeGammaDrmDevice {
        fn set_property<T: smithay::reexports::drm::control::ResourceHandle>(
            &self,
            handle: T,
            prop: smithay::reexports::drm::control::property::Handle,
            value: smithay::reexports::drm::control::property::RawValue,
        ) -> std::io::Result<()> {
            let mut st = self.state.borrow_mut();
            st.set_prop_calls.push((handle.into(), prop.into(), value));
            if st.fail_set_property {
                return Err(std::io::Error::other(
                    "simulated GAMMA_LUT set_property error",
                ));
            }
            Ok(())
        }

        fn create_property_blob<T>(
            &self,
            _data: &T,
        ) -> std::io::Result<smithay::reexports::drm::control::property::Value<'static>> {
            let mut st = self.state.borrow_mut();
            let id = st.next_blob_id;
            st.next_blob_id += 1;
            st.live_blobs.insert(id);
            st.created_blobs.push((id, std::mem::size_of::<T>()));
            Ok(smithay::reexports::drm::control::property::Value::Blob(id))
        }

        fn destroy_property_blob(&self, blob: u64) -> std::io::Result<()> {
            let mut st = self.state.borrow_mut();
            st.live_blobs.remove(&blob);
            st.destroyed_blobs.push(blob);
            Ok(())
        }

        fn set_gamma(
            &self,
            crtc: smithay::reexports::drm::control::crtc::Handle,
            red: &[u16],
            _green: &[u16],
            _blue: &[u16],
        ) -> std::io::Result<()> {
            let mut st = self.state.borrow_mut();
            st.legacy_set_gamma_calls.push((
                crtc.into(),
                red.len(),
                red.last().copied().unwrap_or(0),
            ));
            if st.fail_legacy_set_gamma {
                return Err(std::io::Error::other("simulated legacy set_gamma error"));
            }
            Ok(())
        }
    }

    #[test]
    fn drm_gamma_controller_blob_lifecycle_dedup_and_zero_leak_error_cleanup() {
        use smithay::reexports::drm::control::property;

        use super::DrmGammaController;
        use crate::gamma_control::GammaLut;

        let drm = FakeGammaDrmDevice::new();
        let crtc = test_crtc(42);
        let prop = property::Handle::from(NonZeroU32::new(88).expect("non-zero prop"));
        let mut ctrl = DrmGammaController::from_probed_for_test(Some(prop), 256);
        assert!(ctrl.supported());
        assert_eq!(ctrl.gamma_size(), 256);

        // 1. Applying a 256-entry LUT creates an exact 2048-byte DRM blob (`256 * 8`), NOT a
        //    24-byte Vec header, and commits it via `set_property`.
        let lut_a = GammaLut::identity(256);
        assert!(ctrl.apply_lut(&drm, crtc, &lut_a).expect("apply lut_a"));
        assert_eq!(ctrl.active_blob_id(), Some(200));
        assert_eq!(drm.state.borrow().created_blobs, vec![(200, 256 * 8)]);
        assert_eq!(drm.state.borrow().live_blobs.len(), 1);

        // 2. Identical LUT is deduplicated with ZERO ioctls.
        let calls_before = drm.state.borrow().set_prop_calls.len();
        assert!(ctrl.apply_lut(&drm, crtc, &lut_a).expect("dedup lut_a"));
        assert_eq!(drm.state.borrow().set_prop_calls.len(), calls_before);
        assert_eq!(drm.state.borrow().created_blobs.len(), 1);

        // 3. Replacing with a new LUT creates blob 201, commits it, and destroys old blob 200.
        let mut lut_b = GammaLut::identity(256);
        lut_b.blue[255] = 0x8000;
        assert!(ctrl.apply_lut(&drm, crtc, &lut_b).expect("apply lut_b"));
        assert_eq!(ctrl.active_blob_id(), Some(201));
        assert_eq!(drm.state.borrow().destroyed_blobs, vec![200]);
        assert_eq!(drm.state.borrow().live_blobs.len(), 1);
        assert!(drm.state.borrow().live_blobs.contains(&201));

        // 4. Simulated `set_property` failure MUST destroy newly created blob 202 immediately
        //    (zero leak), preserve previous `active_blob` 201, and invalidate dedup cache so a
        //    subsequent retry of `lut_b` re-commits cleanly once the error clears.
        drm.state.borrow_mut().fail_set_property = true;
        let mut lut_c = GammaLut::identity(256);
        lut_c.green[128] = 0x4000;
        assert!(ctrl.apply_lut(&drm, crtc, &lut_c).is_err());
        assert_eq!(ctrl.active_blob_id(), Some(201));
        assert_eq!(drm.state.borrow().destroyed_blobs, vec![200, 202]);
        assert_eq!(drm.state.borrow().live_blobs.len(), 1);
        assert!(drm.state.borrow().live_blobs.contains(&201));

        // 5. `reset()` destroys active blob 201 EVEN when `set_property(0)` fails (zero leak).
        ctrl.reset(&drm, crtc);
        assert_eq!(ctrl.active_blob_id(), None);
        assert!(
            drm.state.borrow().live_blobs.is_empty(),
            "all GAMMA_LUT blobs must be destroyed on reset even under set_property errors"
        );
        assert_eq!(drm.state.borrow().destroyed_blobs, vec![200, 202, 201]);

        // 6. Length mismatch returns Err without issuing any DRM ioctl.
        drm.state.borrow_mut().fail_set_property = false;
        let wrong_len = GammaLut::identity(128);
        assert!(ctrl.apply_lut(&drm, crtc, &wrong_len).is_err());
    }

    #[test]
    fn drm_gamma_controller_falls_back_to_legacy_set_gamma_and_resets_to_identity() {
        use super::DrmGammaController;
        use crate::gamma_control::GammaLut;

        let drm = FakeGammaDrmDevice::new();
        let crtc = test_crtc(43);
        let mut ctrl = DrmGammaController::from_probed_for_test(None, 256);
        assert!(ctrl.supported());

        let mut warm = GammaLut::identity(256);
        warm.red[255] = 0xE000;
        assert!(
            ctrl.apply_lut(&drm, crtc, &warm)
                .expect("apply legacy gamma")
        );
        assert!(drm.state.borrow().created_blobs.is_empty());
        assert_eq!(
            drm.state.borrow().legacy_set_gamma_calls,
            vec![(43, 256, 0xE000)]
        );

        // Deduplicated on repeat.
        assert!(
            ctrl.apply_lut(&drm, crtc, &warm)
                .expect("dedup legacy gamma")
        );
        assert_eq!(drm.state.borrow().legacy_set_gamma_calls.len(), 1);

        // Reset restores identity ramp (`red[255] == 0xFFFF`).
        ctrl.reset(&drm, crtc);
        assert_eq!(
            drm.state.borrow().legacy_set_gamma_calls,
            vec![(43, 256, 0xE000), (43, 256, 0xFFFF)]
        );
    }

    #[test]
    fn plane_rotation_support_check_vs_prerotate_fallback_and_cursor_hotspot_transform() {
        use kylver_gpu::OutputTransform;
        use smithay::utils::Transform;

        use super::{
            PlaneTransformPlan, map_buffer_hotspot_for_transform, map_point_logical_to_physical,
            resolve_plane_transform_for_buffer,
        };
        use crate::cursor_theme::CursorSprite;

        let hw_supported = [
            OutputTransform::Normal,
            OutputTransform::Rotate90,
            OutputTransform::Rotate180,
            OutputTransform::Rotate270,
        ];
        let no_hw_rotation = [OutputTransform::Normal];

        // Composited buffer already pre-rotated by StageBSceneHost -> ALWAYS pass Transform::Normal
        // to KMS (zero double rotation).
        assert_eq!(
            resolve_plane_transform_for_buffer(
                OutputTransform::Rotate90,
                OutputTransform::Rotate90,
                &hw_supported,
            ),
            PlaneTransformPlan {
                kms_transform: Transform::Normal,
                pre_rotate: OutputTransform::Normal,
            }
        );

        // Unrotated buffer + plane supports hardware rotation -> pass real Transform::_90 to KMS.
        assert_eq!(
            resolve_plane_transform_for_buffer(
                OutputTransform::Normal,
                OutputTransform::Rotate90,
                &hw_supported,
            ),
            PlaneTransformPlan {
                kms_transform: Transform::_90,
                pre_rotate: OutputTransform::Normal,
            }
        );

        // Unrotated buffer + plane lacks `"rotation"` property -> pre-rotate in software/scene and
        // pass Transform::Normal to KMS.
        assert_eq!(
            resolve_plane_transform_for_buffer(
                OutputTransform::Normal,
                OutputTransform::Rotate270,
                &no_hw_rotation,
            ),
            PlaneTransformPlan {
                kms_transform: Transform::Normal,
                pre_rotate: OutputTransform::Rotate270,
            }
        );

        // Verify logical-to-physical pointer mapping for 90° and 180° rotated outputs.
        assert_eq!(
            map_point_logical_to_physical(
                100.0,
                200.0,
                1.0,
                (1920, 1080),
                OutputTransform::Rotate90
            ),
            (200, 980)
        );
        assert_eq!(
            map_point_logical_to_physical(
                100.0,
                200.0,
                1.0,
                (1920, 1080),
                OutputTransform::Rotate180
            ),
            (1820, 880)
        );

        // Verify hardware cursor buffer hotspot transform agrees with `CursorSprite::transformed`.
        let sprite = CursorSprite {
            width: 16,
            height: 22,
            hotspot_x: 3,
            hotspot_y: 5,
            logical_width: 16,
            logical_height: 22,
            logical_hotspot_x: 3,
            logical_hotspot_y: 5,
            scale_120: 120,
            rgba8_premul: vec![0; 16 * 22 * 4],
            argb8888_premul: vec![0; 16 * 22 * 4],
        };
        let rotated_90 = sprite.transformed(OutputTransform::Rotate90);
        assert_eq!(
            (rotated_90.hotspot_x, rotated_90.hotspot_y),
            map_buffer_hotspot_for_transform(3, 5, 16, 22, Transform::_90)
        );
        let rotated_270 = sprite.transformed(OutputTransform::Rotate270);
        assert_eq!(
            (rotated_270.hotspot_x, rotated_270.hotspot_y),
            map_buffer_hotspot_for_transform(3, 5, 16, 22, Transform::_270)
        );
    }

    #[test]
    fn plan_drm_output_change_dispatch_targets_exact_output_and_handles_overflow_and_mirror() {
        use kylver_core::OutputId;

        use super::{
            DrmOutputChangeDispatchPlan, DrmOutputDispatchSlot, plan_drm_output_change_dispatch,
        };
        use crate::monitors::PendingOutputChange;

        let slots = vec![
            DrmOutputDispatchSlot {
                output_id: OutputId(1),
                name: "DP-1".to_owned(),
                has_crtc_slot: true,
                enabled: true,
                scale_120: 120,
                transform: 0,
                mirror_of: None,
            },
            DrmOutputDispatchSlot {
                output_id: OutputId(2),
                name: "HDMI-A-1".to_owned(),
                has_crtc_slot: true,
                enabled: true,
                scale_120: 180,
                transform: 0,
                mirror_of: None,
            },
            DrmOutputDispatchSlot {
                output_id: OutputId(3),
                name: "DP-2".to_owned(),
                has_crtc_slot: false,
                enabled: false,
                scale_120: 120,
                transform: 0,
                mirror_of: None,
            },
        ];

        // 1. Disabling HDMI-A-1 targets ONLY OutputId(2) and clears mirror_of.
        let disable_hdmi = PendingOutputChange {
            name: "HDMI-A-1".to_owned(),
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            scale_120: 180,
            transform: 1,
            x: 1920,
            y: 0,
            enabled: false,
            mirror_of: Some("DP-1".to_owned()),
            vrr: VrrMode::Off,
            tearing: kylver_gpu::TearingPolicy::Fullscreen,
        };
        assert_eq!(
            plan_drm_output_change_dispatch(&slots, &disable_hdmi),
            DrmOutputChangeDispatchPlan::UpdateSlot {
                output_id: OutputId(2),
                disable_crtc: true,
                enable_crtc: false,
                scale_120: 180,
                transform: 1,
                mirror_of: None,
                tearing_policy: kylver_gpu::TearingPolicy::Fullscreen,
            }
        );

        // 2. Enabling mirror HDMI-A-1 -> DP-1 resolves OutputId(1) without touching DP-1.
        let mirror_hdmi = PendingOutputChange {
            enabled: true,
            ..disable_hdmi
        };
        assert_eq!(
            plan_drm_output_change_dispatch(&slots, &mirror_hdmi),
            DrmOutputChangeDispatchPlan::UpdateSlot {
                output_id: OutputId(2),
                disable_crtc: false,
                enable_crtc: false,
                scale_120: 180,
                transform: 1,
                mirror_of: Some(OutputId(1)),
                tearing_policy: kylver_gpu::TearingPolicy::Fullscreen,
            }
        );

        // 3. Requesting enable on CRTC-starved overflow DP-2 triggers PromoteOverflow.
        let enable_overflow = PendingOutputChange {
            name: "DP-2".to_owned(),
            width: 2560,
            height: 1440,
            refresh_mhz: 144_000,
            scale_120: 120,
            transform: 0,
            x: 3840,
            y: 0,
            enabled: true,
            mirror_of: None,
            vrr: VrrMode::Off,
            tearing: kylver_gpu::TearingPolicy::Always,
        };
        assert_eq!(
            plan_drm_output_change_dispatch(&slots, &enable_overflow),
            DrmOutputChangeDispatchPlan::PromoteOverflow {
                output_id: OutputId(3),
            }
        );

        // 4. Unknown connector name returns UnknownOutput cleanly.
        let unknown = PendingOutputChange {
            name: "VGA-1".to_owned(),
            ..enable_overflow
        };
        assert_eq!(
            plan_drm_output_change_dispatch(&slots, &unknown),
            DrmOutputChangeDispatchPlan::UnknownOutput
        );
    }

    #[test]
    fn order_pending_output_changes_places_disables_before_enables_stably() {
        use super::order_pending_output_changes;
        use crate::monitors::PendingOutputChange;

        let make_change = |name: &str, enabled: bool| PendingOutputChange {
            name: name.to_owned(),
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            scale_120: 120,
            transform: 0,
            x: 0,
            y: 0,
            enabled,
            mirror_of: None,
            vrr: VrrMode::Off,
            tearing: kylver_gpu::TearingPolicy::Off,
        };

        let mut batch = vec![
            make_change("DP-1", true),
            make_change("DP-2", true),
            make_change("HDMI-A-1", false),
            make_change("DP-3", false),
        ];

        order_pending_output_changes(&mut batch);

        let ordered: Vec<(&str, bool)> =
            batch.iter().map(|c| (c.name.as_str(), c.enabled)).collect();
        assert_eq!(
            ordered,
            vec![
                ("HDMI-A-1", false),
                ("DP-3", false),
                ("DP-1", true),
                ("DP-2", true),
            ],
            "disables must execute before enables while preserving relative order within each group"
        );
    }

    #[test]
    fn hardware_cursor_rotation_fallback_preserves_availability_and_swaps_nonsquare_dst_axes() {
        use kylver_gpu::OutputTransform;
        use smithay::utils::Transform;

        use super::{
            PlaneTransformPlan, downgrade_cursor_transform_support,
            resolve_plane_transform_for_buffer,
        };

        let cursor_handle = plane::Handle::from(NonZeroU32::new(61).expect("non-zero plane"));
        let cursor_fb = framebuffer::Handle::from(NonZeroU32::new(91).expect("non-zero fb"));
        let mut tracker = AtomicCursorPlaneTracker::default();
        tracker.mark_ready();
        tracker.set_active(true);

        // Non-square 64x32 cursor buffer must swap `dst` dimensions to 32x64 for 90°/270°.
        let normal_state = build_atomic_cursor_plane_state(
            tracker,
            cursor_handle,
            Some((cursor_fb, 64, 32)),
            (400, 300),
            (2, 4),
            Transform::Normal,
        )
        .expect("normal cursor plane state");
        let normal_cfg = normal_state.config.expect("normal config");
        assert_eq!((normal_cfg.dst.size.w, normal_cfg.dst.size.h), (64, 32));

        let rot90_state = build_atomic_cursor_plane_state(
            tracker,
            cursor_handle,
            Some((cursor_fb, 64, 32)),
            (400, 300),
            (2, 4),
            Transform::_90,
        )
        .expect("90-deg rotated cursor plane state");
        let rot90_cfg = rot90_state.config.expect("90-deg config");
        assert_eq!((rot90_cfg.dst.size.w, rot90_cfg.dst.size.h), (32, 64));

        let rot270_state = build_atomic_cursor_plane_state(
            tracker,
            cursor_handle,
            Some((cursor_fb, 64, 32)),
            (400, 300),
            (2, 4),
            Transform::_270,
        )
        .expect("270-deg rotated cursor plane state");
        let rot270_cfg = rot270_state.config.expect("270-deg config");
        assert_eq!((rot270_cfg.dst.size.w, rot270_cfg.dst.size.h), (32, 64));

        // When an atomic commit with `Transform::_90` fails, downgrading cursor transform support
        // shrinks `supported_transforms` to `[Normal]` without disabling `tracker.available`, so
        // the next redraw pre-rotates via `CursorSprite::transformed` and commits `Normal`.
        let mut supported = vec![
            OutputTransform::Normal,
            OutputTransform::Rotate90,
            OutputTransform::Rotate180,
            OutputTransform::Rotate270,
        ];
        assert!(downgrade_cursor_transform_support(
            &mut supported,
            Transform::_90
        ));
        assert_eq!(supported, vec![OutputTransform::Normal]);
        assert!(tracker.available);
        assert_eq!(
            resolve_plane_transform_for_buffer(
                OutputTransform::Normal,
                OutputTransform::Rotate90,
                &supported,
            ),
            PlaneTransformPlan {
                kms_transform: Transform::Normal,
                pre_rotate: OutputTransform::Rotate90,
            }
        );

        // Once already downgraded to `Transform::Normal`, a subsequent error returns `false` so
        // the caller escalates to full software cursor fallback.
        assert!(!downgrade_cursor_transform_support(
            &mut supported,
            Transform::Normal
        ));
    }

    #[test]
    fn pointer_obstructed_above_windows_uses_panel_output_local_coords_on_secondary_monitor() {
        use std::collections::HashMap;
        use std::os::unix::net::UnixStream;
        use std::sync::Arc;

        use kylver_core::{OutputId, Size};
        use kylver_protocol::{
            ipc::OutputSummary,
            wayland::client::{
                kylver_shell_manager_v1::{
                    self, KylverShellManagerV1, PanelLayer as ClientLayer, PanelRole as ClientRole,
                },
                kylver_shell_panel_v1::{self, KylverShellPanelV1},
            },
        };
        use smithay::reexports::wayland_server::Display;
        use wayland_client::{
            Connection, Dispatch, QueueHandle,
            protocol::{
                wl_compositor::{self, WlCompositor},
                wl_output::{self, WlOutput},
                wl_registry::{self, WlRegistry},
                wl_surface::{self, WlSurface as ClientWlSurface},
            },
        };

        use super::pointer_obstructed_above_windows;
        use crate::state::{ClientState, KylverState};

        #[derive(Default)]
        struct SecondaryPanelClient {
            compositor: Option<WlCompositor>,
            manager: Option<KylverShellManagerV1>,
            outputs: Vec<(u32, WlOutput)>,
            output_names: HashMap<u32, String>,
        }

        impl Dispatch<WlRegistry, ()> for SecondaryPanelClient {
            fn event(
                state: &mut Self,
                registry: &WlRegistry,
                event: wl_registry::Event,
                (): &(),
                _conn: &Connection,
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
                            state.compositor = Some(registry.bind::<WlCompositor, _, _>(
                                name,
                                version.min(5),
                                qh,
                                (),
                            ));
                        }
                        "kylver_shell_manager_v1" => {
                            state.manager = Some(registry.bind::<KylverShellManagerV1, _, _>(
                                name,
                                version.min(1),
                                qh,
                                (),
                            ));
                        }
                        "wl_output" => {
                            let output =
                                registry.bind::<WlOutput, _, _>(name, version.min(4), qh, name);
                            state.outputs.push((name, output));
                        }
                        _ => {}
                    }
                }
            }
        }

        impl Dispatch<WlCompositor, ()> for SecondaryPanelClient {
            fn event(
                _: &mut Self,
                _: &WlCompositor,
                _: wl_compositor::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<ClientWlSurface, ()> for SecondaryPanelClient {
            fn event(
                _: &mut Self,
                _: &ClientWlSurface,
                _: wl_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<WlOutput, u32> for SecondaryPanelClient {
            fn event(
                state: &mut Self,
                _: &WlOutput,
                event: wl_output::Event,
                global_id: &u32,
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let wl_output::Event::Name { name } = event {
                    state.output_names.insert(*global_id, name);
                }
            }
        }

        impl Dispatch<KylverShellManagerV1, ()> for SecondaryPanelClient {
            fn event(
                _: &mut Self,
                _: &KylverShellManagerV1,
                _: kylver_shell_manager_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        impl Dispatch<KylverShellPanelV1, ()> for SecondaryPanelClient {
            fn event(
                _: &mut Self,
                _: &KylverShellPanelV1,
                _: kylver_shell_panel_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        let mut display: Display<KylverState> = Display::new().expect("create Display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-drm-secondary-panel-test".to_owned(),
            Size::new(1920, 1080),
            false,
            None,
            None,
            None,
        )
        .expect("create KylverState");

        let out2_id = state.add_output(OutputSummary {
            name: "DP-2".to_owned(),
            width: 1920,
            height: 1080,
            refresh_mhz: 60_000,
            scale_120: 120,
            x: 1920,
            y: 0,
            ..OutputSummary::default()
        });
        assert_eq!(out2_id, OutputId(2));

        let (server_sock, client_sock) = UnixStream::pair().expect("UnixStream::pair");
        let _server_client = display
            .handle()
            .insert_client(server_sock, Arc::new(ClientState::trusted_shell()))
            .expect("insert trusted shell client");

        let conn = Connection::from_socket(client_sock).expect("client Connection");
        let mut queue = conn.new_event_queue::<SecondaryPanelClient>();
        let qh = queue.handle();
        let _registry = conn.display().get_registry(&qh, ());
        let mut client = SecondaryPanelClient::default();

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    queue: &mut wayland_client::EventQueue<SecondaryPanelClient>,
                    client: &mut SecondaryPanelClient| {
            for _ in 0..8 {
                conn.flush().expect("client flush");
                display.dispatch_clients(state).expect("server dispatch");
                display.flush_clients().expect("server flush");
                if let Some(guard) = conn.prepare_read() {
                    let _ = guard.read();
                }
                queue.dispatch_pending(client).expect("client dispatch");
            }
        };

        pump(&mut display, &mut state, &conn, &mut queue, &mut client);
        let wl_out2 = client
            .outputs
            .iter()
            .find(|(id, _)| client.output_names.get(id).map(String::as_str) == Some("DP-2"))
            .map(|(_, o)| o.clone())
            .expect("wl_output for DP-2");
        let compositor = client.compositor.clone().expect("wl_compositor");
        let manager = client.manager.clone().expect("kylver_shell_manager_v1");

        // Pin a visible top bar to secondary monitor DP-2 (origin x=1920) with output-local
        // geometry `(0, 0, 1920, 36)`.
        let surf = compositor.create_surface(&qh, ());
        let panel = manager.create_panel(
            &surf,
            Some(&wl_out2),
            ClientRole::Bar,
            ClientLayer::Bar,
            "bar:DP-2".to_owned(),
            &qh,
            (),
        );
        panel.set_geometry(0, 0, 1920, 36);
        panel.set_visible(1);
        surf.commit();
        pump(&mut display, &mut state, &conn, &mut queue, &mut client);

        // Pointer at `(100, 18)` is on primary monitor (x < 1920) and must NOT hit DP-2's bar.
        state.pointer_location = (100.0, 18.0).into();
        assert!(
            !pointer_obstructed_above_windows(&state),
            "primary monitor pointer must not falsely hit secondary monitor panel at local (0, 0)"
        );

        // Pointer at `(2020, 18)` (`1920 + 100`, y=18) lies inside DP-2's bar -> obstructed!
        state.pointer_location = (2020.0, 18.0).into();
        assert!(
            pointer_obstructed_above_windows(&state),
            "pointer inside secondary monitor bar must report obstruction"
        );

        // Pointer at `(2020, 200)` lies below DP-2's bar -> unobstructed.
        state.pointer_location = (2020.0, 200.0).into();
        assert!(!pointer_obstructed_above_windows(&state));
    }

    #[test]
    fn reconcile_disabled_slots_rescues_last_disabled_slot_and_demotes_crtc_mismatch() {
        use std::collections::HashMap;

        use super::{
            ConnectorCrtcCandidate, DisabledSlotReconcileAction, allocate_connector_crtcs,
            classify_disabled_slot_reconcile_action,
        };

        let c1 = test_crtc(1);
        let c2 = test_crtc(2);
        let dp1 = test_connector(101);
        let hdmi1 = test_connector(102);

        // 1. Last active monitor (`dp1`) disconnects; remaining disabled `hdmi1` (holding `c2`) is
        //    rescued by `allocate_connector_crtcs` onto `c2` -> `RescueInPlace`.
        let rescued_same_crtc: HashMap<_, _> = allocate_connector_crtcs(
            &[ConnectorCrtcCandidate {
                connector: hdmi1,
                name: "HDMI-A-1".to_owned(),
                possible_crtcs: vec![c2],
            }],
            &[],
        )
        .into_iter()
        .collect();
        assert_eq!(
            classify_disabled_slot_reconcile_action(hdmi1, c2, &rescued_same_crtc),
            DisabledSlotReconcileAction::RescueInPlace
        );

        // 2. Last active monitor (`dp1`) disconnects; remaining disabled `hdmi1` (holding `c2`) is
        //    rescued onto freed `c1` (different CRTC!) -> `DemoteToOverflow` so Step 3 recreates
        //    its `DrmSurface` cleanly on `c1`.
        let rescued_new_crtc: HashMap<_, _> = allocate_connector_crtcs(
            &[ConnectorCrtcCandidate {
                connector: hdmi1,
                name: "HDMI-A-1".to_owned(),
                possible_crtcs: vec![c1, c2],
            }],
            &[],
        )
        .into_iter()
        .collect();
        assert_eq!(rescued_new_crtc.get(&hdmi1), Some(&c1));
        assert_eq!(
            classify_disabled_slot_reconcile_action(hdmi1, c2, &rescued_new_crtc),
            DisabledSlotReconcileAction::DemoteToOverflow
        );

        // 3. Another active connector (`dp1`) claims disabled `hdmi1`'s CRTC `c2` ->
        //    `DemoteToOverflow`.
        let claimed_by_other = HashMap::from([(dp1, c2)]);
        assert_eq!(
            classify_disabled_slot_reconcile_action(hdmi1, c2, &claimed_by_other),
            DisabledSlotReconcileAction::DemoteToOverflow
        );

        // 4. Another active connector drives `c1` while disabled `hdmi1` remains unallocated on
        //    `c2` -> `KeepDisabled`.
        let keep_disabled = HashMap::from([(dp1, c1)]);
        assert_eq!(
            classify_disabled_slot_reconcile_action(hdmi1, c2, &keep_disabled),
            DisabledSlotReconcileAction::KeepDisabled
        );
    }

    #[test]
    fn evaluate_drm_multi_plane_scanout_blocks_with_session_locked_when_locked() {
        use kylver_core::{Action, Rect, Size};
        use kylver_gpu::{
            DirectScanoutFallbackReason, MemfdPanelHost, MultiPlaneScanoutDecision,
            OutputScanoutCaps, OutputTransform, ScanoutFormatModifier, VulkanHostContext,
        };
        use smithay::reexports::wayland_server::Display;

        use crate::backend::scene::StageBSceneHost;
        use crate::state::KylverState;

        let Ok(ctx) = VulkanHostContext::new_headless_fallback() else {
            return;
        };
        let panel_host = MemfdPanelHost::new(ctx);
        let scene = StageBSceneHost::new(panel_host.context()).expect("StageBSceneHost");
        let display = Display::<KylverState>::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "test-drm-lock-scanout".to_owned(),
            Size::new(1920, 1080),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");
        let output_id = state.outputs.primary_output().expect("primary output").id;
        let logical_rect = Rect::new(0.0, 0.0, 1920.0, 1080.0);

        // Map a fullscreen window covering the primary output so direct scanout would normally
        // have a candidate.
        let win_id = state.core.allocate_window_id();
        state.dispatch(Action::WindowAdded { id: win_id });
        state.dispatch(Action::WindowMetadataChanged {
            id: win_id,
            app_id: "org.kylver.Game".to_owned(),
            title: "Fullscreen Game".to_owned(),
        });
        state.dispatch(Action::ToggleFullscreen);
        assert!(
            super::has_potential_direct_scanout_candidate_for_output(
                &state,
                output_id,
                logical_rect
            ),
            "unlocked fullscreen window should be a potential direct scanout candidate"
        );

        // Enter locked state -> BOTH pre-check and full multi-plane scanout MUST fail closed
        // with `SessionLocked`.
        state.dispatch(Action::LockSession);
        state.dispatch(Action::SessionLockConfirmed);
        assert!(state.core.is_locked());

        assert!(
            !super::has_potential_direct_scanout_candidate_for_output(
                &state,
                output_id,
                logical_rect
            ),
            "locked session must never report a direct scanout candidate"
        );

        let caps = OutputScanoutCaps {
            output_size: Size::new(1920, 1080),
            scale: 1.0,
            transform: OutputTransform::Normal,
            primary_plane_formats: vec![ScanoutFormatModifier::new(
                super::DRM_FORMAT_XRGB8888,
                super::DRM_FORMAT_MOD_LINEAR,
            )],
            supports_explicit_sync: false,
            has_hardware_cursor: true,
            has_ctm_color_override: false,
            supports_async_flip: false,
            tearing_policy: kylver_gpu::TearingPolicy::Off,
        };
        let decision = super::evaluate_drm_multi_plane_scanout(
            &state,
            &scene,
            &panel_host,
            output_id,
            logical_rect,
            true,
            &caps,
            &[],
        );
        assert_eq!(
            decision,
            MultiPlaneScanoutDecision::Composite {
                reason: DirectScanoutFallbackReason::SessionLocked,
            }
        );
    }

    #[test]
    fn drm_input_wake_classification_and_vt_return_lock_policy() {
        use std::path::PathBuf;

        use smithay::backend::input::{
            ButtonState, Device, DeviceCapability, Event, InputBackend, InputEvent, KeyState,
            KeyboardKeyEvent, Keycode, PointerButtonEvent, Switch, SwitchState, SwitchToggleEvent,
            UnusedEvent,
        };

        use super::{classify_drm_input_wake, should_lock_on_vt_return};
        use crate::dpms::{InputWakeKind, should_wake_on_input};

        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        struct TestDev;
        impl Device for TestDev {
            fn id(&self) -> String {
                "test-dev".to_owned()
            }
            fn name(&self) -> String {
                "test-dev".to_owned()
            }
            fn has_capability(&self, _: DeviceCapability) -> bool {
                true
            }
            fn usb_id(&self) -> Option<(u32, u32)> {
                None
            }
            fn syspath(&self) -> Option<PathBuf> {
                None
            }
        }

        struct TestBackend;
        struct TestKeyEv {
            raw: u32,
            state: KeyState,
        }
        impl Event<TestBackend> for TestKeyEv {
            fn time(&self) -> u64 {
                0
            }
            fn device(&self) -> TestDev {
                TestDev
            }
        }
        impl KeyboardKeyEvent<TestBackend> for TestKeyEv {
            fn key_code(&self) -> Keycode {
                Keycode::from(self.raw)
            }
            fn state(&self) -> KeyState {
                self.state
            }
            fn count(&self) -> u32 {
                1
            }
        }

        struct TestBtnEv {
            button: u32,
            state: ButtonState,
        }
        impl Event<TestBackend> for TestBtnEv {
            fn time(&self) -> u64 {
                0
            }
            fn device(&self) -> TestDev {
                TestDev
            }
        }
        impl PointerButtonEvent<TestBackend> for TestBtnEv {
            fn button_code(&self) -> u32 {
                self.button
            }
            fn state(&self) -> ButtonState {
                self.state
            }
        }

        struct TestSwitchEv {
            switch: Option<Switch>,
            state: SwitchState,
        }
        impl Event<TestBackend> for TestSwitchEv {
            fn time(&self) -> u64 {
                0
            }
            fn device(&self) -> TestDev {
                TestDev
            }
        }
        impl SwitchToggleEvent<TestBackend> for TestSwitchEv {
            fn switch(&self) -> Option<Switch> {
                self.switch
            }
            fn state(&self) -> SwitchState {
                self.state
            }
        }

        impl InputBackend for TestBackend {
            type Device = TestDev;
            type KeyboardKeyEvent = TestKeyEv;
            type PointerAxisEvent = UnusedEvent;
            type PointerButtonEvent = TestBtnEv;
            type PointerMotionEvent = UnusedEvent;
            type PointerMotionAbsoluteEvent = UnusedEvent;
            type GestureSwipeBeginEvent = UnusedEvent;
            type GestureSwipeUpdateEvent = UnusedEvent;
            type GestureSwipeEndEvent = UnusedEvent;
            type GesturePinchBeginEvent = UnusedEvent;
            type GesturePinchUpdateEvent = UnusedEvent;
            type GesturePinchEndEvent = UnusedEvent;
            type GestureHoldBeginEvent = UnusedEvent;
            type GestureHoldEndEvent = UnusedEvent;
            type TouchDownEvent = UnusedEvent;
            type TouchUpEvent = UnusedEvent;
            type TouchMotionEvent = UnusedEvent;
            type TouchCancelEvent = UnusedEvent;
            type TouchFrameEvent = UnusedEvent;
            type TabletToolAxisEvent = UnusedEvent;
            type TabletToolProximityEvent = UnusedEvent;
            type TabletToolTipEvent = UnusedEvent;
            type TabletToolButtonEvent = UnusedEvent;
            type SwitchToggleEvent = TestSwitchEv;
            type SpecialEvent = UnusedEvent;
        }

        // Lid close never wakes; lid open always wakes.
        let lid_close = InputEvent::<TestBackend>::SwitchToggle {
            event: TestSwitchEv {
                switch: Some(Switch::Lid),
                state: SwitchState::On,
            },
        };
        let (kind, key_info) = classify_drm_input_wake(&lid_close, false);
        assert_eq!(kind, InputWakeKind::LidClose);
        assert!(key_info.is_none());
        assert!(!should_wake_on_input(kind));

        let lid_open = InputEvent::<TestBackend>::SwitchToggle {
            event: TestSwitchEv {
                switch: Some(Switch::Lid),
                state: SwitchState::Off,
            },
        };
        let (kind, _) = classify_drm_input_wake(&lid_open, false);
        assert_eq!(kind, InputWakeKind::LidOpen);
        assert!(should_wake_on_input(kind));

        // Printable 'a' (evdev 30 => XKB 38) wakes on Pressed and is marked printable unless
        // Ctrl/Alt/Logo held; Released NEVER wakes DPMS while still returning key info so
        // suppressed wake-key releases match cleanly.
        let key_a_press = InputEvent::<TestBackend>::Keyboard {
            event: TestKeyEv {
                raw: 38,
                state: KeyState::Pressed,
            },
        };
        assert_eq!(
            classify_drm_input_wake(&key_a_press, false),
            (InputWakeKind::Keyboard, Some((38, KeyState::Pressed, true)))
        );
        assert_eq!(
            classify_drm_input_wake(&key_a_press, true),
            (
                InputWakeKind::Keyboard,
                Some((38, KeyState::Pressed, false))
            )
        );

        let key_a_release = InputEvent::<TestBackend>::Keyboard {
            event: TestKeyEv {
                raw: 38,
                state: KeyState::Released,
            },
        };
        let (rel_kind, rel_info) = classify_drm_input_wake(&key_a_release, false);
        assert_eq!(rel_kind, InputWakeKind::Other);
        assert!(!should_wake_on_input(rel_kind));
        assert_eq!(rel_info, Some((38, KeyState::Released, true)));

        // Pointer button press wakes; pointer button release NEVER wakes DPMS.
        let btn_press = InputEvent::<TestBackend>::PointerButton {
            event: TestBtnEv {
                button: 0x110,
                state: ButtonState::Pressed,
            },
        };
        assert_eq!(
            classify_drm_input_wake(&btn_press, false),
            (InputWakeKind::Pointer, None)
        );
        let btn_release = InputEvent::<TestBackend>::PointerButton {
            event: TestBtnEv {
                button: 0x110,
                state: ButtonState::Released,
            },
        };
        let (btn_rel_kind, _) = classify_drm_input_wake(&btn_release, false);
        assert_eq!(btn_rel_kind, InputWakeKind::Other);
        assert!(!should_wake_on_input(btn_rel_kind));

        // Hardware KEY_POWER (evdev 116 => XKB 124) must never wake DPMS.
        let key_power = InputEvent::<TestBackend>::Keyboard {
            event: TestKeyEv {
                raw: 124,
                state: KeyState::Pressed,
            },
        };
        let (power_kind, _) = classify_drm_input_wake(&key_power, false);
        assert_eq!(power_kind, InputWakeKind::PowerOffKey);
        assert!(!should_wake_on_input(power_kind));

        // VT-return lock policy triggers only when enabled and currently unlocked.
        assert!(should_lock_on_vt_return(true, false));
        assert!(!should_lock_on_vt_return(true, true));
        assert!(!should_lock_on_vt_return(false, false));
        assert!(!should_lock_on_vt_return(false, true));
    }

    #[test]
    fn locked_frame_submitted_gate_requires_lock_secure_and_all_active_outputs() {
        use super::{compute_locked_frame_submitted, promote_locked_frame_on_vblank};

        assert!(!compute_locked_frame_submitted(false, [true, true]));
        assert!(!compute_locked_frame_submitted(false, std::iter::empty()));
        assert!(!compute_locked_frame_submitted(true, [true, false]));
        assert!(compute_locked_frame_submitted(true, [true, true]));
        // When all outputs are sleeping in DPMS off (zero active outputs), secure lock is ready.
        assert!(compute_locked_frame_submitted(true, std::iter::empty()));

        // Two active outputs queue locked frames (`pending = true`, `presented = false`):
        // gate MUST remain `false` after `queue_buffer` until VBlank promotes every active output.
        let mut out0_pending = true;
        let mut out0_presented = false;
        let mut out1_pending = true;
        let mut out1_presented = false;
        assert!(
            !compute_locked_frame_submitted(true, [out0_presented, out1_presented]),
            "queued frames must NOT satisfy sleep inhibitor gate before VBlank"
        );

        // VBlank fires on output 0 only -> output 1 still unpresented -> gate remains `false`.
        promote_locked_frame_on_vblank(&mut out0_pending, &mut out0_presented);
        assert!(!out0_pending && out0_presented);
        assert!(
            !compute_locked_frame_submitted(true, [out0_presented, out1_presented]),
            "gate must wait until every active output's VBlank presents a locked frame"
        );

        // VBlank fires on output 1 -> all active outputs presented -> gate becomes `true`.
        promote_locked_frame_on_vblank(&mut out1_pending, &mut out1_presented);
        assert!(!out1_pending && out1_presented);
        assert!(compute_locked_frame_submitted(
            true,
            [out0_presented, out1_presented]
        ));
    }

    #[test]
    fn drm_power_and_sleep_key_classification_honors_policy() {
        use kylver_core::PowerButtonAction;

        use super::{DrmPowerKeyAction, classify_drm_power_key_action};

        // KEY_SLEEP (142 + 8 = 150) and KEY_SUSPEND (205 + 8 = 213) always request suspend.
        assert_eq!(
            classify_drm_power_key_action(150, PowerButtonAction::Ignore),
            DrmPowerKeyAction::Suspend
        );
        assert_eq!(
            classify_drm_power_key_action(213, PowerButtonAction::ShowPowerMenu),
            DrmPowerKeyAction::Suspend
        );

        // KEY_POWER (116 + 8 = 124) follows configured PowerButtonAction.
        assert_eq!(
            classify_drm_power_key_action(124, PowerButtonAction::ShowPowerMenu),
            DrmPowerKeyAction::ShowPowerMenu
        );
        assert_eq!(
            classify_drm_power_key_action(124, PowerButtonAction::Suspend),
            DrmPowerKeyAction::Suspend
        );
        assert_eq!(
            classify_drm_power_key_action(124, PowerButtonAction::Lock),
            DrmPowerKeyAction::Lock
        );
        assert_eq!(
            classify_drm_power_key_action(124, PowerButtonAction::Shutdown),
            DrmPowerKeyAction::PowerOff
        );
        assert_eq!(
            classify_drm_power_key_action(124, PowerButtonAction::Ignore),
            DrmPowerKeyAction::Ignore
        );

        // Regular keys return None.
        assert_eq!(
            classify_drm_power_key_action(38, PowerButtonAction::Shutdown),
            DrmPowerKeyAction::None
        );
    }

    #[test]
    fn drm_wait_timeout_picks_earliest_deadline() {
        use super::compute_drm_wait_timeout;

        let base = Duration::from_millis(250);
        assert_eq!(compute_drm_wait_timeout(base, &[None, None]), base);
        assert_eq!(
            compute_drm_wait_timeout(
                base,
                &[
                    Some(Duration::from_millis(500)),
                    Some(Duration::from_millis(80)),
                    None,
                    Some(Duration::from_millis(120)),
                ],
            ),
            Duration::from_millis(80)
        );
    }

    #[test]
    fn atomic_cursor_pending_update_detects_motion_hotspot_fb_transform_and_clears_on_commit() {
        use std::num::NonZeroU32;

        use smithay::utils::Transform;

        use super::{AtomicCursorPlaneTracker, atomic_cursor_has_pending_update};

        let fb1 = framebuffer::Handle::from(NonZeroU32::new(101).expect("non-zero fb1"));
        let fb2 = framebuffer::Handle::from(NonZeroU32::new(102).expect("non-zero fb2"));

        let mut tracker = AtomicCursorPlaneTracker::default();
        tracker.mark_ready();
        let mut last_applied = None;

        // Hidden and detached -> no pending atomic cursor update.
        assert!(!atomic_cursor_has_pending_update(
            false,
            tracker,
            Some((fb1, (10, 20), (0, 0), Transform::Normal)),
            last_applied,
        ));

        // Activating cursor while detached -> pending attach transition.
        tracker.set_active(true);
        let state_a = Some((fb1, (10, 20), (2, 3), Transform::Normal));
        assert!(atomic_cursor_has_pending_update(
            false,
            tracker,
            state_a,
            last_applied,
        ));

        // After synchronized atomic commit applies, stationary cursor has NO pending update.
        tracker.mark_atomic_commit_applied();
        last_applied = state_a;
        assert!(!atomic_cursor_has_pending_update(
            false,
            tracker,
            state_a,
            last_applied,
        ));

        // Pointer motion sets pending update until next atomic commit applies.
        let moved = Some((fb1, (14, 20), (2, 3), Transform::Normal));
        assert!(atomic_cursor_has_pending_update(
            false,
            tracker,
            moved,
            last_applied,
        ));
        last_applied = moved;
        assert!(!atomic_cursor_has_pending_update(
            false,
            tracker,
            moved,
            last_applied,
        ));

        // Hotspot update sets pending update.
        let hotspot_changed = Some((fb1, (14, 20), (8, 8), Transform::Normal));
        assert!(atomic_cursor_has_pending_update(
            false,
            tracker,
            hotspot_changed,
            last_applied,
        ));

        // Sprite double-buffer FB swap sets pending update.
        let fb_swapped = Some((fb2, (14, 20), (2, 3), Transform::Normal));
        assert!(atomic_cursor_has_pending_update(
            false,
            tracker,
            fb_swapped,
            last_applied,
        ));

        // Rotation transform change sets pending update.
        let rotated = Some((fb1, (14, 20), (2, 3), Transform::_90));
        assert!(atomic_cursor_has_pending_update(
            false,
            tracker,
            rotated,
            last_applied,
        ));

        // Hiding while still attached triggers pending detach transition until commit applies.
        tracker.set_active(false);
        assert!(atomic_cursor_has_pending_update(
            false,
            tracker,
            moved,
            last_applied,
        ));
        tracker.mark_atomic_commit_applied();
        last_applied = None;
        assert!(!atomic_cursor_has_pending_update(
            false,
            tracker,
            moved,
            last_applied,
        ));

        // Legacy KMS never reports pending atomic cursor updates (uses legacy move/set ioctls).
        tracker.set_active(true);
        assert!(!atomic_cursor_has_pending_update(
            true, tracker, fb_swapped, None,
        ));
    }

    #[test]
    fn drm_async_flip_guards_block_vrr_inactive_rotated_overlays_damage_clips_modifier_changes_and_backoff()
     {
        use std::io;

        use kylver_gpu::ScanoutFormatModifier;
        use smithay::utils::Transform;

        use super::{
            DrmAsyncFlipAttemptArgs, DrmAsyncFlipCaps, can_attempt_drm_async_flip,
            should_blacklist_async_flip_format,
        };

        let linear_xrgb =
            ScanoutFormatModifier::new(super::DRM_FORMAT_XRGB8888, super::DRM_FORMAT_MOD_LINEAR);
        let tiled_xrgb =
            ScanoutFormatModifier::new(super::DRM_FORMAT_XRGB8888, 0x0100_0000_0000_0001);

        let base = DrmAsyncFlipAttemptArgs {
            allow_async_flip: true,
            first_frame: false,
            commit_pending: false,
            surface_is_active: true,
            vrr_enabled: false,
            primary_kms_transform: Transform::Normal,
            has_new_overlays: false,
            has_active_overlays: false,
            cursor_has_pending_atomic_update: false,
            primary_plane_has_damage_clips: false,
            driver_supports_async_flip: true,
            last_frame_direct_scanout: true,
            last_direct_scanout_format: Some(linear_xrgb),
            current_format: linear_xrgb,
            format_rejected_for_async_flip: false,
        };

        // Baseline: all steady-state conditions satisfied -> async flip allowed.
        assert!(can_attempt_drm_async_flip(base));

        // Each individual guard must block async flip cleanly (including non-zero primary plane
        // `FB_DAMAGE_CLIPS` so Direct Scanout always clears stale damage clips to 0 on transition).
        assert!(!can_attempt_drm_async_flip(DrmAsyncFlipAttemptArgs {
            allow_async_flip: false,
            ..base
        }));
        assert!(!can_attempt_drm_async_flip(DrmAsyncFlipAttemptArgs {
            first_frame: true,
            ..base
        }));
        assert!(!can_attempt_drm_async_flip(DrmAsyncFlipAttemptArgs {
            commit_pending: true,
            ..base
        }));
        assert!(!can_attempt_drm_async_flip(DrmAsyncFlipAttemptArgs {
            surface_is_active: false,
            ..base
        }));
        assert!(!can_attempt_drm_async_flip(DrmAsyncFlipAttemptArgs {
            vrr_enabled: true,
            ..base
        }));
        assert!(!can_attempt_drm_async_flip(DrmAsyncFlipAttemptArgs {
            primary_kms_transform: Transform::_90,
            ..base
        }));
        assert!(!can_attempt_drm_async_flip(DrmAsyncFlipAttemptArgs {
            has_new_overlays: true,
            ..base
        }));
        assert!(!can_attempt_drm_async_flip(DrmAsyncFlipAttemptArgs {
            has_active_overlays: true,
            ..base
        }));
        assert!(!can_attempt_drm_async_flip(DrmAsyncFlipAttemptArgs {
            cursor_has_pending_atomic_update: true,
            ..base
        }));
        // Primary plane still holds non-zero FB_DAMAGE_CLIPS -> must use sync flip to clear to 0!
        assert!(!can_attempt_drm_async_flip(DrmAsyncFlipAttemptArgs {
            primary_plane_has_damage_clips: true,
            ..base
        }));
        assert!(!can_attempt_drm_async_flip(DrmAsyncFlipAttemptArgs {
            driver_supports_async_flip: false,
            ..base
        }));
        // Transition from compositing -> Direct Scanout must flip synchronously first.
        assert!(!can_attempt_drm_async_flip(DrmAsyncFlipAttemptArgs {
            last_frame_direct_scanout: false,
            ..base
        }));
        // Modifier/format transition must flip synchronously first.
        assert!(!can_attempt_drm_async_flip(DrmAsyncFlipAttemptArgs {
            last_direct_scanout_format: Some(tiled_xrgb),
            ..base
        }));
        assert!(!can_attempt_drm_async_flip(DrmAsyncFlipAttemptArgs {
            last_direct_scanout_format: None,
            ..base
        }));
        // Previously rejected modifier stays on synchronized flips until reset.
        assert!(!can_attempt_drm_async_flip(DrmAsyncFlipAttemptArgs {
            format_rejected_for_async_flip: true,
            ..base
        }));

        // Rejection backoff classification: EBUSY (16) / ResourceBusy / WouldBlock are transient,
        // while EINVAL (22) / Unsupported blacklist the modifier until reset.
        assert!(!should_blacklist_async_flip_format(
            &io::Error::from_raw_os_error(16)
        ));
        assert!(!should_blacklist_async_flip_format(&io::Error::new(
            io::ErrorKind::ResourceBusy,
            "busy"
        )));
        assert!(!should_blacklist_async_flip_format(&io::Error::new(
            io::ErrorKind::WouldBlock,
            "would block"
        )));
        assert!(should_blacklist_async_flip_format(
            &io::Error::from_raw_os_error(22)
        ));
        assert!(should_blacklist_async_flip_format(&io::Error::new(
            io::ErrorKind::Unsupported,
            "missing FB_ID"
        )));

        // Atomic devices without DRM_CAP_ATOMIC_ASYNC_PAGE_FLIP must NOT report async capability
        // merely because legacy DRM_CAP_ASYNC_PAGE_FLIP is advertised.
        let legacy_only_caps = DrmAsyncFlipCaps {
            atomic_async_flip: false,
            legacy_async_flip: true,
        };
        assert!(!legacy_only_caps.supports_for_surface(false));
        assert!(legacy_only_caps.supports_for_surface(true));
        let atomic_only_caps = DrmAsyncFlipCaps {
            atomic_async_flip: true,
            legacy_async_flip: false,
        };
        assert!(atomic_only_caps.supports_for_surface(false));
        assert!(!atomic_only_caps.supports_for_surface(true));
    }

    struct SyntheticXcursorFrame {
        nominal: u32,
        w: u32,
        h: u32,
        xhot: u32,
        yhot: u32,
        bgra: [u8; 4],
    }

    fn build_synthetic_xcursor_bytes(frames: &[SyntheticXcursorFrame]) -> Vec<u8> {
        const XCURSOR_IMAGE_TYPE: u32 = 0xfffd_0002;
        let header_len: u32 = 16;
        let ntoc = u32::try_from(frames.len()).expect("frame count fits u32");
        let mut out = Vec::new();
        out.extend_from_slice(b"Xcur");
        out.extend_from_slice(&header_len.to_le_bytes());
        out.extend_from_slice(&0x0001_0000_u32.to_le_bytes());
        out.extend_from_slice(&ntoc.to_le_bytes());

        let toc_start = out.len();
        out.resize(toc_start + frames.len() * 12, 0);

        for (i, frame) in frames.iter().enumerate() {
            let pos = u32::try_from(out.len()).expect("pos fits u32");
            let toc_off = toc_start + i * 12;
            out[toc_off..toc_off + 4].copy_from_slice(&XCURSOR_IMAGE_TYPE.to_le_bytes());
            out[toc_off + 4..toc_off + 8].copy_from_slice(&frame.nominal.to_le_bytes());
            out[toc_off + 8..toc_off + 12].copy_from_slice(&pos.to_le_bytes());

            out.extend_from_slice(&36_u32.to_le_bytes());
            out.extend_from_slice(&XCURSOR_IMAGE_TYPE.to_le_bytes());
            out.extend_from_slice(&frame.nominal.to_le_bytes());
            out.extend_from_slice(&1_u32.to_le_bytes());
            out.extend_from_slice(&frame.w.to_le_bytes());
            out.extend_from_slice(&frame.h.to_le_bytes());
            out.extend_from_slice(&frame.xhot.to_le_bytes());
            out.extend_from_slice(&frame.yhot.to_le_bytes());
            out.extend_from_slice(&50_u32.to_le_bytes());
            for _ in 0..(frame.w * frame.h) {
                out.extend_from_slice(&frame.bgra);
            }
        }
        out
    }

    #[test]
    fn drm_hardware_cursor_reloads_on_generation_change_and_scales_physical_hotspot() {
        use kylver_gpu::OutputTransform;

        use super::{
            HardwareCursorPlan, cursor_plane_origin, map_point_logical_to_physical,
            plan_named_cursor_for_scale, sync_cursor_theme_for_generation,
        };
        use crate::cursor_theme::CursorThemeCache;

        let tmp = tempfile::tempdir().expect("tempdir");
        let alpha_dir = tmp.path().join("theme_alpha").join("cursors");
        let beta_dir = tmp.path().join("theme_beta").join("cursors");
        std::fs::create_dir_all(&alpha_dir).expect("mkdir alpha");
        std::fs::create_dir_all(&beta_dir).expect("mkdir beta");

        std::fs::write(
            alpha_dir.join("default"),
            build_synthetic_xcursor_bytes(&[
                SyntheticXcursorFrame {
                    nominal: 24,
                    w: 24,
                    h: 24,
                    xhot: 3,
                    yhot: 2,
                    bgra: [0, 0, 255, 255],
                },
                SyntheticXcursorFrame {
                    nominal: 48,
                    w: 48,
                    h: 48,
                    xhot: 6,
                    yhot: 4,
                    bgra: [0, 255, 0, 255],
                },
            ]),
        )
        .expect("write alpha default");
        std::fs::write(
            beta_dir.join("default"),
            build_synthetic_xcursor_bytes(&[
                SyntheticXcursorFrame {
                    nominal: 32,
                    w: 32,
                    h: 32,
                    xhot: 5,
                    yhot: 7,
                    bgra: [255, 0, 0, 255],
                },
                SyntheticXcursorFrame {
                    nominal: 64,
                    w: 64,
                    h: 64,
                    xhot: 10,
                    yhot: 14,
                    bgra: [255, 255, 0, 255],
                },
            ]),
        )
        .expect("write beta default");

        let mut cache =
            CursorThemeCache::new("theme_alpha".to_owned(), 24, vec![tmp.path().to_path_buf()]);
        let mut cursor_generation = u64::MAX;
        let caps = HardwareCursorCaps {
            max_width: 64,
            max_height: 64,
            supports_argb8888: true,
        };

        // Initial sync against matching theme/size records generation 0 without redundant reload.
        assert!(!sync_cursor_theme_for_generation(
            &mut cache,
            &mut cursor_generation,
            0,
            ("theme_alpha".to_owned(), 24),
        ));
        assert_eq!(cursor_generation, 0);
        assert!(!sync_cursor_theme_for_generation(
            &mut cache,
            &mut cursor_generation,
            0,
            ("theme_alpha".to_owned(), 24),
        ));

        // 1.0x output: logical (100, 50) -> physical (100, 50), 24x24 sprite, hotspot (3, 2).
        let pos_1x =
            map_point_logical_to_physical(100.0, 50.0, 1.0, (1920, 1080), OutputTransform::Normal);
        let (plan_1x, spec_1x) = plan_named_cursor_for_scale(
            &mut cache,
            &caps,
            CursorIcon::Default,
            120,
            OutputTransform::Normal,
            true,
            pos_1x,
        );
        assert_eq!(spec_1x, (24, 24, 3, 2));
        assert_eq!(
            plan_1x,
            HardwareCursorPlan::UseHardware {
                x: 100,
                y: 50,
                hotspot_x: 3,
                hotspot_y: 2,
            }
        );
        assert_eq!(cursor_plane_origin((100, 50), (3, 2)), (97, 48));

        // 2.0x output: logical (100, 50) -> physical (200, 100), 48x48 sprite, hotspot (6, 4).
        let pos_2x =
            map_point_logical_to_physical(100.0, 50.0, 2.0, (3840, 2160), OutputTransform::Normal);
        let (plan_2x, spec_2x) = plan_named_cursor_for_scale(
            &mut cache,
            &caps,
            CursorIcon::Default,
            240,
            OutputTransform::Normal,
            true,
            pos_2x,
        );
        assert_eq!(spec_2x, (48, 48, 6, 4));
        assert_eq!(
            plan_2x,
            HardwareCursorPlan::UseHardware {
                x: 200,
                y: 100,
                hotspot_x: 6,
                hotspot_y: 4,
            }
        );
        assert_eq!(cursor_plane_origin((200, 100), (6, 4)), (194, 96));

        // Generation bump (`0 -> 1`) reloads theme_beta @ 32px and invalidates uploaded cache.
        assert!(sync_cursor_theme_for_generation(
            &mut cache,
            &mut cursor_generation,
            1,
            ("theme_beta".to_owned(), 32),
        ));
        assert_eq!(cursor_generation, 1);
        let (plan_beta_2x, spec_beta_2x) = plan_named_cursor_for_scale(
            &mut cache,
            &caps,
            CursorIcon::Default,
            240,
            OutputTransform::Normal,
            true,
            pos_2x,
        );
        assert_eq!(spec_beta_2x, (64, 64, 10, 14));
        assert_eq!(
            plan_beta_2x,
            HardwareCursorPlan::UseHardware {
                x: 200,
                y: 100,
                hotspot_x: 10,
                hotspot_y: 14,
            }
        );
    }

    #[test]
    fn drm_hardware_cursor_falls_back_to_software_when_scaled_sprite_exceeds_kms_caps() {
        use kylver_gpu::OutputTransform;

        use super::{HardwareCursorPlan, plan_named_cursor_for_scale};
        use crate::cursor_theme::CursorThemeCache;

        let tmp = tempfile::tempdir().expect("tempdir");
        let big_dir = tmp.path().join("theme_large").join("cursors");
        std::fs::create_dir_all(&big_dir).expect("mkdir large");
        std::fs::write(
            big_dir.join("default"),
            build_synthetic_xcursor_bytes(&[
                SyntheticXcursorFrame {
                    nominal: 48,
                    w: 48,
                    h: 48,
                    xhot: 6,
                    yhot: 6,
                    bgra: [0, 0, 255, 255],
                },
                SyntheticXcursorFrame {
                    nominal: 96,
                    w: 96,
                    h: 96,
                    xhot: 12,
                    yhot: 12,
                    bgra: [0, 255, 0, 255],
                },
            ]),
        )
        .expect("write large default");

        let mut cache =
            CursorThemeCache::new("theme_large".to_owned(), 48, vec![tmp.path().to_path_buf()]);
        let caps = HardwareCursorCaps {
            max_width: 64,
            max_height: 64,
            supports_argb8888: true,
        };

        // At 1.0x (48x48 <= 64x64), hardware cursor plane is engaged cleanly.
        let (plan_1x, spec_1x) = plan_named_cursor_for_scale(
            &mut cache,
            &caps,
            CursorIcon::Default,
            120,
            OutputTransform::Normal,
            true,
            (100, 100),
        );
        assert_eq!(spec_1x, (48, 48, 6, 6));
        assert_eq!(
            plan_1x,
            HardwareCursorPlan::UseHardware {
                x: 100,
                y: 100,
                hotspot_x: 6,
                hotspot_y: 6,
            }
        );

        // At 2.0x (96x96 > 64x64), hardware cursor plane MUST fall back cleanly to software
        // compositing (no clipping and no stale dumb buffer).
        let (plan_2x, spec_2x) = plan_named_cursor_for_scale(
            &mut cache,
            &caps,
            CursorIcon::Default,
            240,
            OutputTransform::Normal,
            true,
            (200, 200),
        );
        assert_eq!(spec_2x, (96, 96, 12, 12));
        assert_eq!(plan_2x, HardwareCursorPlan::FallbackSoftware);
    }

    #[test]
    fn drm_frame_callbacks_visit_visible_ime_popups_unlocked_and_skip_when_locked() {
        use std::{
            io::{Read, Write},
            os::unix::net::UnixStream,
            sync::Arc,
        };

        use kylver_core::{Action, Size};
        use smithay::reexports::wayland_server::Display;

        use super::{
            has_visible_pending_frame_callbacks_for_output,
            send_visible_frame_callbacks_for_output, surface_tree_has_frame_callbacks,
        };
        use crate::state::{ClientState, KylverState};

        fn wl_msg(obj: u32, opcode: u16, words: &[u32]) -> Vec<u8> {
            let size = (8 + words.len() * 4) as u16;
            let mut out = Vec::with_capacity(usize::from(size));
            out.extend_from_slice(&obj.to_ne_bytes());
            out.extend_from_slice(&((u32::from(size) << 16) | u32::from(opcode)).to_ne_bytes());
            for w in words {
                out.extend_from_slice(&w.to_ne_bytes());
            }
            out
        }

        fn wl_bind(reg: u32, name: u32, iface: &str, ver: u32, new_id: u32) -> Vec<u8> {
            let mut str_bytes = iface.as_bytes().to_vec();
            str_bytes.push(0);
            let str_len = str_bytes.len() as u32;
            while !str_bytes.len().is_multiple_of(4) {
                str_bytes.push(0);
            }
            let size = (8 + 4 + 4 + str_bytes.len() + 4 + 4) as u16;
            let mut out = Vec::with_capacity(usize::from(size));
            out.extend_from_slice(&reg.to_ne_bytes());
            out.extend_from_slice(&(u32::from(size) << 16).to_ne_bytes());
            out.extend_from_slice(&name.to_ne_bytes());
            out.extend_from_slice(&str_len.to_ne_bytes());
            out.extend_from_slice(&str_bytes);
            out.extend_from_slice(&ver.to_ne_bytes());
            out.extend_from_slice(&new_id.to_ne_bytes());
            out
        }

        fn pump_raw(
            stream: &mut UnixStream,
            bytes: &[u8],
            display: &mut Display<KylverState>,
            state: &mut KylverState,
        ) -> Vec<u8> {
            if !bytes.is_empty() {
                stream.write_all(bytes).expect("write raw wayland bytes");
            }
            let _ = display.dispatch_clients(state);
            let _ = display.flush_clients();
            let mut buf = Vec::new();
            let mut chunk = [0_u8; 4096];
            loop {
                match stream.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(n) => buf.extend_from_slice(&chunk[..n]),
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
                    Err(err) => panic!("read raw wayland stream failed: {err}"),
                }
            }
            buf
        }

        fn parse_globals(bytes: &[u8]) -> Vec<(u32, String)> {
            let mut out = Vec::new();
            let mut pos = 0;
            while pos + 8 <= bytes.len() {
                let obj = u32::from_ne_bytes([
                    bytes[pos],
                    bytes[pos + 1],
                    bytes[pos + 2],
                    bytes[pos + 3],
                ]);
                let word = u32::from_ne_bytes([
                    bytes[pos + 4],
                    bytes[pos + 5],
                    bytes[pos + 6],
                    bytes[pos + 7],
                ]);
                let opcode = (word & 0xffff) as u16;
                let size = (word >> 16) as usize;
                if size < 8 || pos + size > bytes.len() {
                    break;
                }
                if obj == 2 && opcode == 0 && size >= 16 {
                    let name = u32::from_ne_bytes([
                        bytes[pos + 8],
                        bytes[pos + 9],
                        bytes[pos + 10],
                        bytes[pos + 11],
                    ]);
                    let slen = u32::from_ne_bytes([
                        bytes[pos + 12],
                        bytes[pos + 13],
                        bytes[pos + 14],
                        bytes[pos + 15],
                    ]) as usize;
                    if slen > 0 && pos + 16 + slen <= pos + size {
                        let iface = String::from_utf8_lossy(&bytes[pos + 16..pos + 16 + slen - 1])
                            .into_owned();
                        out.push((name, iface));
                    }
                }
                pos += size;
            }
            out
        }

        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-drm-ime-frame-cb-test".to_owned(),
            Size::new(800, 600),
            true,
            None,
            None,
            None,
        )
        .expect("init state");
        state.headless_mode = true;
        let output_id = state.primary_output().expect("primary output").id;

        // Connect an app client with an xdg_toplevel surface and focus it so Smithay's
        // `input_method_v2` activates and emits `InputMethodHandler::new_popup`.
        let (app_srv, mut app_cli) = UnixStream::pair().expect("app pair");
        app_cli.set_nonblocking(true).expect("app nonblocking");
        let _app_server_client = display
            .handle()
            .insert_client(app_srv, Arc::new(ClientState::default()))
            .expect("insert app client");
        let app_reg_bytes = pump_raw(&mut app_cli, &wl_msg(1, 1, &[2]), &mut display, &mut state);
        let app_globals = parse_globals(&app_reg_bytes);
        let find_app = |iface: &str| {
            app_globals
                .iter()
                .find(|(_, n)| n == iface)
                .map(|(id, _)| *id)
                .unwrap_or_else(|| panic!("missing global {iface}"))
        };
        let app_comp = find_app("wl_compositor");
        let app_wm = find_app("xdg_wm_base");
        let mut app_setup = Vec::new();
        app_setup.extend_from_slice(&wl_bind(2, app_comp, "wl_compositor", 4, 3));
        app_setup.extend_from_slice(&wl_bind(2, app_wm, "xdg_wm_base", 2, 4));
        app_setup.extend_from_slice(&wl_msg(3, 0, &[5])); // create_surface(5)
        app_setup.extend_from_slice(&wl_msg(4, 2, &[6, 5])); // get_xdg_surface(6, 5)
        app_setup.extend_from_slice(&wl_msg(6, 1, &[7])); // get_toplevel(7)
        app_setup.extend_from_slice(&wl_msg(5, 6, &[])); // wl_surface::commit()
        let _ = pump_raw(&mut app_cli, &app_setup, &mut display, &mut state);

        let server_app_surf = state
            .windows
            .values()
            .next()
            .and_then(crate::xwayland::ManagedWindow::wl_surface)
            .expect("app window surface");
        crate::ime::sync_text_input_focus(
            &mut state,
            Some(&crate::focus::FocusTarget::Wayland(server_app_surf)),
        );

        let (srv, mut cli) = UnixStream::pair().expect("pair");
        cli.set_nonblocking(true).expect("nonblocking");
        let _server_client = display
            .handle()
            .insert_client(srv, Arc::new(ClientState::default()))
            .expect("insert ime client");

        let reg_bytes = pump_raw(&mut cli, &wl_msg(1, 1, &[2]), &mut display, &mut state);
        let globals = parse_globals(&reg_bytes);
        let find = |iface: &str| {
            globals
                .iter()
                .find(|(_, n)| n == iface)
                .map(|(id, _)| *id)
                .unwrap_or_else(|| panic!("missing global {iface}"))
        };
        let seat_name = find("wl_seat");
        let comp_name = find("wl_compositor");
        let imm_name = find("zwp_input_method_manager_v2");

        // Bind wl_seat(3), wl_compositor(4), zwp_input_method_manager_v2(5), create wl_surface(6),
        // create zwp_input_method_v2(7), and attach zwp_input_popup_surface_v2(8) to surface 6.
        let mut setup = Vec::new();
        setup.extend_from_slice(&wl_bind(2, seat_name, "wl_seat", 7, 3));
        setup.extend_from_slice(&wl_bind(2, comp_name, "wl_compositor", 4, 4));
        setup.extend_from_slice(&wl_bind(2, imm_name, "zwp_input_method_manager_v2", 1, 5));
        setup.extend_from_slice(&wl_msg(4, 0, &[6])); // create_surface(6)
        setup.extend_from_slice(&wl_msg(5, 0, &[3, 7])); // get_input_method(3, 7)
        setup.extend_from_slice(&wl_msg(7, 4, &[8, 6])); // get_input_popup_surface(8, 6)
        let _ = pump_raw(&mut cli, &setup, &mut display, &mut state);

        assert_eq!(state.ime.visible_popups().len(), 1);
        assert!(
            !has_visible_pending_frame_callbacks_for_output(&state, output_id),
            "no pending frame callbacks before wl_surface.frame"
        );

        // Request wl_surface(6)::frame(new_id = 9) + commit().
        let mut frame_req = Vec::new();
        frame_req.extend_from_slice(&wl_msg(6, 3, &[9])); // wl_surface::frame(9)
        frame_req.extend_from_slice(&wl_msg(6, 6, &[])); // wl_surface::commit()
        let _ = pump_raw(&mut cli, &frame_req, &mut display, &mut state);

        assert!(
            has_visible_pending_frame_callbacks_for_output(&state, output_id),
            "unlocked DRM frame-callback check must detect pending IME popup frame callback"
        );

        // Sending visible frame callbacks while unlocked must signal and clear the IME callback.
        send_visible_frame_callbacks_for_output(&state, output_id, None);
        assert!(
            !has_visible_pending_frame_callbacks_for_output(&state, output_id),
            "unlocked send_visible_frame_callbacks_for_output must clear IME popup frame callback"
        );
        let _ = pump_raw(&mut cli, &[], &mut display, &mut state);

        // Queue a second frame callback (new_id = 10) and lock the session.
        let mut frame_req_2 = Vec::new();
        frame_req_2.extend_from_slice(&wl_msg(6, 3, &[10])); // wl_surface::frame(10)
        frame_req_2.extend_from_slice(&wl_msg(6, 6, &[])); // wl_surface::commit()
        let _ = pump_raw(&mut cli, &frame_req_2, &mut display, &mut state);
        assert!(has_visible_pending_frame_callbacks_for_output(
            &state, output_id
        ));

        let (popup_surface, popup_origin) = {
            let entry = state.ime.visible_popups()[0];
            (entry.surface.clone(), entry.origin)
        };

        state.dispatch(Action::LockSession);
        assert!(state.core.is_locked());
        // Even if a tracked IME popup entry exists while locked (defense-in-depth), DRM
        // frame-callback helpers must skip it completely and never signal its frame callbacks.
        state
            .ime
            .upsert_popup(popup_surface.clone(), popup_origin, output_id);
        assert!(state.ime.has_visible_popups());
        assert!(
            !has_visible_pending_frame_callbacks_for_output(&state, output_id),
            "locked DRM frame-callback check must skip IME popups"
        );

        // Sending frame callbacks while locked must NOT signal or clear the IME popup callback.
        send_visible_frame_callbacks_for_output(&state, output_id, None);
        assert!(
            surface_tree_has_frame_callbacks(popup_surface.wl_surface()),
            "locked send_visible_frame_callbacks_for_output must NOT signal IME popup frame callbacks"
        );
    }

    #[test]
    fn drm_frame_callbacks_pace_captured_inactive_toplevel_on_owning_output() {
        use std::os::fd::AsFd;
        use std::os::unix::net::UnixStream;
        use std::sync::Arc;

        use kylver_core::{Action, Size};
        use kylver_protocol::ipc::OutputSummary;
        use rustix::fs::{MemfdFlags, memfd_create};
        use smithay::reexports::wayland_protocols::{
            ext::{
                foreign_toplevel_list::v1::client::{
                    ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
                    ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
                },
                image_capture_source::v1::client::{
                    ext_foreign_toplevel_image_capture_source_manager_v1::{
                        self, ExtForeignToplevelImageCaptureSourceManagerV1,
                    },
                    ext_image_capture_source_v1,
                },
                image_copy_capture::v1::client::{
                    ext_image_copy_capture_manager_v1::{self, ExtImageCopyCaptureManagerV1},
                    ext_image_copy_capture_session_v1,
                },
            },
            xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
        };
        use smithay::reexports::wayland_server::Display;
        use wayland_client::{
            Connection, Dispatch, QueueHandle,
            protocol::{
                wl_buffer, wl_callback, wl_compositor, wl_registry,
                wl_shm::{self, Format as ShmFormat},
                wl_shm_pool, wl_surface,
            },
        };

        use super::{
            has_visible_pending_frame_callbacks_for_output, send_visible_frame_callbacks_for_output,
        };
        use crate::state::{ClientState, KylverState};

        #[derive(Default)]
        struct DrmCapClient {
            compositor: Option<wl_compositor::WlCompositor>,
            shm: Option<wl_shm::WlShm>,
            wm_base: Option<xdg_wm_base::XdgWmBase>,
            foreign_list: Option<ExtForeignToplevelListV1>,
            toplevel_source_mgr: Option<ExtForeignToplevelImageCaptureSourceManagerV1>,
            copy_mgr: Option<ExtImageCopyCaptureManagerV1>,
            handles: Vec<(Option<ExtForeignToplevelHandleV1>, String)>,
            frame_done_counts: [usize; 2],
        }

        impl Dispatch<wl_registry::WlRegistry, ()> for DrmCapClient {
            fn event(
                state: &mut Self,
                reg: &wl_registry::WlRegistry,
                ev: wl_registry::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor = Some(reg.bind(name, version.min(6), qh, ()));
                        }
                        "wl_shm" => {
                            state.shm = Some(reg.bind(name, version.min(1), qh, ()));
                        }
                        "xdg_wm_base" => {
                            state.wm_base = Some(reg.bind(name, version.min(5), qh, ()));
                        }
                        "ext_foreign_toplevel_list_v1" => {
                            state.foreign_list = Some(reg.bind(name, version.min(1), qh, ()));
                        }
                        "ext_foreign_toplevel_image_capture_source_manager_v1" => {
                            state.toplevel_source_mgr =
                                Some(reg.bind(name, version.min(1), qh, ()));
                        }
                        "ext_image_copy_capture_manager_v1" => {
                            state.copy_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<wl_compositor::WlCompositor, ()> for DrmCapClient {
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
        impl Dispatch<wl_surface::WlSurface, ()> for DrmCapClient {
            fn event(
                _: &mut Self,
                _: &wl_surface::WlSurface,
                _: wl_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_callback::WlCallback, usize> for DrmCapClient {
            fn event(
                state: &mut Self,
                _: &wl_callback::WlCallback,
                ev: wl_callback::Event,
                slot: &usize,
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if matches!(ev, wl_callback::Event::Done { .. }) {
                    state.frame_done_counts[*slot] += 1;
                }
            }
        }
        impl Dispatch<wl_shm::WlShm, ()> for DrmCapClient {
            fn event(
                _: &mut Self,
                _: &wl_shm::WlShm,
                _: wl_shm::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_shm_pool::WlShmPool, ()> for DrmCapClient {
            fn event(
                _: &mut Self,
                _: &wl_shm_pool::WlShmPool,
                _: wl_shm_pool::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_buffer::WlBuffer, ()> for DrmCapClient {
            fn event(
                _: &mut Self,
                _: &wl_buffer::WlBuffer,
                _: wl_buffer::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<xdg_wm_base::XdgWmBase, ()> for DrmCapClient {
            fn event(
                _: &mut Self,
                wm: &xdg_wm_base::XdgWmBase,
                ev: xdg_wm_base::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = ev {
                    wm.pong(serial);
                }
            }
        }
        impl Dispatch<xdg_surface::XdgSurface, ()> for DrmCapClient {
            fn event(
                _: &mut Self,
                surf: &xdg_surface::XdgSurface,
                ev: xdg_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = ev {
                    surf.ack_configure(serial);
                }
            }
        }
        impl Dispatch<xdg_toplevel::XdgToplevel, ()> for DrmCapClient {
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
        impl Dispatch<ExtForeignToplevelListV1, ()> for DrmCapClient {
            fn event(
                state: &mut Self,
                _: &ExtForeignToplevelListV1,
                ev: ext_foreign_toplevel_list_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = ev {
                    state.handles.push((Some(toplevel), String::new()));
                }
            }

            wayland_client::event_created_child!(DrmCapClient, ExtForeignToplevelListV1, [
                ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
            ]);
        }
        impl Dispatch<ExtForeignToplevelHandleV1, ()> for DrmCapClient {
            fn event(
                state: &mut Self,
                proxy: &ExtForeignToplevelHandleV1,
                ev: ext_foreign_toplevel_handle_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let ext_foreign_toplevel_handle_v1::Event::Title { title } = ev
                    && let Some(entry) = state
                        .handles
                        .iter_mut()
                        .find(|(h, _)| h.as_ref() == Some(proxy))
                {
                    entry.1 = title;
                }
            }
        }
        impl Dispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for DrmCapClient {
            fn event(
                _: &mut Self,
                _: &ExtForeignToplevelImageCaptureSourceManagerV1,
                _: ext_foreign_toplevel_image_capture_source_manager_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ext_image_capture_source_v1::ExtImageCaptureSourceV1, ()> for DrmCapClient {
            fn event(
                _: &mut Self,
                _: &ext_image_capture_source_v1::ExtImageCaptureSourceV1,
                _: ext_image_capture_source_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ExtImageCopyCaptureManagerV1, ()> for DrmCapClient {
            fn event(
                _: &mut Self,
                _: &ExtImageCopyCaptureManagerV1,
                _: ext_image_copy_capture_manager_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1, ()>
            for DrmCapClient
        {
            fn event(
                _: &mut Self,
                _: &ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1,
                _: ext_image_copy_capture_session_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-drm-cap-pace-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init state");
        let out1 = state.primary_output().expect("primary output").id;
        let out2 = state.add_output(OutputSummary {
            name: "HDMI-A-1".to_owned(),
            x: 1280,
            y: 0,
            width: 1280,
            height: 720,
            refresh_mhz: 60_000,
            scale_120: 120,
            transform: 0,
            enabled: true,
            focused: false,
            active_workspace: 3,
            make: "Test".to_owned(),
            model: "Second".to_owned(),
            serial: "2".to_owned(),
            ..OutputSummary::default()
        });

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    eq: &mut wayland_client::EventQueue<DrmCapClient>,
                    cstate: &mut DrmCapClient| {
            for _ in 0..4 {
                let _ = conn.flush();
                let _ = display.dispatch_clients(state);
                let _ = display.flush_clients();
                if let Some(guard) = eq.prepare_read() {
                    let _ = guard.read();
                }
                let _ = eq.dispatch_pending(cstate);
            }
        };

        let (app_srv, app_cli) = UnixStream::pair().expect("socketpair");
        let _app_client = display
            .handle()
            .insert_client(app_srv, Arc::new(ClientState::default()))
            .expect("insert app");
        let app_conn = Connection::from_socket(app_cli).expect("app conn");
        let mut app_eq = app_conn.new_event_queue::<DrmCapClient>();
        let app_qh = app_eq.handle();
        let _app_reg = app_conn.display().get_registry(&app_qh, ());
        let mut app_state = DrmCapClient::default();
        pump(
            &mut display,
            &mut state,
            &app_conn,
            &mut app_eq,
            &mut app_state,
        );

        let comp = app_state.compositor.clone().expect("comp");
        let shm = app_state.shm.clone().expect("shm");
        let wm = app_state.wm_base.clone().expect("wm");
        let memfd = memfd_create(c"kylver-drm-cap-pace", MemfdFlags::CLOEXEC).expect("memfd");
        let file = std::fs::File::from(memfd);
        file.set_len(64 * 64 * 4).expect("set_len");
        let pool = shm.create_pool(file.as_fd(), 64 * 64 * 4, &app_qh, ());
        let buf = pool.create_buffer(0, 64, 64, 64 * 4, ShmFormat::Argb8888, &app_qh, ());

        let surf_a = comp.create_surface(&app_qh, ());
        let xdg_a = wm.get_xdg_surface(&surf_a, &app_qh, ());
        let tl_a = xdg_a.get_toplevel(&app_qh, ());
        tl_a.set_title("drm-captured".to_owned());
        surf_a.attach(Some(&buf), 0, 0);
        surf_a.damage_buffer(0, 0, 64, 64);
        surf_a.commit();

        let surf_b = comp.create_surface(&app_qh, ());
        let xdg_b = wm.get_xdg_surface(&surf_b, &app_qh, ());
        let tl_b = xdg_b.get_toplevel(&app_qh, ());
        tl_b.set_title("drm-uncaptured".to_owned());
        surf_b.attach(Some(&buf), 0, 0);
        surf_b.damage_buffer(0, 0, 64, 64);
        surf_b.commit();
        pump(
            &mut display,
            &mut state,
            &app_conn,
            &mut app_eq,
            &mut app_state,
        );

        // `out2` takes workspace 2 on creation, so switch `out1` to workspace 3 so both windows
        // remain on inactive workspace 1 owned by `out1`.
        state.dispatch(Action::SwitchWorkspace(3));
        let _ = state
            .reconciler
            .reconcile_with_animations(&state.core, 1.0, false);
        assert_eq!(state.core.output(out1).map(|o| o.active_workspace), Some(3));
        assert!(!state.core.is_workspace_visible(1));

        let (cap_srv, cap_cli) = UnixStream::pair().expect("socketpair");
        let _cap_client = display
            .handle()
            .insert_client(cap_srv, Arc::new(ClientState::default()))
            .expect("insert cap");
        let cap_conn = Connection::from_socket(cap_cli).expect("cap conn");
        let mut cap_eq = cap_conn.new_event_queue::<DrmCapClient>();
        let cap_qh = cap_eq.handle();
        let _cap_reg = cap_conn.display().get_registry(&cap_qh, ());
        let mut cap_state = DrmCapClient::default();
        pump(
            &mut display,
            &mut state,
            &cap_conn,
            &mut cap_eq,
            &mut cap_state,
        );

        let handle_a = cap_state
            .handles
            .iter()
            .find(|(_, title)| title == "drm-captured")
            .and_then(|(h, _)| h.clone())
            .expect("handle_a");
        let src_a = cap_state
            .toplevel_source_mgr
            .clone()
            .expect("src_mgr")
            .create_source(&handle_a, &cap_qh, ());
        let copy_mgr = cap_state.copy_mgr.clone().expect("copy_mgr");

        // Uncaptured inactive windows are skipped by per-output active DRM frame callbacks.
        let _cb_a0 = surf_a.frame(&app_qh, 0);
        surf_a.commit();
        let _cb_b0 = surf_b.frame(&app_qh, 1);
        surf_b.commit();
        pump(
            &mut display,
            &mut state,
            &app_conn,
            &mut app_eq,
            &mut app_state,
        );
        assert!(!has_visible_pending_frame_callbacks_for_output(
            &state, out1
        ));
        assert!(!has_visible_pending_frame_callbacks_for_output(
            &state, out2
        ));
        assert!(state.has_inactive_pending_frame_callbacks());

        // Start toplevel capture on surf_a: out1 (its owning output) now paces surf_a, while out2
        // stays unaffected and uncaptured sibling surf_b stays throttled.
        let sess_a = copy_mgr.create_session(
            &src_a,
            ext_image_copy_capture_manager_v1::Options::empty(),
            &cap_qh,
            (),
        );
        pump(
            &mut display,
            &mut state,
            &cap_conn,
            &mut cap_eq,
            &mut cap_state,
        );
        assert!(has_visible_pending_frame_callbacks_for_output(&state, out1));
        assert!(
            !has_visible_pending_frame_callbacks_for_output(&state, out2),
            "captured inactive window owned by out1 must only be paced on out1"
        );

        send_visible_frame_callbacks_for_output(&state, out1, None);
        pump(
            &mut display,
            &mut state,
            &app_conn,
            &mut app_eq,
            &mut app_state,
        );
        assert_eq!(app_state.frame_done_counts[0], 1);
        assert_eq!(app_state.frame_done_counts[1], 0);
        assert!(!has_visible_pending_frame_callbacks_for_output(
            &state, out1
        ));
        assert!(state.has_inactive_pending_frame_callbacks());

        // Locking suppresses active per-output pacing of captured inactive windows.
        let _cb_a1 = surf_a.frame(&app_qh, 0);
        surf_a.commit();
        pump(
            &mut display,
            &mut state,
            &app_conn,
            &mut app_eq,
            &mut app_state,
        );
        state.dispatch(Action::LockSession);
        assert!(!has_visible_pending_frame_callbacks_for_output(
            &state, out1
        ));
        send_visible_frame_callbacks_for_output(&state, out1, None);
        pump(
            &mut display,
            &mut state,
            &app_conn,
            &mut app_eq,
            &mut app_state,
        );
        assert_eq!(app_state.frame_done_counts[0], 1);

        // Unlocking resumes active per-output pacing; destroying the session immediately restores
        // 1 FPS inactive-workspace throttling.
        state.dispatch(Action::SessionUnlocked);
        assert!(has_visible_pending_frame_callbacks_for_output(&state, out1));
        send_visible_frame_callbacks_for_output(&state, out1, None);
        pump(
            &mut display,
            &mut state,
            &app_conn,
            &mut app_eq,
            &mut app_state,
        );
        assert_eq!(app_state.frame_done_counts[0], 2);

        sess_a.destroy();
        pump(
            &mut display,
            &mut state,
            &cap_conn,
            &mut cap_eq,
            &mut cap_state,
        );
        let _cb_a2 = surf_a.frame(&app_qh, 0);
        surf_a.commit();
        pump(
            &mut display,
            &mut state,
            &app_conn,
            &mut app_eq,
            &mut app_state,
        );
        assert!(!has_visible_pending_frame_callbacks_for_output(
            &state, out1
        ));
        assert!(state.has_inactive_pending_frame_callbacks());
    }

    #[test]
    fn drm_inactive_explicit_sync_roots_filter_captured_vs_uncaptured_windows() {
        use std::os::fd::AsFd;
        use std::os::unix::net::UnixStream;
        use std::sync::Arc;

        use kylver_core::{Action, Size};
        use rustix::fs::{MemfdFlags, memfd_create};
        use smithay::reexports::wayland_protocols::{
            ext::{
                foreign_toplevel_list::v1::client::{
                    ext_foreign_toplevel_handle_v1::{self, ExtForeignToplevelHandleV1},
                    ext_foreign_toplevel_list_v1::{self, ExtForeignToplevelListV1},
                },
                image_capture_source::v1::client::{
                    ext_foreign_toplevel_image_capture_source_manager_v1::{
                        self, ExtForeignToplevelImageCaptureSourceManagerV1,
                    },
                    ext_image_capture_source_v1,
                },
                image_copy_capture::v1::client::{
                    ext_image_copy_capture_manager_v1::{self, ExtImageCopyCaptureManagerV1},
                    ext_image_copy_capture_session_v1,
                },
            },
            xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base},
        };
        use smithay::reexports::wayland_server::{Display, Resource as _};
        use wayland_client::{
            Connection, Dispatch, QueueHandle,
            protocol::{
                wl_buffer, wl_compositor, wl_registry,
                wl_shm::{self, Format as ShmFormat},
                wl_shm_pool, wl_surface,
            },
        };

        use super::collect_inactive_workspace_explicit_sync_roots;
        use crate::state::{ClientState, KylverState};

        #[derive(Default)]
        struct SyncFilterClient {
            compositor: Option<wl_compositor::WlCompositor>,
            shm: Option<wl_shm::WlShm>,
            wm_base: Option<xdg_wm_base::XdgWmBase>,
            foreign_list: Option<ExtForeignToplevelListV1>,
            toplevel_source_mgr: Option<ExtForeignToplevelImageCaptureSourceManagerV1>,
            copy_mgr: Option<ExtImageCopyCaptureManagerV1>,
            handles: Vec<(Option<ExtForeignToplevelHandleV1>, String)>,
        }

        impl Dispatch<wl_registry::WlRegistry, ()> for SyncFilterClient {
            fn event(
                state: &mut Self,
                reg: &wl_registry::WlRegistry,
                ev: wl_registry::Event,
                (): &(),
                _: &Connection,
                qh: &QueueHandle<Self>,
            ) {
                if let wl_registry::Event::Global {
                    name,
                    interface,
                    version,
                } = ev
                {
                    match interface.as_str() {
                        "wl_compositor" => {
                            state.compositor = Some(reg.bind(name, version.min(6), qh, ()));
                        }
                        "wl_shm" => {
                            state.shm = Some(reg.bind(name, version.min(1), qh, ()));
                        }
                        "xdg_wm_base" => {
                            state.wm_base = Some(reg.bind(name, version.min(5), qh, ()));
                        }
                        "ext_foreign_toplevel_list_v1" => {
                            state.foreign_list = Some(reg.bind(name, version.min(1), qh, ()));
                        }
                        "ext_foreign_toplevel_image_capture_source_manager_v1" => {
                            state.toplevel_source_mgr =
                                Some(reg.bind(name, version.min(1), qh, ()));
                        }
                        "ext_image_copy_capture_manager_v1" => {
                            state.copy_mgr = Some(reg.bind(name, version.min(1), qh, ()));
                        }
                        _ => {}
                    }
                }
            }
        }
        impl Dispatch<wl_compositor::WlCompositor, ()> for SyncFilterClient {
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
        impl Dispatch<wl_surface::WlSurface, ()> for SyncFilterClient {
            fn event(
                _: &mut Self,
                _: &wl_surface::WlSurface,
                _: wl_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_shm::WlShm, ()> for SyncFilterClient {
            fn event(
                _: &mut Self,
                _: &wl_shm::WlShm,
                _: wl_shm::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_shm_pool::WlShmPool, ()> for SyncFilterClient {
            fn event(
                _: &mut Self,
                _: &wl_shm_pool::WlShmPool,
                _: wl_shm_pool::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<wl_buffer::WlBuffer, ()> for SyncFilterClient {
            fn event(
                _: &mut Self,
                _: &wl_buffer::WlBuffer,
                _: wl_buffer::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<xdg_wm_base::XdgWmBase, ()> for SyncFilterClient {
            fn event(
                _: &mut Self,
                wm: &xdg_wm_base::XdgWmBase,
                ev: xdg_wm_base::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_wm_base::Event::Ping { serial } = ev {
                    wm.pong(serial);
                }
            }
        }
        impl Dispatch<xdg_surface::XdgSurface, ()> for SyncFilterClient {
            fn event(
                _: &mut Self,
                surf: &xdg_surface::XdgSurface,
                ev: xdg_surface::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let xdg_surface::Event::Configure { serial } = ev {
                    surf.ack_configure(serial);
                }
            }
        }
        impl Dispatch<xdg_toplevel::XdgToplevel, ()> for SyncFilterClient {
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
        impl Dispatch<ExtForeignToplevelListV1, ()> for SyncFilterClient {
            fn event(
                state: &mut Self,
                _: &ExtForeignToplevelListV1,
                ev: ext_foreign_toplevel_list_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let ext_foreign_toplevel_list_v1::Event::Toplevel { toplevel } = ev {
                    state.handles.push((Some(toplevel), String::new()));
                }
            }

            wayland_client::event_created_child!(SyncFilterClient, ExtForeignToplevelListV1, [
                ext_foreign_toplevel_list_v1::EVT_TOPLEVEL_OPCODE => (ExtForeignToplevelHandleV1, ()),
            ]);
        }
        impl Dispatch<ExtForeignToplevelHandleV1, ()> for SyncFilterClient {
            fn event(
                state: &mut Self,
                proxy: &ExtForeignToplevelHandleV1,
                ev: ext_foreign_toplevel_handle_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
                if let ext_foreign_toplevel_handle_v1::Event::Title { title } = ev
                    && let Some(entry) = state
                        .handles
                        .iter_mut()
                        .find(|(h, _)| h.as_ref() == Some(proxy))
                {
                    entry.1 = title;
                }
            }
        }
        impl Dispatch<ExtForeignToplevelImageCaptureSourceManagerV1, ()> for SyncFilterClient {
            fn event(
                _: &mut Self,
                _: &ExtForeignToplevelImageCaptureSourceManagerV1,
                _: ext_foreign_toplevel_image_capture_source_manager_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ext_image_capture_source_v1::ExtImageCaptureSourceV1, ()> for SyncFilterClient {
            fn event(
                _: &mut Self,
                _: &ext_image_capture_source_v1::ExtImageCaptureSourceV1,
                _: ext_image_capture_source_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ExtImageCopyCaptureManagerV1, ()> for SyncFilterClient {
            fn event(
                _: &mut Self,
                _: &ExtImageCopyCaptureManagerV1,
                _: ext_image_copy_capture_manager_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }
        impl Dispatch<ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1, ()>
            for SyncFilterClient
        {
            fn event(
                _: &mut Self,
                _: &ext_image_copy_capture_session_v1::ExtImageCopyCaptureSessionV1,
                _: ext_image_copy_capture_session_v1::Event,
                (): &(),
                _: &Connection,
                _: &QueueHandle<Self>,
            ) {
            }
        }

        let mut display: Display<KylverState> = Display::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "kylver-drm-sync-filter-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init state");

        let pump = |display: &mut Display<KylverState>,
                    state: &mut KylverState,
                    conn: &Connection,
                    eq: &mut wayland_client::EventQueue<SyncFilterClient>,
                    cstate: &mut SyncFilterClient| {
            for _ in 0..4 {
                let _ = conn.flush();
                let _ = display.dispatch_clients(state);
                let _ = display.flush_clients();
                if let Some(guard) = eq.prepare_read() {
                    let _ = guard.read();
                }
                let _ = eq.dispatch_pending(cstate);
            }
        };

        let (app_srv, app_cli) = UnixStream::pair().expect("socketpair");
        let _app_client = display
            .handle()
            .insert_client(app_srv, Arc::new(ClientState::default()))
            .expect("insert app");
        let app_conn = Connection::from_socket(app_cli).expect("app conn");
        let mut app_eq = app_conn.new_event_queue::<SyncFilterClient>();
        let app_qh = app_eq.handle();
        let _app_reg = app_conn.display().get_registry(&app_qh, ());
        let mut app_state = SyncFilterClient::default();
        pump(
            &mut display,
            &mut state,
            &app_conn,
            &mut app_eq,
            &mut app_state,
        );

        let comp = app_state.compositor.clone().expect("comp");
        let shm = app_state.shm.clone().expect("shm");
        let wm = app_state.wm_base.clone().expect("wm");
        let memfd = memfd_create(c"kylver-drm-sync-filter", MemfdFlags::CLOEXEC).expect("memfd");
        let file = std::fs::File::from(memfd);
        file.set_len(64 * 64 * 4).expect("set_len");
        let pool = shm.create_pool(file.as_fd(), 64 * 64 * 4, &app_qh, ());
        let buf = pool.create_buffer(0, 64, 64, 64 * 4, ShmFormat::Argb8888, &app_qh, ());

        let surf_a = comp.create_surface(&app_qh, ());
        let xdg_a = wm.get_xdg_surface(&surf_a, &app_qh, ());
        let tl_a = xdg_a.get_toplevel(&app_qh, ());
        tl_a.set_title("sync-captured".to_owned());
        surf_a.attach(Some(&buf), 0, 0);
        surf_a.damage_buffer(0, 0, 64, 64);
        surf_a.commit();

        let surf_b = comp.create_surface(&app_qh, ());
        let xdg_b = wm.get_xdg_surface(&surf_b, &app_qh, ());
        let tl_b = xdg_b.get_toplevel(&app_qh, ());
        tl_b.set_title("sync-uncaptured".to_owned());
        surf_b.attach(Some(&buf), 0, 0);
        surf_b.damage_buffer(0, 0, 64, 64);
        surf_b.commit();
        pump(
            &mut display,
            &mut state,
            &app_conn,
            &mut app_eq,
            &mut app_state,
        );

        let win_a = *state
            .windows
            .keys()
            .find(|&&id| {
                state
                    .core
                    .window(id)
                    .is_some_and(|w| w.title == "sync-captured")
            })
            .expect("win_a");
        let win_b = *state
            .windows
            .keys()
            .find(|&&id| {
                state
                    .core
                    .window(id)
                    .is_some_and(|w| w.title == "sync-uncaptured")
            })
            .expect("win_b");
        let wl_a_id = state.windows[&win_a].wl_surface().expect("wl_a").id();
        let wl_b_id = state.windows[&win_b].wl_surface().expect("wl_b").id();

        state.dispatch(Action::SwitchWorkspace(2));
        let _ = state
            .reconciler
            .reconcile_with_animations(&state.core, 1.0, false);

        // Before capture: both filters include both inactive-workspace windows.
        let uncaptured_before: Vec<_> =
            collect_inactive_workspace_explicit_sync_roots(&state, false)
                .into_iter()
                .map(|s| s.id())
                .collect();
        assert!(uncaptured_before.contains(&wl_a_id));
        assert!(uncaptured_before.contains(&wl_b_id));

        // Start toplevel capture on win_a.
        let (cap_srv, cap_cli) = UnixStream::pair().expect("socketpair");
        let _cap_client = display
            .handle()
            .insert_client(cap_srv, Arc::new(ClientState::default()))
            .expect("insert cap");
        let cap_conn = Connection::from_socket(cap_cli).expect("cap conn");
        let mut cap_eq = cap_conn.new_event_queue::<SyncFilterClient>();
        let cap_qh = cap_eq.handle();
        let _cap_reg = cap_conn.display().get_registry(&cap_qh, ());
        let mut cap_state = SyncFilterClient::default();
        pump(
            &mut display,
            &mut state,
            &cap_conn,
            &mut cap_eq,
            &mut cap_state,
        );

        let handle_a = cap_state
            .handles
            .iter()
            .find(|(_, title)| title == "sync-captured")
            .and_then(|(h, _)| h.clone())
            .expect("handle_a");
        let src_a = cap_state
            .toplevel_source_mgr
            .clone()
            .expect("src_mgr")
            .create_source(&handle_a, &cap_qh, ());
        let sess_a = cap_state
            .copy_mgr
            .clone()
            .expect("copy_mgr")
            .create_session(
                &src_a,
                ext_image_copy_capture_manager_v1::Options::empty(),
                &cap_qh,
                (),
            );
        pump(
            &mut display,
            &mut state,
            &cap_conn,
            &mut cap_eq,
            &mut cap_state,
        );

        // Pre-capture / throttled filter (`include_actively_captured = false`) must skip win_a
        // and only include uncaptured win_b; post-capture filter (`true`) includes both.
        let uncaptured_only: Vec<_> = collect_inactive_workspace_explicit_sync_roots(&state, false)
            .into_iter()
            .map(|s| s.id())
            .collect();
        assert!(
            !uncaptured_only.contains(&wl_a_id),
            "uncaptured-only explicit-sync filter must not drain actively captured off-workspace window"
        );
        assert!(uncaptured_only.contains(&wl_b_id));

        let all_inactive: Vec<_> = collect_inactive_workspace_explicit_sync_roots(&state, true)
            .into_iter()
            .map(|s| s.id())
            .collect();
        assert!(all_inactive.contains(&wl_a_id));
        assert!(all_inactive.contains(&wl_b_id));

        // Locking suppresses active capture, so both windows return to the uncaptured filter.
        state.dispatch(Action::LockSession);
        let uncaptured_locked: Vec<_> =
            collect_inactive_workspace_explicit_sync_roots(&state, false)
                .into_iter()
                .map(|s| s.id())
                .collect();
        assert!(uncaptured_locked.contains(&wl_a_id));
        assert!(uncaptured_locked.contains(&wl_b_id));
        state.dispatch(Action::SessionUnlocked);

        // Destroying the capture session immediately restores win_a into the uncaptured filter.
        sess_a.destroy();
        pump(
            &mut display,
            &mut state,
            &cap_conn,
            &mut cap_eq,
            &mut cap_state,
        );
        let uncaptured_after: Vec<_> =
            collect_inactive_workspace_explicit_sync_roots(&state, false)
                .into_iter()
                .map(|s| s.id())
                .collect();
        assert!(uncaptured_after.contains(&wl_a_id));
        assert!(uncaptured_after.contains(&wl_b_id));
    }

    fn mode_cand(
        width: u16,
        height: u16,
        refresh_mhz: i32,
        preferred: bool,
        interlaced: bool,
    ) -> super::DrmModeCandidate {
        super::DrmModeCandidate {
            width,
            height,
            refresh_mhz,
            preferred,
            interlaced,
        }
    }

    #[test]
    fn select_best_mode_prefers_highest_refresh_at_native_resolution() {
        use super::select_best_mode_index;

        // Monitor advertises 4K@60Hz as EDID PREFERRED alongside 4K@144Hz, 4K@240Hz,
        // and a lower-res 1080p@360Hz mode: must pick native 4K@240Hz.
        let modes = vec![
            mode_cand(3840, 2160, 60_000, true, false),
            mode_cand(3840, 2160, 120_000, false, false),
            mode_cand(3840, 2160, 144_000, false, false),
            mode_cand(3840, 2160, 240_000, false, false),
            mode_cand(2560, 1440, 300_000, false, false),
            mode_cand(1920, 1080, 360_000, false, false),
        ];
        assert_eq!(select_best_mode_index(&modes), Some(3));

        // Native 1440p monitor whose EDID also exposes a downscaled 4K@30Hz HDMI mode:
        // must stick to native EDID PREFERRED resolution (2560x1440) and pick 240Hz there.
        let native_1440p = vec![
            mode_cand(3840, 2160, 30_000, false, false),
            mode_cand(2560, 1440, 60_000, true, false),
            mode_cand(2560, 1440, 144_000, false, false),
            mode_cand(2560, 1440, 240_000, false, false),
            mode_cand(1920, 1080, 360_000, false, false),
        ];
        assert_eq!(select_best_mode_index(&native_1440p), Some(3));

        assert_eq!(select_best_mode_index(&[]), None);
    }

    #[test]
    fn select_best_mode_prefers_progressive_over_interlaced_and_handles_missing_preferred() {
        use super::select_best_mode_index;

        // Interlaced 120Hz must NOT override progressive 60Hz at native resolution.
        let interlaced_high = vec![
            mode_cand(1920, 1080, 60_000, true, false),
            mode_cand(1920, 1080, 120_000, false, true),
        ];
        assert_eq!(select_best_mode_index(&interlaced_high), Some(0));

        // Even if EDID flagged an interlaced mode PREFERRED, progressive at native resolution wins.
        let preferred_interlaced = vec![
            mode_cand(1920, 1080, 60_000, true, true),
            mode_cand(1920, 1080, 144_000, false, false),
        ];
        assert_eq!(select_best_mode_index(&preferred_interlaced), Some(1));

        // No PREFERRED flag at all: pick highest progressive resolution, then highest refresh.
        // An interlaced 4K mode must not beat progressive 1440p, and lower-res 1080p@240Hz
        // must not override 1440p@165Hz.
        let no_preferred = vec![
            mode_cand(1920, 1080, 240_000, false, false),
            mode_cand(2560, 1440, 60_000, false, false),
            mode_cand(2560, 1440, 165_000, false, false),
            mode_cand(3840, 2160, 60_000, false, true),
        ];
        assert_eq!(select_best_mode_index(&no_preferred), Some(2));

        // Interlaced-only connector still selects highest resolution + refresh cleanly.
        let interlaced_only = vec![
            mode_cand(1280, 720, 60_000, false, true),
            mode_cand(1920, 1080, 50_000, false, true),
            mode_cand(1920, 1080, 60_000, false, true),
        ];
        assert_eq!(select_best_mode_index(&interlaced_only), Some(2));

        // Exact tie at native resolution + refresh prefers the EDID PREFERRED timing.
        let tie_prefers_preferred = vec![
            mode_cand(3840, 2160, 144_000, false, false),
            mode_cand(3840, 2160, 144_000, true, false),
        ];
        assert_eq!(select_best_mode_index(&tie_prefers_preferred), Some(1));
    }

    #[test]
    fn resolve_mode_with_saved_respects_monitors_toml_override_and_defaults_to_high_refresh() {
        use super::{resolve_mode_index_with_saved, select_best_mode_index};
        use crate::monitors::SavedMonitorConfig;

        let modes = vec![
            mode_cand(3840, 2160, 60_000, true, false),   // 0
            mode_cand(3840, 2160, 120_000, false, false), // 1
            mode_cand(3840, 2160, 144_000, false, false), // 2
            mode_cand(3840, 2160, 240_000, false, false), // 3 (default preferred)
            mode_cand(2560, 1440, 60_000, false, false),  // 4
            mode_cand(2560, 1440, 144_000, false, false), // 5
            mode_cand(2560, 1440, 240_000, false, true),  // 6 (interlaced)
        ];
        let preferred_idx = select_best_mode_index(&modes).expect("preferred mode");
        assert_eq!(preferred_idx, 3);

        // No monitors.toml entry -> native 4K@240Hz.
        assert_eq!(
            resolve_mode_index_with_saved(&modes, preferred_idx, None),
            3
        );

        // monitors.toml entry with only scale/position -> still defaults to native 4K@240Hz.
        let layout_only = SavedMonitorConfig {
            name: "DP-1".to_owned(),
            scale_120: Some(180),
            x: Some(0),
            y: Some(0),
            ..SavedMonitorConfig::default()
        };
        assert_eq!(
            resolve_mode_index_with_saved(&modes, preferred_idx, Some(&layout_only)),
            3
        );

        // Explicit monitors.toml override to 4K@60Hz MUST win over 4K@240Hz default.
        let explicit_60hz = SavedMonitorConfig {
            name: "DP-1".to_owned(),
            width: Some(3840),
            height: Some(2160),
            refresh_mhz: Some(60_000),
            ..SavedMonitorConfig::default()
        };
        assert_eq!(
            resolve_mode_index_with_saved(&modes, preferred_idx, Some(&explicit_60hz)),
            0
        );

        // Explicit monitors.toml override to 1440p without refresh picks highest progressive (144Hz,
        // NOT interlaced 240Hz).
        let explicit_1440p = SavedMonitorConfig {
            name: "DP-1".to_owned(),
            width: Some(2560),
            height: Some(1440),
            refresh_mhz: None,
            ..SavedMonitorConfig::default()
        };
        assert_eq!(
            resolve_mode_index_with_saved(&modes, preferred_idx, Some(&explicit_1440p)),
            5
        );

        // Explicit monitors.toml refresh-only override applies at native resolution.
        let explicit_refresh_only = SavedMonitorConfig {
            name: "DP-1".to_owned(),
            refresh_mhz: Some(120_000),
            ..SavedMonitorConfig::default()
        };
        assert_eq!(
            resolve_mode_index_with_saved(&modes, preferred_idx, Some(&explicit_refresh_only)),
            1
        );

        // Unavailable saved resolution gracefully falls back to native 4K@240Hz.
        let stale_mode = SavedMonitorConfig {
            name: "DP-1".to_owned(),
            width: Some(5120),
            height: Some(2880),
            refresh_mhz: Some(60_000),
            ..SavedMonitorConfig::default()
        };
        assert_eq!(
            resolve_mode_index_with_saved(&modes, preferred_idx, Some(&stale_mode)),
            3
        );
    }

    #[test]
    fn build_mode_summaries_deduplicates_drops_shadowed_interlaced_and_orders_native_first() {
        use kylver_protocol::ipc::OutputModeSummary;

        use super::{build_mode_summaries, select_best_mode_index};

        let modes = vec![
            mode_cand(3840, 2160, 60_000, true, false),
            mode_cand(3840, 2160, 144_000, false, false),
            mode_cand(3840, 2160, 240_000, false, false),
            mode_cand(3840, 2160, 144_000, false, false), // exact duplicate
            mode_cand(3840, 2160, 120_000, false, false),
            mode_cand(1920, 1080, 60_000, false, true), // shadowed by progressive 1080p
            mode_cand(1920, 1080, 120_000, false, true), // shadowed by progressive 1080p
            mode_cand(1920, 1080, 60_000, false, false),
            mode_cand(1920, 1080, 240_000, false, false),
            mode_cand(720, 480, 60_000, false, true), // interlaced-only resolution retained
        ];
        let best = modes[select_best_mode_index(&modes).expect("best mode")];
        let summaries = build_mode_summaries(&modes, best);

        assert_eq!(
            summaries,
            vec![
                OutputModeSummary {
                    width: 3840,
                    height: 2160,
                    refresh_mhz: 240_000,
                },
                OutputModeSummary {
                    width: 3840,
                    height: 2160,
                    refresh_mhz: 144_000,
                },
                OutputModeSummary {
                    width: 3840,
                    height: 2160,
                    refresh_mhz: 120_000,
                },
                OutputModeSummary {
                    width: 3840,
                    height: 2160,
                    refresh_mhz: 60_000,
                },
                OutputModeSummary {
                    width: 1920,
                    height: 1080,
                    refresh_mhz: 240_000,
                },
                OutputModeSummary {
                    width: 1920,
                    height: 1080,
                    refresh_mhz: 60_000,
                },
                OutputModeSummary {
                    width: 720,
                    height: 480,
                    refresh_mhz: 60_000,
                },
            ]
        );
    }

    #[test]
    fn compute_mode_refresh_mhz_handles_exact_ntsc_high_refresh_interlace_and_fallback() {
        use super::compute_mode_refresh_mhz;

        // 1920x1080 @ 60.000 Hz CEA-861 timing.
        assert_eq!(
            compute_mode_refresh_mhz(148_500, 2200, 1125, 0, 60, false, false),
            60_000
        );
        // 1920x1080 @ 59.940 Hz NTSC timing.
        assert_eq!(
            compute_mode_refresh_mhz(148_352, 2200, 1125, 0, 60, false, false),
            59_940
        );
        // 3840x2160 @ 240.000 Hz timing.
        assert_eq!(
            compute_mode_refresh_mhz(2_112_000, 4000, 2200, 0, 240, false, false),
            240_000
        );
        // Interlaced timing doubles field rate; doublescan halves; vscan divides.
        assert_eq!(
            compute_mode_refresh_mhz(74_250, 2200, 1125, 0, 60, true, false),
            60_000
        );
        assert_eq!(
            compute_mode_refresh_mhz(148_500, 2200, 1125, 0, 30, false, true),
            30_000
        );
        assert_eq!(
            compute_mode_refresh_mhz(148_500, 2200, 1125, 2, 30, false, false),
            30_000
        );
        // Zero clock falls back to vrefresh * 1000.
        assert_eq!(
            compute_mode_refresh_mhz(0, 0, 0, 0, 144, false, false),
            144_000
        );
    }

    #[test]
    fn drm_wgpu_maintenance_polls_once_per_active_tick_and_on_vblank_to_idle() {
        use kylver_gpu::{ExplicitSyncPool, VulkanHostContext};

        use super::DrmWgpuMaintenance;

        let ctx = VulkanHostContext::new_headless_fallback().expect("headless fallback ctx");
        let mut explicit_sync = ExplicitSyncPool::new(&ctx);
        let mut maint = DrmWgpuMaintenance::new();

        // Turn 1: steady 144 Hz active tick (`VBlank` -> `prepare_drm_render_tick` -> `render` ->
        // post-turn check) MUST run non-blocking `wgpu::Device::poll(PollType::Poll)` EXACTLY
        // ONCE (never double-polling in the same event-loop turn).
        maint.begin_turn();
        maint.mark_dirty(); // DrmEvent::VBlank fired
        let report = maint.run_poll(&ctx, &mut explicit_sync); // prepare_drm_render_tick
        assert!(report.polled_wgpu);
        assert_eq!(maint.poll_count(), 1);
        maint.mark_dirty(); // render_composited_dmabuf_frame_for_slot submitted new frame
        assert!(
            !maint.should_poll_post_turn(explicit_sync.in_flight_batch_count() > 0),
            "post-turn maintenance must NOT double-poll when prepare_drm_render_tick already polled this turn"
        );
        assert!(
            maint.is_dirty(),
            "dirty flag must remain set for the newly submitted frame's upcoming VBlank"
        );

        // Turn 2: final VBlank arrives and desktop goes IDLE (no `prepare_drm_render_tick`).
        // Post-turn maintenance MUST poll ONCE so the final frame's `wgpu-core` submission and
        // any dropped window/panel GPU textures are reclaimed immediately.
        maint.begin_turn();
        maint.mark_dirty(); // DrmEvent::VBlank fired for final frame
        assert!(maint.should_poll_post_turn(explicit_sync.in_flight_batch_count() > 0));
        let post_report = maint.run_poll(&ctx, &mut explicit_sync);
        assert!(post_report.polled_wgpu);
        assert_eq!(maint.poll_count(), 2);
        assert!(!maint.is_dirty());

        // Turn 3: subsequent completely idle turn with 0 in-flight batches performs 0 extra polls.
        maint.begin_turn();
        assert!(!maint.should_poll_post_turn(explicit_sync.in_flight_batch_count() > 0));
        assert_eq!(maint.poll_count(), 2);

        // Turn 4: idle turn where a background client disconnects and evicts buffers marks dirty
        // and triggers exactly one non-blocking poll to free deferred `wgpu-core` drops.
        maint.begin_turn();
        maint.mark_dirty();
        assert!(maint.should_poll_post_turn(explicit_sync.in_flight_batch_count() > 0));
        let evict_report = maint.run_poll(&ctx, &mut explicit_sync);
        assert!(evict_report.polled_wgpu);
        assert_eq!(maint.poll_count(), 3);
        assert!(!maint.is_dirty());
    }

    #[test]
    fn drm_wgpu_maintenance_retires_real_wgpu_work_with_vulkan_fence_or_zero_batches() {
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };

        use kylver_gpu::{ExplicitSyncPool, VulkanHostContext};

        use super::DrmWgpuMaintenance;

        let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
        let mut explicit_sync = ExplicitSyncPool::with_max_pool_size(&ctx, 4);
        let mut maint = DrmWgpuMaintenance::new();

        // When hardware explicit sync is active, enqueue a `VulkanFence` (non-WgpuSubmission)
        // batch to mirror the original Issue #97 failure mode where `needs_wgpu_poll` was `false`.
        if explicit_sync.is_explicit() {
            let rel = explicit_sync
                .prepare_release_sync()
                .expect("prepare release sync");
            let fd = explicit_sync
                .submit_wait_and_signal_batch(&ctx, &[], Some(&rel))
                .expect("submit VulkanFence batch");
            drop(fd);
            assert_eq!(explicit_sync.in_flight_batch_count(), 1);
        }

        // Submit real wgpu work + buffer drop + map_async callback that ONLY completes when
        // `wgpu::Device::poll(PollType::Poll)` runs.
        let dropped_tex = ctx.device().create_texture(&wgpu::TextureDescriptor {
            label: Some("kylver-test-drm-maint-dropped-tex"),
            size: wgpu::Extent3d {
                width: 16,
                height: 16,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let staging = ctx.device().create_buffer(&wgpu::BufferDescriptor {
            label: Some("kylver-test-drm-maint-staging"),
            size: 64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let enc = ctx
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kylver-test-drm-maint-enc"),
            });
        let _sub = ctx.queue().submit([enc.finish()]);
        drop(dropped_tex);

        let mapped = Arc::new(AtomicBool::new(false));
        let mapped_cb = Arc::clone(&mapped);
        staging
            .slice(..)
            .map_async(wgpu::MapMode::Read, move |res| {
                if res.is_ok() {
                    mapped_cb.store(true, Ordering::Release);
                }
            });

        for _ in 0..200 {
            maint.begin_turn();
            maint.mark_dirty();
            let report = maint.run_poll(&ctx, &mut explicit_sync);
            assert!(report.polled_wgpu);
            if mapped.load(Ordering::Acquire) && explicit_sync.in_flight_batch_count() == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }

        assert!(
            mapped.load(Ordering::Acquire),
            "DRM maintenance loop must drive wgpu::Device::poll(PollType::Poll) to completion"
        );
        assert_eq!(explicit_sync.in_flight_batch_count(), 0);
        assert_eq!(explicit_sync.stats().in_flight_semaphores, 0);
        staging.unmap();
        drop(staging);
        explicit_sync.destroy();
    }

    #[test]
    fn drm_loop_readiness_dispatches_only_ready_subsystems_and_handles_fallbacks() {
        use std::os::fd::AsFd;

        use smithay::reexports::calloop::{
            EventLoop, Interest, Mode as TriggerMode, PostAction, generic::Generic,
        };
        use smithay::reexports::rustix::{
            io::{read as rustix_read, write as rustix_write},
            pipe::pipe as rustix_pipe,
        };

        use super::DrmLoopReadiness;

        // 1. Initial readiness drains all four FD sources on startup, and take() resets all flags.
        let mut readiness = DrmLoopReadiness::initial();
        let first = readiness.take();
        assert!(first.should_accept_wayland());
        assert!(first.should_dispatch_wayland(false));
        assert!(first.should_dispatch_xwayland(false, false));
        assert!(first.should_poll_ipc(false));

        let second = readiness.take();
        assert!(!second.should_accept_wayland());
        assert!(!second.should_dispatch_wayland(false));
        assert!(!second.should_dispatch_xwayland(false, false));
        assert!(!second.should_poll_ipc(false));

        // 2. Fallback predicates still trigger without FD readiness when state demands it.
        assert!(second.should_dispatch_wayland(true)); // newly accepted Wayland client
        assert!(second.should_dispatch_xwayland(true, false)); // xwayland_needs_restart
        assert!(second.should_dispatch_xwayland(false, true)); // backoff restart_due
        assert!(second.should_poll_ipc(true)); // active non-blocking IPC reader/reply/writer I/O

        // 3. Real calloop EventLoop with 4 Level-triggered pipe FDs mirroring drm.rs:
        //    only the signaled FD marks its subsystem ready, including with Duration::ZERO timeout.
        let (listener_r, listener_w) = rustix_pipe().expect("listener pipe");
        let (wayland_r, wayland_w) = rustix_pipe().expect("wayland pipe");
        let (xwayland_r, xwayland_w) = rustix_pipe().expect("xwayland pipe");
        let (ipc_r, ipc_w) = rustix_pipe().expect("ipc pipe");

        let mut event_loop: EventLoop<'static, DrmLoopReadiness> =
            EventLoop::try_new().expect("create calloop EventLoop");
        let handle = event_loop.handle();
        handle
            .insert_source(
                Generic::new(
                    listener_r
                        .as_fd()
                        .try_clone_to_owned()
                        .expect("clone listener fd"),
                    Interest::READ,
                    TriggerMode::Level,
                ),
                |_, _, r| {
                    r.mark_listener_ready();
                    Ok(PostAction::Continue)
                },
            )
            .expect("insert listener source");
        handle
            .insert_source(
                Generic::new(
                    wayland_r
                        .as_fd()
                        .try_clone_to_owned()
                        .expect("clone wayland fd"),
                    Interest::READ,
                    TriggerMode::Level,
                ),
                |_, _, r| {
                    r.mark_wayland_ready();
                    Ok(PostAction::Continue)
                },
            )
            .expect("insert wayland source");
        handle
            .insert_source(
                Generic::new(
                    xwayland_r
                        .as_fd()
                        .try_clone_to_owned()
                        .expect("clone xwayland fd"),
                    Interest::READ,
                    TriggerMode::Level,
                ),
                |_, _, r| {
                    r.mark_xwayland_ready();
                    Ok(PostAction::Continue)
                },
            )
            .expect("insert xwayland source");
        handle
            .insert_source(
                Generic::new(
                    ipc_r.as_fd().try_clone_to_owned().expect("clone ipc fd"),
                    Interest::READ,
                    TriggerMode::Level,
                ),
                |_, _, r| {
                    r.mark_ipc_ready();
                    Ok(PostAction::Continue)
                },
            )
            .expect("insert ipc source");

        // Idle wakeup (e.g. VBlank/timer): no FD readable -> zero subsystems dispatched.
        event_loop
            .dispatch(Some(Duration::ZERO), &mut readiness)
            .expect("idle dispatch");
        let snap = readiness.take();
        assert!(!snap.should_accept_wayland());
        assert!(!snap.should_dispatch_wayland(false));
        assert!(!snap.should_dispatch_xwayland(false, false));
        assert!(!snap.should_poll_ipc(false));

        // Signal only Wayland pipe -> ONLY wayland_ready fires (even with Duration::ZERO timeout).
        assert_eq!(rustix_write(&wayland_w, &[1_u8]).expect("write wayland"), 1);
        event_loop
            .dispatch(Some(Duration::ZERO), &mut readiness)
            .expect("wayland dispatch");
        let snap = readiness.take();
        assert!(!snap.should_accept_wayland());
        assert!(snap.should_dispatch_wayland(false));
        assert!(!snap.should_dispatch_xwayland(false, false));
        assert!(!snap.should_poll_ipc(false));
        // Level-triggered semantics: until drained, next dispatch fires wayland_ready again.
        event_loop
            .dispatch(Some(Duration::ZERO), &mut readiness)
            .expect("level-triggered re-dispatch");
        assert!(readiness.take().should_dispatch_wayland(false));
        let mut buf = [0_u8; 4];
        assert_eq!(rustix_read(&wayland_r, &mut buf).expect("drain wayland"), 1);

        // Signal listener + IPC simultaneously -> only listener and IPC fire.
        assert_eq!(
            rustix_write(&listener_w, &[1_u8]).expect("write listener"),
            1
        );
        assert_eq!(rustix_write(&ipc_w, &[1_u8]).expect("write ipc"), 1);
        event_loop
            .dispatch(Some(Duration::ZERO), &mut readiness)
            .expect("listener+ipc dispatch");
        let snap = readiness.take();
        assert!(snap.should_accept_wayland());
        assert!(!snap.should_dispatch_wayland(false));
        assert!(snap.should_dispatch_wayland(true));
        assert!(!snap.should_dispatch_xwayland(false, false));
        assert!(snap.should_poll_ipc(false));
        assert_eq!(
            rustix_read(&listener_r, &mut buf).expect("drain listener"),
            1
        );
        assert_eq!(rustix_read(&ipc_r, &mut buf).expect("drain ipc"), 1);

        // Signal only XWayland pipe -> only XWayland fires.
        assert_eq!(
            rustix_write(&xwayland_w, &[1_u8]).expect("write xwayland"),
            1
        );
        event_loop
            .dispatch(Some(Duration::ZERO), &mut readiness)
            .expect("xwayland dispatch");
        let snap = readiness.take();
        assert!(!snap.should_accept_wayland());
        assert!(!snap.should_dispatch_wayland(false));
        assert!(snap.should_dispatch_xwayland(false, false));
        assert!(!snap.should_poll_ipc(false));
        assert_eq!(
            rustix_read(&xwayland_r, &mut buf).expect("drain xwayland"),
            1
        );

        // After draining all pipes, next dispatch is completely quiet again.
        event_loop
            .dispatch(Some(Duration::ZERO), &mut readiness)
            .expect("post-drain idle dispatch");
        let snap = readiness.take();
        assert_eq!(snap, DrmLoopReadiness::default());
    }

    #[test]
    fn pointer_motion_commit_context_gates_cursor_plane_only_path() {
        use super::{PointerMotionCommitContext, should_use_cursor_plane_only_commit};

        let base = PointerMotionCommitContext {
            is_pointer_motion: true,
            woke_dpms: false,
            ssd_hover_changed: false,
            active_grab: false,
            overview_active: false,
            dnd_active: false,
            pointer_constraint_active: false,
            state_needs_redraw: false,
            focused_window_changed: false,
            focused_output_changed: false,
            cursor_owner_output_changed: false,
            vt_switch_pending: false,
        };

        // Pure pointer motion with unchanged state is eligible for cursor-plane-only commit.
        assert!(should_use_cursor_plane_only_commit(base));

        // Non-pointer-motion input events (keyboard, buttons, scroll) always trigger redraw.
        assert!(!should_use_cursor_plane_only_commit(
            PointerMotionCommitContext {
                is_pointer_motion: false,
                ..base
            }
        ));
        // Waking a sleeping DPMS output requires a full redraw.
        assert!(!should_use_cursor_plane_only_commit(
            PointerMotionCommitContext {
                woke_dpms: true,
                ..base
            }
        ));
        // SSD hover visual/icon transition requires a full redraw.
        assert!(!should_use_cursor_plane_only_commit(
            PointerMotionCommitContext {
                ssd_hover_changed: true,
                ..base
            }
        ));
        // Active move/resize grab requires a full redraw.
        assert!(!should_use_cursor_plane_only_commit(
            PointerMotionCommitContext {
                active_grab: true,
                ..base
            }
        ));
        // Workspace overview active requires a full redraw.
        assert!(!should_use_cursor_plane_only_commit(
            PointerMotionCommitContext {
                overview_active: true,
                ..base
            }
        ));
        // Active DnD drag / drag icon requires a full redraw.
        assert!(!should_use_cursor_plane_only_commit(
            PointerMotionCommitContext {
                dnd_active: true,
                ..base
            }
        ));
        // Active pointer lock or confinement constraint falls back cleanly.
        assert!(!should_use_cursor_plane_only_commit(
            PointerMotionCommitContext {
                pointer_constraint_active: true,
                ..base
            }
        ));
        // Any state mutation already marking needs_redraw (e.g. cursor surface change, panel/tooltip).
        assert!(!should_use_cursor_plane_only_commit(
            PointerMotionCommitContext {
                state_needs_redraw: true,
                ..base
            }
        ));
        // Focus-follows-mouse window focus transition requires a full redraw.
        assert!(!should_use_cursor_plane_only_commit(
            PointerMotionCommitContext {
                focused_window_changed: true,
                ..base
            }
        ));
        // Focused output change requires a full redraw.
        assert!(!should_use_cursor_plane_only_commit(
            PointerMotionCommitContext {
                focused_output_changed: true,
                ..base
            }
        ));
        // Cross-output cursor owner transition (hiding on old output & attaching on new output).
        assert!(!should_use_cursor_plane_only_commit(
            PointerMotionCommitContext {
                cursor_owner_output_changed: true,
                ..base
            }
        ));
        // Pending VT switch falls back cleanly.
        assert!(!should_use_cursor_plane_only_commit(
            PointerMotionCommitContext {
                vt_switch_pending: true,
                ..base
            }
        ));
    }

    #[test]
    fn plan_output_cursor_motion_commit_covers_atomic_legacy_mirror_and_fallbacks() {
        use std::num::NonZeroU32;

        use smithay::utils::Transform;

        use super::{
            AtomicCursorPlaneTracker, OutputCursorMotionSnapshot, PointerMotionCommitPlan,
            plan_output_cursor_motion_commit,
        };

        let fb1 = framebuffer::Handle::from(NonZeroU32::new(201).expect("non-zero fb1"));
        let fb2 = framebuffer::Handle::from(NonZeroU32::new(202).expect("non-zero fb2"));
        let attached_active = AtomicCursorPlaneTracker {
            available: true,
            active: true,
            plane_attached: true,
        };

        let atomic_owner_move = OutputCursorMotionSnapshot {
            is_active_output: true,
            is_mirror: false,
            is_legacy: false,
            pointer_on_this_output: true,
            was_hw_cursor_active: true,
            is_hw_cursor_active: true,
            needs_modeset_or_first_frame: false,
            vblank_pending: false,
            already_needs_redraw: false,
            atomic_cursor_move_supported: true,
            tracker: attached_active,
            current_atomic: Some((fb1, (320, 180), (4, 6), Transform::Normal)),
            last_applied_atomic: Some((fb1, (300, 180), (4, 6), Transform::Normal)),
        };

        // 1. Pure atomic cursor move with unchanged FB_ID/transform -> AtomicCursorPlaneMove.
        assert_eq!(
            plan_output_cursor_motion_commit(atomic_owner_move),
            PointerMotionCommitPlan::AtomicCursorPlaneMove { origin: (316, 174) }
        );

        // 2. Negative screen-space origin near top-left edge with non-zero hotspot works cleanly.
        assert_eq!(
            plan_output_cursor_motion_commit(OutputCursorMotionSnapshot {
                current_atomic: Some((fb1, (2, 1), (8, 10), Transform::Normal)),
                ..atomic_owner_move
            }),
            PointerMotionCommitPlan::AtomicCursorPlaneMove { origin: (-6, -9) }
        );

        // 3. Subpixel/clamped motion where physical origin did not change -> NoOp (0 ioctls).
        assert_eq!(
            plan_output_cursor_motion_commit(OutputCursorMotionSnapshot {
                current_atomic: Some((fb1, (300, 180), (4, 6), Transform::Normal)),
                ..atomic_owner_move
            }),
            PointerMotionCommitPlan::NoOp
        );

        // 4. Cursor sprite FB_ID swap falls back to needs_redraw = true.
        assert_eq!(
            plan_output_cursor_motion_commit(OutputCursorMotionSnapshot {
                current_atomic: Some((fb2, (320, 180), (4, 6), Transform::Normal)),
                ..atomic_owner_move
            }),
            PointerMotionCommitPlan::FallbackNeedsRedraw
        );

        // 5. Plane rotation change falls back to needs_redraw = true.
        assert_eq!(
            plan_output_cursor_motion_commit(OutputCursorMotionSnapshot {
                current_atomic: Some((fb1, (320, 180), (4, 6), Transform::_90)),
                ..atomic_owner_move
            }),
            PointerMotionCommitPlan::FallbackNeedsRedraw
        );

        // 6. Software cursor active (or just transitioned from software cursor) falls back.
        assert_eq!(
            plan_output_cursor_motion_commit(OutputCursorMotionSnapshot {
                is_hw_cursor_active: false,
                ..atomic_owner_move
            }),
            PointerMotionCommitPlan::FallbackNeedsRedraw
        );
        assert_eq!(
            plan_output_cursor_motion_commit(OutputCursorMotionSnapshot {
                was_hw_cursor_active: false,
                ..atomic_owner_move
            }),
            PointerMotionCommitPlan::FallbackNeedsRedraw
        );

        // 7. Unattached cursor plane, pending modeset/first_frame, or missing CRTC_X/Y props fall back.
        assert_eq!(
            plan_output_cursor_motion_commit(OutputCursorMotionSnapshot {
                tracker: AtomicCursorPlaneTracker {
                    available: true,
                    active: true,
                    plane_attached: false,
                },
                ..atomic_owner_move
            }),
            PointerMotionCommitPlan::FallbackNeedsRedraw
        );
        assert_eq!(
            plan_output_cursor_motion_commit(OutputCursorMotionSnapshot {
                needs_modeset_or_first_frame: true,
                ..atomic_owner_move
            }),
            PointerMotionCommitPlan::FallbackNeedsRedraw
        );
        assert_eq!(
            plan_output_cursor_motion_commit(OutputCursorMotionSnapshot {
                atomic_cursor_move_supported: false,
                ..atomic_owner_move
            }),
            PointerMotionCommitPlan::FallbackNeedsRedraw
        );

        // 8. In-flight primary flip (`vblank_pending`) or already-dirty output coalesces cleanly.
        assert_eq!(
            plan_output_cursor_motion_commit(OutputCursorMotionSnapshot {
                vblank_pending: true,
                ..atomic_owner_move
            }),
            PointerMotionCommitPlan::FallbackNeedsRedraw
        );
        assert_eq!(
            plan_output_cursor_motion_commit(OutputCursorMotionSnapshot {
                already_needs_redraw: true,
                ..atomic_owner_move
            }),
            PointerMotionCommitPlan::FallbackNeedsRedraw
        );

        // 9. Multi-monitor non-owner atomic output: detached -> NoOp; still attached -> Fallback.
        assert_eq!(
            plan_output_cursor_motion_commit(OutputCursorMotionSnapshot {
                pointer_on_this_output: false,
                was_hw_cursor_active: false,
                is_hw_cursor_active: false,
                tracker: AtomicCursorPlaneTracker {
                    available: true,
                    active: false,
                    plane_attached: false,
                },
                last_applied_atomic: None,
                ..atomic_owner_move
            }),
            PointerMotionCommitPlan::NoOp
        );
        assert_eq!(
            plan_output_cursor_motion_commit(OutputCursorMotionSnapshot {
                pointer_on_this_output: false,
                was_hw_cursor_active: false,
                is_hw_cursor_active: false,
                tracker: AtomicCursorPlaneTracker {
                    available: true,
                    active: false,
                    plane_attached: true,
                },
                ..atomic_owner_move
            }),
            PointerMotionCommitPlan::FallbackNeedsRedraw
        );

        // 10. Inactive (DPMS-off) output is always NoOp.
        assert_eq!(
            plan_output_cursor_motion_commit(OutputCursorMotionSnapshot {
                is_active_output: false,
                ..atomic_owner_move
            }),
            PointerMotionCommitPlan::NoOp
        );

        // 11. Mirrored output redraws ONLY when mirroring the pointer owner output.
        assert_eq!(
            plan_output_cursor_motion_commit(OutputCursorMotionSnapshot {
                is_mirror: true,
                pointer_on_this_output: true,
                ..atomic_owner_move
            }),
            PointerMotionCommitPlan::FallbackNeedsRedraw
        );
        assert_eq!(
            plan_output_cursor_motion_commit(OutputCursorMotionSnapshot {
                is_mirror: true,
                pointer_on_this_output: false,
                ..atomic_owner_move
            }),
            PointerMotionCommitPlan::NoOp
        );

        // 12. Legacy KMS: active HW cursor already updated via move_cursor -> NoOp; software cursor -> Fallback.
        assert_eq!(
            plan_output_cursor_motion_commit(OutputCursorMotionSnapshot {
                is_legacy: true,
                atomic_cursor_move_supported: false,
                ..atomic_owner_move
            }),
            PointerMotionCommitPlan::NoOp
        );
        assert_eq!(
            plan_output_cursor_motion_commit(OutputCursorMotionSnapshot {
                is_legacy: true,
                is_hw_cursor_active: false,
                ..atomic_owner_move
            }),
            PointerMotionCommitPlan::FallbackNeedsRedraw
        );
        assert_eq!(
            plan_output_cursor_motion_commit(OutputCursorMotionSnapshot {
                is_legacy: true,
                pointer_on_this_output: false,
                was_hw_cursor_active: false,
                is_hw_cursor_active: false,
                ..atomic_owner_move
            }),
            PointerMotionCommitPlan::NoOp
        );
    }

    #[test]
    fn submit_drm_cursor_plane_move_uses_nonblock_only_and_handles_ebusy_and_errors() {
        use std::{
            cell::RefCell,
            fs::File,
            io,
            num::NonZeroU32,
            os::fd::{AsFd, BorrowedFd},
        };

        use smithay::{
            backend::drm::DrmError,
            reexports::drm::{
                Device as BasicDrmDevice,
                control::{
                    AtomicCommitFlags, Device as ControlDevice, atomic::AtomicModeReq, property,
                },
            },
            utils::Transform,
        };

        use super::{
            AtomicCursorPlaneTracker, DrmCursorPlaneAtomicProps, atomic_cursor_has_pending_update,
            is_drm_error_busy, is_io_error_busy, submit_drm_cursor_plane_move,
        };

        #[derive(Default)]
        struct MockCursorDrmState {
            commits: Vec<u32>,
            next_error: Option<i32>,
        }

        struct MockCursorDrmDevice {
            dummy_fd: File,
            state: RefCell<MockCursorDrmState>,
        }

        impl MockCursorDrmDevice {
            fn new() -> Self {
                Self {
                    dummy_fd: File::open("/dev/null").expect("open /dev/null for mock DRM fd"),
                    state: RefCell::new(MockCursorDrmState::default()),
                }
            }
        }

        impl AsFd for MockCursorDrmDevice {
            fn as_fd(&self) -> BorrowedFd<'_> {
                self.dummy_fd.as_fd()
            }
        }

        impl BasicDrmDevice for MockCursorDrmDevice {}

        impl ControlDevice for MockCursorDrmDevice {
            fn atomic_commit(
                &self,
                flags: AtomicCommitFlags,
                _req: AtomicModeReq,
            ) -> io::Result<()> {
                let mut st = self.state.borrow_mut();
                st.commits.push(flags.bits());
                if let Some(errno) = st.next_error.take() {
                    return Err(io::Error::from_raw_os_error(errno));
                }
                Ok(())
            }
        }

        let drm = MockCursorDrmDevice::new();
        let cursor_plane = plane::Handle::from(NonZeroU32::new(77).expect("non-zero cursor plane"));
        let props = DrmCursorPlaneAtomicProps {
            crtc_x: Some(property::Handle::from(
                NonZeroU32::new(10).expect("non-zero CRTC_X"),
            )),
            crtc_y: Some(property::Handle::from(
                NonZeroU32::new(11).expect("non-zero CRTC_Y"),
            )),
        };
        let fb = framebuffer::Handle::from(NonZeroU32::new(301).expect("non-zero fb"));
        let mut tracker = AtomicCursorPlaneTracker::default();
        tracker.mark_ready();
        tracker.set_active(true);
        tracker.mark_atomic_commit_applied();
        let mut last_applied = Some((fb, (100, 100), (4, 6), Transform::Normal));

        // 1. Missing CRTC_X/CRTC_Y props fails with Unsupported without touching DRM ioctl.
        let missing_err = submit_drm_cursor_plane_move(
            &drm,
            cursor_plane,
            DrmCursorPlaneAtomicProps::default(),
            (96, 94),
        )
        .expect_err("missing CRTC_X/CRTC_Y must fail");
        assert_eq!(missing_err.kind(), io::ErrorKind::Unsupported);
        assert!(drm.state.borrow().commits.is_empty());

        // 2. Successful cursor-plane-only commit uses strictly AtomicCommitFlags::NONBLOCK
        //    (NO PAGE_FLIP_EVENT, NO ALLOW_MODESET, NO PAGE_FLIP_ASYNC) and clears pending state.
        let moved_state = Some((fb, (140, 120), (4, 6), Transform::Normal));
        assert!(atomic_cursor_has_pending_update(
            false,
            tracker,
            moved_state,
            last_applied,
        ));
        submit_drm_cursor_plane_move(&drm, cursor_plane, props, (136, 114))
            .expect("atomic cursor-plane-only move should succeed");
        last_applied = moved_state;
        assert!(!atomic_cursor_has_pending_update(
            false,
            tracker,
            moved_state,
            last_applied,
        ));
        let recorded = drm.state.borrow().commits.clone();
        assert_eq!(recorded, vec![AtomicCommitFlags::NONBLOCK.bits()]);
        assert_eq!(recorded[0] & AtomicCommitFlags::PAGE_FLIP_EVENT.bits(), 0);
        assert_eq!(recorded[0] & AtomicCommitFlags::ALLOW_MODESET.bits(), 0);
        assert_eq!(recorded[0] & AtomicCommitFlags::PAGE_FLIP_ASYNC.bits(), 0);

        // 3. Negative screen-space origin (near top-left corner with hotspot) commits cleanly.
        submit_drm_cursor_plane_move(&drm, cursor_plane, props, (-4, -6))
            .expect("negative cursor origin should commit cleanly");

        // 4. Kernel EBUSY leaves `last_applied` untouched so pending cursor update is preserved
        //    for the fallback redraw, and `is_io_error_busy` classifies both errno 16 & ResourceBusy.
        drm.state.borrow_mut().next_error = Some(16); // EBUSY
        let next_moved = Some((fb, (200, 150), (4, 6), Transform::Normal));
        let ebusy_err = submit_drm_cursor_plane_move(&drm, cursor_plane, props, (196, 144))
            .expect_err("simulated EBUSY should propagate");
        assert!(is_io_error_busy(&ebusy_err));
        assert!(is_io_error_busy(&io::Error::new(
            io::ErrorKind::ResourceBusy,
            "busy"
        )));
        assert!(atomic_cursor_has_pending_update(
            false,
            tracker,
            next_moved,
            last_applied,
        ));

        // 5. Non-EBUSY errors (e.g. EINVAL, DeviceInactive) are NOT misclassified as busy.
        drm.state.borrow_mut().next_error = Some(22); // EINVAL
        let einval_err = submit_drm_cursor_plane_move(&drm, cursor_plane, props, (196, 144))
            .expect_err("simulated EINVAL should propagate");
        assert!(!is_io_error_busy(&einval_err));
        assert!(!is_drm_error_busy(&DrmError::DeviceInactive));
    }

    #[test]
    fn led_state_to_libinput_leds_maps_all_caps_num_scroll_combinations() {
        let cases = [
            (
                LedState {
                    num: None,
                    caps: None,
                    scroll: None,
                },
                LibinputLed::empty(),
            ),
            (
                LedState {
                    num: Some(false),
                    caps: Some(false),
                    scroll: Some(false),
                },
                LibinputLed::empty(),
            ),
            (
                LedState {
                    num: Some(false),
                    caps: Some(true),
                    scroll: Some(false),
                },
                LibinputLed::CAPSLOCK,
            ),
            (
                LedState {
                    num: Some(true),
                    caps: Some(false),
                    scroll: Some(false),
                },
                LibinputLed::NUMLOCK,
            ),
            (
                LedState {
                    num: Some(false),
                    caps: Some(false),
                    scroll: Some(true),
                },
                LibinputLed::SCROLLLOCK,
            ),
            (
                LedState {
                    num: Some(true),
                    caps: Some(true),
                    scroll: None,
                },
                LibinputLed::NUMLOCK | LibinputLed::CAPSLOCK,
            ),
            (
                LedState {
                    num: None,
                    caps: Some(true),
                    scroll: Some(true),
                },
                LibinputLed::CAPSLOCK | LibinputLed::SCROLLLOCK,
            ),
            (
                LedState {
                    num: Some(true),
                    caps: Some(false),
                    scroll: Some(true),
                },
                LibinputLed::NUMLOCK | LibinputLed::SCROLLLOCK,
            ),
            (
                LedState {
                    num: Some(true),
                    caps: Some(true),
                    scroll: Some(true),
                },
                LibinputLed::NUMLOCK | LibinputLed::CAPSLOCK | LibinputLed::SCROLLLOCK,
            ),
        ];

        for (led_state, expected) in cases {
            assert_eq!(
                led_state_to_libinput_leds(led_state),
                expected,
                "unexpected libinput Led mask for {led_state:?}"
            );
        }
    }

    #[test]
    fn keyboard_led_tracker_tracks_dedups_syncs_removes_and_reapplies_on_resume() {
        #[derive(Debug, Clone)]
        struct FakeLedDevice {
            sysname: String,
            keyboard_cap: bool,
            updates: Vec<LibinputLed>,
        }

        impl FakeLedDevice {
            fn new(sysname: &str, keyboard_cap: bool) -> Self {
                Self {
                    sysname: sysname.to_owned(),
                    keyboard_cap,
                    updates: Vec::new(),
                }
            }
        }

        impl KeyboardLedDevice for FakeLedDevice {
            fn sysname(&self) -> &str {
                &self.sysname
            }

            fn has_keyboard_capability(&self) -> bool {
                self.keyboard_cap
            }

            fn led_update(&mut self, leds: LibinputLed) {
                self.updates.push(leds);
            }
        }

        let caps_only = LedState {
            num: Some(false),
            caps: Some(true),
            scroll: Some(false),
        };
        let caps_and_num = LedState {
            num: Some(true),
            caps: Some(true),
            scroll: Some(false),
        };
        let all_on = LedState {
            num: Some(true),
            caps: Some(true),
            scroll: Some(true),
        };
        let all_off = LedState {
            num: Some(false),
            caps: Some(false),
            scroll: Some(false),
        };

        let mut tracker: KeyboardLedTracker<FakeLedDevice> = KeyboardLedTracker::new();
        assert!(tracker.is_empty());

        // 1. Non-keyboard device (mouse/touchpad) is ignored without touching LEDs.
        let mouse = FakeLedDevice::new("event4", false);
        assert!(!tracker.on_device_added(mouse.clone(), caps_only));
        assert!(tracker.is_empty());
        assert!(!tracker.on_device_removed(&mouse));

        // 2. Adding a keyboard immediately applies the current LedState.
        assert!(tracker.on_device_added(FakeLedDevice::new("event3", true), caps_only));
        assert_eq!(tracker.len(), 1);
        assert_eq!(
            tracker.get("event3").expect("event3 tracked").updates,
            vec![LibinputLed::CAPSLOCK]
        );

        // 3. Duplicate DeviceAdded for the same sysname deduplicates without growing the map
        //    and applies the latest LedState cleanly.
        assert!(tracker.on_device_added(FakeLedDevice::new("event3", true), caps_and_num));
        assert_eq!(tracker.len(), 1);
        assert_eq!(
            tracker.get("event3").expect("event3 tracked").updates,
            vec![LibinputLed::CAPSLOCK | LibinputLed::NUMLOCK]
        );

        // 4. Adding a second keyboard (e.g. external USB or composite keyboard+pointer) syncs it
        //    immediately with current LedState.
        assert!(tracker.on_device_added(FakeLedDevice::new("event9", true), caps_and_num));
        assert_eq!(tracker.len(), 2);
        assert_eq!(
            tracker.get("event9").expect("event9 tracked").updates,
            vec![LibinputLed::CAPSLOCK | LibinputLed::NUMLOCK]
        );

        // 5. flush_pending(None) is a no-op; flush_pending(Some(...)) updates ALL keyboards.
        assert_eq!(tracker.flush_pending(None), None);
        assert_eq!(tracker.flush_pending(Some(all_on)), Some(2));
        let all_leds = LibinputLed::NUMLOCK | LibinputLed::CAPSLOCK | LibinputLed::SCROLLLOCK;
        assert_eq!(
            tracker.get("event3").expect("event3 tracked").updates,
            vec![LibinputLed::CAPSLOCK | LibinputLed::NUMLOCK, all_leds]
        );
        assert_eq!(
            tracker.get("event9").expect("event9 tracked").updates,
            vec![LibinputLed::CAPSLOCK | LibinputLed::NUMLOCK, all_leds]
        );

        // 6. VT resume unconditionally re-applies current LedState across all tracked keyboards.
        assert_eq!(tracker.reapply_on_resume(all_on), 2);
        assert_eq!(
            tracker.get("event3").expect("event3 tracked").updates,
            vec![
                LibinputLed::CAPSLOCK | LibinputLed::NUMLOCK,
                all_leds,
                all_leds,
            ]
        );
        assert_eq!(
            tracker.get("event9").expect("event9 tracked").updates,
            vec![
                LibinputLed::CAPSLOCK | LibinputLed::NUMLOCK,
                all_leds,
                all_leds,
            ]
        );

        // 7. Removing event3 stops further updates to it while continuing to update event9.
        let removed_dev = FakeLedDevice::new("event3", true);
        assert!(tracker.on_device_removed(&removed_dev));
        assert!(!tracker.on_device_removed(&removed_dev));
        assert_eq!(tracker.len(), 1);
        assert!(tracker.get("event3").is_none());

        assert_eq!(tracker.apply_led_state(all_off), 1);
        assert_eq!(
            tracker.get("event9").expect("event9 tracked").updates,
            vec![
                LibinputLed::CAPSLOCK | LibinputLed::NUMLOCK,
                all_leds,
                all_leds,
                LibinputLed::empty(),
            ]
        );
    }

    #[test]
    fn late_latch_calloop_timer_arms_retargets_disarms_and_wakes_loop() {
        use std::time::Instant;

        use smithay::reexports::calloop::EventLoop;

        use super::LateLatchTimer;

        struct TimerHarness {
            timer: LateLatchTimer,
            fired_count: u32,
        }

        let mut event_loop: EventLoop<'static, TimerHarness> =
            EventLoop::try_new().expect("create calloop EventLoop");
        let handle = event_loop.handle();
        let mut harness = TimerHarness {
            timer: LateLatchTimer::new(),
            fired_count: 0,
        };

        // 1. Arm for a far deadline (60 ms), then verify idempotent sync with same deadline.
        let far = Instant::now() + Duration::from_millis(60);
        harness.timer.sync(&handle, Some(far), |h| {
            h.timer.clear_fired();
            h.fired_count += 1;
        });
        assert!(harness.timer.is_armed());
        assert_eq!(harness.timer.armed_deadline(), Some(far));
        harness.timer.sync(&handle, Some(far), |h| {
            h.timer.clear_fired();
            h.fired_count += 1;
        });
        assert_eq!(harness.timer.armed_deadline(), Some(far));

        // 2. Retarget to an earlier deadline (e.g. faster-refresh output becomes dirty: 2 ms).
        let earlier = Instant::now() + Duration::from_millis(2);
        harness.timer.sync(&handle, Some(earlier), |h| {
            h.timer.clear_fired();
            h.fired_count += 1;
        });
        assert_eq!(harness.timer.armed_deadline(), Some(earlier));

        // Dispatch with a long timeout (500 ms); the 2 ms late-latch timer must wake calloop
        // promptly well before 500 ms and clear its armed state.
        let dispatch_start = Instant::now();
        event_loop
            .dispatch(Some(Duration::from_millis(500)), &mut harness)
            .expect("dispatch calloop for late-latch timer");
        let elapsed = dispatch_start.elapsed();
        assert_eq!(harness.fired_count, 1);
        assert!(!harness.timer.is_armed());
        assert_eq!(harness.timer.armed_deadline(), None);
        assert!(
            elapsed < Duration::from_millis(150),
            "late-latch timer must wake calloop promptly, took {elapsed:?}"
        );

        // 3. Arm and then explicitly disarm (e.g. immediate bypass / PauseSession); callback must
        //    never fire.
        let canceled = Instant::now() + Duration::from_millis(2);
        harness.timer.sync(&handle, Some(canceled), |h| {
            h.timer.clear_fired();
            h.fired_count += 1;
        });
        assert!(harness.timer.is_armed());
        harness.timer.sync(&handle, None, |_| {});
        assert!(!harness.timer.is_armed());
        event_loop
            .dispatch(Some(Duration::from_millis(10)), &mut harness)
            .expect("dispatch after disarm");
        assert_eq!(harness.fired_count, 1);
    }

    #[test]
    fn state_reload_shell_toml_from_paths_live_reloads_frame_scheduling_config() {
        use kylver_core::Size;

        use crate::{
            frame_scheduling::{FrameSchedulingConfig, FrameSchedulingMode},
            state::KylverState,
        };

        let tmp = tempfile::tempdir().expect("tempdir");
        let shell_toml = tmp.path().join("shell.toml");
        let kylver_toml = tmp.path().join("kylver.toml");
        std::fs::write(
            &shell_toml,
            "[compositor]\nframe_scheduling = \"immediate\"\nrender_margin_us = 1800\n",
        )
        .expect("write shell.toml");

        let display: smithay::reexports::wayland_server::Display<KylverState> =
            crate::backend::create_wayland_display().expect("create Wayland display");
        let mut state = KylverState::new(
            display.handle(),
            "wayland-test-sched-reload".to_owned(),
            Size::new(1920, 1080),
            true,
            None,
            None,
            None,
        )
        .expect("create KylverState");

        // Default is Adaptive + None.
        assert_eq!(
            state.frame_scheduling_config(),
            FrameSchedulingConfig::default()
        );

        // Reload from shell.toml -> Immediate + 1800 us.
        state.reload_shell_toml_from_paths(&[shell_toml.clone(), kylver_toml.clone()]);
        assert_eq!(
            state.frame_scheduling_config(),
            FrameSchedulingConfig {
                frame_scheduling: FrameSchedulingMode::Immediate,
                render_margin_us: Some(1_800),
            }
        );

        // User adds kylver.toml overriding mode back to Adaptive and clamping low margin to 500 us.
        std::fs::write(
            &kylver_toml,
            "frame_scheduling = \"adaptive\"\nrender_margin_us = 100\n",
        )
        .expect("write kylver.toml");
        state.reload_shell_toml_from_paths(&[shell_toml, kylver_toml]);
        assert_eq!(
            state.frame_scheduling_config(),
            FrameSchedulingConfig {
                frame_scheduling: FrameSchedulingMode::Adaptive,
                render_margin_us: Some(crate::frame_scheduling::MIN_RENDER_MARGIN_US),
            }
        );
    }

    #[test]
    fn vrr_connector_props_detection_handles_present_absent_and_zero_values() {
        use super::is_vrr_capable_connector_props;

        assert!(!is_vrr_capable_connector_props([]));
        assert!(!is_vrr_capable_connector_props([
            (b"DPMS".as_slice(), 0),
            (b"vrr_capable".as_slice(), 0),
        ]));
        assert!(is_vrr_capable_connector_props([
            (b"DPMS".as_slice(), 0),
            (b"vrr_capable".as_slice(), 1),
        ]));
        assert!(!is_vrr_capable_connector_props([
            (b"non-desktop".as_slice(), 1),
            (b"content type".as_slice(), 4),
        ]));
    }

    #[test]
    fn vrr_desired_state_resolution_covers_modes_capability_fullscreen_and_blockers() {
        use super::{VrrEvaluationContext, resolve_desired_vrr};

        let base_capable = VrrEvaluationContext {
            mode: VrrMode::FullscreenOnly,
            vrr_capable: true,
            has_vrr_prop: true,
            output_active: true,
            has_fullscreen_surface: true,
            session_locked: false,
            overview_active: false,
            obscured_by_modal: false,
            workspace_sliding: false,
            has_active_grab: false,
        };

        // Off -> always false, even when capable and fullscreen.
        assert!(!resolve_desired_vrr(VrrEvaluationContext {
            mode: VrrMode::Off,
            ..base_capable
        }));

        // On -> true whenever capable + active, even without fullscreen.
        assert!(resolve_desired_vrr(VrrEvaluationContext {
            mode: VrrMode::On,
            has_fullscreen_surface: false,
            ..base_capable
        }));

        // Missing connector capability, CRTC property, or inactive/DPMS-off output -> always false.
        assert!(!resolve_desired_vrr(VrrEvaluationContext {
            mode: VrrMode::On,
            vrr_capable: false,
            ..base_capable
        }));
        assert!(!resolve_desired_vrr(VrrEvaluationContext {
            mode: VrrMode::On,
            has_vrr_prop: false,
            ..base_capable
        }));
        assert!(!resolve_desired_vrr(VrrEvaluationContext {
            mode: VrrMode::On,
            output_active: false,
            ..base_capable
        }));

        // FullscreenOnly -> true on unobstructed fullscreen, false on leave or any obscuring overlay.
        assert!(resolve_desired_vrr(base_capable));
        assert!(!resolve_desired_vrr(VrrEvaluationContext {
            has_fullscreen_surface: false,
            ..base_capable
        }));
        assert!(!resolve_desired_vrr(VrrEvaluationContext {
            session_locked: true,
            ..base_capable
        }));
        assert!(!resolve_desired_vrr(VrrEvaluationContext {
            overview_active: true,
            ..base_capable
        }));
        assert!(!resolve_desired_vrr(VrrEvaluationContext {
            obscured_by_modal: true,
            ..base_capable
        }));
        assert!(!resolve_desired_vrr(VrrEvaluationContext {
            workspace_sliding: true,
            ..base_capable
        }));
        assert!(!resolve_desired_vrr(VrrEvaluationContext {
            has_active_grab: true,
            ..base_capable
        }));
    }

    #[test]
    fn drm_vrr_controller_tracks_commit_plans_modeset_fallback_and_lifecycle_resets() {
        use std::num::NonZeroU32;

        use super::{DrmVrrController, VrrCommitPlan, VrrEvaluationContext};

        let fake_prop: property::Handle =
            property::Handle::from(NonZeroU32::new(77).expect("non-zero"));

        // Non-capable controller never requests VRR toggles and stays inactive.
        let non_capable = DrmVrrController::from_parts(VrrMode::On, false, Some(fake_prop), false);
        assert!(!non_capable.is_capable());
        assert!(!non_capable.is_active());
        assert_eq!(
            non_capable.plan_commit(true),
            VrrCommitPlan::Unchanged { active: false }
        );

        // Capable FullscreenOnly controller starts uncommitted -> first frame toggles cleanly.
        let mut ctrl =
            DrmVrrController::from_parts(VrrMode::FullscreenOnly, true, Some(fake_prop), false);
        assert!(ctrl.is_capable());
        assert!(!ctrl.is_active());

        let fs_ctx = VrrEvaluationContext {
            mode: ctrl.mode(),
            vrr_capable: true,
            has_vrr_prop: true,
            output_active: true,
            has_fullscreen_surface: true,
            ..VrrEvaluationContext::default()
        };
        assert!(ctrl.desired_enabled(fs_ctx));
        assert_eq!(
            ctrl.plan_commit(true),
            VrrCommitPlan::Toggle {
                target: true,
                require_modeset: false,
            }
        );

        // Once committed, repeated identical desired state is a zero-toggle no-op.
        ctrl.mark_committed(true);
        assert!(ctrl.is_active());
        assert_eq!(
            ctrl.plan_commit(true),
            VrrCommitPlan::Unchanged { active: true }
        );

        // Leaving fullscreen toggles back to false.
        assert_eq!(
            ctrl.plan_commit(false),
            VrrCommitPlan::Toggle {
                target: false,
                require_modeset: false,
            }
        );
        ctrl.mark_committed(false);
        assert!(!ctrl.is_active());

        // Driver needing ALLOW_MODESET is remembered across subsequent toggles.
        ctrl.mark_requires_modeset();
        assert_eq!(
            ctrl.plan_commit(true),
            VrrCommitPlan::Toggle {
                target: true,
                require_modeset: true,
            }
        );
        ctrl.mark_committed(true);
        assert!(ctrl.is_active());

        // Modeset / DPMS / VT pause-resume / GPU_LOST reset forces resync on the next commit.
        ctrl.reset_committed_state();
        assert!(!ctrl.is_active());
        assert_eq!(
            ctrl.plan_commit(true),
            VrrCommitPlan::Toggle {
                target: true,
                require_modeset: true,
            }
        );

        // If driver rejects enabling VRR, controller disables cleanly without breaking presentation,
        // and recovers on mode change or lifecycle reset.
        ctrl.mark_enable_failed();
        assert!(!ctrl.is_active());
        assert!(!ctrl.desired_enabled(fs_ctx));
        assert_eq!(
            ctrl.plan_commit(true),
            VrrCommitPlan::Unchanged { active: false }
        );

        ctrl.set_mode(VrrMode::On);
        let on_ctx = VrrEvaluationContext {
            mode: ctrl.mode(),
            ..fs_ctx
        };
        assert!(ctrl.desired_enabled(on_ctx));
    }

    #[test]
    fn vrr_client_frame_callback_pacing_avoids_busy_spin_on_repeated_empty_damage_loops() {
        use super::{
            DrmVrrController, drm_client_frame_callback_interval, drm_client_frame_callback_wait,
            drm_frame_interval, should_send_idle_client_frame_callbacks,
        };

        let refresh_144 = 144_000;
        let fixed_interval = drm_frame_interval(refresh_144);
        assert!(fixed_interval > Duration::from_millis(6));

        // With VRR off: fixed interval pacing applies regardless of post-flip flag.
        assert_eq!(
            drm_client_frame_callback_interval(refresh_144, false, true),
            fixed_interval
        );
        assert_eq!(
            drm_client_frame_callback_wait(refresh_144, false, false, Duration::from_millis(2)),
            fixed_interval - Duration::from_millis(2)
        );
        assert!(!should_send_idle_client_frame_callbacks(
            refresh_144,
            false,
            true,
            Duration::from_millis(2)
        ));
        assert!(should_send_idle_client_frame_callbacks(
            refresh_144,
            false,
            false,
            fixed_interval
        ));

        // With VRR active: the first post-flip idle callback is immediate (after VBlank flip
        // completion), while repeated empty-damage-only loops without an intervening flip
        // rate-limit to `drm_frame_interval(refresh_mhz)` so idle RAF loops never busy-spin.
        let fake_prop: property::Handle =
            property::Handle::from(NonZeroU32::new(77).expect("non-zero"));
        let mut ctrl = DrmVrrController::from_parts(VrrMode::On, true, Some(fake_prop), false);
        ctrl.mark_committed(true);
        ctrl.on_vblank();
        assert!(ctrl.post_flip_idle_cb_ready());

        assert_eq!(
            drm_client_frame_callback_interval(
                refresh_144,
                ctrl.is_active(),
                ctrl.post_flip_idle_cb_ready()
            ),
            Duration::ZERO
        );
        assert_eq!(
            drm_client_frame_callback_wait(
                refresh_144,
                ctrl.is_active(),
                ctrl.post_flip_idle_cb_ready(),
                Duration::ZERO
            ),
            Duration::ZERO
        );
        assert!(should_send_idle_client_frame_callbacks(
            refresh_144,
            ctrl.is_active(),
            ctrl.post_flip_idle_cb_ready(),
            Duration::ZERO
        ));

        // Consuming the post-flip idle callback rate-limits subsequent empty-damage callbacks.
        ctrl.consume_post_flip_idle_cb();
        assert!(!ctrl.post_flip_idle_cb_ready());
        assert_eq!(
            drm_client_frame_callback_interval(
                refresh_144,
                ctrl.is_active(),
                ctrl.post_flip_idle_cb_ready()
            ),
            fixed_interval
        );
        assert_eq!(
            drm_client_frame_callback_wait(
                refresh_144,
                ctrl.is_active(),
                ctrl.post_flip_idle_cb_ready(),
                Duration::from_millis(2)
            ),
            fixed_interval - Duration::from_millis(2)
        );
        assert!(!should_send_idle_client_frame_callbacks(
            refresh_144,
            ctrl.is_active(),
            ctrl.post_flip_idle_cb_ready(),
            Duration::from_millis(2)
        ));
        assert!(should_send_idle_client_frame_callbacks(
            refresh_144,
            ctrl.is_active(),
            ctrl.post_flip_idle_cb_ready(),
            fixed_interval
        ));
    }

    #[test]
    fn async_tearing_client_frame_callback_pacing_delivers_post_flip_immediately_and_avoids_busy_spin()
     {
        use super::{
            DrmAsyncFlipIdleCbState, combine_idle_client_frame_cb_pacing,
            drm_client_frame_callback_interval, drm_client_frame_callback_wait, drm_frame_interval,
            should_send_idle_client_frame_callbacks,
        };

        let refresh_144 = 144_000_u32;
        let fixed_interval = drm_frame_interval(refresh_144);
        let mut async_cb = DrmAsyncFlipIdleCbState::default();
        assert!(!async_cb.is_ready());

        // Synchronized flips (composited or non-async Direct Scanout) must NOT arm the immediate
        // post-flip idle callback token.
        async_cb.on_vblank(false, false);
        assert!(!async_cb.is_ready());
        async_cb.on_vblank(true, false);
        assert!(!async_cb.is_ready());
        let (unpaced, post_flip_ready) =
            combine_idle_client_frame_cb_pacing(false, false, true, async_cb.is_ready());
        assert!(unpaced);
        assert!(!post_flip_ready);
        assert_eq!(
            drm_client_frame_callback_interval(refresh_144, unpaced, post_flip_ready),
            fixed_interval
        );

        // Completing an async Direct Scanout flip arms the one-shot token even when VRR is off,
        // permitting immediate post-flip idle callback delivery without throttling to refresh.
        async_cb.on_vblank(true, true);
        assert!(async_cb.is_ready());
        let (unpaced, post_flip_ready) =
            combine_idle_client_frame_cb_pacing(false, false, true, async_cb.is_ready());
        assert!(unpaced);
        assert!(post_flip_ready);
        assert_eq!(
            drm_client_frame_callback_interval(refresh_144, unpaced, post_flip_ready),
            Duration::ZERO
        );
        assert_eq!(
            drm_client_frame_callback_wait(refresh_144, unpaced, post_flip_ready, Duration::ZERO),
            Duration::ZERO
        );
        assert!(should_send_idle_client_frame_callbacks(
            refresh_144,
            unpaced,
            post_flip_ready,
            Duration::ZERO
        ));

        // If tearing stops being active (e.g. fullscreen exits or policy becomes Off) before the
        // token is consumed, idle callbacks must immediately revert to fixed-interval pacing.
        let (inactive_unpaced, inactive_ready) =
            combine_idle_client_frame_cb_pacing(false, false, false, async_cb.is_ready());
        assert!(!inactive_unpaced);
        assert!(!inactive_ready);
        assert_eq!(
            drm_client_frame_callback_wait(
                refresh_144,
                inactive_unpaced,
                inactive_ready,
                Duration::from_millis(2)
            ),
            fixed_interval - Duration::from_millis(2)
        );
        assert!(!should_send_idle_client_frame_callbacks(
            refresh_144,
            inactive_unpaced,
            inactive_ready,
            Duration::from_millis(2)
        ));

        // Consuming the post-flip token after delivering the idle callback rate-limits repeated
        // empty-damage loops to `drm_frame_interval(refresh_mhz)` so idle RAF loops never spin.
        async_cb.consume();
        assert!(!async_cb.is_ready());
        let (unpaced, post_flip_ready) =
            combine_idle_client_frame_cb_pacing(false, false, true, async_cb.is_ready());
        assert!(unpaced);
        assert!(!post_flip_ready);
        assert_eq!(
            drm_client_frame_callback_interval(refresh_144, unpaced, post_flip_ready),
            fixed_interval
        );
        assert_eq!(
            drm_client_frame_callback_wait(
                refresh_144,
                unpaced,
                post_flip_ready,
                Duration::from_millis(2)
            ),
            fixed_interval - Duration::from_millis(2)
        );
        assert!(!should_send_idle_client_frame_callbacks(
            refresh_144,
            unpaced,
            post_flip_ready,
            Duration::from_millis(2)
        ));
        assert!(should_send_idle_client_frame_callbacks(
            refresh_144,
            unpaced,
            post_flip_ready,
            fixed_interval
        ));

        // Reset paths (session pause/activate, DPMS, GPU_LOST, output reconfigure) clear any
        // armed token cleanly.
        async_cb.on_vblank(true, true);
        assert!(async_cb.is_ready());
        async_cb.reset();
        assert!(!async_cb.is_ready());
    }

    #[test]
    fn vrr_fallback_only_disables_vrr_when_vrr_off_succeeds_and_cursor_retry_restages_vrr() {
        use std::cell::{Cell, RefCell};

        use smithay::backend::drm::PlaneState;

        use super::{
            DrmVrrController, DrmVrrSurfaceOps, prepare_vrr_for_commit,
            submit_planes_with_vrr_fallback,
        };

        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        enum FakeSurfaceError {
            InvalidArg,
        }

        impl std::fmt::Display for FakeSurfaceError {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("EINVAL")
            }
        }

        struct FakeVrrSurface {
            staged_vrr: Cell<bool>,
            fail_all_with_cursor: Cell<bool>,
            fail_vrr_enable: Cell<bool>,
            fail_non_modeset_toggle: Cell<bool>,
            vrr_calls: RefCell<Vec<bool>>,
            commits: RefCell<Vec<(bool, bool)>>, // (allow_modeset, staged_vrr)
        }

        impl FakeVrrSurface {
            fn new() -> Self {
                Self {
                    staged_vrr: Cell::new(false),
                    fail_all_with_cursor: Cell::new(false),
                    fail_vrr_enable: Cell::new(false),
                    fail_non_modeset_toggle: Cell::new(false),
                    vrr_calls: RefCell::new(Vec::new()),
                    commits: RefCell::new(Vec::new()),
                }
            }
        }

        impl<'a> DrmVrrSurfaceOps<'a> for FakeVrrSurface {
            type Error = FakeSurfaceError;

            fn commit_pending(&self) -> bool {
                false
            }

            fn use_vrr(&self, enabled: bool) -> Result<(), Self::Error> {
                self.staged_vrr.set(enabled);
                self.vrr_calls.borrow_mut().push(enabled);
                Ok(())
            }

            fn commit_planes(&self, _planes: Vec<PlaneState<'a>>) -> Result<(), Self::Error> {
                let vrr = self.staged_vrr.get();
                self.commits.borrow_mut().push((true, vrr));
                if self.fail_all_with_cursor.get() || (self.fail_vrr_enable.get() && vrr) {
                    return Err(FakeSurfaceError::InvalidArg);
                }
                Ok(())
            }

            fn page_flip_planes(&self, _planes: Vec<PlaneState<'a>>) -> Result<(), Self::Error> {
                let vrr = self.staged_vrr.get();
                self.commits.borrow_mut().push((false, vrr));
                if self.fail_all_with_cursor.get()
                    || (self.fail_vrr_enable.get() && vrr)
                    || (self.fail_non_modeset_toggle.get() && vrr)
                {
                    return Err(FakeSurfaceError::InvalidArg);
                }
                Ok(())
            }

            fn is_busy(_err: &Self::Error) -> bool {
                false
            }
        }

        let fake_prop: property::Handle =
            property::Handle::from(NonZeroU32::new(91).expect("non-zero"));

        // Case 1: Unrelated plane error (e.g. rotated hardware cursor) fails BOTH VRR=1 and VRR=0
        // fallback commits. `runtime_disabled_on_error` MUST remain false so the subsequent
        // cursor-disabled retry cleanly re-prepares VRR=1 and succeeds with VRR active.
        let surf = FakeVrrSurface::new();
        surf.fail_all_with_cursor.set(true);
        let mut ctrl = DrmVrrController::from_parts(VrrMode::On, true, Some(fake_prop), false);
        let first_commit = prepare_vrr_for_commit(&surf, "DP-1", &mut ctrl, true);
        let first_err =
            submit_planes_with_vrr_fallback(&surf, &mut ctrl, first_commit, true, Vec::new);
        assert_eq!(first_err, Err(FakeSurfaceError::InvalidArg));
        assert!(
            !ctrl.runtime_disabled_on_error,
            "unrelated failure when VRR=0 fallback also failed must not permanently disable VRR"
        );
        assert_eq!(ctrl.committed_enabled, None);
        assert!(!surf.staged_vrr.get());

        // Cursor is disabled and retry re-prepares VRR from `desired_vrr = true` -> VRR=1 succeeds.
        surf.fail_all_with_cursor.set(false);
        let retry_commit = prepare_vrr_for_commit(&surf, "DP-1", &mut ctrl, true);
        assert!(retry_commit.toggled);
        assert!(retry_commit.target_enabled);
        assert!(surf.staged_vrr.get());
        submit_planes_with_vrr_fallback(&surf, &mut ctrl, retry_commit, true, Vec::new)
            .expect("cursor-disabled retry with re-staged VRR=1 must succeed");
        assert!(ctrl.is_active());
        assert!(!ctrl.runtime_disabled_on_error);

        // Case 2: Driver genuinely rejects VRR_ENABLED=1 while VRR_ENABLED=0 succeeds ->
        // fallback presents the frame and marks VRR disabled on this mode.
        let surf2 = FakeVrrSurface::new();
        surf2.fail_vrr_enable.set(true);
        let mut ctrl2 = DrmVrrController::from_parts(VrrMode::On, true, Some(fake_prop), false);
        let prep2 = prepare_vrr_for_commit(&surf2, "DP-1", &mut ctrl2, true);
        submit_planes_with_vrr_fallback(&surf2, &mut ctrl2, prep2, false, Vec::new)
            .expect("VRR=0 fallback must succeed when only VRR=1 is rejected");
        assert!(!ctrl2.is_active());
        assert!(ctrl2.runtime_disabled_on_error);
        assert_eq!(ctrl2.committed_enabled, Some(false));

        // Case 3: Seamless page_flip rejects VRR toggle without ALLOW_MODESET -> ALLOW_MODESET
        // retry succeeds, marks `requires_modeset`, and keeps VRR active.
        let surf3 = FakeVrrSurface::new();
        surf3.fail_non_modeset_toggle.set(true);
        let mut ctrl3 = DrmVrrController::from_parts(VrrMode::On, true, Some(fake_prop), false);
        let prep3 = prepare_vrr_for_commit(&surf3, "HDMI-A-1", &mut ctrl3, true);
        submit_planes_with_vrr_fallback(&surf3, &mut ctrl3, prep3, false, Vec::new)
            .expect("ALLOW_MODESET retry must succeed");
        assert!(ctrl3.is_active());
        assert!(ctrl3.requires_modeset);
        assert!(!ctrl3.runtime_disabled_on_error);
    }

    #[test]
    fn vrr_active_bypasses_late_latch_and_avoids_missed_vblank_headroom_bumps() {
        use crate::frame_scheduling::{
            DEFAULT_SAFETY_HEADROOM_US, FrameSchedulingConfig, LateLatchBypassContext,
            OutputFrameScheduler, RenderScheduleDecision,
        };

        let cfg = FrameSchedulingConfig::default();
        let interval_144hz = drm_frame_interval(144_000);
        let t0 = Instant::now();

        let mut scheduler = OutputFrameScheduler::new();
        // Anchor VBlank phase so fixed-refresh Adaptive mode would normally defer.
        let _ = scheduler.on_vblank(t0, interval_144hz);
        let early_in_period = t0 + Duration::from_micros(500);
        assert!(matches!(
            scheduler.plan_render(early_in_period, interval_144hz, cfg, false),
            RenderScheduleDecision::WaitUntil(_)
        ));

        // When VRR is active, LateLatchBypassContext bypasses deferral immediately.
        let bypass = LateLatchBypassContext {
            first_frame: false,
            vrr_enabled: true,
            direct_scanout_tearing_active: false,
            session_lock_pending: false,
        }
        .should_bypass();
        assert!(bypass);
        assert_eq!(
            scheduler.plan_render(early_in_period, interval_144hz, cfg, bypass),
            RenderScheduleDecision::Immediate
        );

        // Submitting a VRR frame (non_vsync_or_vrr = true) that presents at 48 FPS (~20.8 ms on a
        // 144 Hz panel) MUST NOT trigger missed-VBlank detection or bump safety headroom.
        scheduler.record_frame_submitted(
            early_in_period,
            early_in_period + Duration::from_micros(900),
            interval_144hz,
            cfg,
            true,
            false,
        );
        let slow_vrr_vblank = t0 + Duration::from_micros(20_833);
        let missed = scheduler.on_vblank(slow_vrr_vblank, interval_144hz);
        assert!(!missed);
        assert_eq!(scheduler.missed_vblanks(), 0);
        assert_eq!(scheduler.safety_headroom_us(), DEFAULT_SAFETY_HEADROOM_US);
    }

    #[test]
    fn probe_plane_fb_damage_clips_prop_falls_back_cleanly_when_unsupported() {
        use std::fs::File;
        use std::num::NonZeroU32;
        use std::os::fd::{AsFd, BorrowedFd};

        use smithay::reexports::drm::{
            Device as BasicDrmDevice,
            control::{Device as ControlDevice, plane},
        };

        use super::probe_plane_fb_damage_clips_prop;

        struct UnsupportedDrmDevice {
            fd: File,
        }
        impl AsFd for UnsupportedDrmDevice {
            fn as_fd(&self) -> BorrowedFd<'_> {
                self.fd.as_fd()
            }
        }
        impl BasicDrmDevice for UnsupportedDrmDevice {}
        impl ControlDevice for UnsupportedDrmDevice {}

        let dev = UnsupportedDrmDevice {
            fd: File::open("/dev/null").expect("open /dev/null"),
        };
        let primary = plane::Handle::from(NonZeroU32::new(31).expect("non-zero plane"));
        assert_eq!(
            probe_plane_fb_damage_clips_prop(&dev, primary),
            None,
            "probing FB_DAMAGE_CLIPS on a driver/plane without support must fall back cleanly to None"
        );
    }
}
