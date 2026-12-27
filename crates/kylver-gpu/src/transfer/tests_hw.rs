// SPDX-License-Identifier: MIT

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};

use super::{
    CrossGpuStagingRing, LinearImageSpec, STAGING_ROW_PITCH_ALIGN, StagingAcquireSpec,
    VulkanTransferContext, align_linear_row_pitch,
};
use crate::device::{
    DrmNodeId, VulkanHostContext, enter_shared_gpu_test_scope, run_with_shared_gpu_test_guard,
    with_vulkan_init_lock,
};
use crate::format_table::DRM_FORMAT_XRGB8888;

fn find_hardware_drm_node() -> Option<DrmNodeId> {
    let ctx = VulkanHostContext::new().ok()?;
    if ctx.capabilities().is_software_rasterizer || !ctx.supports_dmabuf_export() {
        return None;
    }
    let interop = ctx.interop()?;
    if !interop.has_extension(ash::ext::physical_device_drm::NAME) {
        return None;
    }
    (128..=131)
        .map(|minor| DrmNodeId::new(226, minor))
        .find(|&candidate| VulkanTransferContext::new_for_drm_node(candidate).is_ok())
}

#[test]
fn transfer_context_exact_node_never_falls_back() {
    assert!(VulkanTransferContext::new_for_drm_node(DrmNodeId::new(999_999, 999_999)).is_err());
}

#[test]
fn transfer_context_attach_detach_cycles_do_not_disturb_host_context() {
    let host = VulkanHostContext::new().expect("host context");
    let Some(node) = find_hardware_drm_node() else {
        return;
    };
    for _ in 0..3 {
        let mut transfer = VulkanTransferContext::new_for_drm_node(node)
            .expect("dedicated transfer context on matched node");
        assert_eq!(transfer.target_node(), node);
        let _ = transfer.query_transfer_features(DRM_FORMAT_XRGB8888, 0);
        transfer.clear_imported_caches();
        drop(transfer);
    }
    let lost_ctx = VulkanTransferContext::new_for_drm_node(node).expect("transfer context");
    lost_ctx.mark_device_lost();
    assert!(lost_ctx.is_device_lost() && !host.gpu_lost());
}

#[test]
fn shared_gpu_test_guard_serializes_on_vulkan_init_lock_without_deadlock() {
    let in_flight = Arc::new(AtomicUsize::new(0));
    let max_in_flight = Arc::new(AtomicUsize::new(0));
    run_with_shared_gpu_test_guard(|| {
        // Parent can acquire the init lock before spawning and joining workers.
        with_vulkan_init_lock(|| {});
        let barrier = Arc::new(Barrier::new(2));
        let handles: Vec<_> = (0..2)
            .map(|_| {
                let b = Arc::clone(&barrier);
                let cur = Arc::clone(&in_flight);
                let max = Arc::clone(&max_in_flight);
                std::thread::spawn(move || {
                    let _scope = enter_shared_gpu_test_scope();
                    b.wait();
                    for _ in 0..8 {
                        with_vulkan_init_lock(|| {
                            let active = cur.fetch_add(1, Ordering::SeqCst) + 1;
                            max.fetch_max(active, Ordering::SeqCst);
                            std::thread::yield_now();
                            cur.fetch_sub(1, Ordering::SeqCst);
                        });
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().expect("worker completed without deadlock");
        }
    });
    assert_eq!(max_in_flight.load(Ordering::SeqCst), 1);
}

#[test]
fn owned_linear_images_are_freed_explicitly_on_request() {
    let Some(node) = find_hardware_drm_node() else {
        return;
    };
    let mut tctx = VulkanTransferContext::new_for_drm_node(node).expect("transfer ctx");
    assert_eq!(tctx.owned_linear_image_count(), 0);
    let Ok(exported) = tctx.allocate_host_visible_linear_image(LinearImageSpec {
        width: 64,
        height: 64,
        fourcc: DRM_FORMAT_XRGB8888,
        row_pitch: align_linear_row_pitch(64, 4),
    }) else {
        return;
    };
    assert_eq!(tctx.owned_linear_image_count(), 1);
    assert!(tctx.free_host_visible_linear_image(exported.id));
    assert!(!tctx.free_host_visible_linear_image(exported.id));
    assert_eq!(tctx.owned_linear_image_count(), 0);
}

fn spawn_init_stress_workers(node: DrmNodeId) {
    let barrier = Arc::new(Barrier::new(2));
    let b1 = Arc::clone(&barrier);
    let t1 = std::thread::spawn(move || {
        let _scope = enter_shared_gpu_test_scope();
        b1.wait();
        for _ in 0..2 {
            let mut ctx = VulkanHostContext::new_for_drm_node(Some(node)).expect("host ctx");
            ctx.mark_lost();
            ctx.recreate().expect("recreate");
        }
    });
    let b2 = Arc::clone(&barrier);
    let t2 = std::thread::spawn(move || {
        let _scope = enter_shared_gpu_test_scope();
        b2.wait();
        for _ in 0..2 {
            let ctx = VulkanTransferContext::new_for_drm_node(node).expect("transfer ctx");
            assert_eq!(ctx.target_node(), node);
        }
    });
    t1.join().expect("host thread");
    t2.join().expect("transfer thread");
}

#[test]
fn concurrent_host_and_transfer_init_drop_stress() {
    let Some(node) = find_hardware_drm_node() else {
        return;
    };
    run_with_shared_gpu_test_guard(|| {
        spawn_init_stress_workers(node);
        let host = VulkanHostContext::new_for_drm_node(Some(node)).expect("host ctx");
        if host.supports_dmabuf_export() {
            let mut ring = CrossGpuStagingRing::new(2);
            let spec = StagingAcquireSpec {
                width: 64,
                height: 64,
                fourcc: DRM_FORMAT_XRGB8888,
                d_device_lost: false,
            };
            if let Ok(lease) = ring.acquire_slot(&host, spec, None) {
                let slot = ring.slot(lease.slot_index).expect("allocated slot");
                assert_eq!(slot.row_pitch() % STAGING_ROW_PITCH_ALIGN, 0);
            }
            ring.clear();
        }
    });
}
