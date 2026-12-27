// SPDX-License-Identifier: MIT

use std::fs::{self, File};
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{CheckStatus, DoctorCheck, DoctorContext, push_unique};

pub(super) fn check_hardware_seat(ctx: &DoctorContext) -> Vec<DoctorCheck> {
    let (valid_icds, invalid_explicit) =
        collect_valid_vulkan_icds(&ctx.vulkan_icd_dirs, ctx.vk_icd_filenames.as_deref());
    let mut checks = vec![
        check_drm_devices(&ctx.dri_dir),
        format_vulkan_icd_check(&ctx.vulkan_icd_dirs, &valid_icds, &invalid_explicit),
        check_seat_provider(
            &ctx.systemd_seats_dir,
            &ctx.seatd_socket_path,
            ctx.libseat_backend.as_deref(),
        ),
    ];
    checks.extend(super::multi_gpu::check_multi_gpu(ctx, &valid_icds));
    checks
}

#[derive(Default)]
struct DrmNodes {
    readable: Vec<String>,
    unreadable: Vec<String>,
}

impl DrmNodes {
    fn probe(&mut self, name: String, path: &Path) {
        if File::open(path).is_ok() {
            self.readable.push(name);
        } else {
            self.unreadable.push(name);
        }
    }

    fn sort(&mut self) {
        self.readable.sort();
        self.unreadable.sort();
    }

    fn is_empty(&self) -> bool {
        self.readable.is_empty() && self.unreadable.is_empty()
    }

    fn append_details(&self, parts: &mut Vec<String>, label: &str) {
        if !self.readable.is_empty() {
            parts.push(format!("readable {label}: {}", self.readable.join(", ")));
        }
        if !self.unreadable.is_empty() {
            parts.push(format!(
                "unreadable {label}: {}",
                self.unreadable.join(", ")
            ));
        }
    }
}

fn probe_drm_nodes(entries: fs::ReadDir) -> (DrmNodes, DrmNodes) {
    let mut cards = DrmNodes::default();
    let mut renders = DrmNodes::default();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        if name.starts_with("card") {
            cards.probe(name, &path);
        } else if name.starts_with("renderD") {
            renders.probe(name, &path);
        }
    }
    cards.sort();
    renders.sort();
    (cards, renders)
}

fn check_drm_devices(dri_dir: &Path) -> DoctorCheck {
    let entries = match fs::read_dir(dri_dir) {
        Ok(entries) => entries,
        Err(err) => {
            return DoctorCheck {
                id: "hardware_seat.drm",
                category: "hardware_seat",
                status: CheckStatus::Warn,
                summary: format!(
                    "DRM device directory {} is unavailable (headless backend only)",
                    dri_dir.display()
                ),
                detail: Some(err.to_string()),
                remediation: Some(
                    "Verify GPU kernel drivers are loaded and `/dev/dri` exists for KMS sessions"
                        .to_owned(),
                ),
            };
        }
    };

    let (cards, renders) = probe_drm_nodes(entries);
    if cards.is_empty() && renders.is_empty() {
        return DoctorCheck {
            id: "hardware_seat.drm",
            category: "hardware_seat",
            status: CheckStatus::Warn,
            summary: format!(
                "No DRM card* or renderD* nodes found in {}",
                dri_dir.display()
            ),
            detail: None,
            remediation: Some(
                "Ensure DRM/KMS GPU drivers are loaded (`ls -l /dev/dri`)".to_owned(),
            ),
        };
    }

    let mut detail_parts = Vec::new();
    cards.append_details(&mut detail_parts, "cards");
    renders.append_details(&mut detail_parts, "render nodes");

    if has_full_drm_access(&cards, &renders) {
        DoctorCheck {
            id: "hardware_seat.drm",
            category: "hardware_seat",
            status: CheckStatus::Pass,
            summary: format!(
                "DRM devices readable ({} card(s), {} render node(s))",
                cards.readable.len(),
                renders.readable.len()
            ),
            detail: Some(detail_parts.join("; ")),
            remediation: None,
        }
    } else {
        DoctorCheck {
            id: "hardware_seat.drm",
            category: "hardware_seat",
            status: CheckStatus::Warn,
            summary: format!("Incomplete DRM device access in {}", dri_dir.display()),
            detail: Some(detail_parts.join("; ")),
            remediation: Some(
                "Add your user to the `video` and `render` groups or launch via systemd-logind/seatd"
                    .to_owned(),
            ),
        }
    }
}

fn has_full_drm_access(cards: &DrmNodes, renders: &DrmNodes) -> bool {
    let has_both = !cards.readable.is_empty() && !renders.readable.is_empty();
    has_both && cards.unreadable.is_empty() && renders.unreadable.is_empty()
}

fn explicit_icds(vk_icd_filenames: Option<&str>) -> (Vec<PathBuf>, Vec<String>) {
    let mut valid_manifests = Vec::new();
    let mut invalid_explicit = Vec::new();

    if let Some(raw) = vk_icd_filenames.filter(|s| !s.trim().is_empty()) {
        for entry in raw.split(':').filter(|s| !s.trim().is_empty()) {
            let path = PathBuf::from(entry);
            if is_valid_json_file(&path) {
                push_unique(&mut valid_manifests, path);
            } else {
                invalid_explicit.push(entry.to_owned());
            }
        }
    }

    (valid_manifests, invalid_explicit)
}

fn collect_directory_icds(dir: &Path, valid_manifests: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut dir_paths: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
        .collect();
    dir_paths.sort();
    for path in dir_paths {
        if is_valid_json_file(&path) {
            push_unique(valid_manifests, path);
        }
    }
}

fn collect_valid_vulkan_icds(
    icd_dirs: &[PathBuf],
    vk_icd_filenames: Option<&str>,
) -> (Vec<PathBuf>, Vec<String>) {
    let (mut valid_manifests, invalid_explicit) = explicit_icds(vk_icd_filenames);
    for dir in icd_dirs {
        collect_directory_icds(dir, &mut valid_manifests);
    }
    (valid_manifests, invalid_explicit)
}

fn format_vulkan_icd_check(
    icd_dirs: &[PathBuf],
    valid_manifests: &[PathBuf],
    invalid_explicit: &[String],
) -> DoctorCheck {
    let valid_list: Vec<String> = valid_manifests
        .iter()
        .map(|p| p.display().to_string())
        .collect();

    if !valid_manifests.is_empty() && invalid_explicit.is_empty() {
        return DoctorCheck {
            id: "hardware_seat.vulkan_icd",
            category: "hardware_seat",
            status: CheckStatus::Pass,
            summary: format!(
                "Found {} Vulkan ICD JSON manifest(s)",
                valid_manifests.len()
            ),
            detail: Some(valid_list.join(", ")),
            remediation: None,
        };
    }

    if !valid_manifests.is_empty() {
        return DoctorCheck {
            id: "hardware_seat.vulkan_icd",
            category: "hardware_seat",
            status: CheckStatus::Warn,
            summary: format!(
                "Found {} valid Vulkan ICD manifest(s), but VK_ICD_FILENAMES has invalid entries",
                valid_manifests.len()
            ),
            detail: Some(format!(
                "valid: {}; invalid VK_ICD_FILENAMES: {}",
                valid_list.join(", "),
                invalid_explicit.join(", ")
            )),
            remediation: Some(
                "Fix or unset VK_ICD_FILENAMES so every path points to a readable Vulkan ICD JSON file"
                    .to_owned(),
            ),
        };
    }

    missing_vulkan_icds(icd_dirs, invalid_explicit)
}

fn missing_vulkan_icds(icd_dirs: &[PathBuf], invalid_explicit: &[String]) -> DoctorCheck {
    if !invalid_explicit.is_empty() {
        return DoctorCheck {
            id: "hardware_seat.vulkan_icd",
            category: "hardware_seat",
            status: CheckStatus::Fail,
            summary: "VK_ICD_FILENAMES points to missing or invalid Vulkan ICD JSON manifests"
                .to_owned(),
            detail: Some(format!("invalid: {}", invalid_explicit.join(", "))),
            remediation: Some(
                "Fix or unset VK_ICD_FILENAMES and install Vulkan GPU driver ICD packages"
                    .to_owned(),
            ),
        };
    }

    DoctorCheck {
        id: "hardware_seat.vulkan_icd",
        category: "hardware_seat",
        status: CheckStatus::Warn,
        summary: "No Vulkan ICD JSON manifests found".to_owned(),
        detail: Some(format!(
            "Searched: {}",
            icd_dirs
                .iter()
                .map(|d| d.display().to_string())
                .collect::<Vec<_>>()
                .join(", ")
        )),
        remediation: Some(
            "Install Vulkan drivers for your GPU (e.g. vulkan-radeon, vulkan-intel, nvidia-utils, or vulkan-swrast)"
                .to_owned(),
        ),
    }
}

fn is_valid_json_file(path: &Path) -> bool {
    fs::read_to_string(path)
        .ok()
        .is_some_and(|text| serde_json::from_str::<Value>(&text).is_ok())
}

fn check_seat_provider(
    systemd_seats_dir: &Path,
    seatd_socket_path: &Path,
    libseat_backend: Option<&str>,
) -> DoctorCheck {
    let has_logind = systemd_seats_dir.is_dir();
    let has_seatd = fs::metadata(seatd_socket_path).is_ok_and(|meta| !meta.is_dir());

    let mut providers = Vec::new();
    if has_logind {
        providers.push(format!("systemd-logind ({})", systemd_seats_dir.display()));
    }
    if has_seatd {
        providers.push(format!("seatd ({})", seatd_socket_path.display()));
    }

    let backend = libseat_backend.filter(|s| !s.trim().is_empty());
    match backend {
        Some("seatd") if !has_seatd => {
            return missing_seat_backend(
                "seatd",
                seatd_socket_path,
                "Start seatd (`systemctl enable --now seatd`) or unset LIBSEAT_BACKEND",
            );
        }
        Some("logind") if !has_logind => {
            return missing_seat_backend(
                "logind",
                systemd_seats_dir,
                "Ensure systemd-logind is active or unset LIBSEAT_BACKEND",
            );
        }
        _ => {}
    }

    let backend_note = backend.map(|b| format!("LIBSEAT_BACKEND={b}"));
    if !providers.is_empty() {
        let summary = format!("Seat provider available: {}", providers.join(", "));
        let mut detail_parts = providers;
        detail_parts.extend(backend_note);
        return DoctorCheck {
            id: "hardware_seat.seat_provider",
            category: "hardware_seat",
            status: CheckStatus::Pass,
            summary,
            detail: Some(detail_parts.join("; ")),
            remediation: None,
        };
    }

    DoctorCheck {
        id: "hardware_seat.seat_provider",
        category: "hardware_seat",
        status: CheckStatus::Warn,
        summary: "No seat provider detected (neither systemd-logind nor seatd)".to_owned(),
        detail: Some(format!(
            "Checked {} and {}{}",
            systemd_seats_dir.display(),
            seatd_socket_path.display(),
            backend_note
                .map(|n| format!(" ({n})"))
                .unwrap_or_default()
        )),
        remediation: Some(
            "Ensure systemd-logind is running or enable seatd for DRM/KMS input & display seat access"
                .to_owned(),
        ),
    }
}

fn missing_seat_backend(backend: &str, path: &Path, remediation: &str) -> DoctorCheck {
    let note = format!("LIBSEAT_BACKEND={backend}");
    DoctorCheck {
        id: "hardware_seat.seat_provider",
        category: "hardware_seat",
        status: CheckStatus::Warn,
        summary: format!("{note} is set, but {} was not found", path.display()),
        detail: Some(note),
        remediation: Some(remediation.to_owned()),
    }
}
