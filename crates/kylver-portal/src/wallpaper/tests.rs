// SPDX-License-Identifier: MIT

use std::{
    fs,
    os::unix::fs::symlink,
    path::PathBuf,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};

use image::{DynamicImage, ImageFormat, Rgba, RgbaImage};
use zbus::zvariant::Str;

use super::*;

static NEXT_TMP_ID: AtomicU64 = AtomicU64::new(1);

struct TempDirGuard(PathBuf);

impl TempDirGuard {
    fn new(label: &str) -> Self {
        let id = NEXT_TMP_ID.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "kylver-portal-wp-test-{label}-{}-{id}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn save_test_image(path: &std::path::Path, width: u32, height: u32, format: ImageFormat) {
    let img = RgbaImage::from_pixel(width, height, Rgba([0x22, 0x88, 0xcc, 0xff]));
    let mut file = fs::File::create(path).expect("create image");
    DynamicImage::ImageRgba8(img)
        .write_to(&mut file, format)
        .expect("write test image");
}

fn png_crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xffff_ffff;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

fn crafted_oversized_png(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut ihdr = Vec::with_capacity(17);
    ihdr.extend_from_slice(b"IHDR");
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    out.extend_from_slice(&13_u32.to_be_bytes());
    out.extend_from_slice(&ihdr);
    out.extend_from_slice(&png_crc32(&ihdr).to_be_bytes());
    let iend = b"IEND";
    out.extend_from_slice(&0_u32.to_be_bytes());
    out.extend_from_slice(iend);
    out.extend_from_slice(&png_crc32(iend).to_be_bytes());
    out
}

fn file_uri(path: &std::path::Path) -> String {
    crate::screenshot::path_to_file_uri(path).expect("file uri")
}

struct RecordingBridge {
    calls: Mutex<Vec<(String, String, u32)>>,
    delay: Duration,
    result: Result<(), PortalWallpaperApplyError>,
}

impl RecordingBridge {
    fn ok() -> Self {
        Self {
            calls: Mutex::new(Vec::new()),
            delay: Duration::ZERO,
            result: Ok(()),
        }
    }

    fn calls(&self) -> Vec<(String, String, u32)> {
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl WallpaperBridge for RecordingBridge {
    fn apply_wallpaper<'a>(
        &'a self,
        app_id: String,
        path: String,
        target: u32,
        cancel_token: RequestCancelToken,
    ) -> WallpaperFuture<'a, Result<(), PortalWallpaperApplyError>> {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push((app_id, path, target));
            if !self.delay.is_zero() {
                tokio::select! {
                    () = tokio::time::sleep(self.delay) => {}
                    () = cancel_token.cancelled() => {
                        return Err(PortalWallpaperApplyError::Cancelled);
                    }
                }
            }
            self.result.clone()
        })
    }
}

struct MockPreview {
    outcome: Option<Result<bool, WallpaperPreviewError>>,
    calls: Mutex<Vec<(String, String, String, WallpaperPreviewRequest)>>,
}

impl MockPreview {
    fn returning(result: Result<bool, WallpaperPreviewError>) -> Self {
        Self {
            outcome: Some(result),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn hang() -> Self {
        Self {
            outcome: None,
            calls: Mutex::new(Vec::new()),
        }
    }

    fn calls(&self) -> Vec<(String, String, String, WallpaperPreviewRequest)> {
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

impl WallpaperPreviewClient for MockPreview {
    fn confirm_wallpaper<'a>(
        &'a self,
        request_id: &'a str,
        app_id: &'a str,
        target: &'a str,
        preview: &'a WallpaperPreviewRequest,
        cancel_token: &'a RequestCancelToken,
    ) -> WallpaperFuture<'a, Result<bool, WallpaperPreviewError>> {
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push((
                request_id.to_owned(),
                app_id.to_owned(),
                target.to_owned(),
                preview.clone(),
            ));
        Box::pin(async move {
            match &self.outcome {
                Some(Ok(val)) => Ok(*val),
                Some(Err(_)) => Err(WallpaperPreviewError::Unavailable),
                None => {
                    cancel_token.cancelled().await;
                    Ok(false)
                }
            }
        })
    }
}

#[test]
fn parse_file_uri_accepts_local_uris_and_rejects_malformed_or_remote() {
    assert_eq!(
        parse_file_uri("file:///tmp/my%20wallpaper.png").expect("percent-encoded space"),
        PathBuf::from("/tmp/my wallpaper.png")
    );
    assert_eq!(
        parse_file_uri("file://localhost/home/user/pic.jpg").expect("localhost"),
        PathBuf::from("/home/user/pic.jpg")
    );

    for bad in [
        "",
        "http://example.com/a.png",
        "file://evil.example/a.png",
        "file:///tmp/a%2.png",
        "file:///tmp/a%2G.png",
        "file:///tmp/a%00b.png",
        "file:///tmp/a%0Ab.png",
        "file:///tmp/../etc/passwd.png",
        "file:///tmp/a.png?raw=1",
        "file:///tmp/a.png#frag",
        "file://localhost",
        "/tmp/not-a-uri.png",
    ] {
        assert!(
            parse_file_uri(bad).is_err(),
            "expected URI rejection: {bad}"
        );
    }
}

#[test]
fn options_parsing_handles_defaults_targets_and_invalid_types() {
    let empty = HashMap::new();
    assert_eq!(
        SetWallpaperOptions::from_portal_options(&empty).expect("defaults"),
        SetWallpaperOptions {
            target: WallpaperTarget::Both,
            show_preview: false,
        }
    );

    let mut opts = HashMap::new();
    opts.insert(
        "set-on".to_owned(),
        OwnedValue::from(Str::from("lockscreen")),
    );
    opts.insert("show-preview".to_owned(), OwnedValue::from(true));
    assert_eq!(
        SetWallpaperOptions::from_portal_options(&opts).expect("explicit"),
        SetWallpaperOptions {
            target: WallpaperTarget::Lockscreen,
            show_preview: true,
        }
    );

    let mut bad_target = HashMap::new();
    bad_target.insert("set-on".to_owned(), OwnedValue::from(Str::from("panel")));
    assert!(SetWallpaperOptions::from_portal_options(&bad_target).is_err());

    let mut bad_type = HashMap::new();
    bad_type.insert(
        "show-preview".to_owned(),
        OwnedValue::from(Str::from("true")),
    );
    assert!(SetWallpaperOptions::from_portal_options(&bad_type).is_err());
}

#[test]
fn file_validation_enforces_symlink_format_corruption_and_dimension_limits() {
    let tmp = TempDirGuard::new("validation");

    let valid_png = tmp.path().join("valid.png");
    save_test_image(&valid_png, 1280, 720, ImageFormat::Png);
    let validated = validate_wallpaper_file(&valid_png, true).expect("valid png with preview");
    assert_eq!((validated.width, validated.height), (1280, 720));
    let preview_bytes = validated.preview_png.expect("preview bytes");
    let preview_img = image::load_from_memory(&preview_bytes).expect("decode preview png");
    assert!(preview_img.width() <= MAX_PREVIEW_WIDTH);
    assert!(preview_img.height() <= MAX_PREVIEW_HEIGHT);

    let valid_jpg = tmp.path().join("valid.jpg");
    save_test_image(&valid_jpg, 64, 48, ImageFormat::Jpeg);
    assert!(validate_wallpaper_file(&valid_jpg, false).is_ok());

    let link_png = tmp.path().join("link.png");
    symlink(&valid_png, &link_png).expect("symlink");
    assert!(validate_wallpaper_file(&link_png, false).is_err());

    let dir_png = tmp.path().join("dir.png");
    fs::create_dir(&dir_png).expect("dir");
    assert!(validate_wallpaper_file(&dir_png, false).is_err());

    let empty_png = tmp.path().join("empty.png");
    fs::write(&empty_png, b"").expect("empty");
    assert!(validate_wallpaper_file(&empty_png, false).is_err());

    let fake_png = tmp.path().join("fake.png");
    fs::write(&fake_png, b"not actually a png").expect("fake");
    assert!(validate_wallpaper_file(&fake_png, false).is_err());

    let svg = tmp.path().join("vector.svg");
    fs::write(&svg, b"<svg/>").expect("svg");
    assert!(validate_wallpaper_file(&svg, false).is_err());

    let oversized = tmp.path().join("bomb.png");
    fs::write(&oversized, crafted_oversized_png(20_000, 20_000)).expect("oversized");
    assert!(validate_wallpaper_file(&oversized, false).is_err());
}

#[tokio::test]
async fn backend_handles_preview_approve_cancel_unavailable_and_request_close() {
    let tmp = TempDirGuard::new("backend");
    let preview_root = tmp.path().join("thumbs");
    let wp_path = tmp.path().join("scene.png");
    save_test_image(&wp_path, 32, 24, ImageFormat::Png);
    let uri = file_uri(&wp_path);

    let requests = RequestRegistry::new();
    let bridge = Arc::new(RecordingBridge::ok());
    let cancel_preview = Arc::new(MockPreview::returning(Ok(false)));
    let backend_cancel =
        WallpaperBackend::with_deps(requests.clone(), bridge.clone(), cancel_preview.clone())
            .with_preview_root(preview_root.clone());

    let mut preview_opts = HashMap::new();
    preview_opts.insert("show-preview".to_owned(), OwnedValue::from(true));
    preview_opts.insert(
        "set-on".to_owned(),
        OwnedValue::from(Str::from("background")),
    );

    let h1 = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/wp1").expect("h1");
    let code = backend_cancel
        .set_wallpaper_uri(
            PortalCallContext::local(),
            h1,
            "org.example.Viewer".to_owned(),
            String::new(),
            uri.clone(),
            preview_opts.clone(),
        )
        .await;
    assert_eq!(code, PORTAL_RESPONSE_CANCELLED);
    assert!(bridge.calls().is_empty());
    let preview_call = &cancel_preview.calls()[0];
    assert_eq!(preview_call.1, "org.example.Viewer");
    assert_eq!(preview_call.2, "background");
    assert_eq!(preview_call.3.filename, "scene.png");
    assert!(preview_call.3.preview_path.is_some());
    assert!(
        !PathBuf::from(preview_call.3.preview_path.as_deref().expect("path")).exists(),
        "preview PNG must be removed after confirmation returns"
    );

    let approve_preview = Arc::new(MockPreview::returning(Ok(true)));
    let backend_approve =
        WallpaperBackend::with_deps(requests.clone(), bridge.clone(), approve_preview)
            .with_preview_root(preview_root.clone());
    let h2 = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/wp2").expect("h2");
    let code = backend_approve
        .set_wallpaper_uri(
            PortalCallContext::local(),
            h2,
            "org.example.Viewer".to_owned(),
            String::new(),
            uri.clone(),
            preview_opts.clone(),
        )
        .await;
    assert_eq!(code, PORTAL_RESPONSE_SUCCESS);
    let calls = bridge.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0, "org.example.Viewer");
    assert_eq!(calls[0].2, WallpaperTarget::Background.as_wire());
    let pinned = PathBuf::from(&calls[0].1);
    assert!(
        pinned.starts_with(&preview_root),
        "expected pinned path under preview_root, got {}",
        pinned.display()
    );
    assert_ne!(pinned, fs::canonicalize(&wp_path).expect("canon"));
    assert_eq!(
        fs::read(&pinned).expect("read pinned"),
        fs::read(&wp_path).expect("read orig")
    );

    let unavailable = Arc::new(MockPreview::returning(Err(
        WallpaperPreviewError::Unavailable,
    )));
    let backend_unavail =
        WallpaperBackend::with_deps(requests.clone(), bridge.clone(), unavailable)
            .with_preview_root(preview_root.clone());
    let h3 = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/wp3").expect("h3");
    let code = backend_unavail
        .set_wallpaper_uri(
            PortalCallContext::local(),
            h3,
            "org.example.Viewer".to_owned(),
            String::new(),
            uri.clone(),
            preview_opts.clone(),
        )
        .await;
    assert_eq!(code, PORTAL_RESPONSE_OTHER);

    let hanging = Arc::new(MockPreview::hang());
    let backend_close = WallpaperBackend::with_deps(requests.clone(), bridge, hanging)
        .with_preview_root(preview_root);
    let h4 = OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/wp4").expect("h4");
    let h4_path = h4.to_string();
    let req_clone = requests.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(25)).await;
        let _ = req_clone.cancel_by_path(&h4_path);
    });
    let code = backend_close
        .set_wallpaper_uri(
            PortalCallContext::local(),
            h4,
            "org.example.Viewer".to_owned(),
            String::new(),
            uri,
            preview_opts,
        )
        .await;
    assert_eq!(code, PORTAL_RESPONSE_CANCELLED);
}

#[test]
fn parse_file_uri_accepts_uppercase_scheme_and_strips_bidi_filename() {
    assert_eq!(
        parse_file_uri("FILE:///tmp/wall.png").expect("uppercase scheme"),
        PathBuf::from("/tmp/wall.png")
    );
    let tmp = TempDirGuard::new("bidi");
    let tricky = tmp.path().join("photo\u{202e}gnp.png");
    save_test_image(&tricky, 16, 16, ImageFormat::Png);
    let validated = validate_wallpaper_file(&tricky, false).expect("validate");
    assert!(!validated.filename.contains('\u{202e}'));
    assert_eq!(validated.extension, "png");
    assert!(!validated.validated_bytes.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_same_image_pinning_succeeds() {
    let tmp = TempDirGuard::new("conc_pin");
    let preview_root = tmp.path().join("pinned");
    let wp_path = tmp.path().join("same.png");
    save_test_image(&wp_path, 64, 48, ImageFormat::Png);
    let uri = format!("file://{}", wp_path.display());
    let bridge = Arc::new(RecordingBridge::ok());
    let preview = Arc::new(MockPreview::returning(Ok(true)));
    let backend = WallpaperBackend::with_deps(RequestRegistry::new(), bridge, preview)
        .with_preview_root(preview_root);

    let mut tasks = Vec::new();
    for idx in 0..8_u32 {
        let b = backend.clone();
        let u = uri.clone();
        let h = OwnedObjectPath::try_from(format!(
            "/org/freedesktop/portal/desktop/request/wp/conc_{idx}"
        ))
        .expect("handle");
        tasks.push(tokio::spawn(async move {
            b.set_wallpaper_uri(
                PortalCallContext::local(),
                h,
                "org.example.Conc".to_owned(),
                String::new(),
                u,
                HashMap::new(),
            )
            .await
        }));
    }
    for task in tasks {
        assert_eq!(task.await.expect("join"), PORTAL_RESPONSE_SUCCESS);
    }
}

fn dir_entries_with_prefix(dir: &std::path::Path, prefix: &str) -> Vec<PathBuf> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    rd.filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(prefix))
        })
        .collect()
}

struct InspectingPreview {
    root: PathBuf,
    outcome: Result<bool, WallpaperPreviewError>,
    saw_staged_0600: std::sync::atomic::AtomicBool,
}

impl WallpaperPreviewClient for InspectingPreview {
    fn confirm_wallpaper<'a>(
        &'a self,
        _request_id: &'a str,
        _app_id: &'a str,
        _target: &'a str,
        _preview: &'a WallpaperPreviewRequest,
        _cancel_token: &'a RequestCancelToken,
    ) -> WallpaperFuture<'a, Result<bool, WallpaperPreviewError>> {
        use std::os::unix::fs::PermissionsExt;
        let tmps = dir_entries_with_prefix(&self.root, ".tmp-");
        let wps = dir_entries_with_prefix(&self.root, "wp-");
        if tmps.len() == 1
            && wps.is_empty()
            && fs::metadata(&tmps[0])
                .map(|m| m.permissions().mode() & 0o777 == 0o600)
                .unwrap_or(false)
        {
            self.saw_staged_0600.store(true, Ordering::Release);
        }
        let outcome = match &self.outcome {
            Ok(val) => Ok(*val),
            Err(_) => Err(WallpaperPreviewError::Unavailable),
        };
        Box::pin(async move { outcome })
    }
}

#[tokio::test]
async fn preview_staging_cleans_temp_files_and_persists_0600_on_approve() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDirGuard::new("staging");
    let wp_path = tmp.path().join("staged.png");
    save_test_image(&wp_path, 48, 32, ImageFormat::Png);
    let uri = file_uri(&wp_path);

    let mut preview_opts = HashMap::new();
    preview_opts.insert("show-preview".to_owned(), OwnedValue::from(true));

    let cancel_root = tmp.path().join("cancel-root");
    let cancel_preview = Arc::new(InspectingPreview {
        root: cancel_root.clone(),
        outcome: Ok(false),
        saw_staged_0600: std::sync::atomic::AtomicBool::new(false),
    });
    let cancel_backend = WallpaperBackend::with_deps(
        RequestRegistry::new(),
        Arc::new(RecordingBridge::ok()),
        cancel_preview.clone(),
    )
    .with_preview_root(cancel_root.clone());
    let h_cancel =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/stage_cancel")
            .expect("handle");
    assert_eq!(
        cancel_backend
            .set_wallpaper_uri(
                PortalCallContext::local(),
                h_cancel,
                "org.example.Stage".to_owned(),
                String::new(),
                uri.clone(),
                preview_opts.clone(),
            )
            .await,
        PORTAL_RESPONSE_CANCELLED
    );
    assert!(cancel_preview.saw_staged_0600.load(Ordering::Acquire));
    assert!(dir_entries_with_prefix(&cancel_root, ".tmp-").is_empty());
    assert!(dir_entries_with_prefix(&cancel_root, "wp-").is_empty());

    let unavail_root = tmp.path().join("unavail-root");
    let unavail_preview = Arc::new(InspectingPreview {
        root: unavail_root.clone(),
        outcome: Err(WallpaperPreviewError::Unavailable),
        saw_staged_0600: std::sync::atomic::AtomicBool::new(false),
    });
    let unavail_backend = WallpaperBackend::with_deps(
        RequestRegistry::new(),
        Arc::new(RecordingBridge::ok()),
        unavail_preview.clone(),
    )
    .with_preview_root(unavail_root.clone());
    let h_unavail =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/stage_unavail")
            .expect("handle");
    assert_eq!(
        unavail_backend
            .set_wallpaper_uri(
                PortalCallContext::local(),
                h_unavail,
                "org.example.Stage".to_owned(),
                String::new(),
                uri.clone(),
                preview_opts.clone(),
            )
            .await,
        PORTAL_RESPONSE_OTHER
    );
    assert!(unavail_preview.saw_staged_0600.load(Ordering::Acquire));
    assert!(dir_entries_with_prefix(&unavail_root, ".tmp-").is_empty());
    assert!(dir_entries_with_prefix(&unavail_root, "wp-").is_empty());

    let approve_root = tmp.path().join("approve-root");
    let approve_bridge = Arc::new(RecordingBridge::ok());
    let approve_preview = Arc::new(InspectingPreview {
        root: approve_root.clone(),
        outcome: Ok(true),
        saw_staged_0600: std::sync::atomic::AtomicBool::new(false),
    });
    let approve_backend = WallpaperBackend::with_deps(
        RequestRegistry::new(),
        approve_bridge.clone(),
        approve_preview.clone(),
    )
    .with_preview_root(approve_root.clone());
    let h_approve =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/stage_approve")
            .expect("handle");
    assert_eq!(
        approve_backend
            .set_wallpaper_uri(
                PortalCallContext::local(),
                h_approve,
                "org.example.Stage".to_owned(),
                String::new(),
                uri.clone(),
                preview_opts,
            )
            .await,
        PORTAL_RESPONSE_SUCCESS
    );
    assert!(approve_preview.saw_staged_0600.load(Ordering::Acquire));
    assert!(dir_entries_with_prefix(&approve_root, ".tmp-").is_empty());
    let pinned = PathBuf::from(&approve_bridge.calls()[0].1);
    assert_eq!(
        fs::metadata(&pinned).expect("meta").permissions().mode() & 0o777,
        0o600
    );
    assert_eq!(
        fs::read(&pinned).expect("pinned bytes"),
        fs::read(&wp_path).expect("orig bytes")
    );

    let direct_root = tmp.path().join("direct-root");
    let direct_bridge = Arc::new(RecordingBridge::ok());
    let direct_backend = WallpaperBackend::with_deps(
        RequestRegistry::new(),
        direct_bridge.clone(),
        Arc::new(MockPreview::returning(Err(
            WallpaperPreviewError::Unavailable,
        ))),
    )
    .with_preview_root(direct_root.clone());
    let h_direct =
        OwnedObjectPath::try_from("/org/freedesktop/portal/desktop/request/stage_direct")
            .expect("handle");
    assert_eq!(
        direct_backend
            .set_wallpaper_uri(
                PortalCallContext::local(),
                h_direct,
                "org.example.Stage".to_owned(),
                String::new(),
                uri,
                HashMap::new(),
            )
            .await,
        PORTAL_RESPONSE_SUCCESS
    );
    assert!(dir_entries_with_prefix(&direct_root, ".tmp-").is_empty());
    let direct_pinned = PathBuf::from(&direct_bridge.calls()[0].1);
    assert_eq!(
        fs::metadata(&direct_pinned)
            .expect("meta")
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
}
