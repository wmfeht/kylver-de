// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use image::{Rgba, RgbaImage};
use kylver_compositor::cursor_theme::{CursorSprite, CursorThemeCache, parse_xcursor_best_frame};
use kylver_compositor::syncobj::{SyncTimelinePoint, SyncobjCommitError, validate_syncobj_commit};
use kylver_compositor::wallpaper::{WallpaperPixels, WallpaperRenderer, fit_rgba_to_output};
use kylver_tokens::WallpaperFit;
use serde::{Deserialize, Serialize};
use smithay::input::pointer::CursorIcon;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use tempfile::TempDir;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum WallpaperMiscAction {
    FitRgba {
        src_w: u32,
        src_h: u32,
        out_w: u32,
        out_h: u32,
        fit: FitKind,
    },
    SyncValidPng {
        which: u8,
        fit: FitKind,
        out_w: u32,
        out_h: u32,
    },
    SyncInvalidPath,
    SyncClear,
    CheckSyncobjCommit {
        has_buffer: bool,
        is_dmabuf: bool,
        same_timeline: bool,
        acq: Option<u64>,
        rel: Option<u64>,
    },
    ParseXcursor(XcursorCase),
    LookupFallbackCursor(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FitKind {
    Cover,
    Contain,
    Stretch,
    Center,
}

impl FitKind {
    fn to_fit(self) -> WallpaperFit {
        match self {
            Self::Cover => WallpaperFit::Cover,
            Self::Contain => WallpaperFit::Contain,
            Self::Stretch => WallpaperFit::Stretch,
            Self::Center => WallpaperFit::Center,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum XcursorCase {
    Empty,
    BadMagic,
    TruncatedToc,
    ValidMinimal,
    ZeroDimImage,
    HugeHotspot,
    BestCorruptFallbackValid,
}

pub struct WallpaperMiscApp {
    pub _tmp: TempDir,
    pub png_paths: [PathBuf; 2],
    pub renderer: WallpaperRenderer,
    pub cursors: CursorThemeCache,
    pub err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct WallpaperMiscSnap {
    pub animating: bool,
    pub layer_count: usize,
}

pub struct WallpaperMiscHost;

fn make_test_xcursor(width: u32, height: u32, xhot: u32, yhot: u32) -> Vec<u8> {
    let mut buf = Vec::new();
    buf.extend_from_slice(b"Xcur");
    buf.extend_from_slice(&16u32.to_le_bytes()); // header len
    buf.extend_from_slice(&0x0001_0000u32.to_le_bytes()); // version
    buf.extend_from_slice(&1u32.to_le_bytes()); // ntoc
    // TOC entry: type, subtype(nominal), pos
    buf.extend_from_slice(&0xfffd_0002u32.to_le_bytes());
    buf.extend_from_slice(&24u32.to_le_bytes());
    buf.extend_from_slice(&28u32.to_le_bytes());
    // Image chunk header (36 bytes): header_len, type, subtype, version, w, h, xhot, yhot, delay
    buf.extend_from_slice(&36u32.to_le_bytes());
    buf.extend_from_slice(&0xfffd_0002u32.to_le_bytes());
    buf.extend_from_slice(&24u32.to_le_bytes());
    buf.extend_from_slice(&1u32.to_le_bytes());
    buf.extend_from_slice(&width.to_le_bytes());
    buf.extend_from_slice(&height.to_le_bytes());
    buf.extend_from_slice(&xhot.to_le_bytes());
    buf.extend_from_slice(&yhot.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    let pixels = (width as usize) * (height as usize) * 4;
    buf.resize(buf.len() + pixels, 0xFF);
    buf
}

impl Host for WallpaperMiscHost {
    type App = WallpaperMiscApp;
    type Action = WallpaperMiscAction;
    type Reply = ();
    type Snap = WallpaperMiscSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<WallpaperMiscApp, Failure> {
        let tmp = tempfile::tempdir()
            .map_err(|e| Failure::assert("tempdir", format!("tempdir failed: {e}")))?;
        let p0 = tmp.path().join("wp0.png");
        let p1 = tmp.path().join("wp1.png");
        let img0 = RgbaImage::from_pixel(16, 12, Rgba([200, 100, 50, 255]));
        let img1 = RgbaImage::from_pixel(12, 16, Rgba([50, 150, 220, 255]));
        img0.save(&p0)
            .map_err(|e| Failure::assert("save-png0", format!("{e}")))?;
        img1.save(&p1)
            .map_err(|e| Failure::assert("save-png1", format!("{e}")))?;
        Ok(WallpaperMiscApp {
            _tmp: tmp,
            png_paths: [p0, p1],
            renderer: WallpaperRenderer::new(),
            cursors: CursorThemeCache::new("nonexistent-theme".to_owned(), 24, Vec::new()),
            err: None,
        })
    }

    fn act(
        &self,
        app: &mut WallpaperMiscApp,
        action: WallpaperMiscAction,
        _ctx: &HostCtx,
    ) -> Result<(), Failure> {
        app.err = None;
        match action {
            WallpaperMiscAction::FitRgba {
                src_w,
                src_h,
                out_w,
                out_h,
                fit,
            } => Self::check_fit(app, (src_w, src_h), (out_w, out_h), fit),
            WallpaperMiscAction::SyncValidPng {
                which,
                fit,
                out_w,
                out_h,
            } => {
                Self::sync_png(app, which, fit, (out_w, out_h));
            }
            WallpaperMiscAction::SyncInvalidPath => {
                let _ = app.renderer.sync(
                    Some("/nonexistent/kylver-wallpaper.png"),
                    WallpaperFit::Cover,
                    64,
                    64,
                    [0, 0, 0, 255],
                );
            }
            WallpaperMiscAction::SyncClear => {
                let _ = app
                    .renderer
                    .sync(None, WallpaperFit::Cover, 64, 64, [0, 0, 0, 255]);
            }
            WallpaperMiscAction::CheckSyncobjCommit {
                has_buffer,
                is_dmabuf,
                same_timeline,
                acq,
                rel,
            } => {
                let acq_pt = acq.map(|point| SyncTimelinePoint {
                    timeline_id: 1,
                    point,
                });
                let rel_pt = rel.map(|point| SyncTimelinePoint {
                    timeline_id: if same_timeline { 1 } else { 2 },
                    point,
                });
                let res = validate_syncobj_commit(has_buffer, is_dmabuf, acq_pt, rel_pt);
                let expected = Self::expected_commit(has_buffer, is_dmabuf, acq_pt, rel_pt);
                if res != expected {
                    app.err = Some((
                        "syncobj-commit-spec".to_owned(),
                        format!("validate_syncobj_commit = {res:?}, expected {expected:?}"),
                    ));
                }
            }
            WallpaperMiscAction::ParseXcursor(case) => Self::check_xcursor(app, case),
            WallpaperMiscAction::LookupFallbackCursor(idx) => Self::check_fallback(app, idx),
        }
        Ok(())
    }

    fn observe(&self, app: &WallpaperMiscApp, _ctx: &HostCtx) -> Option<WallpaperMiscSnap> {
        Some(WallpaperMiscSnap {
            animating: app.renderer.is_animating(),
            layer_count: app.renderer.active_layers().len(),
        })
    }
}

impl WallpaperMiscHost {
    fn check_fit(
        app: &mut WallpaperMiscApp,
        (src_w, src_h): (u32, u32),
        (out_w, out_h): (u32, u32),
        fit: FitKind,
    ) {
        let src = RgbaImage::from_pixel(src_w, src_h, Rgba([0x11, 0x22, 0x33, 0xFF]));
        let bg = [0xAA, 0xBB, 0xCC, 0xFF];
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            fit_rgba_to_output(&src, fit.to_fit(), out_w, out_h, bg)
        }));
        let expected_len = (out_w.max(1) as usize) * (out_h.max(1) as usize) * 4;
        match res {
            Ok(out) => {
                if out.len() != expected_len {
                    app.err = Some((
                        "fit-rgba-exact-len".to_owned(),
                        format!(
                            "fit_rgba_to_output({src_w}x{src_h} -> {out_w}x{out_h}, {fit:?}) len={} != {expected_len}",
                            out.len()
                        ),
                    ));
                }
            }
            Err(payload) => {
                let msg = payload
                    .downcast_ref::<String>()
                    .cloned()
                    .or_else(|| payload.downcast_ref::<&str>().map(|s| (*s).to_owned()))
                    .unwrap_or_else(|| "panic".to_owned());
                app.err = Some((
                    "fit-rgba-no-panic".to_owned(),
                    format!(
                        "fit_rgba_to_output({src_w}x{src_h} -> {out_w}x{out_h}, {fit:?}) panicked: {msg}"
                    ),
                ));
            }
        }
    }

    fn sync_png(app: &mut WallpaperMiscApp, which: u8, fit: FitKind, (out_w, out_h): (u32, u32)) {
        let p = app.png_paths[usize::from(which % 2)]
            .to_string_lossy()
            .into_owned();
        let _ = app
            .renderer
            .sync(Some(&p), fit.to_fit(), out_w, out_h, [10, 20, 30, 255]);
        for layer in app.renderer.active_layers() {
            let expected = (layer.width as usize) * (layer.height as usize) * 4;
            let actual_len = match layer.pixels {
                WallpaperPixels::Rgba8(bytes) => bytes.len(),
                WallpaperPixels::Rgba16Float { pixels, .. } => pixels.len(),
            };
            if actual_len != expected || !Self::valid_alpha(layer.alpha) {
                app.err = Some((
                    "wallpaper-layer-valid".to_owned(),
                    format!(
                        "invalid layer {}x{} len={} alpha={}",
                        layer.width, layer.height, actual_len, layer.alpha
                    ),
                ));
            }
        }
    }

    fn valid_alpha(alpha: f32) -> bool {
        alpha.is_finite() && (0.0..=1.0).contains(&alpha)
    }

    fn expected_commit(
        has_buffer: bool,
        is_dmabuf: bool,
        acq_pt: Option<SyncTimelinePoint>,
        rel_pt: Option<SyncTimelinePoint>,
    ) -> Result<(), SyncobjCommitError> {
        match (acq_pt, rel_pt) {
            (None, None) => Ok(()),
            (Some(_), _) | (_, Some(_)) if !has_buffer => Err(SyncobjCommitError::NoBuffer),
            (Some(_), None) => Err(SyncobjCommitError::NoReleasePoint),
            (None, Some(_)) => Err(SyncobjCommitError::NoAcquirePoint),
            (Some(a), Some(r)) => {
                if a.timeline_id == r.timeline_id && r.point <= a.point {
                    Err(SyncobjCommitError::ConflictingPoints)
                } else if !is_dmabuf {
                    Err(SyncobjCommitError::UnsupportedBuffer)
                } else {
                    Ok(())
                }
            }
        }
    }

    fn check_xcursor(app: &mut WallpaperMiscApp, case: XcursorCase) {
        match case {
            XcursorCase::Empty => {
                if parse_xcursor_best_frame(&[], 24).is_some() {
                    app.err = Some(("xcur-empty".to_owned(), "parsed empty".to_owned()));
                }
            }
            XcursorCase::BadMagic => {
                if parse_xcursor_best_frame(&[0u8; 64], 24).is_some() {
                    app.err = Some(("xcur-magic".to_owned(), "parsed bad magic".to_owned()));
                }
            }
            XcursorCase::TruncatedToc => {
                let mut b = b"Xcur".to_vec();
                b.extend_from_slice(&16u32.to_le_bytes());
                b.extend_from_slice(&1u32.to_le_bytes());
                b.extend_from_slice(&999u32.to_le_bytes());
                if parse_xcursor_best_frame(&b, 24).is_some() {
                    app.err = Some(("xcur-toc".to_owned(), "parsed truncated toc".to_owned()));
                }
            }
            XcursorCase::ValidMinimal => {
                let data = make_test_xcursor(8, 8, 2, 3);
                match parse_xcursor_best_frame(&data, 24) {
                    Some(CursorSprite {
                        width: 8,
                        height: 8,
                        hotspot_x: 2,
                        hotspot_y: 3,
                        ..
                    }) => {}
                    other => {
                        app.err = Some(("xcur-valid".to_owned(), format!("got {other:?}")));
                    }
                }
            }
            XcursorCase::ZeroDimImage => {
                let data = make_test_xcursor(0, 8, 0, 0);
                if parse_xcursor_best_frame(&data, 24).is_some() {
                    app.err = Some((
                        "xcur-zero-dim".to_owned(),
                        "parsed 0-width cursor".to_owned(),
                    ));
                }
            }
            XcursorCase::HugeHotspot => {
                let data = make_test_xcursor(8, 8, u32::MAX, 100);
                let _ = parse_xcursor_best_frame(&data, 24);
            }
            XcursorCase::BestCorruptFallbackValid => Self::parse_corrupt_with_fallback(),
        }
    }

    fn parse_corrupt_with_fallback() {
        // Build 2 TOC entries: nominal 24 pointing out-of-bounds, nominal 32 valid.
        let mut buf = Vec::new();
        buf.extend_from_slice(b"Xcur");
        buf.extend_from_slice(&16u32.to_le_bytes());
        buf.extend_from_slice(&0x0001_0000u32.to_le_bytes());
        buf.extend_from_slice(&2u32.to_le_bytes());
        // TOC 0: nominal 24, bad pos 99999
        buf.extend_from_slice(&0xfffd_0002u32.to_le_bytes());
        buf.extend_from_slice(&24u32.to_le_bytes());
        buf.extend_from_slice(&99999u32.to_le_bytes());
        // TOC 1: nominal 32, valid pos = 16 + 24 = 40
        buf.extend_from_slice(&0xfffd_0002u32.to_le_bytes());
        buf.extend_from_slice(&32u32.to_le_bytes());
        buf.extend_from_slice(&40u32.to_le_bytes());
        // Chunk at offset 40
        buf.extend_from_slice(&36u32.to_le_bytes());
        buf.extend_from_slice(&0xfffd_0002u32.to_le_bytes());
        buf.extend_from_slice(&32u32.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&4u32.to_le_bytes());
        buf.extend_from_slice(&4u32.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes());
        buf.extend_from_slice(&0u32.to_le_bytes());
        buf.resize(buf.len() + 4 * 4 * 4, 0xFF);
        let _ = parse_xcursor_best_frame(&buf, 24);
    }

    fn check_fallback(app: &mut WallpaperMiscApp, idx: u8) {
        let icons = [
            CursorIcon::Default,
            CursorIcon::Pointer,
            CursorIcon::Text,
            CursorIcon::Grab,
            CursorIcon::EResize,
            CursorIcon::NResize,
            CursorIcon::NeResize,
            CursorIcon::NwResize,
        ];
        let icon = icons[usize::from(idx) % icons.len()];
        let sp = app.cursors.get(icon);
        let expected_bytes = (sp.width as usize) * (sp.height as usize) * 4;
        if !Self::valid_pixels(sp, expected_bytes) || !Self::valid_hotspot(sp) {
            app.err = Some((
                "fallback-cursor-valid".to_owned(),
                format!(
                    "invalid fallback cursor for {icon:?}: {}x{} hot=({},{})",
                    sp.width, sp.height, sp.hotspot_x, sp.hotspot_y
                ),
            ));
        }
    }

    fn valid_pixels(sp: &CursorSprite, expected_bytes: usize) -> bool {
        sp.width != 0
            && sp.height != 0
            && sp.rgba8_premul.len() == expected_bytes
            && sp.argb8888_premul.len() == expected_bytes
    }

    fn valid_hotspot(sp: &CursorSprite) -> bool {
        sp.hotspot_x >= 0
            && sp.hotspot_y >= 0
            && (sp.hotspot_x as u32) < sp.width
            && (sp.hotspot_y as u32) < sp.height
    }
}

pub struct WallpaperMiscTest;

impl Test for WallpaperMiscTest {
    type State = ();
    type Action = WallpaperMiscAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "wallpaper-misc".to_owned(),
            description: Some(
                "Wallpaper fit_rgba_to_output & WallpaperRenderer, syncobj commit validation, and XCursor parser"
                    .to_owned(),
            ),
            max_steps: Some(25),
            bug: None,
            services: None,
            hosts: vec!["wp".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("wp", WallpaperMiscHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<WallpaperMiscAction>> {
        let mut out = Self::wallpaper_choices();
        Self::append_syncobj_choices(&mut out);
        Self::append_cursor_choices(&mut out);
        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: WallpaperMiscAction) -> Result<(), Failure> {
        w.send("wp", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<WallpaperMiscApp>("wp");
        if let Some((name, msg)) = &app.err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }
        Ok(())
    }
}

impl WallpaperMiscTest {
    fn wallpaper_choices() -> Vec<Choice<WallpaperMiscAction>> {
        let mut out = Vec::new();
        for fit in [
            FitKind::Cover,
            FitKind::Contain,
            FitKind::Stretch,
            FitKind::Center,
        ] {
            for (sw, sh, ow, oh) in [
                (0, 0, 16, 16),
                (0, 0, 1, 1),
                (1, 1, 1, 1),
                (16, 4, 4, 16),
                (4, 16, 16, 4),
                (20, 20, 0, 0),
                (31, 17, 13, 29),
            ] {
                out.push(Choice::exact(WallpaperMiscAction::FitRgba {
                    src_w: sw,
                    src_h: sh,
                    out_w: ow,
                    out_h: oh,
                    fit,
                }));
            }
            out.push(Choice::exact(WallpaperMiscAction::SyncValidPng {
                which: 0,
                fit,
                out_w: 32,
                out_h: 24,
            }));
            out.push(Choice::exact(WallpaperMiscAction::SyncValidPng {
                which: 1,
                fit,
                out_w: 24,
                out_h: 32,
            }));
        }
        out.push(Choice::exact(WallpaperMiscAction::SyncInvalidPath));
        out.push(Choice::exact(WallpaperMiscAction::SyncClear));
        out
    }

    fn append_syncobj_choices(out: &mut Vec<Choice<WallpaperMiscAction>>) {
        for (hb, dm, same, acq, rel) in [
            (true, true, true, Some(1), Some(2)),
            (true, true, true, Some(2), Some(2)),
            (true, true, true, Some(5), Some(3)),
            (true, true, false, Some(5), Some(3)),
            (false, true, true, Some(1), Some(2)),
            (true, false, true, Some(1), Some(2)),
            (true, true, true, Some(1), None),
            (true, true, true, None, Some(2)),
            (false, false, true, None, None),
        ] {
            out.push(Choice::exact(WallpaperMiscAction::CheckSyncobjCommit {
                has_buffer: hb,
                is_dmabuf: dm,
                same_timeline: same,
                acq,
                rel,
            }));
        }
    }

    fn append_cursor_choices(out: &mut Vec<Choice<WallpaperMiscAction>>) {
        for case in [
            XcursorCase::Empty,
            XcursorCase::BadMagic,
            XcursorCase::TruncatedToc,
            XcursorCase::ValidMinimal,
            XcursorCase::ZeroDimImage,
            XcursorCase::HugeHotspot,
            XcursorCase::BestCorruptFallbackValid,
        ] {
            out.push(Choice::exact(WallpaperMiscAction::ParseXcursor(case)));
        }
        for idx in 0..8 {
            out.push(Choice::exact(WallpaperMiscAction::LookupFallbackCursor(
                idx,
            )));
        }
    }
}
