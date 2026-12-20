// SPDX-License-Identifier: MIT

mod atlas;

use ash::vk;
use kylver_core::Rect;
use kylver_gpu::{
    ATLAS_PAGE_MAX_HEIGHT, ATLAS_START_ROWS, BlurPassStats, CLIENT_FORMAT_TABLE, CaptureCropRect,
    MirrorAtlas, ShmPixelFormat, aligned_bytes_per_row, compute_scissor_rect,
    copy_packed_pixels_to_strided, fourcc_to_client_format, validate_scanout_modifier_props,
    vk_format_to_client_format, wgpu_format_to_client_format, wgpu_format_to_fourcc,
};
use kylver_protocol::shm_ring::{RingLayout, ShmRingReader, ShmRingWriter};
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

fn scissored_blur_stats((sw, sh): (u32, u32), (ow, oh): (u32, u32)) -> BlurPassStats {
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
                app.err = app
                    .sync_atlas(atlas::Update {
                        rows: y0..y1,
                        declared_height,
                        tag,
                    })
                    .err();
            }
            GpuPureAction::ConsumeDirty => app.err = app.consume_dirty().err(),
            GpuPureAction::InvalidateAtlas => app.invalidate_atlas(),
            GpuPureAction::ResetAtlas => app.reset_atlas(),
            GpuPureAction::CheckFormatTable => app.err = check_formats().err(),
            GpuPureAction::CheckCropAndStride {
                src_w,
                src_h,
                x,
                y,
                w,
                h,
                stride,
            } => {
                let input = CropInput { x, y, w, h };
                app.err = check_crop(input, (src_w, src_h), stride).err();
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
                app.err = check_scissor(rect, halo, (ow, oh)).err();
            }
            GpuPureAction::CheckModifierProps {
                modifier,
                planes,
                disjoint,
                has_color,
                has_disjoint,
                driver_planes,
            } => {
                let driver = DriverModifier {
                    has_color,
                    has_disjoint,
                    driver_planes,
                };
                app.err = driver.check(modifier, planes, disjoint).err();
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

fn check_formats() -> Result<(), (String, String)> {
    for &entry in CLIENT_FORMAT_TABLE {
        if fourcc_to_client_format(entry.fourcc) != Some(entry) {
            return Err((
                "fourcc-roundtrip".to_owned(),
                format!("fourcc lookup failed for {entry:?}"),
            ));
        }
        if vk_format_to_client_format(entry.vk_format, entry.is_opaque) != Some(entry) {
            return Err((
                "vk-format-roundtrip".to_owned(),
                format!("vk_format lookup failed for {entry:?}"),
            ));
        }
        let Some(wgpu_fourcc) = wgpu_format_to_fourcc(entry.wgpu_format, entry.is_opaque) else {
            return Err((
                "wgpu-to-fourcc".to_owned(),
                format!("wgpu_format_to_fourcc returned None for {entry:?}"),
            ));
        };
        if wgpu_format_to_client_format(entry.wgpu_format, entry.is_opaque)
            != fourcc_to_client_format(wgpu_fourcc)
        {
            return Err((
                "wgpu-client-consistent".to_owned(),
                format!("wgpu_format_to_client_format mismatch for {entry:?}"),
            ));
        }
    }
    check_shm_formats()
}

fn check_shm_formats() -> Result<(), (String, String)> {
    for shm in [
        ShmPixelFormat::Argb8888,
        ShmPixelFormat::Xrgb8888,
        ShmPixelFormat::Abgr8888,
        ShmPixelFormat::Xbgr8888,
    ] {
        let f = shm.to_fourcc();
        let code_mismatch = ShmPixelFormat::from_fourcc(f) != Some(shm)
            || ShmPixelFormat::from_wl_shm_code(f) != Some(shm);
        if code_mismatch || Some(shm.to_client_format()) != fourcc_to_client_format(f) {
            return Err((
                "shm-format-roundtrip".to_owned(),
                format!("SHM format roundtrip failed for {shm:?}"),
            ));
        }
    }
    Ok(())
}

// The oracle must not inherit any normalization by CaptureCropRect::new.
struct CropInput {
    x: u32,
    y: u32,
    w: u32,
    h: u32,
}

fn crop_fits(input: &CropInput, (src_w, src_h): (u32, u32)) -> bool {
    let CropInput { x, y, w, h } = *input;
    src_w > 0
        && src_h > 0
        && w > 0
        && h > 0
        && x.checked_add(w).is_some_and(|ex| ex <= src_w)
        && y.checked_add(h).is_some_and(|ey| ey <= src_h)
}

fn check_crop(
    input: CropInput,
    (src_w, src_h): (u32, u32),
    stride: u32,
) -> Result<(), (String, String)> {
    let CropInput { x, y, w, h } = input;
    let crop = CaptureCropRect::new(x, y, w, h);
    let val_ok = crop.validate((src_w, src_h)).is_ok();
    let expected_ok = crop_fits(&input, (src_w, src_h));
    if val_ok != expected_ok {
        return Err((
            "crop-validate".to_owned(),
            format!("crop {crop:?} validate(({src_w},{src_h})) = {val_ok}, expected {expected_ok}"),
        ));
    }
    check_alignment(w)?;
    if w <= 32 && h <= 32 {
        check_copy(&input, stride)?;
    }
    Ok(())
}

fn check_alignment(w: u32) -> Result<(), (String, String)> {
    let Ok(aligned) = aligned_bytes_per_row(w) else {
        return Ok(());
    };
    let misaligned = aligned == 0 || aligned % wgpu::COPY_BYTES_PER_ROW_ALIGNMENT != 0;
    if misaligned || aligned < w * 4 {
        return Err((
            "aligned-row".to_owned(),
            format!("aligned_bytes_per_row({w}) = {aligned}"),
        ));
    }
    Ok(())
}

fn valid_stride(input: &CropInput, stride: u32) -> bool {
    input.w > 0 && input.h > 0 && stride >= input.w * 4
}

fn check_copy(input: &CropInput, stride: u32) -> Result<(), (String, String)> {
    let CropInput { w, h, .. } = *input;
    let src = vec![0xABu8; (w as usize) * (h as usize) * 4];
    let mut dst = vec![0u8; 4096];
    let res = copy_packed_pixels_to_strided(&src, w, h, &mut dst, stride);
    let need_dst = if valid_stride(input, stride) {
        ((h as usize) - 1) * (stride as usize) + (w as usize) * 4
    } else {
        usize::MAX
    };
    let copy_expected = valid_stride(input, stride) && dst.len() >= need_dst;
    if res.is_ok() != copy_expected {
        return Err((
            "copy-strided-validation".to_owned(),
            format!(
                "copy_packed_pixels_to_strided(w={w},h={h},stride={stride}) ok={} expected={copy_expected}",
                res.is_ok()
            ),
        ));
    }
    Ok(())
}

fn check_scissor(rect: Rect, halo: u32, (ow, oh): (u32, u32)) -> Result<(), (String, String)> {
    if let Some([sx, sy, sw, sh]) = compute_scissor_rect(rect, halo, ow, oh) {
        let empty = sw == 0 || sh == 0;
        if empty || exceeds_output([sx, sy, sw, sh], (ow, oh)) {
            return Err((
                "scissor-in-bounds".to_owned(),
                format!("scissor [{sx},{sy},{sw},{sh}] out of bounds for {ow}x{oh}"),
            ));
        }
        let mut stats = scissored_blur_stats((sw, sh), (ow, oh));
        let r = stats.blur_coverage_ratio();
        if !r.is_finite() || r < 0.0 {
            return Err((
                "blur-ratio-finite".to_owned(),
                format!("blur_coverage_ratio()={r}"),
            ));
        }
        stats.accumulate(BlurPassStats::default());
    }
    Ok(())
}

fn exceeds_output([sx, sy, sw, sh]: [u32; 4], (ow, oh): (u32, u32)) -> bool {
    u64::from(sx) + u64::from(sw) > u64::from(ow) || u64::from(sy) + u64::from(sh) > u64::from(oh)
}

struct DriverModifier {
    has_color: bool,
    has_disjoint: bool,
    driver_planes: u32,
}

impl DriverModifier {
    fn check(self, modifier: u64, planes: usize, disjoint: bool) -> Result<(), (String, String)> {
        let Self {
            has_color,
            has_disjoint,
            driver_planes,
        } = self;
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
            return Err((
                "modifier-props-spec".to_owned(),
                format!(
                    "validate_scanout_modifier_props ok={} expected={expected}",
                    res.is_ok()
                ),
            ));
        }
        Ok(())
    }
}

fn atlas_choices() -> Vec<Choice<GpuPureAction>> {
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
    out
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
        let mut out = atlas_choices();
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
