// SPDX-License-Identifier: MIT

use std::collections::HashSet;
use std::ops::Range;

use kylver_core::WindowId;
use rune::render::{Instance, KIND_RECT, NO_CLIP};
use rune::text::{ATLAS_SIZE, Atlas};
use rune::{Color, Cx, El, Env, FontSmoothing, Runtime, TextStyle, el, text};

use super::{DecorationDrawOutput, DecorationRenderHost, DecorationSurfaceId};
use crate::atlas_mirror::ATLAS_START_ROWS;
use crate::device::VulkanHostContext;
use crate::dmabuf_bridge::PanelRenderOutput;

mod overview;
use overview::{Hud, OverviewScene};

struct LabelTestState {
    text: String,
}

fn label_test_view(state: &LabelTestState, _cx: &mut Cx<LabelTestState>) -> El {
    el().w_full()
        .h_full()
        .fill(Color {
            r: 0.08,
            g: 0.10,
            b: 0.14,
            a: 1.0,
        })
        .child(
            text(state.text.clone())
                .font(TextStyle::new(20.0, 600.0))
                .color(Color::WHITE),
        )
}

fn count_bright_pixels(rgba: &[u8], width: u32, content_w: u32, content_h: u32) -> usize {
    count_bright_pixels_band(rgba, width, 0..content_w, 0..content_h)
}

fn count_bright_pixels_band(
    rgba: &[u8],
    stride_w: u32,
    columns: Range<u32>,
    rows: Range<u32>,
) -> usize {
    let mut lit = 0;
    for y in rows {
        for x in columns.clone() {
            let idx = ((y * stride_w + x) * 4) as usize;
            if rgba[idx + 3] > 200 && rgba[idx..idx + 3].iter().any(|&channel| channel >= 180) {
                lit += 1;
            }
        }
    }
    lit
}

const LABEL_W: u32 = 240;
const LABEL_H: u32 = 56;

#[test]
fn decoration_host_renders_window_label_with_atlas_caches_and_prunes_tab_indicators() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut host = DecorationRenderHost::new_offscreen(&ctx).expect("decoration host");

    // Build CPU-only Rune instances + populated glyph atlas (mirroring kylver-ssd).
    let mut rt = Runtime::new(
        LabelTestState {
            text: "KYLVER OVERVIEW".to_owned(),
        },
        label_test_view,
        (LABEL_W as f32, LABEL_H as f32),
        Env::new(true, 1.0),
    );
    rt.set_font_smoothing(FontSmoothing::Off);
    let _ = rt.frame(0.0);
    assert!(rt.text.atlas.rasterized() > 0);

    let win1 = WindowId(10);
    let win2 = WindowId(20);

    let lit1 = check_label_cache(&mut host, &ctx, win1, &rt);
    let tab_inst = tab_instances(48.0);
    check_tab_cache(&mut host, &ctx, win1, &tab_inst);
    let _ = host
        .render_window_label(
            &ctx,
            win2,
            0x3333,
            LABEL_W,
            LABEL_H,
            &rt.instances,
            &rt.text.atlas,
        )
        .expect("render win2 label");
    let _ = host
        .render_tab_indicator(&ctx, win2, 0x4444, 6, 50, &tab_inst)
        .expect("render win2 tab");
    assert_eq!(host.window_surface_count(), 4);

    prune_second_window(&mut host, win1, win2);
    // GPU reset invalidates atlas sync and clears cached surfaces; subsequent label render
    // re-uploads glyphs identically without mutating the caller's `&Atlas`.
    host.handle_gpu_reset(&ctx).expect("gpu reset");
    assert_eq!(host.window_surface_count(), 0);
    let after_reset = host
        .render_window_label(
            &ctx,
            win1,
            0x1111,
            LABEL_W,
            LABEL_H,
            &rt.instances,
            &rt.text.atlas,
        )
        .expect("render label after gpu reset");
    assert!(after_reset.rendered);
    let rgba_after = host
        .output(after_reset.surface_id)
        .and_then(PanelRenderOutput::as_pixels)
        .expect("pixels after reset");
    let lit_after = count_bright_pixels(rgba_after, after_reset.target_width, LABEL_W, LABEL_H);
    assert_eq!(
        lit_after, lit1,
        "glyphs must re-upload and render identically after GPU reset"
    );

    host.clear();
    assert_eq!(host.window_surface_count(), 0);
}

fn rect_instance(rect: [f32; 4], radius: f32, fill: [f32; 4], border: [f32; 4]) -> Instance {
    Instance {
        rect,
        radii: [radius; 4],
        fill,
        border,
        params: [0.0, KIND_RECT, 0.5, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    }
}

fn tab_instances(height: f32) -> Vec<Instance> {
    vec![rect_instance(
        [1.0, 1.0, 4.0, height],
        2.0,
        [0.35, 0.70, 1.0, 1.0],
        [0.0; 4],
    )]
}

fn border_instances(rect: [f32; 4], border: [f32; 4]) -> Vec<Instance> {
    let mut instance = rect_instance(rect, 8.0, [0.0; 4], border);
    instance.params[0] = 2.0;
    vec![instance]
}

fn check_label_cache(
    host: &mut DecorationRenderHost,
    ctx: &VulkanHostContext,
    win1: WindowId,
    rt: &Runtime<LabelTestState>,
) -> usize {
    // First render of WindowLabel executes GPU work and produces bright text pixels.
    let meta1 = host
        .render_window_label(
            ctx,
            win1,
            0x1111,
            LABEL_W,
            LABEL_H,
            &rt.instances,
            &rt.text.atlas,
        )
        .expect("render label");
    assert!(meta1.rendered);
    assert_eq!(
        meta1.surface_id,
        DecorationSurfaceId::WindowLabel { window_id: win1 }
    );
    assert_eq!(host.render_count(), 1);
    let rgba1 = host
        .output(meta1.surface_id)
        .and_then(PanelRenderOutput::as_pixels)
        .expect("label offscreen pixels");
    let lit1 = count_bright_pixels(rgba1, meta1.target_width, LABEL_W, LABEL_H);
    assert!(
        lit1 > 30,
        "expected bright glyph pixels in label, got {lit1}"
    );

    // Identical cache_key skips GPU rendering completely (0 redraws at 120 Hz).
    let meta1_hit = host
        .render_window_label(
            ctx,
            win1,
            0x1111,
            LABEL_W,
            LABEL_H,
            &rt.instances,
            &rt.text.atlas,
        )
        .expect("cache hit label");
    assert!(!meta1_hit.rendered);
    assert_eq!(meta1_hit.target_generation, meta1.target_generation);
    assert_eq!(host.render_count(), 1);
    lit1
}

fn check_tab_cache(
    host: &mut DecorationRenderHost,
    ctx: &VulkanHostContext,
    win1: WindowId,
    tab_inst: &[Instance],
) {
    let tab1 = host
        .render_tab_indicator(ctx, win1, 0x2222, 6, 50, tab_inst)
        .expect("render tab1");
    assert!(tab1.rendered);
    assert_eq!(
        tab1.surface_id,
        DecorationSurfaceId::TabIndicator { window_id: win1 }
    );
    assert_eq!(host.render_count(), 2);

    // Cache hit on TabIndicator skips GPU redraw.
    let tab1_hit = host
        .render_tab_indicator(ctx, win1, 0x2222, 6, 50, tab_inst)
        .expect("tab1 cache hit");
    assert!(!tab1_hit.rendered);
    assert_eq!(host.render_count(), 2);
}

fn prune_second_window(host: &mut DecorationRenderHost, win1: WindowId, win2: WindowId) {
    // Prune closed win2 -> drops both WindowLabel and TabIndicator for win2 while keeping win1.
    let live: HashSet<WindowId> = [win1].into_iter().collect();
    let removed = host.prune_windows(&live);
    assert_eq!(removed.len(), 2);
    assert!(removed.contains(&DecorationSurfaceId::WindowLabel { window_id: win2 }));
    assert!(removed.contains(&DecorationSurfaceId::TabIndicator { window_id: win2 }));
    assert_eq!(host.window_surface_count(), 2);

    check_no_window_outputs(host, win2);
    check_live_window(host, win1);
}

fn check_live_window(host: &DecorationRenderHost, window_id: WindowId) {
    for id in [
        DecorationSurfaceId::WindowLabel { window_id },
        DecorationSurfaceId::TabIndicator { window_id },
    ] {
        assert!(host.output(id).is_some());
    }
}

#[derive(Clone)]
struct AtlasGrowthState {
    phase: u8,
}

fn atlas_growth_view(state: &AtlasGrowthState, _cx: &mut Cx<AtlasGrowthState>) -> El {
    use rune::col;

    let mut root = col()
        .w_full()
        .h_full()
        .fill(Color {
            r: 0.06,
            g: 0.08,
            b: 0.12,
            a: 1.0,
        })
        .child(
            el().w_full().h(40.0).child(
                text("ALPHA KYLVER 12:34")
                    .font(TextStyle::new(22.0, 500.0))
                    .color(Color::WHITE),
            ),
        );

    if state.phase >= 1 {
        root = add_sample_rows(root, &[18.0, 24.0, 28.0]);
    }
    if state.phase >= 2 {
        root = add_sample_rows(root, &[36.0, 42.0, 48.0, 54.0, 60.0, 66.0, 72.0]);
        root = root.child(
            el().w_full()
                .h(48.0)
                .child(
                    text("OMEGA")
                        .font(TextStyle::new(38.0, 600.0))
                        .color(Color {
                            r: 1.0,
                            g: 0.85,
                            b: 0.20,
                            a: 1.0,
                        }),
                ),
        );
    }

    root
}

fn add_sample_rows(mut root: El, sizes: &[f32]) -> El {
    let sample = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789!@#$%^&*()_+-=[]{}";

    for &sz in sizes {
        root = root.child(
            el().w_full().h(10.0).child(
                text(sample)
                    .font(TextStyle::new(sz, 400.0))
                    .color(Color::WHITE),
            ),
        );
    }
    root
}

const GROWTH_WIDTH: u32 = 384;
const GROWTH_HEIGHT: u32 = 280;

#[test]
fn local_atlas_sync_handles_incremental_diff_source_swap_growth_past_256_and_offscreen_switch() {
    check_source_swap();
    // 2. End-to-end GPU test: growth past ATLAS_START_ROWS (256 -> 512+) preserves earlier
    //    glyphs while rendering new glyphs, and switch_to_offscreen clears label/tab surfaces.
    let mut rt = Runtime::new(
        AtlasGrowthState { phase: 0 },
        atlas_growth_view,
        (GROWTH_WIDTH as f32, GROWTH_HEIGHT as f32),
        Env::new(true, 1.0),
    );
    rt.set_font_smoothing(FontSmoothing::Off);
    let _ = rt.frame(0.0);
    assert!(rt.text.atlas.page_rows(0) <= ATLAS_START_ROWS);

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut host = DecorationRenderHost::new_offscreen(&ctx).expect("decoration host");
    let win = WindowId(77);

    let alpha_lit_1 = check_initial_glyphs(&mut host, &ctx, &rt, win);
    let meta3 = grow_atlas(&mut host, &ctx, &mut rt, win);
    check_grown_glyphs(&host, alpha_lit_1, meta3);
    // Also register a TabIndicator, then verify switch_to_offscreen() clears both surfaces.
    let tab_inst = tab_instances(40.0);
    let _ = host
        .render_tab_indicator(&ctx, win, 0xB001, 6, 42, &tab_inst)
        .expect("render tab");
    assert_eq!(host.window_surface_count(), 2);

    host.switch_to_offscreen();
    assert!(!host.prefers_dmabuf());
    assert_eq!(host.window_surface_count(), 0);
    check_no_window_outputs(&host, win);
}

fn check_source_swap() {
    use super::LocalAtlasSync;
    // 1. Unit-level check: incremental diffing & source-pointer swap reset.
    let mut sync = LocalAtlasSync::new();
    let mut src_a = Atlas::new();
    src_a.data.resize((128 * ATLAS_SIZE) as usize, 0);
    src_a.data[(4 * ATLAS_SIZE) as usize..(12 * ATLAS_SIZE) as usize].fill(0xAA);
    src_a.dirty = Some((4, 12));
    sync.sync_from(&src_a);
    assert_eq!(sync.atlas.dirty, Some((4, 12)));
    sync.atlas.dirty = None;

    // Second incremental write to rows 20..28 only marks 20..28 dirty (not 0..28).
    src_a.data[(20 * ATLAS_SIZE) as usize..(28 * ATLAS_SIZE) as usize].fill(0xBB);
    src_a.dirty = Some((20, 28));
    sync.sync_from(&src_a);
    assert_eq!(sync.atlas.dirty, Some((20, 28)));
    sync.atlas.dirty = None;

    // Swapping to a distinct shorter source Atlas clears stale tail rows and triggers reset upload.
    let mut src_b = Atlas::new();
    src_b.data.resize((128 * ATLAS_SIZE) as usize, 0);
    src_b.data[(2 * ATLAS_SIZE) as usize..(8 * ATLAS_SIZE) as usize].fill(0xCC);
    src_b.dirty = Some((2, 8));
    sync.sync_from(&src_b);
    assert_eq!(sync.atlas.dirty, Some((0, 8)));
    assert_eq!(sync.max_seen_row, 8);
    check_source_rows(&sync);
}

fn check_source_rows(sync: &super::LocalAtlasSync) {
    assert_eq!(sync.atlas.data[(2 * ATLAS_SIZE) as usize], 0xCC);
    assert_eq!(
        sync.atlas.data[(20 * ATLAS_SIZE) as usize],
        0,
        "stale tail rows from previous source Atlas must be zeroed on source swap"
    );
}

fn check_initial_glyphs(
    host: &mut DecorationRenderHost,
    ctx: &VulkanHostContext,
    rt: &Runtime<AtlasGrowthState>,
    win: WindowId,
) -> usize {
    let meta1 = host
        .render_window_label(
            ctx,
            win,
            0xA001,
            GROWTH_WIDTH,
            GROWTH_HEIGHT,
            &rt.instances,
            &rt.text.atlas,
        )
        .expect("render phase 0");
    assert!(meta1.rendered);
    let alpha_lit_1 = {
        let rgba = host
            .output(meta1.surface_id)
            .and_then(PanelRenderOutput::as_pixels)
            .expect("phase 0 pixels");
        count_bright_pixels_band(rgba, meta1.target_width, 0..GROWTH_WIDTH, 0..40)
    };
    assert!(
        alpha_lit_1 > 40,
        "expected ALPHA glyphs in upper band, got {alpha_lit_1}"
    );
    alpha_lit_1
}

fn grow_atlas(
    host: &mut DecorationRenderHost,
    ctx: &VulkanHostContext,
    rt: &mut Runtime<AtlasGrowthState>,
    win: WindowId,
) -> DecorationDrawOutput {
    // Phase 1 fills shelves below 256 rows.
    let _ = rt.update_if(|s, tx| {
        s.phase = 1;
        tx.settle();
        true
    });
    let _ = rt.frame(0.016);
    assert!(rt.text.atlas.page_rows(0) <= ATLAS_START_ROWS);
    let _ = host
        .render_window_label(
            ctx,
            win,
            0xA002,
            GROWTH_WIDTH,
            GROWTH_HEIGHT,
            &rt.instances,
            &rt.text.atlas,
        )
        .expect("render phase 1");

    // Phase 2 grows the CPU atlas past 256 rows into 512+ rows.
    let _ = rt.update_if(|s, tx| {
        s.phase = 2;
        tx.settle();
        true
    });
    let _ = rt.frame(0.016);
    assert!(
        rt.text.atlas.page_rows(0) > ATLAS_START_ROWS,
        "phase 2 must push atlas rows past 256, got {}",
        rt.text.atlas.page_rows(0)
    );

    let meta3 = host
        .render_window_label(
            ctx,
            win,
            0xA003,
            GROWTH_WIDTH,
            GROWTH_HEIGHT,
            &rt.instances,
            &rt.text.atlas,
        )
        .expect("render grown atlas phase 2");
    assert!(meta3.rendered);
    assert!(
        host.glyph_sync.gpu_atlas_height >= 512,
        "GPU atlas height must grow to >= 512, got {}",
        host.glyph_sync.gpu_atlas_height
    );
    meta3
}

fn check_grown_glyphs(
    host: &DecorationRenderHost,
    alpha_lit_1: usize,
    meta3: DecorationDrawOutput,
) {
    let rgba3 = host
        .output(meta3.surface_id)
        .and_then(PanelRenderOutput::as_pixels)
        .expect("phase 2 pixels");
    let alpha_lit_3 = count_bright_pixels_band(rgba3, meta3.target_width, 0..GROWTH_WIDTH, 0..40);
    assert_eq!(
        alpha_lit_3, alpha_lit_1,
        "earlier ALPHA glyphs from rows < 256 must survive 256 -> 512+ growth identically"
    );
    let lower_lit_3 = count_bright_pixels_band(
        rgba3,
        meta3.target_width,
        0..GROWTH_WIDTH,
        40..GROWTH_HEIGHT,
    );
    assert!(
        lower_lit_3 > 100,
        "expected newly rasterized glyphs in lower region after atlas growth, got {lower_lit_3}"
    );
}

fn check_no_window_outputs(host: &DecorationRenderHost, win: WindowId) {
    assert!(
        host.output(DecorationSurfaceId::WindowLabel { window_id: win })
            .is_none()
    );
    assert!(
        host.output(DecorationSurfaceId::TabIndicator { window_id: win })
            .is_none()
    );
}

#[test]
fn decoration_host_renders_overview_huds_caches_preserves_on_prune_clears_and_handles_offscreen_reset()
 {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut host = DecorationRenderHost::new_offscreen(&ctx).expect("decoration host");

    // Build CPU-only Rune instances + shared glyph atlas.
    let filter_w = 384_u32;
    let filter_h = 40_u32;
    let empty_w = 344_u32;
    let empty_h = 64_u32;

    let mut rt = Runtime::new(
        LabelTestState {
            text: "FILTER: FIREFOX 2 / 7".to_owned(),
        },
        label_test_view,
        (filter_w as f32, filter_h as f32),
        Env::new(true, 1.0),
    );
    rt.set_font_smoothing(FontSmoothing::Off);
    let _ = rt.frame(0.0);
    let filter_instances = rt.instances.clone();

    rt.set_viewport((empty_w as f32, empty_h as f32), 1.0);
    let _ = rt.update_if(|s, tx| {
        s.text = "WORKSPACE 2 — EMPTY".to_owned();
        tx.settle();
        true
    });
    let _ = rt.frame(0.016);
    let empty_instances = rt.instances.clone();
    assert!(rt.text.atlas.rasterized() > 0);

    let filter = OverviewScene {
        ctx: &ctx,
        atlas: &rt.text.atlas,
        width: filter_w,
        height: filter_h,
        instances: &filter_instances,
    };
    let empty = OverviewScene {
        ctx: &ctx,
        atlas: &rt.text.atlas,
        width: empty_w,
        height: empty_h,
        instances: &empty_instances,
    };
    let filter_lit = Hud::FILTER.check_cache(&mut host, &filter);
    let empty_lit = Hud::EMPTY.check_cache(&mut host, &empty);
    let win = WindowId(55);
    overview::prune_label_keep_huds(&mut host, &filter, win);
    overview::clear_huds_keep_label(&mut host, &filter, win);
    overview::reset_filter(&mut host, &filter, filter_lit);
    overview::switch_empty_offscreen(&mut host, &empty, empty_lit);
}

#[test]
fn window_nine_slice_reuses_target_without_reallocation_or_lru_eviction_and_prunes_cleanly() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut host = DecorationRenderHost::new_offscreen(&ctx).expect("decoration host");

    // 1. Seed shared steady-state 9-slice LRU cache so we can verify zero eviction/churn.
    let steady_keys = [0xCAFE_0001_u64, 0xCAFE_0002, 0xCAFE_0003, 0xCAFE_0004];
    for (idx, &key) in steady_keys.iter().enumerate() {
        host.begin_frame();
        let inst = make_border_instance(96.0, 96.0, 0.2 + (idx as f32) * 0.2);
        let (meta, evicted) = host
            .ensure_nine_slice_patch(&ctx, key, 96, 96, &inst, &[])
            .expect("seed steady patch");
        assert!(meta.rendered);
        assert!(evicted.is_empty());
    }
    assert_eq!(host.patch_cache_len(), steady_keys.len());
    let renders_after_seed = host.render_count();

    let win1 = WindowId(101);
    let win2 = WindowId(202);
    let transition = run_focus_transition(&mut host, &ctx, win1);
    assert_eq!(host.render_count(), renders_after_seed + 80);
    assert_eq!(host.window_surface_count(), 2);
    // Steady-state 9-slice LRU cache must be completely untouched.
    assert_eq!(host.patch_cache_len(), steady_keys.len());
    for &key in &steady_keys {
        assert!(
            host.output(DecorationSurfaceId::NineSlicePatch(key))
                .is_some(),
            "steady-state 9-slice patch {key:#x} must not be evicted by transient transitions"
        );
    }

    let hit_inst = repeat_and_resize(&mut host, &ctx, win1, transition);
    // 4. Add a transient 9-slice surface for win2 and verify prune_windows cleans it up
    //    while keeping win1's surfaces intact.
    let win2_out = host
        .render_window_nine_slice(&ctx, win2, 0, 0x7000_0001, 96, 96, &hit_inst, &[])
        .expect("render win2 transient 9-slice");
    assert!(win2_out.rendered);
    assert_eq!(host.window_surface_count(), 3);

    prune_transient(&mut host, win1, win2);
    // 5. GPU reset, switch_to_offscreen, and clear all drop WindowNineSlice surfaces cleanly.
    host.handle_gpu_reset(&ctx).expect("gpu reset");
    assert_eq!(host.window_surface_count(), 0);
    assert!(
        host.output(DecorationSurfaceId::WindowNineSlice {
            window_id: win1,
            pass_tag: 0,
        })
        .is_none()
    );

    let _ = host
        .render_window_nine_slice(&ctx, win1, 0, 0x8000_0001, 96, 96, &hit_inst, &[])
        .expect("re-render after gpu reset");
    assert_eq!(host.window_surface_count(), 1);
    host.switch_to_offscreen();
    assert_eq!(host.window_surface_count(), 0);
    assert!(
        host.output(DecorationSurfaceId::WindowNineSlice {
            window_id: win1,
            pass_tag: 0,
        })
        .is_none()
    );
}

fn make_border_instance(w: f32, h: f32, blue: f32) -> Vec<Instance> {
    border_instances([4.0, 4.0, w - 8.0, h - 8.0], [0.25, 0.55, blue, 1.0])
}

struct Transition {
    underlay_gen: Option<u64>,
    last_key: u64,
    last_dim: u32,
}

fn run_focus_transition(
    host: &mut DecorationRenderHost,
    ctx: &VulkanHostContext,
    win1: WindowId,
) -> Transition {
    // 2. Simulate a 40-frame focus spring transition across 40 unique cache_keys with slight
    //    patch-size variation inside the 64px bucket (96..=128px): target_generation must stay
    //    strictly identical (zero VkImage/DMA-BUF reallocation) and shared LRU patches untouched.
    let mut underlay_gen = None;
    let mut overlay_gen = None;
    let mut last_key = 0_u64;
    let mut last_dim = 0_u32;

    for frame in 0..40_u64 {
        host.begin_frame();
        let dim = 96 + ((frame % 5) as u32) * 8; // 96, 104, 112, 120, 128 -> all bucket to 128
        let blue = (frame as f32) / 39.0;
        let inst = make_border_instance(dim as f32, dim as f32, blue);
        let key_underlay = 0x5000_0000 + frame;
        let key_overlay = 0x6000_0000 + frame;

        let out_u = host
            .render_window_nine_slice(ctx, win1, 0, key_underlay, dim, dim, &inst, &[])
            .expect("render transient underlay 9-slice");
        check_underlay(&out_u, win1, dim);
        if let Some(expected) = underlay_gen {
            assert_eq!(
                out_u.target_generation, expected,
                "transient underlay 9-slice must reuse the exact same target_generation across frames"
            );
        } else {
            underlay_gen = Some(out_u.target_generation);
        }

        let out_o = host
            .render_window_nine_slice(ctx, win1, 1, key_overlay, dim, dim, &inst, &[])
            .expect("render transient overlay 9-slice");
        assert!(out_o.rendered);
        assert_eq!(
            out_o.surface_id,
            DecorationSurfaceId::WindowNineSlice {
                window_id: win1,
                pass_tag: 1,
            }
        );
        if let Some(expected) = overlay_gen {
            assert_eq!(
                out_o.target_generation, expected,
                "transient overlay 9-slice must reuse the exact same target_generation across frames"
            );
        } else {
            overlay_gen = Some(out_o.target_generation);
        }

        last_key = key_underlay;
        last_dim = dim;
    }
    Transition {
        underlay_gen,
        last_key,
        last_dim,
    }
}

fn check_underlay(out_u: &DecorationDrawOutput, win1: WindowId, dim: u32) {
    assert!(out_u.rendered);
    assert_eq!(
        out_u.surface_id,
        DecorationSurfaceId::WindowNineSlice {
            window_id: win1,
            pass_tag: 0,
        }
    );
    check_bucket(out_u, dim);
}

fn check_bucket(out_u: &DecorationDrawOutput, dim: u32) {
    assert_eq!(out_u.content_width, dim);
    assert_eq!(out_u.content_height, dim);
    check_target_size(out_u);
}

fn check_target_size(out_u: &DecorationDrawOutput) {
    assert_eq!(out_u.target_width, 128);
    assert_eq!(out_u.target_height, 128);
}

fn repeat_and_resize(
    host: &mut DecorationRenderHost,
    ctx: &VulkanHostContext,
    win1: WindowId,
    transition: Transition,
) -> Vec<Instance> {
    let Transition {
        underlay_gen,
        last_key,
        last_dim,
    } = transition;
    // 3. Repeating the same cache_key & dimensions hits cache with zero GPU draw.
    let count_before_hit = host.render_count();
    let hit_inst = make_border_instance(last_dim as f32, last_dim as f32, 1.0);
    let hit = host
        .render_window_nine_slice(ctx, win1, 0, last_key, last_dim, last_dim, &hit_inst, &[])
        .expect("cache hit on repeat cache_key");
    assert!(!hit.rendered);
    assert_eq!(hit.target_generation, underlay_gen.expect("underlay gen"));
    assert_eq!(host.render_count(), count_before_hit);
    check_underlay_output(host, win1);
    // Same cache_key with different dimensions in the same 64px bucket must re-render in
    // place with updated content_width/content_height and unchanged target_generation.
    let alt_dim = if last_dim == 96 { 128 } else { 96 };
    let alt_inst = make_border_instance(alt_dim as f32, alt_dim as f32, 1.0);
    let resized_same_key = host
        .render_window_nine_slice(ctx, win1, 0, last_key, alt_dim, alt_dim, &alt_inst, &[])
        .expect("same cache_key with different dimensions inside bucket");
    assert!(resized_same_key.rendered);
    check_bucket(&resized_same_key, alt_dim);
    assert_eq!(
        resized_same_key.target_generation,
        underlay_gen.expect("underlay gen")
    );
    assert_eq!(host.render_count(), count_before_hit + 1);
    hit_inst
}

fn check_underlay_output(host: &DecorationRenderHost, win1: WindowId) {
    assert!(
        host.output(DecorationSurfaceId::WindowNineSlice {
            window_id: win1,
            pass_tag: 0,
        })
        .is_some()
    );
}

fn prune_transient(host: &mut DecorationRenderHost, win1: WindowId, win2: WindowId) {
    let live: HashSet<WindowId> = [win1].into_iter().collect();
    let removed = host.prune_windows(&live);
    assert_eq!(
        removed,
        vec![DecorationSurfaceId::WindowNineSlice {
            window_id: win2,
            pass_tag: 0,
        }]
    );
    assert_eq!(host.window_surface_count(), 2);
    assert!(
        host.output(DecorationSurfaceId::WindowNineSlice {
            window_id: win2,
            pass_tag: 0,
        })
        .is_none()
    );
    check_underlay_output(host, win1);
    assert!(
        host.output(DecorationSurfaceId::WindowNineSlice {
            window_id: win1,
            pass_tag: 1,
        })
        .is_some()
    );
}

#[test]
fn decoration_host_internal_texture_mode_renders_caches_and_exposes_sampleable_view() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut host =
        DecorationRenderHost::new_internal_texture(&ctx).expect("internal texture deco host");
    assert_eq!(host.target_mode(), crate::PanelTargetMode::InternalTexture);
    assert!(!host.prefers_dmabuf());
    host.begin_frame();

    let instances = border_instances([8.0, 8.0, 64.0, 64.0], [0.3, 0.7, 1.0, 1.0]);

    let (meta1, evicted) = host
        .ensure_nine_slice_patch(&ctx, 0xCAFE, 80, 80, &instances, &[])
        .expect("render internal texture patch");
    assert!(meta1.rendered);
    assert!(evicted.is_empty());
    assert_eq!(host.render_count(), 1);
    check_internal_output(&host, meta1);

    // Cache hit must skip GPU rendering completely.
    let (meta2, _) = host
        .ensure_nine_slice_patch(&ctx, 0xCAFE, 80, 80, &instances, &[])
        .expect("cache hit");
    assert!(!meta2.rendered);
    assert_eq!(host.render_count(), 1);

    // Bucketed per-window transient 9-slice also renders, exposes sampleable_view, and caches.
    let win = WindowId(77);
    let wmeta1 = host
        .render_window_nine_slice(&ctx, win, 1, 0xBEEF, 80, 80, &instances, &[])
        .expect("render window 9-slice");
    assert!(wmeta1.rendered);
    assert!(host.sampleable_view(wmeta1.surface_id).is_some());
    let wmeta2 = host
        .render_window_nine_slice(&ctx, win, 1, 0xBEEF, 80, 80, &instances, &[])
        .expect("window 9-slice cache hit");
    assert!(!wmeta2.rendered);

    // GPU_LOST recovery must reject a still-lost context without disturbing cached state,
    // then atomically rebuild and render cleanly on a fresh VulkanHostContext.
    ctx.mark_lost();
    assert!(matches!(
        host.handle_gpu_reset(&ctx),
        Err(crate::GpuError::DeviceLost)
    ));
    assert_eq!(host.patch_cache_len(), 1);
    assert_eq!(host.window_surface_count(), 1);

    let fresh_ctx = VulkanHostContext::new().expect("init fresh VulkanHostContext");
    host.clear();
    host.handle_gpu_reset(&fresh_ctx)
        .expect("rebuild InternalTexture DecorationRenderHost on fresh context");
    assert_eq!(host.patch_cache_len(), 0);
    assert_eq!(host.window_surface_count(), 0);
    assert!(host.sampleable_view(meta1.surface_id).is_none());

    let (rebuilt_meta, _) = host
        .ensure_nine_slice_patch(&fresh_ctx, 0xCAFE, 80, 80, &instances, &[])
        .expect("re-render patch after GPU reset");
    assert!(rebuilt_meta.rendered);
    assert!(host.sampleable_view(rebuilt_meta.surface_id).is_some());
}

fn check_internal_output(host: &DecorationRenderHost, meta1: DecorationDrawOutput) {
    assert!(
        host.output(meta1.surface_id).is_none(),
        "InternalTexture mode must not perform CPU readback or DMA-BUF export"
    );
    assert!(
        host.sampleable_view(meta1.surface_id).is_some(),
        "InternalTexture mode must expose a directly sampleable wgpu::TextureView"
    );
}

#[test]
fn decoration_host_renders_caches_prunes_and_clears_overview_sections_and_card_frames() {
    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut host = DecorationRenderHost::new_offscreen(&ctx).expect("decoration host");

    let hdr_w = 480_u32;
    let hdr_h = 28_u32;
    let card_s = 260_u32;

    let mut rt = Runtime::new(
        LabelTestState {
            text: "WORKSPACE 1".to_owned(),
        },
        label_test_view,
        (hdr_w as f32, hdr_h as f32),
        Env::new(true, 1.0),
    );
    rt.set_font_smoothing(FontSmoothing::Off);
    let _ = rt.frame(0.0);
    let hdr_instances = rt.instances.clone();

    rt.set_viewport((card_s as f32, card_s as f32), 1.0);
    let _ = rt.update_if(|s, tx| {
        s.text = "FROZEN".to_owned();
        tx.settle();
        true
    });
    let _ = rt.frame(0.016);
    let card_instances = rt.instances.clone();

    let hdr = OverviewScene {
        ctx: &ctx,
        atlas: &rt.text.atlas,
        width: hdr_w,
        height: hdr_h,
        instances: &hdr_instances,
    };
    let card = OverviewScene {
        ctx: &ctx,
        atlas: &rt.text.atlas,
        width: card_s,
        height: card_s,
        instances: &card_instances,
    };
    overview::check_headers(&mut host, &hdr);
    overview::check_cards(&mut host, &card);
    overview::prune_variants(&mut host);
    overview::clear_variants(&mut host, &hdr);
}

fn make_solid_gradient_ring(rgba: [f32; 4]) -> super::GradientRingDraw {
    let mut stops = [(0.0_f32, [0.0_f32; 4]); kylver_core::MAX_DECORATION_GRADIENT_STOPS];
    stops[0] = (0.0, rgba);
    stops[1] = (1.0, rgba);
    super::GradientRingDraw {
        rect: [4.0, 4.0, 56.0, 56.0],
        radii: [0.0; 4],
        widths: [4.0; 4],
        is_conic: false,
        angle_rad: 0.0,
        stop_count: 2,
        stops,
    }
}

fn read_internal_deco_rgba(
    ctx: &VulkanHostContext,
    host: &DecorationRenderHost,
    id: DecorationSurfaceId,
) -> Vec<u8> {
    let super::SurfaceKey::Window(key) = super::SurfaceKey::from(id) else {
        panic!("expected window key");
    };
    let surf = host.window_surfaces.get(&key).expect("window surface");
    let super::DecorationBackingTarget::InternalTexture { _texture, .. } = &surf.target else {
        panic!("expected internal texture");
    };
    crate::readback_texture_rgba(ctx, _texture, surf.target_width, surf.target_height)
        .expect("readback")
}

#[test]
fn decoration_host_batches_multiple_internal_textures_and_gradients_into_one_encoder() {
    use rune::render::{Instance, KIND_EFFECT, NO_CLIP};

    let ctx = VulkanHostContext::new().expect("init VulkanHostContext");
    let mut host =
        DecorationRenderHost::new_internal_texture(&ctx).expect("internal texture deco host");
    host.begin_frame();

    let effect_inst = vec![Instance {
        rect: [4.0, 4.0, 56.0, 56.0],
        radii: [0.0; 4],
        fill: [0.0, 0.0, 0.0, 1.0],
        border: [0.0; 4],
        params: [0.0, KIND_EFFECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    }];
    let enc = ctx
        .device()
        .create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("test-deco-batch"),
        });
    host.install_batch_encoder(enc);

    let m_red = host
        .render_window_nine_slice(
            &ctx,
            WindowId(10),
            1,
            0xA001,
            64,
            64,
            &effect_inst,
            &[make_solid_gradient_ring([1.0, 0.0, 0.0, 1.0])],
        )
        .expect("encode red gradient ring");
    let m_blue = host
        .render_window_nine_slice(
            &ctx,
            WindowId(11),
            1,
            0xA002,
            64,
            64,
            &effect_inst,
            &[make_solid_gradient_ring([0.0, 0.0, 1.0, 1.0])],
        )
        .expect("encode blue gradient ring");

    let enc = host.take_batch_encoder().expect("shared encoder returned");
    ctx.queue().submit(std::iter::once(enc.finish()));
    let _ = ctx.device().poll(wgpu::PollType::Wait {
        submission_index: None,
        timeout: None,
    });

    assert!(m_red.rendered && m_blue.rendered);
    assert_eq!(host.render_count(), 2);
    let px_red = read_internal_deco_rgba(&ctx, &host, m_red.surface_id);
    let px_blue = read_internal_deco_rgba(&ctx, &host, m_blue.surface_id);
    let idx = (6 * 64 + 32) * 4;
    assert!(px_red[idx] > 200 && px_red[idx + 2] < 30);
    assert!(px_blue[idx + 2] > 200 && px_blue[idx] < 30);
}
