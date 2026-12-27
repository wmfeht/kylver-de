// SPDX-License-Identifier: MIT

use std::{
    cell::RefCell,
    collections::HashMap,
    fs::File,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use kylver_core::{OutputId, disambiguate_connector_names};
use kylver_gpu::{ClientBufferId, PanelId};
use smithay::{
    backend::drm::{DrmDeviceFd, DrmNode},
    reexports::{
        calloop::{
            EventLoop,
            timer::{TimeoutAction, Timer},
        },
        rustix::fs::makedev,
    },
    utils::DeviceFd,
};

use super::{
    super::{
        buffers::ClientFramebufferCache,
        gpu_discovery::is_dumb_only_gpu,
        gpu_lifecycle::{GpuEffect, GpuLifecyclePhase, GpuLifecyclePolicy},
        gpu_state::{
            DebounceExpiryInput, GpuEvictionBatch, drain_cache_pair_evictions, step_debounce_expiry,
        },
        hdr::validator::{
            DrmGpuValidatorEntry, DrmValidatorSnapshot, ValidatorOverflowConnector,
            evict_gpu_from_validator_snapshot, precheck_validator_changes,
        },
        outputs_multi_gpu::clear_frames_and_discard,
    },
    *,
};
use crate::monitors::PendingOutputChange;

fn host_drm_nodes() -> Vec<DrmNode> {
    let Ok(entries) = std::fs::read_dir("/sys/dev/char") else {
        return Vec::new();
    };
    let mut minors: Vec<u32> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let minor = name.strip_prefix("226:")?;
            minor.parse().ok()
        })
        .collect();
    minors.sort_unstable();
    minors
        .into_iter()
        .filter_map(|minor| DrmNode::from_dev_id(makedev(226, minor)).ok())
        .collect()
}

fn test_drm_fd() -> DrmDeviceFd {
    DrmDeviceFd::new(DeviceFd::from(std::os::fd::OwnedFd::from(
        File::open("/dev/null").expect("open /dev/null"),
    )))
}

#[test]
fn crtc_to_output_isolates_identical_raw_handles_across_gpus() {
    let shared_crtc = test_crtc(42);
    let out_a = OutputId(1);
    let out_b = OutputId(2);
    let nodes = host_drm_nodes();
    if nodes.len() >= 2 {
        let mut crtc_to_output: HashMap<(DrmNode, crtc::Handle), OutputId> = HashMap::new();
        crtc_to_output.insert((nodes[0], shared_crtc), out_a);
        crtc_to_output.insert((nodes[1], shared_crtc), out_b);
        crtc_to_output.remove(&(nodes[1], shared_crtc));
        assert_eq!(
            (
                crtc_to_output.get(&(nodes[0], shared_crtc)).copied(),
                crtc_to_output.get(&(nodes[1], shared_crtc)).copied(),
            ),
            (Some(out_a), None)
        );
    } else {
        let mut crtc_to_output: HashMap<(u64, crtc::Handle), OutputId> = HashMap::new();
        crtc_to_output.insert((makedev(226, 0), shared_crtc), out_a);
        crtc_to_output.insert((makedev(226, 1), shared_crtc), out_b);
        crtc_to_output.remove(&(makedev(226, 1), shared_crtc));
        assert_eq!(
            (
                crtc_to_output.get(&(makedev(226, 0), shared_crtc)).copied(),
                crtc_to_output.get(&(makedev(226, 1), shared_crtc)).copied(),
            ),
            (Some(out_a), None)
        );
    }
}

#[test]
fn removing_notifier_token_prevents_dispatch_before_gpu_drop() {
    let mut event_loop: EventLoop<'static, ()> = EventLoop::try_new().expect("create event loop");
    let handle = event_loop.handle();
    let fired = Arc::new(AtomicUsize::new(0));
    let fired_cb = Arc::clone(&fired);

    let token = handle
        .insert_source(Timer::from_duration(Duration::ZERO), move |_, _, ()| {
            fired_cb.fetch_add(1, Ordering::Relaxed);
            TimeoutAction::Drop
        })
        .expect("insert timer");

    // Mirrors ActiveDrmGpu::unregister_notifier calling loop_handle.remove(token) before drop.
    handle.remove(token);
    event_loop
        .dispatch(Some(Duration::from_millis(10)), &mut ())
        .expect("dispatch");
    assert_eq!(fired.load(Ordering::Relaxed), 0);
}

#[test]
fn drain_cache_pair_evictions_clears_all_active_gpus() {
    let mut primary_clients: ClientFramebufferCache<&'static str> = ClientFramebufferCache::new(8);
    let mut primary_overlays: HashMap<PanelId, u64> = HashMap::new();
    let mut secondary_clients: ClientFramebufferCache<&'static str> =
        ClientFramebufferCache::new(8);
    let mut secondary_overlays: HashMap<PanelId, u64> = HashMap::new();

    let buf_dead = ClientBufferId(7);
    let buf_live = ClientBufferId(8);
    let panel_dead = PanelId(11);
    let panel_live = PanelId(12);

    primary_clients.insert(buf_dead, None, "p-dead");
    primary_clients.insert(buf_live, None, "p-live");
    primary_overlays.insert(panel_dead, 1);
    primary_overlays.insert(panel_live, 2);

    secondary_clients.insert(buf_dead, None, "s-dead");
    secondary_clients.insert(buf_live, None, "s-live");
    secondary_overlays.insert(panel_dead, 3);
    secondary_overlays.insert(panel_live, 4);

    let evicted_bufs = [buf_dead];
    let removed_panels = [panel_dead];
    let batch = GpuEvictionBatch {
        evicted_client_buffers: &evicted_bufs,
        removed_panel_ids: &removed_panels,
        evicted_foreign_copy_windows: &[],
    };

    let (evicted_primary, _) =
        drain_cache_pair_evictions(&mut primary_clients, &mut primary_overlays, batch, |id| {
            id == panel_live
        });
    let (evicted_secondary, _) = drain_cache_pair_evictions(
        &mut secondary_clients,
        &mut secondary_overlays,
        batch,
        |id| id == panel_live,
    );

    assert_eq!((evicted_primary, evicted_secondary), (true, true));
    assert_eq!(
        (
            primary_clients.get(buf_dead).copied(),
            secondary_clients.get(buf_dead).copied(),
            primary_clients.get(buf_live).copied(),
            secondary_clients.get(buf_live).copied(),
        ),
        (None, None, Some("p-live"), Some("s-live"))
    );
    assert_eq!(
        (
            primary_overlays.contains_key(&panel_dead),
            secondary_overlays.contains_key(&panel_dead),
            primary_overlays.contains_key(&panel_live),
            secondary_overlays.contains_key(&panel_live),
        ),
        (false, false, true, true)
    );
}

#[test]
fn validator_snapshot_evicts_secondary_gpu_entry_and_handles() {
    let nodes = host_drm_nodes();
    if nodes.len() < 2 {
        let snap = DrmValidatorSnapshot::default();
        assert!(snap.gpus.is_empty());
        return;
    }
    let primary = nodes[0];
    let secondary = nodes[1];
    let snapshot = Rc::new(RefCell::new(DrmValidatorSnapshot {
        supports_dmabuf_export: true,
        session_active: true,
        vulkan_modifiers: Vec::new(),
        primary_node: Some(primary),
        gpus: HashMap::from([
            (
                primary,
                DrmGpuValidatorEntry {
                    is_atomic: true,
                    drm_fd: test_drm_fd(),
                    gbm: None,
                    active_slots: Vec::new(),
                    overflow_connectors: Vec::new(),
                },
            ),
            (
                secondary,
                DrmGpuValidatorEntry {
                    is_atomic: true,
                    drm_fd: test_drm_fd(),
                    gbm: None,
                    active_slots: Vec::new(),
                    overflow_connectors: Vec::new(),
                },
            ),
        ]),
    }));

    assert!(snapshot.borrow().gpus.contains_key(&secondary));
    assert!(evict_gpu_from_validator_snapshot(&snapshot, secondary));
    assert!(!evict_gpu_from_validator_snapshot(&snapshot, secondary));
    let snap = snapshot.borrow();
    assert_eq!(
        (
            snap.gpus.contains_key(&secondary),
            snap.gpus.contains_key(&primary),
            snap.is_primary_gpu(secondary),
            snap.is_primary_gpu(primary),
        ),
        (false, true, false, true)
    );
}

#[test]
fn clear_frames_before_vblank_drops_secondary_frames_leaving_primary_intact() {
    #[derive(Debug, Default)]
    struct MockFrame {
        feedbacks: usize,
        discarded: bool,
    }

    let primary_pending = Some(MockFrame {
        feedbacks: 2,
        discarded: false,
    });
    let primary_current = Some(MockFrame {
        feedbacks: 1,
        discarded: false,
    });
    let mut secondary_pending = Some(MockFrame {
        feedbacks: 3,
        discarded: false,
    });
    let mut secondary_current = Some(MockFrame {
        feedbacks: 1,
        discarded: false,
    });

    let mut discarded_total = 0_usize;
    let discarded =
        clear_frames_and_discard(&mut secondary_pending, &mut secondary_current, |frame| {
            frame.discarded = true;
            discarded_total += frame.feedbacks;
            frame.feedbacks
        });

    assert_eq!(
        (
            discarded,
            discarded_total,
            secondary_pending.is_none(),
            secondary_current.is_none(),
            primary_pending.is_some(),
            primary_current.is_some(),
        ),
        (3, 3, true, true, true, true)
    );
}

#[test]
fn dumb_only_gpu_classification_and_sdr_cpu_fallback_validation() {
    let node = host_drm_nodes().into_iter().next();
    let dumb_flags = [
        is_dumb_only_gpu(None, "i915"),
        is_dumb_only_gpu(None, "evdi"),
        is_dumb_only_gpu(node, "evdi"),
        is_dumb_only_gpu(node, "udl"),
        is_dumb_only_gpu(node, "vkms"),
        is_dumb_only_gpu(node, "simpledrm"),
    ];
    assert_eq!(dumb_flags, [true, true, true, true, true, true]);
    if let Some(render) = node {
        assert_eq!(
            [
                is_dumb_only_gpu(Some(render), "i915"),
                is_dumb_only_gpu(Some(render), "nvidia-drm"),
                is_dumb_only_gpu(Some(render), "amdgpu"),
            ],
            [false, false, false]
        );
    }

    let snap = DrmValidatorSnapshot {
        supports_dmabuf_export: true,
        session_active: true,
        primary_node: node,
        ..DrmValidatorSnapshot::default()
    };
    let hdr_change = PendingOutputChange {
        name: "DVI-I-1".to_owned(),
        enabled: true,
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 120,
        transform: 0,
        x: 0,
        y: 0,
        mirror_of: None,
        vrr: VrrMode::Off,
        tearing: kylver_gpu::TearingPolicy::Off,
        hdr: true,
    };
    let sdr_change = PendingOutputChange {
        hdr: false,
        ..hdr_change.clone()
    };

    assert!(precheck_validator_changes(&snap, true, true, &[hdr_change]).is_err());
    assert_eq!(
        precheck_validator_changes(&snap, true, true, &[sdr_change]),
        Ok(true)
    );
}

#[test]
fn disambiguates_colliding_connector_names_across_gpus() {
    let names = disambiguate_connector_names(&[
        ("eDP-1", "/dev/dri/card0"),
        ("HDMI-A-1", "/dev/dri/card0"),
        ("HDMI-A-1", "/dev/dri/card1"),
    ]);
    assert_eq!(names, vec!["eDP-1", "HDMI-A-1@card0", "HDMI-A-1@card1"]);
}

fn mock_overflow_connector(output_id: OutputId, name: &str) -> ValidatorOverflowConnector {
    ValidatorOverflowConnector {
        output_id,
        name: name.to_owned(),
        connector: test_connector(output_id.0),
        possible_crtcs: Vec::new(),
        available_modes: Vec::new(),
        preferred_mode: None,
        hdr_props: super::super::hdr::ProbedHdrProps::default(),
        edid_is_hdr_capable: false,
        output_bpc: kylver_tokens::hdr::OutputBpc::Auto,
        hdr_metadata_bytes: [0; super::super::hdr::HDR_OUTPUT_METADATA_LEN],
    }
}

struct DebounceTimerTestState {
    empty_since: Option<Instant>,
    token: Option<smithay::reexports::calloop::RegistrationToken>,
    connected_outputs: usize,
    effects: Vec<GpuEffect>,
}

#[test]
fn debounce_timer_expiry_tears_down_when_armed_and_empty() {
    let policy = GpuLifecyclePolicy {
        is_primary: false,
        allow_dormant_secondary: true,
        dormant_teardown_delay: Duration::from_millis(10),
    };
    let mut event_loop: EventLoop<'static, DebounceTimerTestState> =
        EventLoop::try_new().expect("create event loop");
    let handle = event_loop.handle();
    let token = handle
        .insert_source(Timer::from_duration(Duration::ZERO), move |_, _, state| {
            let input = DebounceExpiryInput {
                policy,
                connected_outputs: state.connected_outputs,
                now: Instant::now(),
            };
            let (_, effects) =
                step_debounce_expiry(input, &mut state.empty_since, &mut state.token);
            state.effects = effects;
            TimeoutAction::Drop
        })
        .expect("insert timer");

    let empty_since = Instant::now() - Duration::from_millis(20);
    let mut state = DebounceTimerTestState {
        empty_since: Some(empty_since),
        token: Some(token),
        connected_outputs: 0,
        effects: Vec::new(),
    };
    event_loop
        .dispatch(Some(Duration::from_millis(20)), &mut state)
        .expect("dispatch timer");
    assert!(state.token.is_none());
    assert!(matches!(
        state.effects.as_slice(),
        [GpuEffect::TeardownToDormant { .. }]
    ));
}

#[test]
fn debounce_timer_expiry_skips_teardown_when_reconnected_or_unarmed() {
    let policy = GpuLifecyclePolicy {
        is_primary: false,
        allow_dormant_secondary: true,
        dormant_teardown_delay: Duration::from_millis(10),
    };
    let empty_since = Instant::now() - Duration::from_millis(20);

    let mut reconnected_token = Some(());
    let mut reconnected_since = Some(empty_since);
    let (reconnected_phase, reconnected_effects) = step_debounce_expiry(
        DebounceExpiryInput {
            policy,
            connected_outputs: 1,
            now: Instant::now(),
        },
        &mut reconnected_since,
        &mut reconnected_token,
    );
    assert!(reconnected_token.is_none());
    assert!(reconnected_since.is_none());
    assert!(reconnected_effects.is_empty());
    assert!(matches!(
        reconnected_phase,
        GpuLifecyclePhase::Active {
            connected_outputs: 1,
            empty_since: None,
            debounce_armed: false,
        }
    ));

    let mut unarmed_token: Option<()> = None;
    let mut unarmed_since = Some(empty_since);
    let (_, unarmed_effects) = step_debounce_expiry(
        DebounceExpiryInput {
            policy,
            connected_outputs: 0,
            now: Instant::now(),
        },
        &mut unarmed_since,
        &mut unarmed_token,
    );
    assert!(unarmed_effects.is_empty());
}

#[test]
fn validator_snapshot_resolves_disambiguated_colliding_overflow_names() {
    let nodes = host_drm_nodes();
    if nodes.len() < 2 {
        return;
    }
    let card0 = nodes[0];
    let card1 = nodes[1];
    let snap = DrmValidatorSnapshot {
        supports_dmabuf_export: true,
        session_active: true,
        vulkan_modifiers: Vec::new(),
        primary_node: Some(card0),
        gpus: HashMap::from([
            (
                card0,
                DrmGpuValidatorEntry {
                    is_atomic: true,
                    drm_fd: test_drm_fd(),
                    gbm: None,
                    active_slots: Vec::new(),
                    overflow_connectors: vec![mock_overflow_connector(
                        OutputId(1),
                        "HDMI-A-1@card0",
                    )],
                },
            ),
            (
                card1,
                DrmGpuValidatorEntry {
                    is_atomic: true,
                    drm_fd: test_drm_fd(),
                    gbm: None,
                    active_slots: Vec::new(),
                    overflow_connectors: vec![mock_overflow_connector(
                        OutputId(2),
                        "HDMI-A-1@card1",
                    )],
                },
            ),
        ]),
    };

    assert_eq!(snap.find_gpu_for_output("HDMI-A-1@card0"), Some(card0));
    assert_eq!(snap.find_gpu_for_output("HDMI-A-1@card1"), Some(card1));
    assert_eq!(snap.find_gpu_for_output("HDMI-A-1"), None);
}
