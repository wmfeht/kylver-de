// SPDX-License-Identifier: MIT

use std::collections::BTreeSet;
use std::fs::{self, Permissions};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use super::*;

fn sample_png() -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, 2, 2);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().expect("png header");
    let pixels = [
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255,
    ];
    writer.write_image_data(&pixels).expect("png pixels");
    drop(writer);
    bytes
}

fn private_dir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
        .expect("private dir")
}

fn read_all_chunks(store: &mut ImageStore, handle: &str, max_bytes: Option<usize>) -> Vec<u8> {
    let context = ReadContext {
        now: Instant::now(),
        alive: true,
    };
    let mut out = Vec::new();
    let mut offset = 0;
    loop {
        let chunk = store
            .read(
                &ImageRead {
                    handle: handle.into(),
                    offset,
                    max_bytes,
                },
                context,
                || Ok(()),
            )
            .expect("chunk");
        assert_eq!(chunk["encoding"], "base64");
        assert_eq!(chunk["offset"], offset);
        let decoded = BASE64_STANDARD
            .decode(chunk["data"].as_str().expect("data"))
            .expect("base64");
        assert_eq!(chunk["bytes"], decoded.len());
        out.extend_from_slice(&decoded);
        match chunk["next_offset"].as_u64() {
            Some(next) => {
                offset = usize::try_from(next).expect("offset fits");
                assert_eq!(offset, out.len());
            }
            None => return out,
        }
    }
}

fn deliver_req(
    mode: Delivery,
    id: &str,
    png: Vec<u8>,
    window: (Instant, Instant),
) -> DeliveryRequest<'_> {
    DeliveryRequest {
        mode,
        capture_id: id,
        png,
        now: window.0,
        deadline: window.1,
    }
}

fn live_ctx(now: Instant) -> ReadContext {
    ReadContext { now, alive: true }
}

#[test]
fn identical_png_bytes_across_handle_inline_and_file() {
    let dir = private_dir();
    let mut store = ImageStore::with_export_dir(dir.path().to_path_buf());
    let png = sample_png();
    let now = Instant::now();
    let window = (now, now + Duration::from_secs(60));

    let inline = store
        .deliver(
            deliver_req(Delivery::Inline, "1", png.clone(), window),
            || Ok(()),
            |image| Ok(json!({ "image": image })),
        )
        .expect("inline");
    let inline_bytes = BASE64_STANDARD
        .decode(inline["image"]["data"].as_str().expect("inline data"))
        .expect("inline base64");

    let file = store
        .deliver(
            deliver_req(Delivery::File, "2", png.clone(), window),
            || Ok(()),
            |image| Ok(json!({ "image": image })),
        )
        .expect("file");
    let file_path = PathBuf::from(file["image"]["path"].as_str().expect("file path"));
    let file_bytes = fs::read(&file_path).expect("read exported file");

    let handle = store
        .deliver(
            deliver_req(Delivery::Handle, "3", png.clone(), window),
            || Ok(()),
            |image| Ok(json!({ "image": image })),
        )
        .expect("handle");
    let handle_id = handle["image"]["handle"].as_str().expect("handle id");
    let handle_bytes = read_all_chunks(&mut store, handle_id, Some(13));

    assert_eq!(inline_bytes, png);
    assert_eq!(file_bytes, png);
    assert_eq!(handle_bytes, png);
}

#[test]
fn inline_and_read_enforce_exact_49152_boundary() {
    let mut store = ImageStore::new();
    let now = Instant::now();
    let window = (now, now + Duration::from_secs(60));
    let exact = vec![0x5a; MAX_INLINE_PNG_BYTES];
    let over = vec![0x5a; MAX_INLINE_PNG_BYTES + 1];

    let ok = store
        .deliver(
            deliver_req(Delivery::Inline, "ok", exact.clone(), window),
            || Ok(()),
            |image| Ok(json!({ "image": image })),
        )
        .expect("exact limit accepted");
    let data = ok["image"]["data"].as_str().expect("data");
    assert_eq!(data.len(), MAX_INLINE_PNG_BYTES.div_ceil(3) * 4);
    assert_eq!(BASE64_STANDARD.decode(data).expect("decode"), exact);

    let err = store
        .deliver(
            deliver_req(Delivery::Inline, "over", over.clone(), window),
            || Ok(()),
            |image| Ok(json!({ "image": image })),
        )
        .expect_err("over limit rejected");
    assert_eq!(
        err,
        ImageError::Size {
            bytes: MAX_INLINE_PNG_BYTES + 1,
            limit: MAX_INLINE_PNG_BYTES,
        }
    );
    let reply = err.into_reply(json!(9));
    assert!(!reply.ok);
    assert!(reply.fields.is_empty());
    let reply_err = reply.error.expect("error");
    assert_eq!(reply_err.code, ErrorCode::ImageTooLarge);
    assert_eq!(reply_err.details["bytes"], MAX_INLINE_PNG_BYTES + 1);
    assert_eq!(reply_err.details["limit"], MAX_INLINE_PNG_BYTES);

    let handle_reply = store
        .deliver(
            deliver_req(Delivery::Handle, "big", over.clone(), window),
            || Ok(()),
            |image| Ok(json!({ "image": image })),
        )
        .expect("handle accepts larger image");
    let handle = handle_reply["image"]["handle"].as_str().expect("handle");

    for bad_max in [0, MAX_INLINE_PNG_BYTES + 1] {
        assert_eq!(
            store.read(
                &ImageRead {
                    handle: handle.into(),
                    offset: 0,
                    max_bytes: Some(bad_max),
                },
                live_ctx(now),
                || Ok(()),
            ),
            Err(ErrorCode::InvalidArgument)
        );
    }
    let full = read_all_chunks(&mut store, handle, Some(MAX_INLINE_PNG_BYTES));
    assert_eq!(full, over);
}

#[test]
fn oversized_control_map_preserves_handles_and_unlinks_staged_file() {
    let dir = private_dir();
    let mut store = ImageStore::with_export_dir(dir.path().to_path_buf());
    let now = Instant::now();
    let window = (now, now + Duration::from_secs(60));

    for n in 0..MAX_HANDLES {
        store
            .deliver(
                deliver_req(Delivery::Handle, &n.to_string(), vec![1], window),
                || Ok(()),
                |image| Ok(json!({ "image": image })),
            )
            .expect("seed handle");
    }

    let oversized_map = json!({
        "marks": [{ "name": "x".repeat(MAX_REPLY_BYTES - 700) }]
    });
    let mut staged_path = None;
    for mode in [Delivery::File, Delivery::Handle] {
        let err = store
            .deliver(
                deliver_req(mode, "overflow", vec![2], window),
                || Ok(()),
                |image| {
                    if let ImageSource::File { path, .. } = &image.source {
                        staged_path = Some(PathBuf::from(path));
                    }
                    Ok(json!({ "image": image, "control_map": oversized_map }))
                },
            )
            .expect_err("oversized reply rejected");
        assert!(matches!(
            err,
            ImageError::Size {
                limit: MAX_REPLY_BYTES,
                ..
            }
        ));
    }

    assert!(!staged_path.expect("staged path").exists());
    assert_eq!(store.export_count(), 0);
    assert_eq!(store.handle_count(), MAX_HANDLES);
    assert!(
        store
            .read(
                &ImageRead {
                    handle: "p0".into(),
                    offset: 0,
                    max_bytes: None,
                },
                live_ctx(now),
                || Ok(()),
            )
            .is_ok()
    );
}

#[test]
fn file_delivery_refuses_missing_unowned_bad_mode_relative_and_symlinked_dirs() {
    let now = Instant::now();
    let window = (now, now + Duration::from_secs(60));

    let mut unconfigured = ImageStore::new();
    assert!(!unconfigured.supports_file());
    assert_eq!(
        unconfigured.deliver(
            deliver_req(Delivery::File, "1", vec![1], window),
            || Ok(()),
            |image| Ok(json!({ "image": image })),
        ),
        Err(ImageError::Code(ErrorCode::Unavailable))
    );
    assert_eq!(unconfigured.handle_count(), 0);

    let base = private_dir();
    let missing = base.path().join("missing");
    let relative = PathBuf::from("relative/exports");
    let bad_mode = base.path().join("bad-mode");
    fs::create_dir(&bad_mode).expect("bad mode dir");
    fs::set_permissions(&bad_mode, Permissions::from_mode(0o755)).expect("chmod");
    let real_target = base.path().join("real");
    fs::create_dir(&real_target).expect("real target");
    fs::set_permissions(&real_target, Permissions::from_mode(0o700)).expect("chmod real");
    let link = base.path().join("link");
    symlink(&real_target, &link).expect("symlink dir");

    for bad_dir in [missing, relative, bad_mode, link] {
        let mut store = ImageStore::with_export_dir(bad_dir);
        assert!(!store.supports_file());
        let err = store.deliver(
            deliver_req(Delivery::File, "1", vec![1], window),
            || Ok(()),
            |image| Ok(json!({ "image": image })),
        );
        assert_eq!(err, Err(ImageError::Code(ErrorCode::Unavailable)));
        assert_eq!(store.export_count(), 0);
        assert_eq!(store.handle_count(), 0);
    }

    assert_eq!(check_dir_stat(true, 1000, 1000, 0o700), Ok(()));
    assert_eq!(
        check_dir_stat(true, 1001, 1000, 0o700),
        Err(ErrorCode::Unavailable)
    );
    assert_eq!(
        check_dir_stat(true, 1000, 1000, 0o750),
        Err(ErrorCode::Unavailable)
    );
    assert_eq!(
        check_dir_stat(false, 1000, 1000, 0o700),
        Err(ErrorCode::Unavailable)
    );
}

#[test]
fn no_implicit_fallback_between_delivery_modes() {
    let mut store = ImageStore::new();
    let now = Instant::now();
    let window = (now, now + Duration::from_secs(60));

    let inline_err = store.deliver(
        deliver_req(
            Delivery::Inline,
            "inline",
            vec![0; MAX_INLINE_PNG_BYTES + 1],
            window,
        ),
        || Ok(()),
        |image| Ok(json!({ "image": image })),
    );
    assert!(matches!(inline_err, Err(ImageError::Size { .. })));
    assert_eq!(store.handle_count(), 0);
    assert_eq!(store.export_count(), 0);

    let file_err = store.deliver(
        deliver_req(Delivery::File, "file", sample_png(), window),
        || Ok(()),
        |image| Ok(json!({ "image": image })),
    );
    assert_eq!(file_err, Err(ImageError::Code(ErrorCode::Unavailable)));
    assert_eq!(store.handle_count(), 0);
    assert_eq!(store.export_count(), 0);
}

#[test]
fn export_files_are_private_random_and_unlinked_on_expiry_drop_and_purge() {
    let dir = private_dir();
    let now = Instant::now();
    let window = (now, now + Duration::from_secs(60));
    let mut names = BTreeSet::new();

    let mut store = ImageStore::with_export_dir(dir.path().to_path_buf());
    let mut paths = Vec::new();
    for n in 0..3 {
        let reply = store
            .deliver(
                deliver_req(Delivery::File, &n.to_string(), sample_png(), window),
                || Ok(()),
                |image| Ok(json!({ "image": image })),
            )
            .expect("export");
        let path = PathBuf::from(reply["image"]["path"].as_str().expect("path"));
        assert_eq!(path.parent(), Some(dir.path()));
        let meta = fs::symlink_metadata(&path).expect("metadata");
        assert!(meta.is_file());
        assert_eq!(meta.mode() & 0o777, 0o600);
        let name = path.file_name().expect("file name").to_string_lossy();
        let hex = name.strip_suffix(".png").expect("png suffix");
        assert_eq!(hex.len(), 32);
        assert!(hex.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(names.insert(name.into_owned()));
        paths.push(path);
    }

    store.prune_expired(now + EXPORT_LEASE);
    assert_eq!(store.export_count(), 0);
    for path in &paths {
        assert!(!path.exists());
    }

    let reply = store
        .deliver(
            deliver_req(Delivery::File, "purge", sample_png(), window),
            || Ok(()),
            |image| Ok(json!({ "image": image })),
        )
        .expect("export");
    let purged_path = PathBuf::from(reply["image"]["path"].as_str().expect("path"));
    assert!(purged_path.exists());
    store.purge();
    assert!(!purged_path.exists());

    let reply = store
        .deliver(
            deliver_req(Delivery::File, "drop", sample_png(), window),
            || Ok(()),
            |image| Ok(json!({ "image": image })),
        )
        .expect("export");
    let dropped_path = PathBuf::from(reply["image"]["path"].as_str().expect("path"));
    assert!(dropped_path.exists());
    drop(store);
    assert!(!dropped_path.exists());
}

#[test]
fn mid_write_revocation_unlinks_staged_file_without_publishing() {
    let dir = private_dir();
    let mut store = ImageStore::with_export_dir(dir.path().to_path_buf());
    let now = Instant::now();
    let window = (now, now + Duration::from_secs(60));

    let revoked = AtomicBool::new(false);
    let mut staged_path = None;
    let err = store.deliver(
        deliver_req(Delivery::File, "race", sample_png(), window),
        || {
            if revoked.swap(true, Ordering::SeqCst) {
                Err(ErrorCode::Revoked)
            } else {
                Ok(())
            }
        },
        |image| {
            if let ImageSource::File { path, .. } = &image.source {
                staged_path = Some(PathBuf::from(path));
            }
            Ok(json!({ "image": image }))
        },
    );

    assert_eq!(err, Err(ImageError::Code(ErrorCode::Revoked)));
    assert!(!staged_path.expect("staged file path").exists());
    assert_eq!(store.export_count(), 0);
}

#[test]
fn image_read_rechecks_grant_on_every_chunk_and_purges() {
    let mut store = ImageStore::new();
    let now = Instant::now();
    let window = (now, now + Duration::from_secs(60));
    let reply = store
        .deliver(
            deliver_req(Delivery::Handle, "h", vec![0xab; 128], window),
            || Ok(()),
            |image| Ok(json!({ "image": image })),
        )
        .expect("handle");
    let handle = reply["image"]["handle"].as_str().expect("handle");

    let first = store
        .read(
            &ImageRead {
                handle: handle.into(),
                offset: 0,
                max_bytes: Some(32),
            },
            live_ctx(now),
            || Ok(()),
        )
        .expect("first chunk");
    assert_eq!(first["bytes"], 32);
    assert_eq!(first["next_offset"], 32);

    let denied = store.read(
        &ImageRead {
            handle: handle.into(),
            offset: 32,
            max_bytes: Some(32),
        },
        live_ctx(now),
        || Err(ErrorCode::Denied),
    );
    assert_eq!(denied, Err(ErrorCode::Denied));
    assert_eq!(store.handle_count(), 0);
    assert_eq!(
        store.read(
            &ImageRead {
                handle: handle.into(),
                offset: 32,
                max_bytes: Some(32),
            },
            live_ctx(now),
            || Ok(()),
        ),
        Err(ErrorCode::StaleCapture)
    );
}

#[test]
fn image_read_purges_handles_when_session_expires() {
    let mut store = ImageStore::new();
    let now = Instant::now();
    let window = (now, now + Duration::from_secs(60));
    store
        .deliver(
            deliver_req(Delivery::Handle, "h2", vec![0xab; 128], window),
            || Ok(()),
            |image| Ok(json!({ "image": image })),
        )
        .expect("handle");

    let expired = store.read(
        &ImageRead {
            handle: "ph2".into(),
            offset: 0,
            max_bytes: Some(32),
        },
        ReadContext { now, alive: false },
        || Ok(()),
    );
    assert_eq!(expired, Err(ErrorCode::Revoked));
    assert_eq!(store.handle_count(), 0);
}

#[test]
fn sweep_stale_exports_removes_orphans_without_following_symlinks() {
    let root = private_dir();
    let outside = private_dir();
    let sentinel_file = outside.path().join("keep.txt");
    fs::write(&sentinel_file, b"untouched").expect("sentinel file");

    let nested = root.path().join("session-1");
    fs::create_dir(&nested).expect("nested dir");
    fs::set_permissions(&nested, Permissions::from_mode(0o700)).expect("chmod nested");
    fs::write(nested.join("orphan.png"), b"stale").expect("orphan");
    fs::write(root.path().join("top.png"), b"stale").expect("top orphan");
    symlink(outside.path(), nested.join("escape-dir")).expect("symlink dir");
    symlink(&sentinel_file, root.path().join("escape-file")).expect("symlink file");

    let removed = sweep_stale_exports(root.path()).expect("sweep");
    assert_eq!(removed, 5);
    assert!(fs::read_dir(root.path()).expect("dir").next().is_none());
    assert!(sentinel_file.exists());
    assert_eq!(fs::read(&sentinel_file).expect("sentinel"), b"untouched");

    let missing = root.path().join("missing");
    assert_eq!(sweep_stale_exports(&missing), Ok(0));

    let root_link = outside.path().join("root-link");
    symlink(root.path(), &root_link).expect("root symlink");
    assert_eq!(sweep_stale_exports(&root_link), Err(ErrorCode::Unavailable));

    let bad_root = outside.path().join("bad-root");
    fs::create_dir(&bad_root).expect("bad root");
    fs::set_permissions(&bad_root, Permissions::from_mode(0o755)).expect("chmod");
    let keep_in_bad = bad_root.join("keep.png");
    fs::write(&keep_in_bad, b"keep").expect("write");
    assert_eq!(sweep_stale_exports(&bad_root), Err(ErrorCode::Unavailable));
    assert!(keep_in_bad.exists());
}

#[test]
fn deliver_handle_replaces_existing_entry_for_same_capture_id() {
    let mut store = ImageStore::new();
    let now = Instant::now();
    let window = (now, now + Duration::from_secs(60));
    let first = vec![1, 2, 3, 4];
    let second = vec![9, 8, 7, 6, 5];

    for n in 0..MAX_HANDLES {
        store
            .deliver(
                deliver_req(Delivery::Handle, &n.to_string(), first.clone(), window),
                || Ok(()),
                |image| Ok(json!({ "image": image })),
            )
            .expect("seed handle");
    }
    assert_eq!(store.handle_count(), MAX_HANDLES);

    store
        .deliver(
            deliver_req(Delivery::Handle, "0", second.clone(), window),
            || Ok(()),
            |image| Ok(json!({ "image": image })),
        )
        .expect("replace handle");
    assert_eq!(store.handle_count(), MAX_HANDLES);
    assert_eq!(read_all_chunks(&mut store, "p0", None), second);
    assert_eq!(read_all_chunks(&mut store, "p1", None), first);
}

#[test]
fn sweep_stale_exports_rejects_bad_mode_nested_dir_and_enforces_depth_limit() {
    let bad_mode_root = private_dir();
    let bad_nested = bad_mode_root.path().join("bad-nested");
    fs::create_dir(&bad_nested).expect("bad nested dir");
    fs::set_permissions(&bad_nested, Permissions::from_mode(0o755)).expect("chmod nested");
    let keep_file = bad_nested.join("keep.png");
    fs::write(&keep_file, b"keep").expect("write keep");
    assert_eq!(
        sweep_stale_exports(bad_mode_root.path()),
        Err(ErrorCode::Unavailable)
    );
    assert!(keep_file.exists());

    let depth_ok_root = private_dir();
    let mut cur = depth_ok_root.path().to_path_buf();
    for level in 0..MAX_SWEEP_DEPTH {
        cur = cur.join(format!("d{level}"));
        fs::create_dir(&cur).expect("nested dir");
        fs::set_permissions(&cur, Permissions::from_mode(0o700)).expect("chmod");
    }
    fs::write(cur.join("leaf.png"), b"ok").expect("write leaf");
    assert_eq!(
        sweep_stale_exports(depth_ok_root.path()),
        Ok(MAX_SWEEP_DEPTH + 1)
    );
    assert!(
        fs::read_dir(depth_ok_root.path())
            .expect("dir")
            .next()
            .is_none()
    );

    let too_deep_root = private_dir();
    let mut cur = too_deep_root.path().to_path_buf();
    for level in 0..=MAX_SWEEP_DEPTH {
        cur = cur.join(format!("d{level}"));
        fs::create_dir(&cur).expect("nested dir");
        fs::set_permissions(&cur, Permissions::from_mode(0o700)).expect("chmod");
    }
    let deep_file = cur.join("deep.png");
    fs::write(&deep_file, b"deep").expect("write deep");
    assert_eq!(
        sweep_stale_exports(too_deep_root.path()),
        Err(ErrorCode::Unavailable)
    );
    assert!(deep_file.exists());
}
