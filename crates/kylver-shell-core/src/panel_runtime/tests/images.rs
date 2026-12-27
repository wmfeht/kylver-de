// SPDX-License-Identifier: MIT

use kylver_protocol::shm_ring::{PanelGlassSpec, RING_VERSION_IMAGES, ShmRingReader};
use rune::{Pixels, SurfaceFit, el};

use super::super::{CpuPanelRuntime, Cx, El};

struct ImgPanelState {
    pixels: Option<Pixels>,
    tick: u32,
}

fn img_panel_view(state: &ImgPanelState, _cx: &mut Cx<ImgPanelState>) -> El {
    let mut root = el()
        .w_full()
        .h_full()
        .fill(rune::Color::WHITE.alpha(((state.tick % 2) as f32) * 0.1));
    if let Some(px) = state.pixels.as_ref() {
        root = root.child(el().size(96.0, 54.0).pixels_fit(px, SurfaceFit::Fill));
    }
    root
}

fn first_image_frame() -> (CpuPanelRuntime<ImgPanelState>, ShmRingReader, u32) {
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
    (rt, reader, delta1.page_count)
}

#[test]
fn cpu_panel_runtime_streams_image_atlas_deltas_and_reuses_steady_frames() {
    let (mut rt, reader, initial_page_count) = first_image_frame();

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
    assert_eq!(delta2.page_count, initial_page_count);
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
    assert_image_removal(&mut rt, &reader);
}

fn assert_image_removal(rt: &mut CpuPanelRuntime<ImgPanelState>, reader: &ShmRingReader) {
    // Removing the image and settling exit transitions stops emitting KIND_IMAGE instances
    // and resting the image atlas clears page_count to 0 so the host releases GPU textures.
    rt.update_state(|s, _tx| {
        s.pixels = None;
        true
    });
    let meta4 = rt
        .step_frame(1.0 / 60.0, PanelGlassSpec::default())
        .expect("step 4")
        .expect("commit 4");
    rt.runtime_mut().settle_all();
    rt.mark_dirty();
    let meta4b = rt
        .step_frame(1.0 / 60.0, PanelGlassSpec::default())
        .expect("step 4b")
        .unwrap_or(meta4);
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
        .unwrap_or(meta4b);
    let delta5 = reader
        .read_slot_image_delta(meta5.slot_idx as usize)
        .expect("read delta 5")
        .expect("cleared delta");
    assert_eq!(delta5.page_count, 0);
    assert!(delta5.updates.is_empty());
}
