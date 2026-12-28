// SPDX-License-Identifier: MIT

use super::*;
use kylver_gpu::wgpu;

fn make_caps(
    formats: Vec<wgpu::TextureFormat>,
    present_modes: Vec<wgpu::PresentMode>,
    alpha_modes: Vec<wgpu::CompositeAlphaMode>,
    usages: wgpu::TextureUsages,
) -> wgpu::SurfaceCapabilities {
    wgpu::SurfaceCapabilities {
        formats,
        format_capabilities: Vec::new(),
        present_modes,
        alpha_modes,
        usages,
    }
}

#[test]
fn build_nested_surface_config_prefers_bgra_then_rgba_and_fifo() {
    let caps = make_caps(
        vec![
            wgpu::TextureFormat::Rgba8UnormSrgb,
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureFormat::Bgra8Unorm,
        ],
        vec![wgpu::PresentMode::Mailbox, wgpu::PresentMode::Fifo],
        vec![
            wgpu::CompositeAlphaMode::PreMultiplied,
            wgpu::CompositeAlphaMode::Opaque,
        ],
        wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
    );

    let cfg = build_nested_surface_config(&caps, 1920, 1080).expect("valid surface config");
    assert_modes(
        &cfg,
        wgpu::TextureFormat::Bgra8Unorm,
        wgpu::PresentMode::Fifo,
        wgpu::CompositeAlphaMode::Opaque,
    );
    assert_eq!((cfg.width, cfg.height), (1920, 1080));
    assert!(cfg.usage.contains(wgpu::TextureUsages::RENDER_ATTACHMENT));
    assert!(cfg.usage.contains(wgpu::TextureUsages::COPY_SRC));

    // Falls back to Rgba8Unorm, Mailbox, Auto, and omits COPY_SRC when unsupported.
    let rgba_caps = make_caps(
        vec![
            wgpu::TextureFormat::Bgra8UnormSrgb,
            wgpu::TextureFormat::Rgba8Unorm,
        ],
        vec![wgpu::PresentMode::Immediate, wgpu::PresentMode::Mailbox],
        vec![
            wgpu::CompositeAlphaMode::PostMultiplied,
            wgpu::CompositeAlphaMode::Auto,
        ],
        wgpu::TextureUsages::RENDER_ATTACHMENT,
    );
    let rgba_cfg =
        build_nested_surface_config(&rgba_caps, 1280, 720).expect("rgba fallback config");
    assert_modes(
        &rgba_cfg,
        wgpu::TextureFormat::Rgba8Unorm,
        wgpu::PresentMode::Mailbox,
        wgpu::CompositeAlphaMode::Auto,
    );
    assert_eq!(rgba_cfg.usage, wgpu::TextureUsages::RENDER_ATTACHMENT);

    // Falls back to the first advertised format if neither linear 8-bit format is listed.
    let srgb_only = make_caps(
        vec![wgpu::TextureFormat::Bgra8UnormSrgb],
        vec![wgpu::PresentMode::Immediate],
        vec![wgpu::CompositeAlphaMode::Inherit],
        wgpu::TextureUsages::RENDER_ATTACHMENT,
    );
    let srgb_cfg = build_nested_surface_config(&srgb_only, 800, 600).expect("srgb fallback config");
    assert_modes(
        &srgb_cfg,
        wgpu::TextureFormat::Bgra8UnormSrgb,
        wgpu::PresentMode::Immediate,
        wgpu::CompositeAlphaMode::Inherit,
    );
}

fn assert_modes(
    cfg: &wgpu::SurfaceConfiguration,
    format: wgpu::TextureFormat,
    present: wgpu::PresentMode,
    alpha: wgpu::CompositeAlphaMode,
) {
    assert_eq!(cfg.format, format);
    assert_eq!(cfg.present_mode, present);
    assert_eq!(cfg.alpha_mode, alpha);
}

#[test]
fn build_nested_surface_config_clamps_zero_dimensions_and_rejects_empty_formats() {
    let caps = make_caps(
        vec![wgpu::TextureFormat::Bgra8Unorm],
        vec![wgpu::PresentMode::Fifo],
        vec![wgpu::CompositeAlphaMode::Opaque],
        wgpu::TextureUsages::RENDER_ATTACHMENT,
    );
    let clamped = build_nested_surface_config(&caps, 0, 0).expect("clamped config");
    assert_eq!(clamped.width, 1);
    assert_eq!(clamped.height, 1);

    let clamped_w = build_nested_surface_config(&caps, 0, 720).expect("clamped width");
    assert_eq!(clamped_w.width, 1);
    assert_eq!(clamped_w.height, 720);

    let clamped_h = build_nested_surface_config(&caps, 1280, 0).expect("clamped height");
    assert_eq!(clamped_h.width, 1280);
    assert_eq!(clamped_h.height, 1);

    let empty_caps = make_caps(
        Vec::new(),
        vec![wgpu::PresentMode::Fifo],
        vec![wgpu::CompositeAlphaMode::Opaque],
        wgpu::TextureUsages::RENDER_ATTACHMENT,
    );
    let err = build_nested_surface_config(&empty_caps, 1280, 720)
        .expect_err("empty formats must return SurfacePresent error");
    assert!(matches!(err, GpuError::SurfacePresent(_)));
}

#[test]
fn surface_error_recovery_state_machine_handles_all_variants() {
    let mut recovery = SurfaceRecoveryState::new();

    // Outdated and Suboptimal -> Reconfigure.
    assert_eq!(
        recovery.record_acquire_issue(SurfaceAcquireIssue::Outdated, false),
        SurfaceAcquireAction::Reconfigure
    );
    assert!(recovery.pending_reconfigure());
    recovery.record_reconfigured();
    assert!(!recovery.pending_reconfigure());
    assert_eq!(recovery.reconfigure_count(), 1);

    assert_eq!(
        recovery.record_acquire_issue(SurfaceAcquireIssue::Suboptimal, false),
        SurfaceAcquireAction::Reconfigure
    );
    recovery.record_reconfigured();
    assert_eq!(recovery.reconfigure_count(), 2);
    check_surface_recreation(&mut recovery);
    check_skipped_frames(&mut recovery);
    check_device_loss(&mut recovery);
}

fn check_surface_recreation(recovery: &mut SurfaceRecoveryState) {
    // Lost while device is healthy -> RecreateSurface.
    assert_eq!(
        recovery.record_acquire_issue(SurfaceAcquireIssue::Lost, false),
        SurfaceAcquireAction::RecreateSurface
    );
    assert!(recovery.pending_surface_recreate());
    recovery.record_surface_recreated();
    assert!(!recovery.pending_surface_recreate());
    assert_eq!(recovery.surface_recreate_count(), 1);
}

fn check_skipped_frames(recovery: &mut SurfaceRecoveryState) {
    // Timeout and Occluded -> SkipFrame; resets on acquire ok.
    assert_eq!(
        recovery.record_acquire_issue(SurfaceAcquireIssue::Timeout, false),
        SurfaceAcquireAction::SkipFrame
    );
    assert_eq!(
        recovery.record_acquire_issue(SurfaceAcquireIssue::Occluded, false),
        SurfaceAcquireAction::SkipFrame
    );
    assert_eq!(recovery.consecutive_skips(), 2);
    recovery.record_acquire_ok();
    assert_eq!(recovery.consecutive_skips(), 0);
}

fn check_device_loss(recovery: &mut SurfaceRecoveryState) {
    // Validation error or any issue when device is lost -> TriggerGpuLost.
    assert_eq!(
        recovery.record_acquire_issue(SurfaceAcquireIssue::Validation, false),
        SurfaceAcquireAction::TriggerGpuLost
    );
    assert!(recovery.pending_gpu_lost());
    recovery.record_gpu_reset();
    assert!(!recovery.pending_gpu_lost());
    assert_eq!(recovery.gpu_reset_count(), 1);
    check_lost_device_reset(recovery);
}

fn check_lost_device_reset(recovery: &mut SurfaceRecoveryState) {
    assert_eq!(
        recovery.record_acquire_issue(SurfaceAcquireIssue::Lost, true),
        SurfaceAcquireAction::TriggerGpuLost
    );
    assert!(recovery.pending_gpu_lost());
    recovery.record_gpu_reset();
    assert_eq!(recovery.gpu_reset_count(), 2);
}
