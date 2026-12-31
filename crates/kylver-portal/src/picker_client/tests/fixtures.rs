// SPDX-License-Identifier: MIT

use super::{
    CaptureCatalog, OutputCatalogEntry, PortalCandidate, PortalSourceKind, ToplevelCatalogEntry,
};
use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
};
use wayland_client::protocol::wl_output;

static THUMB_TEST_SEQ: AtomicU64 = AtomicU64::new(0);

pub(super) struct TestTempRoot {
    pub(super) path: PathBuf,
}

impl TestTempRoot {
    pub(super) fn new(tag: &str) -> Self {
        let seq = THUMB_TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "kylver-portal-picker-test-{}-{}-{seq}",
            std::process::id(),
            tag
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp root");
        Self { path }
    }
}

impl Drop for TestTempRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

pub(super) fn sample_candidates() -> Vec<PortalCandidate> {
    vec![
        PortalCandidate {
            id: "monitor:DP-1".to_owned(),
            kind: PortalSourceKind::Monitor,
            title: "DP-1".to_owned(),
            subtitle: "2560×1440 @ 144 Hz".to_owned(),
            app_id: None,
            width: 2560,
            height: 1440,
            thumbnail_path: None,
            icon_name: None,
            icon_path: None,
        },
        PortalCandidate {
            id: "window:win-7".to_owned(),
            kind: PortalSourceKind::Window,
            title: "Terminal".to_owned(),
            subtitle: "org.example.Terminal".to_owned(),
            app_id: Some("org.example.Terminal".to_owned()),
            width: 1280,
            height: 720,
            thumbnail_path: None,
            icon_name: None,
            icon_path: None,
        },
    ]
}

pub(super) fn thumbnail_catalog() -> CaptureCatalog {
    let mut catalog = CaptureCatalog::new();
    catalog.upsert_output(OutputCatalogEntry {
        global_id: 1,
        connector_name: "DP-1".to_owned(),
        description: "Fast Monitor".to_owned(),
        logical_x: 0,
        logical_y: 0,
        logical_width: 1920,
        logical_height: 1080,
        mode_width: 1920,
        mode_height: 1080,
        refresh_mhz: 60_000,
        scale: 1,
        transform: wl_output::Transform::Normal,
        wl_output: None,
    });
    catalog.upsert_toplevel(ToplevelCatalogEntry {
        identifier: "slow-win".to_owned(),
        app_id: "org.example.Slow".to_owned(),
        title: "Slow Window".to_owned(),
        handle: None,
    });
    catalog
}
