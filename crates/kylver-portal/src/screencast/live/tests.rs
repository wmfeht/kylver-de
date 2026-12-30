// SPDX-License-Identifier: MIT

use super::*;
use std::time::Duration;

fn send_early_stream_events(tx: &mpsc::UnboundedSender<PwStreamEvent>) {
    use crate::{dmabuf_pool::BufferAllocationKind, pw_stream::ParsedVideoFormat};
    tx.send(PwStreamEvent::FormatNegotiated {
        stream_id: 1,
        format: ParsedVideoFormat {
            format: PixelFormat::Argb8888,
            width: 1280,
            height: 720,
            framerate_num: 0,
            framerate_denom: 1,
            max_framerate_num: 60,
            max_framerate_denom: 1,
            modifier: None,
            modifiers: Vec::new(),
            modifier_fixation_required: false,
        },
        allocation: BufferAllocationKind::MemFd,
    })
    .expect("send format");
    tx.send(PwStreamEvent::BufferAdded {
        stream_id: 1,
        pool_generation: 2,
        slot_id: 10,
        buffer: crate::pw_stream::PwBufferExport::Dmabuf(crate::dmabuf_pool::DmabufDescriptor {
            width: 1280,
            height: 720,
            format: PixelFormat::Argb8888,
            modifier: crate::dmabuf_pool::DRM_FORMAT_MOD_LINEAR,
            planes: Vec::new(),
        }),
    })
    .expect("send BufferAdded");
    tx.send(PwStreamEvent::SlotLeased {
        stream_id: 1,
        pool_generation: 2,
        slot_id: 10,
    })
    .expect("send SlotLeased");
    tx.send(PwStreamEvent::PacingChanged {
        stream_id: 1,
        pacing: CapturePacing::Active,
    })
    .expect("send pacing");
    tx.send(PwStreamEvent::NodeIdAssigned {
        stream_id: 1,
        node_id: 77,
    })
    .expect("send node_id");
}

#[tokio::test]
async fn wait_for_node_id_retains_early_format_negotiated_and_constraints_update_formats() {
    let (tx, mut rx) = mpsc::unbounded_channel();
    send_early_stream_events(&tx);

    let cancel = RequestCancelToken::new();
    let (node_id, pacing, negotiated, early_events) = wait_for_node_id(&mut rx, &cancel, 144)
        .await
        .expect("node id assigned");
    assert_eq!(node_id, 77);
    assert_eq!(pacing, CapturePacing::Active);
    let (neg, min_frame_interval) = negotiated.expect("early FormatNegotiated must be retained");
    assert_eq!(neg.format, PixelFormat::Argb8888);
    assert_eq!(neg.geometry.width, 1280);
    assert_eq!(neg.geometry.height, 720);
    assert_eq!(min_frame_interval, Some(Duration::from_nanos(16_666_666)));
    assert_eq!(early_events.len(), 2);
    assert!(matches!(
        early_events[0],
        PwStreamEvent::BufferAdded {
            pool_generation: 2,
            slot_id: 10,
            ..
        }
    ));
    assert!(matches!(
        early_events[1],
        PwStreamEvent::SlotLeased {
            pool_generation: 2,
            slot_id: 10,
            ..
        }
    ));

    assert_constraint_updates();
}

fn assert_constraint_updates() {
    use crate::dmabuf_pool::{DRM_FORMAT_MOD_LINEAR, DmabufFormatOffer};
    use wayland_client::protocol::wl_shm;

    let offer = DmabufFormatOffer {
        fourcc: PixelFormat::Argb8888.to_fourcc(),
        modifiers: vec![DRM_FORMAT_MOD_LINEAR],
    };
    let mut cfg = StreamConfig {
        stream_id: 1,
        session_label: "s".to_owned(),
        stream_index: 0,
        target_label: "win".to_owned(),
        width: 1,
        height: 1,
        max_refresh_hz: 60,
        cursor_mode: CursorMode::Hidden,
        dmabuf_device: None,
        dmabuf_formats: Vec::new(),
        shm_formats: vec![PixelFormat::Xrgb8888],
    };
    let constraints = SessionConstraints {
        width: 800,
        height: 600,
        shm_formats: vec![wl_shm::Format::Argb8888],
        dmabuf_device: Some(0xe280),
        dmabuf_formats: vec![offer.clone()],
    };
    assert!(apply_session_constraints(&mut cfg, &constraints));
    assert_eq!(cfg.width, 800);
    assert_eq!(cfg.height, 600);
    assert_eq!(cfg.shm_formats, vec![PixelFormat::Argb8888]);
    assert_eq!(cfg.dmabuf_device, Some(0xe280));
    assert_eq!(cfg.dmabuf_formats, vec![offer]);
    assert!(!apply_session_constraints(&mut cfg, &constraints));

    let shm_only = SessionConstraints {
        dmabuf_device: None,
        dmabuf_formats: Vec::new(),
        ..constraints
    };
    assert!(apply_session_constraints(&mut cfg, &shm_only));
    assert_eq!(cfg.dmabuf_device, None);
    assert!(cfg.dmabuf_formats.is_empty());
}

#[tokio::test]
async fn ensure_wayland_evicts_dead_worker_after_peer_eof() {
    let (client, server_sock, _registry_id) =
        crate::wayland_capture::tests::spawn_test_mock_client();
    let client = Arc::new(client);
    let backend = LiveScreenCastMediaBackend::with_wayland(Arc::clone(&client));

    // While connected, ensure_wayland returns the cached live client.
    let cached = backend
        .ensure_wayland()
        .expect("live cached client must be returned");
    assert!(Arc::ptr_eq(&cached, &client));
    assert!(cached.is_alive());

    // Close peer socket and wait for worker exit.
    drop(server_sock);
    let deadline = std::time::Instant::now() + Duration::from_secs(1);
    while client.is_alive() && std::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!client.is_alive());

    // Once the cached worker exited, ensure_wayland must evict it and attempt a fresh
    // Wayland connection (which errors under headless WAYLAND_DISPLAY rather than returning
    // the stale dead client).
    let err = backend
        .ensure_wayland()
        .expect_err("dead client must be evicted instead of reused");
    assert!(matches!(err, ScreenCastError::Media(_)));
}
