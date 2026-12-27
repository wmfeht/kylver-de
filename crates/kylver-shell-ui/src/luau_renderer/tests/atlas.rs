// SPDX-License-Identifier: MIT

use super::*;

use kylver_protocol::shm_ring::{ImageAtlasDelta, ShmRingReader};
use kylver_services::tray::cache_pixmap_png;

struct TrayRenderState {
    pool: Arc<ScaledImagePool>,
    svg_source: String,
    pixmap_source: String,
    tick: u32,
}

impl LuauHostTarget for TrayRenderState {
    fn emit_shell_action(&mut self, _action: ShellAction) {}
}

fn render_tray_state(s: &TrayRenderState, _cx: &mut rune::Cx<TrayRenderState>) -> El {
    let look = KylverLook::default();
    let ctx = RenderViewCtx::panel(&look, "kylver.tray", Arc::new(NoopActionSink))
        .with_image_pool(Arc::clone(&s.pool));

    let tree = ViewNode::Row {
        props: NodeProps {
            style: NodeStyle {
                gap: Some(4.0),
                align: Some(Align::Center),
                ..NodeStyle::default()
            },
            ..NodeProps::default()
        },
        children: vec![tray_image(&s.svg_source), tray_image(&s.pixmap_source)],
    };
    render_view_node_for::<TrayRenderState>(&tree, &ctx)
}

fn tray_image(source: &str) -> ViewNode {
    ViewNode::Image {
        props: NodeProps::default(),
        source: source.to_owned(),
        width: Some(18.0),
        height: Some(18.0),
        symbolic_tint: false,
        fit: ImageFit::Contain,
        decode_width: None,
        decode_height: None,
        placeholder_bg: None,
        anchor: None,
    }
}

fn has_pixel(delta: &ImageAtlasDelta, target: [u8; 4]) -> bool {
    delta.updates.iter().any(|u| {
        u.rgba
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| px[..3].iter().zip(target).all(|(c, t)| c.abs_diff(t) <= 2) && px[3] >= 250)
    })
}

fn initial_upload(rt: &mut CpuPanelRuntime<TrayRenderState>) -> ShmRingReader {
    let meta1 = rt
        .step_frame(0.0, Default::default())
        .expect("step 1")
        .expect("commit 1");
    assert!(
        rt.ring_layout().image_region_bytes() > 0,
        "SVG + IconPixmap tray icons must emit KIND_IMAGE and upgrade ring to v2 image atlas"
    );

    let reader = ShmRingReader::from_fd(
        rt.try_clone_ring_fd().expect("clone ring fd"),
        rt.ring_layout().total_byte_size(),
    )
    .expect("open v2 shm reader");
    let delta1 = reader
        .read_slot_image_delta(meta1.slot_idx as usize)
        .expect("read delta 1")
        .expect("image delta present");
    assert!(
        !delta1.updates.is_empty(),
        "first frame must upload rasterized SVG and IconPixmap pixels to ImageAtlas"
    );
    // Verify the uploaded atlas RGBA bytes contain both the SVG blue (#2288ee) and
    // IconPixmap magenta (#e030c0) pixels — proving real icons rendered instead of placeholders.
    assert!(
        has_pixel(&delta1, [0x22, 0x88, 0xee, 0xff]),
        "ImageAtlas must contain rasterized SVG blue pixels"
    );
    assert!(
        has_pixel(&delta1, [0xe0, 0x30, 0xc0, 0xff]),
        "ImageAtlas must contain SNI IconPixmap magenta pixels"
    );

    reader
}

fn check_steady_frame(rt: &mut CpuPanelRuntime<TrayRenderState>, reader: &ShmRingReader) {
    // Steady frame with unchanged files must emit zero dirty image atlas updates.
    rt.update_state(|s, _tx| {
        s.tick += 1;
        true
    });
    if let Some(meta2) = rt
        .step_frame(1.0 / 60.0, Default::default())
        .expect("step 2")
    {
        let delta2 = reader
            .read_slot_image_delta(meta2.slot_idx as usize)
            .expect("read delta 2")
            .expect("header present");
        assert!(
            delta2.updates.is_empty(),
            "unchanged SVG/PNG tray icons must not churn ImageAtlas"
        );
    }
}

#[test]
fn cpu_panel_runtime_renders_svg_and_pixmap_tray_icons_into_image_atlas() {
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let svg_path = tmp.path().join("third-party-app.svg");
    std::fs::write(
    &svg_path,
    br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24" fill="#2288ee"/></svg>"##,
)
.expect("write svg");

    // Synthesize an SNI IconPixmap cached PNG with opaque magenta ARGB32 (A=FF, R=E0, G=30, B=C0).
    let argb: Vec<u8> = [0xFFu8, 0xE0, 0x30, 0xC0].repeat(16 * 16);
    let pixmap_png = cache_pixmap_png(tmp.path(), 16, 16, &argb).expect("cache SNI pixmap PNG");

    let state = TrayRenderState {
        pool: create_image_cache(8),
        svg_source: svg_path.to_string_lossy().into_owned(),
        pixmap_source: pixmap_png.to_string_lossy().into_owned(),
        tick: 0,
    };

    let mut rt = CpuPanelRuntime::new("tray-svg-e2e", state, render_tray_state, (120.0, 32.0), 1.0)
        .expect("create tray runtime");

    let reader = initial_upload(&mut rt);
    check_steady_frame(&mut rt, &reader);

    // Overwriting the SVG file on disk (e.g. dynamic unread badge) must upload new pixels.
    std::fs::write(
        &svg_path,
        br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><rect width="24" height="24" fill="#11dd55"/><circle cx="18" cy="6" r="4" fill="#ff3322"/></svg>"##,
    )
    .expect("overwrite svg with green badge");
    rt.update_state(|s, _tx| {
        s.tick += 1;
        true
    });
    let meta3 = rt
        .step_frame(2.0 / 60.0, Default::default())
        .expect("step 3")
        .expect("commit 3");
    let delta3 = reader
        .read_slot_image_delta(meta3.slot_idx as usize)
        .expect("read delta 3")
        .expect("header present");
    assert!(
        has_pixel(&delta3, [0x11, 0xdd, 0x55, 0xff]),
        "overwritten SVG tray icon must upload updated green pixels to ImageAtlas"
    );
}
