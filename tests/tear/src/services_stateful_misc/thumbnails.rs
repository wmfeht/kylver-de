// SPDX-License-Identifier: MIT

use super::{MiscAction, MiscApp};
use kylver_services::thumbnails::{
    GenerationOutcome, ThumbnailManager, md5_hex, parse_image_dimensions,
};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use tear_host::{Choice, Failure};

pub(super) struct Sources {
    pub manager: ThumbnailManager,
    pub calls: Arc<AtomicUsize>,
    pub ok: PathBuf,
    pub fail: PathBuf,
}

pub(super) fn sources(tmp: &tempfile::TempDir) -> Result<Sources, Failure> {
    // ThumbnailManager with deterministic fake generator
    let thumb_cache = tmp.path().join("thumbs");
    let thumb_src_ok = tmp.path().join("ok.png");
    let thumb_src_fail = tmp.path().join("bad.png");
    fs::write(&thumb_src_ok, b"fake-ok-image")
        .map_err(|e| Failure::assert("write-ok", format!("{e}")))?;
    fs::write(&thumb_src_fail, b"fake-bad-image")
        .map_err(|e| Failure::assert("write-bad", format!("{e}")))?;

    let thumb_gen_calls = Arc::new(AtomicUsize::new(0));
    let calls_clone = Arc::clone(&thumb_gen_calls);
    let ok_path_clone = thumb_src_ok.clone();
    let thumb_mgr = ThumbnailManager::with_generator(
        thumb_cache,
        Arc::new(move |src, tmp_out, _max_px| {
            calls_clone.fetch_add(1, Ordering::SeqCst);
            if src == ok_path_clone {
                let _ = fs::write(tmp_out, b"thumb-jpg-bytes");
                GenerationOutcome::Generated
            } else {
                GenerationOutcome::FailedPermanent
            }
        }),
    );
    Ok(Sources {
        manager: thumb_mgr,
        calls: thumb_gen_calls,
        ok: thumb_src_ok,
        fail: thumb_src_fail,
    })
}

fn zero_dimension(w: u32, h: u32) -> bool {
    w == 0 || h == 0
}

pub(super) fn parse(app: &mut MiscApp, bytes: &[u8]) {
    if let Some((w, h)) = parse_image_dimensions(bytes)
        && zero_dimension(w, h)
    {
        app.err = Some((
            "thumb-dims-nonzero".to_owned(),
            format!("parse_image_dimensions returned zero dim ({w}, {h})"),
        ));
    }
    let digest = md5_hex(bytes);
    if digest.len() != 32 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        app.err = Some((
            "md5-hex-format".to_owned(),
            format!("invalid md5_hex output: {digest:?}"),
        ));
    }
}

pub(super) fn prefetch(app: &mut MiscApp, which: u8, max_px: u32) {
    let path = if which == 0 {
        app.thumb_src_ok.clone()
    } else {
        app.thumb_src_fail.clone()
    };
    app.thumb_mgr
        .prefetch(vec![path.clone(), path], max_px, |_| {});
    // Brief deterministic wait only if we didn't already cache it.
    let _ = app.thumb_mgr.cached_path_for(&app.thumb_src_ok);
    if app.thumb_mgr.cached_path_for(&app.thumb_src_fail).is_some() {
        app.err = Some((
            "thumb-failed-not-cached".to_owned(),
            "FailedPermanent source appeared in cached_path_for".to_owned(),
        ));
    }
}

pub(super) fn choices(out: &mut Vec<Choice<MiscAction>>) {
    out.extend([
        Choice::exact(MiscAction::ThumbParseDims(vec![])),
        Choice::exact(MiscAction::ThumbParseDims(vec![
            0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R', 0,
            0, 0, 0, 0, 0, 0, 10,
        ])),
        Choice::exact(MiscAction::ThumbParseDims(vec![
            0xFF, 0xD8, 0xFF, 0xC0, 0x00, 0x0B, 0x08, 0x00, 0x10, 0x00, 0x20, 0xFF, 0xD9,
        ])),
        Choice::exact(MiscAction::ThumbParseDims(vec![
            b'B', b'M', 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 40, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF,
            0x00, 0x00, 0x00, 0x80,
        ])), // negative width + i32::MIN height BMP!
        Choice::exact(MiscAction::ThumbParseDims(vec![
            b'R', b'I', b'F', b'F', 0, 0, 0, 0, b'W', b'E', b'B', b'P', b'V', b'P', b'8', b'X', 0,
            0, 0, 0, 0, 0, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF,
        ])),
        Choice::exact(MiscAction::ThumbPrefetch {
            which: 0,
            max_px: 512,
        }),
        Choice::exact(MiscAction::ThumbPrefetch {
            which: 1,
            max_px: 50,
        }),
    ]);
}
