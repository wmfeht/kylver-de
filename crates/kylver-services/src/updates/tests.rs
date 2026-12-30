// SPDX-License-Identifier: MIT

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;

use kylver_tokens::updates::{
    BuildInfo, BuildKind, DetectionReport, InstallSource, InstallerState, UpdateCheckStatus,
    UpdatesConfig, Version,
};
use tempfile::TempDir;

use super::*;
use crate::notifications::{NotificationService, NotificationsConfig};

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/signed-update")
}

#[test]
fn signed_manifest_fixture_verifies_and_rejects_tampering() {
    let dir = fixture_dir();
    let keys: Vec<String> = serde_json::from_str(
        &std::fs::read_to_string(dir.join("test-keys.json")).expect("test-keys.json"),
    )
    .expect("parse test keys");
    let key_refs: Vec<&str> = keys.iter().map(String::as_str).collect();

    let prod_keys = production_trusted_keys().expect("production keys");
    for key in &keys {
        assert!(
            !prod_keys.contains(key),
            "test fixture key must never appear in production trust store"
        );
    }

    let manifest = std::fs::read(dir.join(MANIFEST_NAME)).expect("manifest fixture");
    let sigs = std::fs::read(dir.join(SIGNATURES_NAME)).expect("signatures fixture");

    let verified = authenticate_with_keys(
        &manifest,
        &sigs,
        "v0.2.0",
        "x86_64-unknown-linux-gnu",
        "arch-pkg",
        &key_refs,
    )
    .expect("valid signed manifest");
    assert_eq!(verified.tag, "v0.2.0");
    assert_eq!(
        verified.artifact.name,
        "kylver-de-0.2.0-1-x86_64.pkg.tar.zst"
    );
    verified
        .verify_archive(&dir.join(&verified.artifact.name))
        .expect("archive matches signed size and sha256");

    // Overlapping rotation: verifying with only the second key still succeeds.
    authenticate_with_keys(
        &manifest,
        &sigs,
        "v0.2.0",
        "x86_64-unknown-linux-gnu",
        "arch-pkg",
        &[key_refs[1]],
    )
    .expect("secondary rotation key verifies");

    // Tampered manifest bytes fail closed.
    let mut tampered = manifest.clone();
    tampered.push(b' ');
    assert!(
        authenticate_with_keys(
            &tampered,
            &sigs,
            "v0.2.0",
            "x86_64-unknown-linux-gnu",
            "arch-pkg",
            &key_refs,
        )
        .is_err()
    );

    // Wrong tag fails closed.
    assert!(
        authenticate_with_keys(
            &manifest,
            &sigs,
            "v0.2.1",
            "x86_64-unknown-linux-gnu",
            "arch-pkg",
            &key_refs,
        )
        .is_err()
    );

    // Empty trust store fails closed.
    assert!(
        authenticate_with_keys(
            &manifest,
            &sigs,
            "v0.2.0",
            "x86_64-unknown-linux-gnu",
            "arch-pkg",
            &[],
        )
        .is_err()
    );
}

#[test]
fn update_service_opt_in_default_and_notification_deduplication() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let hits = Arc::new(AtomicUsize::new(0));
    let hits_server = Arc::clone(&hits);

    let server = thread::spawn(move || {
        for stream in listener.incoming().take(4) {
            let Ok(mut stream) = stream else { break };
            let mut req_buf = [0_u8; 2048];
            let n = stream.read(&mut req_buf).unwrap_or(0);
            let req = String::from_utf8_lossy(&req_buf[..n]);
            let count = hits_server.fetch_add(1, Ordering::AcqRel);
            let (status, body) = if req.contains("GET /releases/latest") {
                if req
                    .to_ascii_lowercase()
                    .contains("if-none-match: \"etag-v020\"")
                {
                    ("304 Not Modified", String::new())
                } else {
                    (
                        "200 OK",
                        format!(
                            r#"{{
                              "tag_name": "v0.2.0",
                              "draft": false,
                              "prerelease": false,
                              "published_at": "2026-06-01T00:00:00Z",
                              "body": "First stable release",
                              "assets": [
                                {{"name": "{MANIFEST_NAME}", "browser_download_url": "https://example.invalid/m"}},
                                {{"name": "{SIGNATURES_NAME}", "browser_download_url": "https://example.invalid/s"}},
                                {{"name": "kylver-de-0.2.0-1-{arch}.pkg.tar.zst", "browser_download_url": "https://example.invalid/p"}}
                              ]
                            }}"#,
                            arch = std::env::consts::ARCH
                        ),
                    )
                }
            } else if req.contains("GET /commits/v0.2.0") {
                (
                    "200 OK",
                    r#"{"sha":"0123456789abcdef0123456789abcdef01234567"}"#.to_owned(),
                )
            } else if req.contains("GET /stable/Cargo.toml") {
                (
                    "200 OK",
                    "[workspace.package]\nversion = \"0.2.0\"\n".to_owned(),
                )
            } else {
                ("404 Not Found", "{}".to_owned())
            };
            let etag_header = if status.starts_with("200") && req.contains("GET /releases/latest") {
                "ETag: \"etag-v020\"\r\n"
            } else {
                ""
            };
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{etag_header}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            if count >= 3 {
                break;
            }
        }
    });

    let tmp = TempDir::new().expect("tempdir");
    let notifications = NotificationService::in_memory(NotificationsConfig::default());
    let endpoints = ProbeEndpoints {
        api_root: format!("http://{addr}/releases"),
        commits_root: format!("http://{addr}/commits"),
        releases_url: format!("http://{addr}/web/releases"),
        nix_manifest_url: format!("http://{addr}/stable/Cargo.toml"),
    };
    let build = BuildInfo {
        version: "0.1.0-alpha.1".to_owned(),
        release_tag: Some("v0.1.0-alpha.1".to_owned()),
        commit: None,
        build_kind: BuildKind::Alpha,
        updater_enabled: true,
    };
    let detection = DetectionReport {
        executable: None,
        source: InstallSource::InstallScript {
            state: InstallerState {
                origin: Some("release-pkg".to_owned()),
                ..InstallerState::default()
            },
        },
    };
    let svc = UpdateService::from_parts(
        UpdatesConfig::default(),
        build,
        detection,
        UpdatePaths::from_root(tmp.path()),
        endpoints.clone(),
        Some(notifications.clone()),
        false,
    );

    // Default config is opt-in: automatic checks stay off.
    assert!(!svc.should_run_automatic_check());

    // Manual check still works and emits exactly one notification for v0.2.0.
    let first = svc.check_now_blocking(true);
    assert!(matches!(first.status, UpdateCheckStatus::Available { .. }));
    assert!(first.has_visible_update());
    assert_eq!(notifications.snapshot().active_toasts.len(), 1);

    // Second check hits 304 Not Modified via ETag and does not emit a duplicate toast.
    let second = svc.check_now_blocking(true);
    assert!(matches!(second.status, UpdateCheckStatus::Available { .. }));
    assert_eq!(notifications.snapshot().active_toasts.len(), 1);

    // Skipping v0.2.0 hides the update indicator.
    let skipped = svc.skip_version("v0.2.0");
    assert!(!skipped.has_visible_update());

    // Nix stable Cargo.toml probe parses workspace version cleanly.
    let nix_ver = fetch_nix_stable_version(&endpoints.nix_manifest_url)
        .expect("nix fetch")
        .expect("nix version");
    assert_eq!(nix_ver, Version::parse("0.2.0").expect("0.2.0"));

    let _ = server.join();
    assert!(hits.load(Ordering::Acquire) >= 3);
}

#[test]
fn update_service_respects_env_disabled_and_hydrates_disk_cache() {
    let tmp = TempDir::new().expect("tempdir");
    let build = BuildInfo {
        version: "0.1.0-alpha.1".to_owned(),
        release_tag: Some("v0.1.0-alpha.1".to_owned()),
        commit: None,
        build_kind: BuildKind::Alpha,
        updater_enabled: true,
    };
    let detection = DetectionReport {
        executable: None,
        source: InstallSource::InstallScript {
            state: InstallerState {
                origin: Some("release-pkg".to_owned()),
                ..InstallerState::default()
            },
        },
    };
    let dead_endpoints = ProbeEndpoints {
        api_root: "http://127.0.0.1:1/releases".to_owned(),
        commits_root: "http://127.0.0.1:1/commits".to_owned(),
        releases_url: "https://github.com/wmfeht/kylver-de/releases".to_owned(),
        nix_manifest_url: "http://127.0.0.1:1/Cargo.toml".to_owned(),
    };

    // env_disabled prevents even forced checks from making network requests.
    let disabled_svc = UpdateService::from_parts(
        UpdatesConfig::default(),
        build.clone(),
        detection.clone(),
        UpdatePaths::from_root(tmp.path()),
        dead_endpoints.clone(),
        None,
        true,
    );
    let snap = disabled_svc.check_now_blocking(true);
    assert!(matches!(snap.status, UpdateCheckStatus::Idle));

    // Pre-populated cache on disk hydrates immediately on startup and refresh_from_disk.
    let cache_path = tmp
        .path()
        .join(kylver_tokens::updates::UPDATE_CHECK_CACHE_FILENAME);
    let cache = kylver_tokens::updates::UpdateCheckCache {
        channel: "stable".to_owned(),
        checked_at: 1_700_000_000,
        etag: None,
        releases: vec![kylver_tokens::updates::CachedRelease {
            tag: "v0.2.0".to_owned(),
            draft: false,
            prerelease: false,
            has_signed_manifest: true,
            asset_name: Some(format!(
                "kylver-de-0.2.0-1-{}.pkg.tar.zst",
                std::env::consts::ARCH
            )),
            download_url: Some("https://example.invalid/p".to_owned()),
            published_at: None,
            notes: "Hydrated notes".to_owned(),
            commit: None,
        }],
        failure: None,
        retry_after_unix_secs: None,
    };
    cache::write_check_cache(&cache_path, &cache);

    let hydrated = UpdateService::from_parts(
        UpdatesConfig::default(),
        build,
        detection,
        UpdatePaths::from_root(tmp.path()),
        dead_endpoints,
        None,
        false,
    );
    assert!(matches!(
        hydrated.snapshot().status,
        UpdateCheckStatus::Available { .. }
    ));
    assert!(hydrated.snapshot().has_visible_update());

    // Simulate another process (e.g., kylverctl update skip v0.2.0) writing update-state.toml.
    let state_path = tmp
        .path()
        .join(kylver_tokens::updates::UPDATE_STATE_FILENAME);
    cache::write_update_state(
        &state_path,
        &kylver_tokens::updates::UpdateState {
            skipped_tag: Some("v0.2.0".to_owned()),
            ..kylver_tokens::updates::UpdateState::default()
        },
    );
    let refreshed = hydrated.refresh_from_disk();
    assert_eq!(refreshed.skipped_tag.as_deref(), Some("v0.2.0"));
    assert!(!refreshed.has_visible_update());

    // Non-canonical tags are rejected by parse_update_skip_action_key and skip_version.
    assert!(parse_update_skip_action_key(Some("kylver-update-skip:../evil")).is_none());
    assert_eq!(
        parse_update_skip_action_key(Some("kylver-update-skip:v0.2.0")),
        Some("v0.2.0")
    );
}
