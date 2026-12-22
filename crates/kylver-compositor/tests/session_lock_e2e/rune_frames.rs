// SPDX-License-Identifier: MIT

//! Rune lock frames and the recycled glyph-atlas regression fixtures.

use std::{
    thread,
    time::{Duration, Instant},
};

use kylver_compositor::state::KylverState;
use kylver_gpu::{MemfdPanelHost, PanelId, PanelRenderOutput, VulkanHostContext};
use kylver_protocol::{
    shm_ring::{FrameCommitMeta, PanelGlassSpec, RingLayout, ShmRingReader, ShmRingWriter},
    wayland::client::kylver_rune_surface_v1::KylverRuneSurfaceV1,
};
use rune::{Color, Cx, El, Env, FontSmoothing, Runtime, TextStyle, col, text, text::ATLAS_SIZE};
use wayland_client::protocol::wl_surface::WlSurface;

use super::{
    render::{Frame, Renderer, Target},
    wayland::{Client, Server},
};

fn solid_rune_view(color: &Color, _: &mut Cx<Color>) -> El {
    col().w_full().h_full().fill(*color)
}

pub(super) fn commit_cyan_lock(
    rune_surface: &KylverRuneSurfaceV1,
    wl_surface: &WlSurface,
    (width, height): (u32, u32),
) -> ShmRingWriter {
    let mut rt = Runtime::new(
        Color {
            r: 0.01,
            g: 0.78,
            b: 0.86,
            a: 1.0,
        },
        solid_rune_view,
        (width as f32, height as f32),
        Env::new(true, 1.0),
    );
    rt.set_font_smoothing(FontSmoothing::Off);
    let _ = rt.frame(0.0);
    let layout = RingLayout::new(512, ATLAS_SIZE, 256).expect("ring layout");
    let writer = ShmRingWriter::create("lock-surface-e2e", layout).expect("create ShmRingWriter");
    let inst_bytes: &[u8] = bytemuck::cast_slice(rt.instances.as_slice());
    let inst_count = writer
        .write_slot_instances(0, inst_bytes)
        .expect("write lock surface instances");
    let atlas_h = u32::try_from(rt.text.atlas.data.len() / (ATLAS_SIZE as usize))
        .expect("atlas height")
        .min(256);
    rune_surface.attach_ring(writer.as_fd(), writer.byte_size_u32());
    rune_surface.commit_frame(
        0, 1, inst_count, 0, 0, ATLAS_SIZE, atlas_h, width, height, 0, 255, 0,
    );
    wl_surface.commit();
    writer
}

fn bar_view(label: &&'static str, _: &mut Cx<&'static str>) -> El {
    let bar = glyph_background(0.05, 0.05, 0.08);
    bar.child(glyph_label(label, 24.0))
}

fn lock_label_view(label: &&'static str, _: &mut Cx<&'static str>) -> El {
    let lock = glyph_background(0.08, 0.11, 0.16);
    lock.center().child(glyph_label(label, 36.0))
}

fn glyph_background(r: f32, g: f32, b: f32) -> El {
    col().w_full().h_full().fill(Color { r, g, b, a: 1.0 })
}

fn glyph_label(label: &'static str, size: f32) -> El {
    text(label)
        .font(TextStyle::new(size, 600.0))
        .color(Color::WHITE)
}

fn glyph_ring(label: &str) -> ShmRingWriter {
    let layout = RingLayout::new(4096, ATLAS_SIZE, ATLAS_SIZE).expect("ring layout");
    ShmRingWriter::create(label, layout).expect("create glyph ring")
}

fn write_dirty_rows(writer: &ShmRingWriter, atlas: &[u8], y0: u32, y1: u32) {
    writer
        .write_slot_atlas_rows(
            0,
            y0,
            y1,
            &atlas[(y0 as usize * ATLAS_SIZE as usize)..(y1 as usize * ATLAS_SIZE as usize)],
        )
        .expect("write slot 0 atlas rows");
}

fn glyph_commit(instance_count: u32, atlas_height: u32, dirty: (u32, u32)) -> FrameCommitMeta {
    FrameCommitMeta {
        slot_idx: 0,
        frame_seq: 1,
        instance_count,
        atlas_dirty_y_start: dirty.0,
        atlas_dirty_y_end: dirty.1,
        atlas_width: ATLAS_SIZE,
        atlas_height,
        glass: PanelGlassSpec::default(),
        wants_next_frame: false,
    }
}

/// Put a StatusBar renderer back into the one-slot pool, leaving stale glyphs
/// that will show through if the next lock frame misses an atlas upload.
pub(super) fn warm_recycled_renderer_with_text(
    panel_host: &mut MemfdPanelHost,
    label: &'static str,
) {
    let mut bar_rt = Runtime::new(label, bar_view, (800.0, 48.0), Env::new(true, 1.0));
    bar_rt.set_font_smoothing(FontSmoothing::Off);
    let _ = bar_rt.frame(0.0);
    let writer = glyph_ring("repro-bar");
    let reader = ShmRingReader::from_fd(writer.try_clone_fd().expect("clone"), writer.byte_size())
        .expect("reader");
    let inst_count = writer
        .write_slot_instances(0, bytemuck::cast_slice(bar_rt.instances.as_slice()))
        .expect("write bar instances");
    let atlas_h = (bar_rt.text.atlas.data.len() / (ATLAS_SIZE as usize)) as u32;
    let (y0, y1) = bar_rt.text.atlas.dirty.take().unwrap_or((0, atlas_h));
    let y1 = y1.min(atlas_h);
    write_dirty_rows(&writer, &bar_rt.text.atlas.data, y0, y1);
    let bar_id = PanelId(1);
    panel_host
        .register_panel(bar_id, "bar:warm", 800, 48)
        .expect("register bar");
    panel_host.attach_ring(bar_id, reader).expect("attach bar");
    let meta = glyph_commit(inst_count, atlas_h, (y0, y1));
    panel_host.ingest_commit(bar_id, &meta).expect("render bar");
    assert!(panel_host.release_panel_renderer(bar_id));
    assert_eq!(panel_host.memory_stats().idle_pooled_renderers, 1);
}

pub(super) struct LockLabel {
    writer: ShmRingWriter,
    first: FrameCommitMeta,
    size: (u32, u32),
}

impl LockLabel {
    pub fn new(size: (u32, u32)) -> Self {
        let mut rt = Runtime::new(
            "LOCKED 09:42",
            lock_label_view,
            (size.0 as f32, size.1 as f32),
            Env::new(true, 1.0),
        );
        rt.set_font_smoothing(FontSmoothing::Off);
        let _ = rt.frame(0.0);
        let writer = glyph_ring("lock-ref-text");
        let inst_bytes: &[u8] = bytemuck::cast_slice(rt.instances.as_slice());
        let inst_count = writer
            .write_slot_instances(0, inst_bytes)
            .expect("write slot 0 instances");
        let _ = writer
            .write_slot_instances(1, inst_bytes)
            .expect("write slot 1 instances");
        let atlas_h = (rt.text.atlas.data.len() / (ATLAS_SIZE as usize)) as u32;
        let (dirty_y0, dirty_y1) = rt.text.atlas.dirty.take().expect("initial dirty rows");
        let dirty_y1 = dirty_y1.min(atlas_h);
        assert!(dirty_y1 > dirty_y0);
        write_dirty_rows(&writer, &rt.text.atlas.data, dirty_y0, dirty_y1);
        Self {
            writer,
            first: glyph_commit(inst_count, atlas_h, (dirty_y0, dirty_y1)),
            size,
        }
    }

    pub fn reference(&self) -> Frame {
        let _gpu_guard = super::render::lock_gpu();
        let ctx = VulkanHostContext::new_headless_fallback().expect("ref VulkanHostContext");
        let mut host = MemfdPanelHost::new_offscreen(ctx);
        let reader = ShmRingReader::from_fd(
            self.writer.try_clone_fd().expect("clone ref fd"),
            self.writer.byte_size(),
        )
        .expect("ref reader");
        let pid = PanelId(99);
        host.register_panel(pid, "ref-lock", self.size.0, self.size.1)
            .expect("register ref");
        host.attach_ring(pid, reader).expect("attach ref");
        host.ingest_commit(pid, &self.first).expect("render ref");
        let rgba = host
            .panel(pid)
            .and_then(|p| p.output())
            .and_then(PanelRenderOutput::as_pixels)
            .expect("ref pixels")
            .to_vec();
        Frame {
            rgba,
            size: self.size,
        }
    }

    pub fn commit_burst(&self, rune: &KylverRuneSurfaceV1, surface: &WlSurface) {
        rune.attach_ring(self.writer.as_fd(), self.writer.byte_size_u32());
        // Both commits precede VSync; only the superseded slot has dirty glyph rows.
        let first = &self.first;
        for (slot, seq, y0, y1) in [
            (0, 1, first.atlas_dirty_y_start, first.atlas_dirty_y_end),
            (1, 2, 0, 0),
        ] {
            rune.commit_frame(
                slot,
                seq,
                first.instance_count,
                y0,
                y1,
                ATLAS_SIZE,
                first.atlas_height,
                self.size.0,
                self.size.1,
                0,
                255,
                0,
            );
        }
        surface.commit();
    }
}

pub(super) fn assert_retained_glyph_rows(state: &KylverState, locker: &Client) {
    let rec = state
        .rune_surfaces
        .surfaces()
        .next()
        .expect("rune surface record");
    assert_eq!(rec.pending_commit.map(|c| c.frame_seq), Some(2));
    assert_eq!(rec.superseded_atlas_commits.len(), 1);
    assert_eq!(rec.superseded_atlas_commits[0].frame_seq, 1);
    assert!(
        locker.events.frame_dones.is_empty(),
        "compositor must not prematurely emit frame_done for retained superseded commit before reading its ring slot, got {:?}",
        locker.events.frame_dones
    );
}

fn initial_atlas_rows(state: &KylverState) -> u32 {
    let pending_commit = state
        .rune_surfaces
        .surfaces()
        .find_map(|rec| rec.pending_commit)
        .expect("lock rune surface must have pending initial commit before first render");
    assert_eq!(
        pending_commit.frame_seq, 1,
        "locker must wait for frame_done before committing frame 2"
    );
    assert!(
        pending_commit.atlas_dirty_y_end > pending_commit.atlas_dirty_y_start,
        "initial lock commit must carry non-empty dirty R8 glyph atlas rows: {pending_commit:?}"
    );
    pending_commit.atlas_dirty_y_end
}

pub(super) fn check_initial_text(server: &mut Server, renderer: &mut Renderer, target: &Target) {
    let state = &mut server.state;
    let expected_atlas_rows = initial_atlas_rows(state);
    let frame = renderer.render(state, target);
    state.rune_surfaces.flush_frame_dones();
    server.display.flush_clients().expect("flush frame_done");

    let lock_panel_id = state
        .rune_surfaces
        .surfaces()
        .next()
        .expect("lock rune surface")
        .id;
    let lock_panel = renderer
        .panels
        .panel(lock_panel_id)
        .expect("lock panel registered on MemfdPanelHost");
    assert!(
        lock_panel.atlas().max_seen_row() >= expected_atlas_rows,
        "lock panel MirrorAtlas must ingest initial glyph rows (expected >= {expected_atlas_rows}, got {})",
        lock_panel.atlas().max_seen_row()
    );
    let hero_clock_lit = frame.bright_pixels(460..820, 180..310, 150);
    assert!(
        hero_clock_lit > 1000,
        "hero clock digits must render bright crisp glyph pixels, got {hero_clock_lit}"
    );
    let power_pills_lit = frame.bright_pixels(440..840, 650..710, 150);
    assert!(
        power_pills_lit > 120,
        "bottom power action pills (Suspend/Reboot/Shutdown) must render visible text/icons, got {power_pills_lit}"
    );
    let top_badge_lit = frame.bright_pixels(1140..1265, 15..70, 140);
    assert!(
        top_badge_lit > 20,
        "top-right XKB status strip must render visible badge text/icon, got {top_badge_lit}"
    );
}

pub(super) fn check_deferred_text(server: &mut Server, renderer: &mut Renderer, target: &Target) {
    let Server { display, state, .. } = server;
    let deadline = Instant::now() + Duration::from_secs(2);
    while Instant::now() < deadline && !state.rune_surfaces.has_pending_commits() {
        display.dispatch_clients(state).expect("dispatch");
        display.flush_clients().expect("flush");
        thread::sleep(Duration::from_millis(10));
    }
    if state.rune_surfaces.has_pending_commits() {
        let frame = renderer.render(state, target);
        state.rune_surfaces.flush_frame_dones();
        display.flush_clients().expect("flush");
        let hero_clock_lit_2 = frame.bright_pixels(460..820, 180..310, 150);
        let power_pills_lit_2 = frame.bright_pixels(440..840, 650..710, 150);
        assert!(
            hero_clock_lit_2 > 1000 && power_pills_lit_2 > 120,
            "deferred follow-up lock frame must keep crisp glyphs (clock={hero_clock_lit_2}, pills={power_pills_lit_2})"
        );
    }
}
