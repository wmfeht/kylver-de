use ash::vk;
use kylver_core::Rect;
use kylver_gpu::{
    ATLAS_PAGE_MAX_HEIGHT, ATLAS_PAGE_WIDTH, ATLAS_START_ROWS, BlurPassStats, CLIENT_FORMAT_TABLE,
    CaptureCropRect, MirrorAtlas, ShmPixelFormat, aligned_bytes_per_row, compute_scissor_rect,
    copy_packed_pixels_to_strided, fourcc_to_client_format, validate_scanout_modifier_props,
    vk_format_to_client_format, wgpu_format_to_client_format, wgpu_format_to_fourcc,
};
use kylver_protocol::shm_ring::{
    FrameCommitMeta, PanelGlassSpec, RingLayout, ShmRingReader, ShmRingWriter,
};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum GpuPureAction {
    /// Writes a tagged pattern into rows `y0..y1` of the SHM ring and syncs MirrorAtlas.
    SyncAtlas {
        y0: u32,
        y1: u32,
        declared_height: u32,
        tag: u8,
    },
    /// Simulates Rune Renderer::prepare consuming dirty rows (clears `atlas.dirty`).
    ConsumeDirty,
    InvalidateAtlas,
    ResetAtlas,
    CheckFormatTable,
    CheckCropAndStride {
        src_w: u32,
        src_h: u32,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        stride: u32,
    },
    CheckScissorAndBlurStats {
        rx: Option<f32>,
        ry: f32,
        rw: f32,
        rh: f32,
        halo: u32,
        ow: u32,
        oh: u32,
    },
    CheckModifierProps {
        modifier: u64,
        planes: usize,
        disjoint: bool,
        has_color: bool,
        has_disjoint: bool,
        driver_planes: u32,
    },
}

pub struct GpuPureApp {
    pub writer: ShmRingWriter,
    pub reader: ShmRingReader,
    pub mirror: MirrorAtlas,
    pub ring_width: u32,
    /// Ground truth row bytes: `row_tags[y]` holds the expected byte written across `0..ring_width` on row `y`.
    pub row_tags: Vec<u8>,
    /// Ground truth of what the simulated GPU texture currently holds per row (cleared on growth/invalidate).
    pub gpu_tex_height: u32,
    pub gpu_row_tags: Vec<u8>,
    pub frame_seq: u32,
    pub err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct GpuPureSnap {
    pub gpu_atlas_height: u32,
    pub max_seen_row: u32,
    pub dirty: Option<(u32, u32)>,
}

pub struct GpuPureHost;

fn scissored_blur_stats(sw: u32, sh: u32, ow: u32, oh: u32) -> BlurPassStats {
    BlurPassStats {
        blur_passes_executed: 2,
        shadow_passes_executed: 1,
        total_blur_pixels: u64::from(sw) * u64::from(sh),
        output_pixels: u64::from(ow) * u64::from(oh),
        ..BlurPassStats::default()
    }
}

impl Host for GpuPureHost {
    type App = GpuPureApp;
    type Action = GpuPureAction;
    type Reply = ();
    type Snap = GpuPureSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<GpuPureApp, Failure> {
        let ring_width = 512_u32;
        let layout = RingLayout::new(16, ring_width, ATLAS_PAGE_MAX_HEIGHT)
            .map_err(|e| Failure::assert("ring-layout", format!("RingLayout::new: {e}")))?;
        let writer = ShmRingWriter::create("tear-gpu-pure", layout)
            .map_err(|e| Failure::assert("ring-writer", format!("ShmRingWriter::create: {e}")))?;
        let fd = writer
            .try_clone_fd()
            .map_err(|e| Failure::assert("ring-fd", format!("try_clone_fd: {e}")))?;
        let reader = ShmRingReader::from_fd(fd, layout.total_byte_size())
            .map_err(|e| Failure::assert("ring-reader", format!("from_fd: {e}")))?;
        Ok(GpuPureApp {
            writer,
            reader,
            mirror: MirrorAtlas::new(),
            ring_width,
            row_tags: vec![0u8; ATLAS_PAGE_MAX_HEIGHT as usize],
            gpu_tex_height: ATLAS_START_ROWS,
            gpu_row_tags: vec![0u8; ATLAS_START_ROWS as usize],
            frame_seq: 1,
            err: None,
        })
    }

    fn act(
        &self,
        app: &mut GpuPureApp,
        action: GpuPureAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.err = None;
        match action {
            GpuPureAction::SyncAtlas {
                y0,
                y1,
                declared_height,
                tag,
            } => {
                let slot_idx = 0usize;
                if y0 < y1 && y1 <= ATLAS_PAGE_MAX_HEIGHT {
                    let row_count = (y1 - y0) as usize;
                    let bytes = vec![tag; row_count * (app.ring_width as usize)];
                    if let Err(e) = app.writer.write_slot_atlas_rows(slot_idx, y0, y1, &bytes) {
                        app.err = Some(("write-atlas".to_owned(), format!("{e}")));
                        return Ok(());
                    }
                }
                let commit = FrameCommitMeta {
                    slot_idx: slot_idx as u32,
                    frame_seq: app.frame_seq,
                    instance_count: 0,
                    atlas_width: app.ring_width,
                    atlas_height: declared_height,
                    atlas_dirty_y_start: y0,
                    atlas_dirty_y_end: y1,
                    glass: PanelGlassSpec::default(),
                    wants_next_frame: false,
                };
                app.frame_seq = app.frame_seq.wrapping_add(1).max(1);

                let prev_gpu_h = app.mirror.gpu_atlas_height();
                let res = app.mirror.sync_from_ring(&app.reader, &commit);
                let valid =
                    y0 <= y1 && y1 <= declared_height && declared_height <= ATLAS_PAGE_MAX_HEIGHT;
                match (res, valid) {
                    (Ok(has_dirty), true) => {
                        if y0 < y1 {
                            for y in y0..y1 {
                                app.row_tags[y as usize] = tag;
                            }
                        }
                        if has_dirty != app.mirror.atlas().dirty.is_some() {
                            app.err = Some((
                                "sync-return-matches-dirty".to_owned(),
                                format!(
                                    "sync_from_ring returned {has_dirty} but atlas.dirty={:?}",
                                    app.mirror.atlas().dirty
                                ),
                            ));
                            return Ok(());
                        }
                        // Verify CPU mirror backing buffer matches ground-truth tags for every seen row.
                        let max_seen = app.mirror.max_seen_row();
                        let data = &app.mirror.atlas().data;
                        for y in 0..max_seen {
                            let row_start = (y as usize) * (ATLAS_PAGE_WIDTH as usize);
                            if row_start + (app.ring_width as usize) > data.len() {
                                app.err = Some((
                                    "backing-buffer-large-enough".to_owned(),
                                    format!("row {y} exceeds atlas.data.len()={}", data.len()),
                                ));
                                return Ok(());
                            }
                            let expected_tag = app.row_tags[y as usize];
                            if data[row_start] != expected_tag
                                || data[row_start + (app.ring_width as usize) - 1] != expected_tag
                            {
                                app.err = Some((
                                    "cpu-mirror-data-matches".to_owned(),
                                    format!(
                                        "row {y}: expected tag {expected_tag}, got first={} last={}",
                                        data[row_start],
                                        data[row_start + (app.ring_width as usize) - 1]
                                    ),
                                ));
                                return Ok(());
                            }
                        }
                        // Verify dirty range fits within backing buffer and gpu_atlas_height.
                        if let Some((d0, d1)) = app.mirror.atlas().dirty {
                            if d0 >= d1 || d1 > app.mirror.gpu_atlas_height() {
                                app.err = Some((
                                    "dirty-range-valid".to_owned(),
                                    format!(
                                        "invalid dirty=({d0},{d1}) with gpu_atlas_height={}",
                                        app.mirror.gpu_atlas_height()
                                    ),
                                ));
                                return Ok(());
                            }
                            let needed_bytes = (d1 as usize) * (ATLAS_PAGE_WIDTH as usize);
                            if needed_bytes > data.len() {
                                app.err = Some((
                                    "dirty-fits-backing".to_owned(),
                                    format!(
                                        "dirty end {d1} needs {needed_bytes} bytes, backing has {}",
                                        data.len()
                                    ),
                                ));
                                return Ok(());
                            }
                        }
                        // If gpu_atlas_height grew, dirty MUST start at 0 and cover at least 0..max_seen_row!
                        if app.mirror.gpu_atlas_height() > prev_gpu_h {
                            match app.mirror.atlas().dirty {
                                Some((0, end)) if end >= max_seen && end > prev_gpu_h => {}
                                other => {
                                    app.err = Some((
                                        "growth-widens-dirty".to_owned(),
                                        format!(
                                            "gpu height grew {prev_gpu_h}->{} (max_seen={max_seen}) but dirty={other:?}",
                                            app.mirror.gpu_atlas_height()
                                        ),
                                    ));
                                }
                            }
                        }
                    }
                    (Err(_), false) => {}
                    (Ok(_), false) => {
                        app.err = Some((
                            "reject-invalid-commit".to_owned(),
                            format!(
                                "accepted invalid commit y0={y0} y1={y1} declared_height={declared_height}"
                            ),
                        ));
                    }
                    (Err(e), true) => {
                        app.err = Some((
                            "accept-valid-commit".to_owned(),
                            format!(
                                "rejected valid commit y0={y0} y1={y1} declared_height={declared_height}: {e}"
                            ),
                        ));
                    }
                }
            }
            GpuPureAction::ConsumeDirty => {
                // Simulate Rune's Renderer::prepare uploading dirty rows to GPU texture!
                if let Some((d0, d1)) = app.mirror.atlas_mut().dirty.take() {
                    if d1 > app.gpu_tex_height {
                        let new_h = d1
                            .next_power_of_two()
                            .clamp(ATLAS_START_ROWS, ATLAS_PAGE_MAX_HEIGHT);
                        app.gpu_tex_height = new_h;
                        app.gpu_row_tags = vec![0u8; new_h as usize];
                    }
                    let data = &app.mirror.atlas().data;
                    for y in d0..d1 {
                        let row_start = (y as usize) * (ATLAS_PAGE_WIDTH as usize);
                        app.gpu_row_tags[y as usize] = data[row_start];
                    }
                    // After consuming dirty, simulated GPU texture MUST match ground-truth for every row 0..max_seen_row!
                    for y in 0..app.mirror.max_seen_row() {
                        let expected = app.row_tags[y as usize];
                        let actual = app.gpu_row_tags.get(y as usize).copied().unwrap_or(0);
                        if actual != expected {
                            app.err = Some((
                                "gpu-texture-matches-truth".to_owned(),
                                format!(
                                    "after ConsumeDirty(d0={d0},d1={d1}): GPU row {y} has tag {actual}, expected {expected} (gpu_tex_height={}, mirror_gpu_h={})",
                                    app.gpu_tex_height,
                                    app.mirror.gpu_atlas_height()
                                ),
                            ));
                            return Ok(());
                        }
                    }
                }
            }
            GpuPureAction::InvalidateAtlas => {
                app.mirror.invalidate();
                // Simulate GPU_LOST: GPU texture resets to empty ATLAS_START_ROWS!
                app.gpu_tex_height = ATLAS_START_ROWS;
                app.gpu_row_tags = vec![0u8; ATLAS_START_ROWS as usize];
            }
            GpuPureAction::ResetAtlas => {
                app.mirror.reset();
                app.row_tags.fill(0);
                app.gpu_tex_height = ATLAS_START_ROWS;
                app.gpu_row_tags = vec![0u8; ATLAS_START_ROWS as usize];
            }
            GpuPureAction::CheckFormatTable => {
                for &entry in CLIENT_FORMAT_TABLE {
                    if fourcc_to_client_format(entry.fourcc) != Some(entry) {
                        app.err = Some((
                            "fourcc-roundtrip".to_owned(),
                            format!("fourcc lookup failed for {entry:?}"),
                        ));
                        return Ok(());
                    }
                    if vk_format_to_client_format(entry.vk_format, entry.is_opaque) != Some(entry) {
                        app.err = Some((
                            "vk-format-roundtrip".to_owned(),
                            format!("vk_format lookup failed for {entry:?}"),
                        ));
                        return Ok(());
                    }
                    let Some(wgpu_fourcc) =
                        wgpu_format_to_fourcc(entry.wgpu_format, entry.is_opaque)
                    else {
                        app.err = Some((
                            "wgpu-to-fourcc".to_owned(),
                            format!("wgpu_format_to_fourcc returned None for {entry:?}"),
                        ));
                        return Ok(());
                    };
                    if wgpu_format_to_client_format(entry.wgpu_format, entry.is_opaque)
                        != fourcc_to_client_format(wgpu_fourcc)
                    {
                        app.err = Some((
                            "wgpu-client-consistent".to_owned(),
                            format!("wgpu_format_to_client_format mismatch for {entry:?}"),
                        ));
                        return Ok(());
                    }
                }
                for shm in [
                    ShmPixelFormat::Argb8888,
                    ShmPixelFormat::Xrgb8888,
                    ShmPixelFormat::Abgr8888,
                    ShmPixelFormat::Xbgr8888,
                ] {
                    let f = shm.to_fourcc();
                    if ShmPixelFormat::from_fourcc(f) != Some(shm)
                        || ShmPixelFormat::from_wl_shm_code(f) != Some(shm)
                        || Some(shm.to_client_format()) != fourcc_to_client_format(f)
                    {
                        app.err = Some((
                            "shm-format-roundtrip".to_owned(),
                            format!("SHM format roundtrip failed for {shm:?}"),
                        ));
                        return Ok(());
                    }
                }
            }
            GpuPureAction::CheckCropAndStride {
                src_w,
                src_h,
                x,
                y,
                w,
                h,
                stride,
            } => {
                let crop = CaptureCropRect::new(x, y, w, h);
                let val_ok = crop.validate((src_w, src_h)).is_ok();
                let expected_ok = src_w > 0
                    && src_h > 0
                    && w > 0
                    && h > 0
                    && x.checked_add(w).is_some_and(|ex| ex <= src_w)
                    && y.checked_add(h).is_some_and(|ey| ey <= src_h);
                if val_ok != expected_ok {
                    app.err = Some((
                        "crop-validate".to_owned(),
                        format!(
                            "crop {crop:?} validate(({src_w},{src_h})) = {val_ok}, expected {expected_ok}"
                        ),
                    ));
                    return Ok(());
                }
                if let Ok(aligned) = aligned_bytes_per_row(w) {
                    if aligned == 0
                        || aligned % wgpu::COPY_BYTES_PER_ROW_ALIGNMENT != 0
                        || aligned < w * 4
                    {
                        app.err = Some((
                            "aligned-row".to_owned(),
                            format!("aligned_bytes_per_row({w}) = {aligned}"),
                        ));
                        return Ok(());
                    }
                }
                if w <= 32 && h <= 32 {
                    let src = vec![0xABu8; (w as usize) * (h as usize) * 4];
                    let mut dst = vec![0u8; 4096];
                    let res = copy_packed_pixels_to_strided(&src, w, h, &mut dst, stride);
                    let need_dst = if w > 0 && h > 0 && stride >= w * 4 {
                        ((h as usize) - 1) * (stride as usize) + (w as usize) * 4
                    } else {
                        usize::MAX
                    };
                    let copy_expected = w > 0 && h > 0 && stride >= w * 4 && dst.len() >= need_dst;
                    if res.is_ok() != copy_expected {
                        app.err = Some((
                            "copy-strided-validation".to_owned(),
                            format!(
                                "copy_packed_pixels_to_strided(w={w},h={h},stride={stride}) ok={} expected={copy_expected}",
                                res.is_ok()
                            ),
                        ));
                    }
                }
            }
            GpuPureAction::CheckScissorAndBlurStats {
                rx,
                ry,
                rw,
                rh,
                halo,
                ow,
                oh,
            } => {
                let rect = Rect::new(rx.unwrap_or(f32::NAN), ry, rw, rh);
                if let Some([sx, sy, sw, sh]) = compute_scissor_rect(rect, halo, ow, oh) {
                    if sw == 0
                        || sh == 0
                        || u64::from(sx) + u64::from(sw) > u64::from(ow)
                        || u64::from(sy) + u64::from(sh) > u64::from(oh)
                    {
                        app.err = Some((
                            "scissor-in-bounds".to_owned(),
                            format!("scissor [{sx},{sy},{sw},{sh}] out of bounds for {ow}x{oh}"),
                        ));
                        return Ok(());
                    }
                    let mut stats = scissored_blur_stats(sw, sh, ow, oh);
                    let r = stats.blur_coverage_ratio();
                    if !r.is_finite() || r < 0.0 {
                        app.err = Some((
                            "blur-ratio-finite".to_owned(),
                            format!("blur_coverage_ratio()={r}"),
                        ));
                        return Ok(());
                    }
                    stats.accumulate(BlurPassStats::default());
                }
            }
            GpuPureAction::CheckModifierProps {
                modifier,
                planes,
                disjoint,
                has_color,
                has_disjoint,
                driver_planes,
            } => {
                let mut flags = vk::FormatFeatureFlags::SAMPLED_IMAGE;
                if has_color {
                    flags |= vk::FormatFeatureFlags::COLOR_ATTACHMENT;
                }
                if has_disjoint {
                    flags |= vk::FormatFeatureFlags::DISJOINT;
                }
                let props = [vk::DrmFormatModifierPropertiesEXT {
                    drm_format_modifier: modifier,
                    drm_format_modifier_plane_count: driver_planes,
                    drm_format_modifier_tiling_features: flags,
                }];
                let res = validate_scanout_modifier_props(modifier, planes, disjoint, &props);
                let expected =
                    has_color && planes == (driver_planes as usize) && (!disjoint || has_disjoint);
                if res.is_ok() != expected {
                    app.err = Some((
                        "modifier-props-spec".to_owned(),
                        format!(
                            "validate_scanout_modifier_props ok={} expected={expected}",
                            res.is_ok()
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    fn observe(&self, app: &GpuPureApp, _ctx: &HostCtx) -> Option<GpuPureSnap> {
        Some(GpuPureSnap {
            gpu_atlas_height: app.mirror.gpu_atlas_height(),
            max_seen_row: app.mirror.max_seen_row(),
            dirty: app.mirror.atlas().dirty,
        })
    }
}

pub struct GpuPureTest;

impl Test for GpuPureTest {
    type State = ();
    type Action = GpuPureAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "gpu-pure".to_owned(),
            description: Some(
                "MirrorAtlas growth/invalidation, format_table roundtrips, CaptureCropRect, strided copy, scissor & modifier validation"
                    .to_owned(),
            ),
            max_steps: Some(25),
            bug: None,
            services: None,
            hosts: vec!["gpu".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("gpu", GpuPureHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<GpuPureAction>> {
        let mut out = Vec::new();
        for (y0, y1, dh, tag) in [
            (0, 32, 128, 11),
            (32, 120, 256, 22),
            (240, 300, 512, 33),
            (300, 512, 512, 44),
            (500, 700, 1024, 55),
            (0, 0, 256, 66),
            (0, 0, 512, 77),  // declared_height grows with empty dirty range!
            (0, 0, 1024, 88), // declared_height grows again with empty dirty range!
            (100, 100, 128, 99),
            (200, 100, 256, 1), // invalid: y0 > y1
            (0, 300, 256, 2),   // invalid: y1 > declared_height
            (0, 10, 4096, 3),   // invalid: declared_height > 2048
        ] {
            out.push(
                Choice::exact(GpuPureAction::SyncAtlas {
                    y0,
                    y1,
                    declared_height: dh,
                    tag,
                })
                .weight(2),
            );
        }
        out.push(Choice::exact(GpuPureAction::ConsumeDirty).weight(5));
        out.push(Choice::exact(GpuPureAction::InvalidateAtlas).weight(3));
        out.push(Choice::exact(GpuPureAction::ResetAtlas));
        out.push(Choice::exact(GpuPureAction::CheckFormatTable));

        for (sw, sh, x, y, w, h, stride) in [
            (1920, 1080, 0, 0, 16, 16, 64),
            (1920, 1080, 1900, 1070, 32, 16, 128),
            (1920, 1080, u32::MAX, 0, 1, 1, 4),
            (1920, 1080, 0, 0, 0, 10, 64),
            (1920, 1080, 0, 0, 16, 16, 60),
            (1920, 1080, 0, 0, 16, 16, 256),
            (0, 1080, 0, 0, 1, 1, 4),
        ] {
            out.push(Choice::exact(GpuPureAction::CheckCropAndStride {
                src_w: sw,
                src_h: sh,
                x,
                y,
                w,
                h,
                stride,
            }));
        }

        for (rx, ry, rw, rh, halo, ow, oh) in [
            (Some(10.0), 20.0, 200.0, 100.0, 16, 1920, 1080),
            (Some(-50.0), -50.0, 60.0, 60.0, 32, 1920, 1080),
            (Some(1910.0), 1070.0, 50.0, 50.0, 64, 1920, 1080),
            (None, 0.0, 100.0, 100.0, 8, 1920, 1080),
            (Some(10.0), 10.0, 100.0, 100.0, u32::MAX, 1920, 1080),
            (Some(10.0), 10.0, 0.0, 100.0, 8, 1920, 1080),
            (Some(10.0), 10.0, 100.0, 100.0, 8, 0, 1080),
        ] {
            out.push(Choice::exact(GpuPureAction::CheckScissorAndBlurStats {
                rx,
                ry,
                rw,
                rh,
                halo,
                ow,
                oh,
            }));
        }

        for (planes, disjoint, has_color, has_disjoint, driver_planes) in [
            (1, false, true, false, 1),
            (2, true, true, true, 2),
            (2, true, true, false, 2),
            (1, false, false, false, 1),
            (2, false, true, false, 1),
        ] {
            out.push(Choice::exact(GpuPureAction::CheckModifierProps {
                modifier: 0,
                planes,
                disjoint,
                has_color,
                has_disjoint,
                driver_planes,
            }));
        }

        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: GpuPureAction) -> Result<(), Failure> {
        w.send("gpu", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<GpuPureApp>("gpu");
        if let Some((name, msg)) = &app.err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }
        Ok(())
    }
}
