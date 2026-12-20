// SPDX-License-Identifier: MIT

use std::{
    os::unix::fs::PermissionsExt,
    sync::atomic::{AtomicU64, Ordering},
};

use tokio::time::sleep;

use super::*;
use crate::request::validate_object_path;

static SHOT_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TestDir {
    path: PathBuf,
}

impl TestDir {
    fn new(tag: &str) -> Self {
        let seq = SHOT_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "kylver-portal-shot-test-{}-{}-{seq}",
            std::process::id(),
            tag
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

struct MockScreenshotProvider {
    interactive_delay: Duration,
    interactive_path: PathBuf,
    sample_rgb: (u8, u8, u8),
}

impl ScreenshotProvider for MockScreenshotProvider {
    fn capture_noninteractive<'a>(
        &'a self,
        cancel_token: RequestCancelToken,
    ) -> ScreenshotFuture<'a, CapturedImage> {
        Box::pin(async move {
            if cancel_token.is_cancelled() {
                return Err(ScreenshotError::Cancelled);
            }
            CapturedImage::new(
                2,
                2,
                vec![
                    255, 0, 0, 255, // (0, 0) red
                    0, 255, 0, 255, // (1, 0) green
                    0, 0, 255, 255, // (0, 1) blue
                    51, 102, 153, 255, // (1, 1) slate
                ],
            )
            .map_err(|err| ScreenshotError::Capture(err.to_string()))
        })
    }

    fn capture_interactive<'a>(
        &'a self,
        cancel_token: RequestCancelToken,
    ) -> ScreenshotFuture<'a, PathBuf> {
        let delay = self.interactive_delay;
        let path = self.interactive_path.clone();
        Box::pin(async move {
            tokio::select! {
                biased;
                () = cancel_token.cancelled() => Err(ScreenshotError::Cancelled),
                () = sleep(delay) => Ok(path),
            }
        })
    }

    fn pick_color_rgb8<'a>(
        &'a self,
        cancel_token: RequestCancelToken,
    ) -> ScreenshotFuture<'a, (u8, u8, u8)> {
        let rgb = self.sample_rgb;
        Box::pin(async move {
            if cancel_token.is_cancelled() {
                return Err(ScreenshotError::Cancelled);
            }
            Ok(rgb)
        })
    }
}

#[test]
fn encodes_rfc8089_file_uris_with_spaces_utf8_hash_and_percent() {
    let uri = path_to_file_uri(Path::new("/home/user/My Shots/100% #1 café.png"))
        .expect("valid absolute path");
    assert_eq!(
        uri,
        "file:///home/user/My%20Shots/100%25%20%231%20caf%C3%A9.png"
    );
    assert!(path_to_file_uri(Path::new("relative/shot.png")).is_err());
}

#[test]
fn converts_rgb8_to_portal_srgb_and_samples_pixels() {
    assert_eq!(rgb8_to_portal_srgb(0, 0, 0), (0.0, 0.0, 0.0));
    assert_eq!(rgb8_to_portal_srgb(255, 255, 255), (1.0, 1.0, 1.0));
    let (r, g, b) = rgb8_to_portal_srgb(51, 102, 204);
    assert!((r - 0.2).abs() < 1e-12);
    assert!((g - 0.4).abs() < 1e-12);
    assert!((b - 0.8).abs() < 1e-12);

    let img = CapturedImage::new(
        2,
        2,
        vec![
            10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255,
        ],
    )
    .expect("img");
    assert_eq!(sample_pixel_rgb8(&img, 0, 0), Some((10, 20, 30)));
    assert_eq!(sample_pixel_rgb8(&img, 1, 0), Some((40, 50, 60)));
    assert_eq!(sample_pixel_rgb8(&img, 1, 1), Some((100, 110, 120)));
    assert_eq!(sample_pixel_rgb8(&img, 2, 0), None);
}

#[tokio::test]
async fn noninteractive_screenshot_writes_atomic_0600_png_and_returns_file_uri() {
    let temp = TestDir::new("atomic-png");
    let shot_dir = temp.path.join("portal-screenshots");
    let req_reg = RequestRegistry::new();
    let provider = Arc::new(MockScreenshotProvider {
        interactive_delay: Duration::from_millis(10),
        interactive_path: temp.path.join("interactive.png"),
        sample_rgb: (51, 102, 204),
    });
    let backend =
        ScreenshotBackend::with_provider(req_reg, provider).with_screenshots_dir(shot_dir.clone());

    let handle =
        validate_object_path("/org/freedesktop/portal/desktop/request/1/shot1").expect("handle");
    let (code, res) = backend
        .screenshot(
            None,
            None,
            handle,
            "org.example.App".to_owned(),
            String::new(),
            HashMap::new(),
        )
        .await;
    assert_eq!(code, PORTAL_RESPONSE_SUCCESS);

    let uri: &str = res.get("uri").expect("uri").try_into().expect("uri str");
    assert!(uri.starts_with("file://"));
    assert!(uri.ends_with(".png"));

    let saved_path = PathBuf::from(uri.trim_start_matches("file://"));
    assert!(saved_path.is_file());
    let dir_mode = fs::metadata(&shot_dir)
        .expect("dir meta")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(dir_mode, 0o700);
    let file_mode = fs::metadata(&saved_path)
        .expect("file meta")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(file_mode, 0o600);

    let bytes = fs::read(&saved_path).expect("read png");
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
}

#[tokio::test]
async fn interactive_screenshot_cancel_returns_code_1_and_pick_color_returns_srgb() {
    let temp = TestDir::new("interactive-and-color");
    let req_reg = RequestRegistry::new();
    let provider = Arc::new(MockScreenshotProvider {
        interactive_delay: Duration::from_secs(10),
        interactive_path: temp.path.join("never.png"),
        sample_rgb: (255, 0, 128),
    });
    let backend = ScreenshotBackend::with_provider(req_reg.clone(), provider);

    // Interactive screenshot cancelled via Request.Close() -> code 1.
    let h_cancel =
        validate_object_path("/org/freedesktop/portal/desktop/request/1/ic").expect("handle");
    let req_bg = req_reg.clone();
    let h_str = h_cancel.to_string();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let _ = req_bg.cancel_by_path(&h_str);
    });
    let mut opts = HashMap::new();
    opts.insert("interactive".to_owned(), OwnedValue::from(true));
    let (code, res) = backend
        .screenshot(
            None,
            None,
            h_cancel,
            "org.example.App".to_owned(),
            String::new(),
            opts,
        )
        .await;
    assert_eq!(code, PORTAL_RESPONSE_CANCELLED);
    assert!(res.is_empty());

    // PickColor returns normalized (f64, f64, f64).
    let h_color =
        validate_object_path("/org/freedesktop/portal/desktop/request/1/pc").expect("handle");
    let (c_code, c_res) = backend
        .pick_color(
            None,
            None,
            h_color,
            "org.example.App".to_owned(),
            String::new(),
            HashMap::new(),
        )
        .await;
    assert_eq!(c_code, PORTAL_RESPONSE_SUCCESS);
    let color: (f64, f64, f64) = c_res
        .get("color")
        .expect("color")
        .clone()
        .try_into()
        .expect("color (ddd)");
    assert!((color.0 - 1.0).abs() < 1e-12);
    assert!((color.1 - 0.0).abs() < 1e-12);
    assert!((color.2 - (128.0 / 255.0)).abs() < 1e-12);
}

#[test]
fn dbus_interface_exposes_screenshot_v2_contract_and_refuses_symlinks() {
    use zbus::object_server::Interface;

    // Focused output extraction supports real CompositorSnapshot outputs array + flat fallback.
    let snapshot_json = serde_json::json!({
        "outputs": [
            { "name": "DP-1", "focused": false },
            { "name": "HDMI-A-1", "focused": true }
        ]
    });
    assert_eq!(
        extract_focused_output_name(&snapshot_json),
        Some("HDMI-A-1")
    );
    let fallback_json = serde_json::json!({ "focused_output": "eDP-1" });
    assert_eq!(extract_focused_output_name(&fallback_json), Some("eDP-1"));

    let temp = TestDir::new("symlink-shot");
    let real_dir = temp.path.join("real");
    fs::create_dir_all(&real_dir).expect("create real dir");
    let link_dir = temp.path.join("link-shots");
    std::os::unix::fs::symlink(&real_dir, &link_dir).expect("symlink dir");
    assert!(matches!(
        write_png_atomic(&link_dir, b"\x89PNG\r\n\x1a\n"),
        Err(ScreenshotError::SymlinkRefused(_))
    ));

    let provider = Arc::new(MockScreenshotProvider {
        interactive_delay: Duration::ZERO,
        interactive_path: temp.path.join("out.png"),
        sample_rgb: (0, 0, 0),
    });
    let iface = ScreenshotDbusInterface {
        backend: ScreenshotBackend::with_provider(RequestRegistry::new(), provider),
    };
    assert_eq!(
        ScreenshotDbusInterface::name(),
        crate::PORTAL_SCREENSHOT_INTERFACE
    );
    assert_eq!(iface.version(), SCREENSHOT_VERSION);
    let mut xml = String::new();
    iface.introspect_to_writer(&mut xml, 0);
    assert!(xml.contains("Screenshot"), "missing Screenshot: {xml}");
    assert!(xml.contains("PickColor"), "missing PickColor: {xml}");
    assert!(
        xml.contains("name=\"version\" type=\"u\" access=\"read\""),
        "missing version property: {xml}"
    );
}
