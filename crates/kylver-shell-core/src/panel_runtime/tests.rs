// SPDX-License-Identifier: MIT

use std::sync::mpsc;

use kylver_protocol::shm_ring::{RING_SLOTS, ShmRingReader};
use rune::{Color, Key, ScrollSpec, col, el, row, text};

use super::*;
use crate::surface::{BarEdge, ShellAction};

mod images;
mod ime;

#[derive(Default)]
struct TestState {
    label: String,
    clicks: usize,
    queued_actions: Vec<ShellAction>,
}

fn test_view(state: &TestState, _cx: &mut Cx<TestState>) -> El {
    col()
        .w_full()
        .h_full()
        .fill(Color {
            r: 0.1,
            g: 0.12,
            b: 0.16,
            a: 1.0,
        })
        .px(8.0)
        .py(8.0)
        .child(
            el().key("btn")
                .w(120.0)
                .h(28.0)
                .fill(Color {
                    r: 0.25,
                    g: 0.45,
                    b: 0.85,
                    a: 1.0,
                })
                .on_press(|s: &mut TestState| {
                    s.clicks += 1;
                    s.label = format!("Clicked {}", s.clicks);
                    s.queued_actions.push(ShellAction::CycleLayout);
                })
                .child(text(&state.label).color(Color::WHITE)),
        )
}

fn assert_glyph_frame_bytes(
    rt: &CpuPanelRuntime<TestState>,
    reader: &ShmRingReader,
    meta: &FrameCommitMeta,
) -> Vec<u8> {
    let slot = meta.slot_idx as usize;
    let mut instances = Vec::new();
    reader
        .read_slot_instances(slot, meta.instance_count, &mut instances)
        .expect("read instances");
    let expected: &[u8] = bytemuck::cast_slice(rt.instances());
    assert_eq!(instances.as_slice(), expected);

    let mut atlas = Vec::new();
    reader
        .read_slot_atlas_rows(
            slot,
            meta.atlas_dirty_y_start,
            meta.atlas_dirty_y_end,
            &mut atlas,
        )
        .expect("read dirty atlas rows");
    let start = meta.atlas_dirty_y_start as usize * ATLAS_SIZE as usize;
    let end = meta.atlas_dirty_y_end as usize * ATLAS_SIZE as usize;
    assert_eq!(atlas.as_slice(), &rt.runtime().text.atlas.data[start..end]);
    atlas
}

fn first_glyph_frame(glass: PanelGlassSpec) -> (CpuPanelRuntime<TestState>, ShmRingReader, u32) {
    let state = TestState {
        label: "Kylver Bar 12:34".to_owned(),
        clicks: 0,
        queued_actions: Vec::new(),
    };
    let mut rt = CpuPanelRuntime::new("bar:DP-1", state, test_view, (400.0, 48.0), 1.0)
        .expect("create cpu panel runtime");

    assert_eq!(rt.font_smoothing(), FontSmoothing::Off);
    assert!(rt.take_ring_reattach());
    assert!(!rt.take_ring_reattach());

    // Frame 1: builds instances + CPU glyph atlas rows and writes into slot 0.
    let meta1 = rt
        .step_frame(0.0, glass)
        .expect("step frame 1")
        .expect("frame 1 commits");
    assert_eq!(meta1.slot_idx, 0);
    assert_eq!(meta1.frame_seq, 1);
    assert!(meta1.instance_count > 0, "expected non-empty instances");
    assert_eq!(meta1.atlas_width, ATLAS_SIZE);
    assert!(meta1.atlas_height > 0, "expected CPU atlas allocation");
    assert!(
        meta1.atlas_dirty_y_end > meta1.atlas_dirty_y_start,
        "expected dirty R8 glyph atlas rows on first text render"
    );
    assert_eq!(meta1.glass, glass);

    // Verify ShmRingReader reads back identical instance and dirty R8 atlas bytes!
    let reader_fd = rt.try_clone_ring_fd().expect("clone memfd");
    let reader =
        ShmRingReader::from_fd(reader_fd, rt.ring_byte_size() as usize).expect("open reader");
    reader
        .layout()
        .validate_commit(&meta1)
        .expect("valid commit metadata");

    let read_atlas = assert_glyph_frame_bytes(&rt, &reader, &meta1);
    assert!(
        read_atlas.iter().any(|&px| px > 0),
        "CPU glyph rasterization must produce non-zero alpha coverage bytes"
    );
    (rt, reader, meta1.frame_seq)
}

#[test]
fn cpu_panel_runtime_rasterizes_cpu_atlas_writes_memfd_suppresses_idle_and_resyncs() {
    let glass = PanelGlassSpec {
        blur_px: 12,
        opacity_u8: 220,
    };
    let (mut rt, reader, first_seq) = first_glyph_frame(glass);

    // Settle any pending initial animations if Rune requested another frame, then verify idle returns None.
    let mut settle_steps = 0;
    while rt.needs_frame() && settle_steps < 120 {
        let _ = rt.step_frame(1.0 / 60.0, glass).expect("settle step");
        settle_steps += 1;
    }
    assert!(
        rt.step_frame(1.0 / 60.0, glass)
            .expect("idle step")
            .is_none(),
        "idle panel must produce None without redundant memfd commits"
    );

    // Mutate text with brand-new glyphs and verify the next commit alternates to slot 1
    // (when frame 1 settled in slot 0) and writes incremental dirty R8 atlas rows readable by
    // ShmRingReader.
    let prev_slot = rt.frame_seq() % (RING_SLOTS as u32);
    let expected_next_slot = prev_slot % (RING_SLOTS as u32);
    assert!(rt.update_state(|s, _tx| {
        s.label = "Quartz Sphinx 9876 @#%!".to_owned();
        true
    }));
    let meta2 = rt
        .step_frame(1.0 / 60.0, glass)
        .expect("step frame 2")
        .expect("frame 2 with new glyphs commits");
    assert_eq!(meta2.slot_idx, expected_next_slot);
    assert_eq!(
        meta2.slot_idx, 1,
        "second committed frame should alternate to ring slot 1"
    );
    assert!(meta2.frame_seq > first_seq);
    assert!(meta2.instance_count > 0);
    assert!(
        meta2.atlas_dirty_y_end > meta2.atlas_dirty_y_start,
        "mutating text with new glyphs must emit incremental dirty R8 atlas rows"
    );
    reader
        .layout()
        .validate_commit(&meta2)
        .expect("valid commit 2 metadata");

    let read_atlas2 = assert_glyph_frame_bytes(&rt, &reader, &meta2);
    assert!(
        read_atlas2.iter().any(|&px| px > 0),
        "incremental dirty atlas strip must carry non-zero rasterized glyph coverage"
    );

    // Simulate compositor gpu_reset: force_full_atlas_resync must re-upload 0..max_seen_row.
    assert_glyph_resync(&mut rt, &reader, glass);
}

fn assert_glyph_resync(
    rt: &mut CpuPanelRuntime<TestState>,
    reader: &ShmRingReader,
    glass: PanelGlassSpec,
) {
    let max_row = rt.max_seen_atlas_row();
    assert!(max_row > 0);
    rt.force_full_atlas_resync();
    let meta_resync = rt
        .step_frame(0.0, glass)
        .expect("resync step")
        .expect("resync commits");
    assert_eq!(meta_resync.atlas_dirty_y_start, 0);
    assert_eq!(meta_resync.atlas_dirty_y_end, max_row);

    let mut full_rows = Vec::new();
    reader
        .read_slot_atlas_rows(
            meta_resync.slot_idx as usize,
            meta_resync.atlas_dirty_y_start,
            meta_resync.atlas_dirty_y_end,
            &mut full_rows,
        )
        .expect("read resynced atlas rows");
    assert_eq!(
        full_rows.as_slice(),
        &rt.runtime().text.atlas.data[0..(max_row as usize * ATLAS_SIZE as usize)]
    );
}

#[test]
fn cpu_panel_runtime_grows_ring_automatically_when_instances_exceed_capacity() {
    let tiny_layout = RingLayout::new(1, ATLAS_SIZE, 128).expect("tiny ring layout");
    let state = TestState {
        label: "Grow Ring".to_owned(),
        clicks: 0,
        queued_actions: Vec::new(),
    };
    let mut rt = CpuPanelRuntime::with_ring_layout(
        "test-grow",
        state,
        test_view,
        (300.0, 48.0),
        1.0,
        tiny_layout,
    )
    .expect("create with tiny ring");
    assert!(rt.take_ring_reattach());

    let meta = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("step triggers growth")
        .expect("commit after growth");
    assert!(meta.instance_count > 1);
    assert!(
        rt.take_ring_reattach(),
        "growing memfd ring must request attach_ring"
    );
    assert!(rt.ring_layout().max_instances() >= meta.instance_count);
}

#[test]
fn rune_panel_component_routes_pointer_keyboard_and_drains_actions() {
    let spec = SurfaceSpec::bar("bar:test", BarEdge::Top, 48.0);
    let state = TestState {
        label: "Click Me".to_owned(),
        clicks: 0,
        queued_actions: Vec::new(),
    };
    let mut panel = RunePanelComponent::new(spec, state, test_view)
        .expect("create rune panel component")
        .with_on_key(|s, ev, _tx| {
            if ev.key == Key::Escape {
                s.queued_actions.push(ShellAction::HideLauncher);
                true
            } else {
                false
            }
        })
        .with_on_action_drain(|s, disp| {
            for action in s.queued_actions.drain(..) {
                disp.dispatch(action);
            }
        });

    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);

    panel.set_viewport((400.0, 48.0), 1.0);
    let _ = panel
        .step_frame(0.0, &dispatcher)
        .expect("initial layout frame");

    // Click inside the "btn" element at (40, 20).
    panel.on_pointer_move(40.0, 20.0);
    panel.on_pointer_button(40.0, 20.0, PointerButton::Primary, true);
    panel.on_pointer_button(40.0, 20.0, PointerButton::Primary, false);
    let _ = panel
        .step_frame(0.0, &dispatcher)
        .expect("frame after click");
    assert_eq!(
        rx.try_recv().expect("click action"),
        ShellAction::CycleLayout
    );

    // Press Escape and verify on_key fires + drains HideLauncher.
    panel.on_keyboard_enter();
    panel.on_key(KeyEvent::from(Key::Escape), true, false, &dispatcher);
    let _ = panel
        .step_frame(0.0, &dispatcher)
        .expect("frame after escape");
    assert_eq!(
        rx.try_recv().expect("escape action"),
        ShellAction::HideLauncher
    );
}

struct SimpleBarComponent {
    spec: SurfaceSpec,
}

impl ShellComponent for SimpleBarComponent {
    fn spec(&self) -> SurfaceSpec {
        self.spec.clone()
    }

    fn view(&self, ctx: &SurfaceContext, _cx: &mut Cx<ComponentHost>) -> El {
        el().w_full()
            .h_full()
            .child(text(ctx.panel_id.as_str()).color(Color::WHITE))
    }
}

#[test]
fn review_floating_non_bar_component_suppresses_default_zone() {
    let mut spec = SurfaceSpec::launcher("launcher");
    spec.initially_visible = true;
    spec.exclusive_zone = Some((BarEdge::Left, 17));
    let snap = std::sync::Arc::new(kylver_services::ServiceHub::offline().snapshot());
    let ctx = SurfaceContext::new("launcher", snap, None, (320.0, 240.0), 1.0, true);
    let driver = ComponentPanelDriver::new(
        Box::new(SimpleBarComponent { spec }),
        ctx,
        ShellDispatcher::noop(),
    )
    .expect("create launcher driver");
    assert_eq!(
        driver.desired_exclusive_zone(false),
        Some((BarEdge::Left, 17))
    );
    assert_eq!(driver.desired_exclusive_zone(true), None);
}

#[test]
fn component_panel_driver_renders_shell_component_to_memfd() {
    let hub = kylver_services::ServiceHub::offline();
    let snap = std::sync::Arc::new(hub.snapshot());
    let spec = SurfaceSpec::bar("bar:simple", BarEdge::Top, 30.0);
    let ctx = SurfaceContext::new("bar:simple", snap, None, (320.0, 30.0), 1.0, true);
    let dispatcher = ShellDispatcher::noop();
    let mut driver = ComponentPanelDriver::new(
        Box::new(SimpleBarComponent { spec }),
        ctx,
        dispatcher.clone(),
    )
    .expect("create component panel driver");

    let meta = driver
        .step_frame(0.0, &dispatcher)
        .expect("step frame")
        .expect("initial commit");
    assert!(meta.instance_count > 0);
    assert!(meta.atlas_dirty_y_end > meta.atlas_dirty_y_start);
}

#[derive(Default)]
struct TouchState {
    taps: usize,
}

fn touch_view(_state: &TouchState, _cx: &mut Cx<TouchState>) -> El {
    let mut list = col().w_full().gap(4.0);
    for idx in 0..20 {
        list = list.child(el().key(format!("row-{idx}")).w_full().h(28.0).fill(Color {
            r: 0.2,
            g: 0.22,
            b: 0.28,
            a: 1.0,
        }));
    }
    col()
        .w_full()
        .h_full()
        .gap(8.0)
        .child(
            el().key("touch-btn")
                .w(140.0)
                .h(36.0)
                .fill(Color {
                    r: 0.25,
                    g: 0.45,
                    b: 0.85,
                    a: 1.0,
                })
                .on_press(|s: &mut TouchState| {
                    s.taps += 1;
                }),
        )
        .child(
            col()
                .key("touch-scroll")
                .w_full()
                .h(120.0)
                .scroll(ScrollSpec::default())
                .child(list),
        )
}

#[test]
fn cpu_panel_runtime_forwards_wl_touch_tap_and_scroll_into_rune() {
    let mut rt = CpuPanelRuntime::new(
        "touch-test",
        TouchState::default(),
        touch_view,
        (240.0, 200.0),
        1.0,
    )
    .expect("create touch runtime");
    let _ = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("initial layout");

    // 1. Tap the button via wl_touch Started -> Ended.
    rt.touch(0, TouchPhase::Started, 50.0, 18.0, 100);
    let _ = rt
        .step_frame(0.016, PanelGlassSpec::default())
        .expect("touch down");
    rt.touch(0, TouchPhase::Ended, 50.0, 18.0, 140);
    let _ = rt
        .step_frame(0.016, PanelGlassSpec::default())
        .expect("touch up");
    assert_eq!(
        rt.inspect_state(|s| s.taps),
        1,
        "touch tap must trigger on_press"
    );

    // 2. Vertical drag inside the scroll viewport must pan list items upward.
    let (_, before_row0_y) = rt.runtime().find("row-0").expect("row-0 before scroll");
    rt.touch(1, TouchPhase::Started, 100.0, 140.0, 300);
    let _ = rt
        .step_frame(0.016, PanelGlassSpec::default())
        .expect("drag start");
    for step in 1..=6 {
        let y = 140.0 - (step as f32) * 14.0;
        rt.touch(1, TouchPhase::Moved, 100.0, y, 300 + step * 16);
        let _ = rt
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("drag move");
    }
    rt.touch(1, TouchPhase::Ended, 100.0, 56.0, 420);
    let _ = rt
        .step_frame(0.016, PanelGlassSpec::default())
        .expect("drag end");
    let (_, after_row0_y) = rt.runtime().find("row-0").expect("row-0 after scroll");
    assert!(
        after_row0_y < before_row0_y,
        "vertical touch pan must scroll list content upward (before={before_row0_y}, after={after_row0_y})"
    );
}

fn overlay_view(_state: &TestState, _cx: &mut Cx<TestState>) -> El {
    let btn_a = el()
        .key("btn-a")
        .w(40.0)
        .h(40.0)
        .fill(Color::TRANSPARENT)
        .hover_fill(Color {
            r: 0.2,
            g: 0.5,
            b: 0.9,
            a: 0.4,
        })
        .on_press(|s: &mut TestState| s.clicks += 1);
    let btn_b = el()
        .key("btn-b")
        .w(40.0)
        .h(40.0)
        .fill(Color::TRANSPARENT)
        .hover_fill(Color {
            r: 0.9,
            g: 0.2,
            b: 0.2,
            a: 0.4,
        })
        .on_press(|s: &mut TestState| s.clicks += 1);
    let inert_border = el()
        .key("inert-panel-border")
        .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
        .border(1.0, Color::WHITE.alpha(0.2))
        .inert();
    row()
        .key("panel")
        .w_full()
        .h_full()
        .gap(8.0)
        .child(btn_a)
        .child(btn_b)
        .child(inert_border)
}

#[test]
fn pointer_move_under_inert_overlay_marks_dirty_between_interactive_buttons() {
    let mut rt = CpuPanelRuntime::new(
        "inert-hover-test",
        TestState::default(),
        overlay_view,
        (160.0, 60.0),
        1.0,
    )
    .expect("create runtime");
    let _ = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("initial frame");
    assert!(!rt.needs_frame());

    let (ax, ay) = rt.runtime().find("btn-a").expect("btn-a");
    let (bx, by) = rt.runtime().find("btn-b").expect("btn-b");

    rt.pointer_move(ax, ay);
    assert!(rt.needs_frame(), "hovering btn-a must mark runtime dirty");
    let _ = rt
        .step_frame(0.1, PanelGlassSpec::default())
        .expect("hover btn-a");
    rt.runtime_mut().settle_all();
    let _ = rt
        .step_frame(0.1, PanelGlassSpec::default())
        .expect("settle btn-a");

    // Moving directly to btn-b underneath the `.inert()` border overlay must still mark dirty.
    rt.pointer_move(bx, by);
    assert!(
        rt.needs_frame(),
        "moving from btn-a to btn-b beneath an inert overlay must mark runtime dirty"
    );
}

#[test]
fn cpu_panel_runtime_starts_compact_and_compacts_grown_ring_on_hide() {
    let mut rt = CpuPanelRuntime::new(
        "compact-test",
        TestState {
            label: "Compact Ring".to_owned(),
            clicks: 0,
            queued_actions: Vec::new(),
        },
        test_view,
        (320.0, 48.0),
        1.0,
    )
    .expect("create compact runtime");
    let compact_layout = *rt.ring_layout();
    assert_eq!(compact_layout.max_instances(), COMPACT_MAX_INSTANCES);
    assert_eq!(compact_layout.atlas_max_height(), COMPACT_ATLAS_HEIGHT);
    assert_eq!(compact_layout.image_region_bytes(), 0);
    assert!(rt.take_ring_reattach());

    let meta1 = rt
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("initial frame")
        .expect("commits");
    assert!(rt.max_seen_atlas_row() > 0);
    assert!(meta1.instance_count > 0);

    let grown_layout = RingLayout::with_image_region(2048, ATLAS_SIZE, ATLAS_SIZE, 1024 * 1024)
        .expect("grown layout");
    let mut grown = CpuPanelRuntime::with_ring_layout(
        "grown-test",
        TestState {
            label: "Grown Ring".to_owned(),
            clicks: 0,
            queued_actions: Vec::new(),
        },
        test_view,
        (320.0, 48.0),
        1.0,
        grown_layout,
    )
    .expect("create grown runtime");
    assert!(grown.take_ring_reattach());
    let grown_bytes = grown.ring_byte_size();
    assert!(grown_bytes > rt.ring_byte_size());

    let _ = grown
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("grown frame")
        .expect("grown commits");
    let grown_max_row = grown.max_seen_atlas_row();
    assert!(grown_max_row > 0);

    assert!(grown.compact_hidden_buffers().expect("compact"));
    assert!(grown.ring_byte_size() < grown_bytes);
    assert_eq!(grown.ring_layout().max_instances(), COMPACT_MAX_INSTANCES);
    assert_eq!(grown.ring_layout().atlas_max_height(), COMPACT_ATLAS_HEIGHT);
    assert_eq!(grown.ring_layout().image_region_bytes(), 0);
    assert!(grown.take_ring_reattach());
    // Calling compact again when already compact is a no-op.
    assert!(!grown.compact_hidden_buffers().expect("idempotent compact"));

    let meta_after = grown
        .step_frame(0.0, PanelGlassSpec::default())
        .expect("re-open frame")
        .expect("re-open commits");
    assert_eq!(meta_after.atlas_dirty_y_start, 0);
    assert_eq!(meta_after.atlas_dirty_y_end, grown_max_row);
    assert!(meta_after.instance_count > 0);
}

fn passive_and_button_view(_state: &TestState, _cx: &mut Cx<TestState>) -> El {
    row()
        .key("panel")
        .w_full()
        .h_full()
        .child(el().key("passive-a").w(50.0).h(40.0).fill(Color::BLACK))
        .child(el().key("passive-b").w(50.0).h(40.0).fill(Color::BLACK))
        .child(
            el().key("interactive-btn")
                .w(50.0)
                .h(40.0)
                .fill(Color::TRANSPARENT)
                .hover_fill(Color::WHITE.alpha(0.2))
                .on_press(|s: &mut TestState| s.clicks += 1),
        )
}

#[test]
fn pointer_move_across_passive_elements_does_not_mark_dirty_and_noop_step_elides_commit() {
    let glass = PanelGlassSpec::default();
    let mut rt = CpuPanelRuntime::new(
        "passive-noop-test",
        TestState::default(),
        passive_and_button_view,
        (160.0, 40.0),
        1.0,
    )
    .expect("create runtime");
    let first = rt
        .step_frame(0.0, glass)
        .expect("initial frame")
        .expect("initial commit");
    let mut settle = 0;
    while rt.needs_frame() && settle < 32 {
        let _ = rt.step_frame(1.0 / 60.0, glass).expect("settle");
        settle += 1;
    }
    let settled_seq = rt.frame_seq();
    assert!(settled_seq >= first.frame_seq);

    let (ax, ay) = rt.runtime().find("passive-a").expect("passive-a");
    let (bx, by) = rt.runtime().find("passive-b").expect("passive-b");
    rt.pointer_move(ax, ay);
    assert!(
        rt.step_frame(1.0 / 60.0, glass)
            .expect("passive-a step")
            .is_none(),
        "hovering a passive element must elide memfd commit"
    );
    rt.pointer_move(bx, by);
    assert!(
        rt.step_frame(1.0 / 60.0, glass)
            .expect("passive-b step")
            .is_none(),
        "crossing between passive elements must elide memfd commit"
    );
    assert_eq!(rt.frame_seq(), settled_seq);

    rt.mark_dirty();
    assert!(
        rt.step_frame(1.0 / 60.0, glass)
            .expect("noop dirty step")
            .is_none(),
        "unchanged instances, atlases, and glass must elide memfd commit"
    );
    assert_eq!(rt.frame_seq(), settled_seq);

    let (btn_x, btn_y) = rt
        .runtime()
        .find("interactive-btn")
        .expect("interactive-btn");
    rt.pointer_move(btn_x, btn_y);
    assert!(rt.needs_frame(), "entering interactive button marks dirty");
    let hovered = rt
        .step_frame(1.0 / 60.0, glass)
        .expect("hover step")
        .expect("hover fill change commits");
    assert!(hovered.frame_seq > settled_seq);
}

fn help_only_view(_state: &TestState, _cx: &mut Cx<TestState>) -> El {
    row()
        .key("panel")
        .w_full()
        .h_full()
        .child(el().key("empty").w(60.0).h(40.0).fill(Color::BLACK))
        .child(
            el().key("help-target")
                .w(60.0)
                .h(40.0)
                .fill(Color::BLACK)
                .help("Truncated identity"),
        )
}

#[test]
fn force_resync_clears_image_flag_on_image_free_panel_and_help_hover_marks_dirty() {
    let glass = PanelGlassSpec::default();
    let mut rt = CpuPanelRuntime::new(
        "resync-and-help-test",
        TestState::default(),
        help_only_view,
        (160.0, 40.0),
        1.0,
    )
    .expect("create runtime");
    let _ = rt.step_frame(0.0, glass).expect("initial");
    rt.force_full_atlas_resync();
    assert!(rt.step_frame(0.0, glass).expect("resync").is_some());
    assert!(
        !rt.needs_frame(),
        "image-free panel must settle to !needs_frame() after force_full_atlas_resync"
    );

    let (hx, hy) = rt.runtime().find("help-target").expect("help-target");
    rt.pointer_move(hx, hy);
    assert!(
        rt.needs_frame(),
        "entering a non-interactive .help(...) region must mark dirty"
    );
}

fn scrollable_spatial_opt_out_view(_state: &TestState, _cx: &mut Cx<TestState>) -> El {
    let mut list = col().w_full().gap(4.0);
    for idx in 0..24 {
        list = list.child(
            el().w_full()
                .h(32.0)
                .fill(Color {
                    r: 0.18,
                    g: 0.22,
                    b: 0.30,
                    a: 1.0,
                })
                .child(text(format!("Row {idx}")).color(Color::WHITE)),
        );
    }
    el().w_full()
        .h_full()
        .fill(Color {
            r: 0.08,
            g: 0.10,
            b: 0.14,
            a: 1.0,
        })
        .child(
            col()
                .key("scroll-viewport")
                .w_full()
                .h(120.0)
                .scroll(ScrollSpec::default())
                .child(list),
        )
}

#[test]
fn cpu_panel_runtime_opts_out_of_spatial_nodes_for_scrollable_content() {
    let glass = PanelGlassSpec::default();
    let mut rt = CpuPanelRuntime::new(
        "spatial-opt-out-test",
        TestState::default(),
        scrollable_spatial_opt_out_view,
        (240.0, 120.0),
        1.0,
    )
    .expect("create runtime");

    let meta = rt
        .step_frame(0.0, glass)
        .expect("step initial frame")
        .expect("initial frame commits");
    assert!(meta.instance_count > 0);
    assert!(
        rt.instances().iter().all(|inst| inst.spatial_id() == 0),
        "CpuPanelRuntime must disable SpatialNode emission so all instances stay self-contained"
    );
}

#[test]
fn hidden_panel_cancels_active_inputs_and_drops_interactive_events() {
    let spec = SurfaceSpec::bar("bar:hidden-input", BarEdge::Top, 48.0);
    let mut panel = RunePanelComponent::new(spec, TestState::default(), test_view)
        .expect("create panel")
        .with_on_key(|s, ev, _tx| {
            if ev.key == Key::Escape {
                s.queued_actions.push(ShellAction::HideLauncher);
                true
            } else {
                false
            }
        })
        .with_on_action_drain(|s, disp| {
            for action in s.queued_actions.drain(..) {
                disp.dispatch(action);
            }
        });
    let (tx, rx) = mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    panel.set_viewport((400.0, 48.0), 1.0);
    panel.set_visible(true);
    let _ = panel.step_frame(0.0, &dispatcher).expect("initial frame");

    panel.on_pointer_move(40.0, 20.0);
    panel.on_pointer_button(40.0, 20.0, PointerButton::Primary, true);
    panel.on_keyboard_enter();
    assert!(panel.cpu_runtime().runtime().pressing());
    assert!(panel.cpu_runtime().last_hover.is_some());

    panel.set_visible(false);
    assert!(!panel.cpu_runtime().runtime().pressing());
    assert!(panel.cpu_runtime().last_hover.is_none());

    panel.on_pointer_button(40.0, 20.0, PointerButton::Primary, false);
    panel.on_pointer_move(40.0, 20.0);
    panel.on_pointer_scroll(40.0, 20.0, 0.0, 10.0);
    panel.on_touch(1, TouchPhase::Started, 40.0, 20.0, 1);
    panel.on_ime_preedit(Some("hi".to_owned()), 0, 2);
    panel.on_ime_commit("hi".to_owned());
    panel.on_ime_delete_surrounding(1, 0);
    assert!(!panel.on_key(KeyEvent::from(Key::Escape), true, false, &dispatcher));
    let _ = panel.step_frame(0.016, &dispatcher).expect("hidden step");
    assert_eq!(panel.cpu_runtime_mut().inspect_state(|s| s.clicks), 0);
    assert!(rx.try_recv().is_err());

    assert!(!panel.on_key(KeyEvent::from(Key::Escape), false, false, &dispatcher));
}
