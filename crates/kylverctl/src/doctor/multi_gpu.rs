// SPDX-License-Identifier: MIT

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::{CheckStatus, DoctorCheck, DoctorContext};

const VENDOR_INTEL: &str = "0x8086";
const VENDOR_AMD: &str = "0x1002";
const VENDOR_NVIDIA: &str = "0x10de";
const MIN_EXPLICIT_SYNC_NVIDIA_MAJOR: u32 = 555;

#[derive(Debug, Clone)]
struct SysfsCard {
    name: String,
    render_name: Option<String>,
    pci_bus_id: Option<String>,
    driver: String,
    vendor_id: Option<String>,
    boot_vga: bool,
    runtime_status: Option<String>,
    power_state: Option<String>,
}

impl SysfsCard {
    fn is_nvidia(&self) -> bool {
        matches!(self.driver.as_str(), "nvidia-drm" | "nvidia")
    }

    fn format_summary(&self) -> String {
        let render = self.render_name.as_deref().unwrap_or("no-render");
        let pci = self.pci_bus_id.as_deref().unwrap_or("unknown-pci");
        let driver = if self.driver.is_empty() {
            "unknown"
        } else {
            &self.driver
        };
        let boot = if self.boot_vga { " boot_vga" } else { "" };
        let runtime = self.runtime_status.as_deref().unwrap_or("unknown");
        let power = self.power_state.as_deref().unwrap_or("unknown");
        format!(
            "{} -> {render} (pci={pci}, driver={driver}{boot}, runtime_status={runtime}, power_state={power})",
            self.name
        )
    }
}

pub(super) fn check_multi_gpu(
    ctx: &DoctorContext,
    valid_icd_paths: &[PathBuf],
) -> Vec<DoctorCheck> {
    let cards = scan_sysfs_cards(&ctx.sys_dir.join("class/drm"));
    let nvidia_drm_dir = ctx.sys_dir.join("module/nvidia_drm");
    let has_nvidia_drm = nvidia_drm_dir.exists() || cards.iter().any(SysfsCard::is_nvidia);

    let mut checks = Vec::new();
    if has_nvidia_drm {
        checks.push(check_nvidia_modeset(&nvidia_drm_dir));
    }
    if !cards.is_empty() {
        checks.push(check_multi_gpu_topology(&cards, valid_icd_paths));
    }
    if has_nvidia_drm {
        checks.push(check_nvidia_explicit_sync(&ctx.sys_dir));
    }
    if let Some(fbdev_check) = check_secondary_fbdev(&ctx.sys_dir, &cards, &nvidia_drm_dir) {
        checks.push(fbdev_check);
    }
    checks
}

fn check_nvidia_modeset(nvidia_drm_dir: &Path) -> DoctorCheck {
    let modeset_path = nvidia_drm_dir.join("parameters/modeset");
    let value = read_trimmed(&modeset_path);
    match value.as_deref() {
        Some("Y" | "1") => DoctorCheck {
            id: "hardware_seat.nvidia_modeset",
            category: "hardware_seat",
            status: CheckStatus::Pass,
            summary: "NVIDIA DRM KMS modeset is enabled".to_owned(),
            detail: Some(format!("{} = {}", modeset_path.display(), value.unwrap_or_default())),
            remediation: None,
        },
        Some("N" | "0") => DoctorCheck {
            id: "hardware_seat.nvidia_modeset",
            category: "hardware_seat",
            status: CheckStatus::Fail,
            summary: "NVIDIA DRM KMS modeset is disabled (`nvidia-drm.modeset=0`)".to_owned(),
            detail: Some(format!("{} = {}", modeset_path.display(), value.unwrap_or_default())),
            remediation: Some(
                "Enable `nvidia-drm.modeset=1` via kernel parameters or `/etc/modprobe.d/nvidia.conf` and reboot"
                    .to_owned(),
            ),
        },
        _ => DoctorCheck {
            id: "hardware_seat.nvidia_modeset",
            category: "hardware_seat",
            status: CheckStatus::Warn,
            summary: "Could not confirm `nvidia-drm.modeset` parameter state".to_owned(),
            detail: Some(format!("Checked {}", modeset_path.display())),
            remediation: Some(
                "Verify `nvidia-drm.modeset=1` is configured and `/sys/module/nvidia_drm/parameters/modeset` reads `Y`"
                    .to_owned(),
            ),
        },
    }
}

fn check_multi_gpu_topology(cards: &[SysfsCard], valid_icd_paths: &[PathBuf]) -> DoctorCheck {
    let icd_texts = load_icd_match_strings(valid_icd_paths);
    let missing_icds = find_missing_vendor_icds(cards, &icd_texts);
    let card_summaries: Vec<String> = cards.iter().map(SysfsCard::format_summary).collect();
    let detail = card_summaries.join("; ");

    if missing_icds.is_empty() {
        return DoctorCheck {
            id: "hardware_seat.multi_gpu_topology",
            category: "hardware_seat",
            status: CheckStatus::Pass,
            summary: format!(
                "Detected {} DRM GPU card(s) with matching Vulkan ICDs",
                cards.len()
            ),
            detail: Some(detail),
            remediation: None,
        };
    }

    DoctorCheck {
        id: "hardware_seat.multi_gpu_topology",
        category: "hardware_seat",
        status: CheckStatus::Warn,
        summary: format!(
            "Detected {} DRM GPU card(s); missing Vulkan ICD for {}",
            cards.len(),
            missing_icds.join(", ")
        ),
        detail: Some(detail),
        remediation: Some(format!(
            "Install the missing Vulkan ICD package(s): {}",
            missing_icds.join(", ")
        )),
    }
}

fn check_nvidia_explicit_sync(sys_dir: &Path) -> DoctorCheck {
    let version_path = sys_dir.join("module/nvidia/version");
    let raw = read_trimmed(&version_path);
    let parsed_major = raw.as_deref().and_then(parse_nvidia_major_version);
    match parsed_major {
        Some(major) if major >= MIN_EXPLICIT_SYNC_NVIDIA_MAJOR => DoctorCheck {
            id: "hardware_seat.nvidia_explicit_sync",
            category: "hardware_seat",
            status: CheckStatus::Pass,
            summary: format!("NVIDIA driver major {major} supports explicit sync"),
            detail: raw,
            remediation: None,
        },
        Some(major) => DoctorCheck {
            id: "hardware_seat.nvidia_explicit_sync",
            category: "hardware_seat",
            status: CheckStatus::Warn,
            summary: format!(
                "NVIDIA driver major {major} is below {MIN_EXPLICIT_SYNC_NVIDIA_MAJOR} (pre-explicit-sync)"
            ),
            detail: raw,
            remediation: Some(
                "Upgrade NVIDIA drivers to 555 or newer to avoid Wayland flickering and missing explicit sync support"
                    .to_owned(),
            ),
        },
        None => DoctorCheck {
            id: "hardware_seat.nvidia_explicit_sync",
            category: "hardware_seat",
            status: CheckStatus::Warn,
            summary: "Could not determine NVIDIA driver version for explicit sync check".to_owned(),
            detail: Some(format!("Checked {}", version_path.display())),
            remediation: Some(
                "Ensure NVIDIA driver 555 or newer is installed for Wayland explicit sync".to_owned(),
            ),
        },
    }
}

fn check_secondary_fbdev(
    sys_dir: &Path,
    cards: &[SysfsCard],
    nvidia_drm_dir: &Path,
) -> Option<DoctorCheck> {
    let fbdev_param_path = nvidia_drm_dir.join("parameters/fbdev");
    let fbdev_param = read_trimmed(&fbdev_param_path);
    let secondary_buses = secondary_pci_buses(cards);
    if fbdev_param.is_none() && secondary_buses.is_empty() {
        return None;
    }

    let bound_fbs =
        find_bound_secondary_framebuffers(&sys_dir.join("class/graphics"), &secondary_buses);
    let mut detail_parts = Vec::new();
    if let Some(ref val) = fbdev_param {
        detail_parts.push(format!("{} = {val}", fbdev_param_path.display()));
    }
    if !bound_fbs.is_empty() {
        detail_parts.push(format!("bound secondary fbdev: {}", bound_fbs.join(", ")));
    }
    let detail = (!detail_parts.is_empty()).then(|| detail_parts.join("; "));

    if !bound_fbs.is_empty() {
        return Some(DoctorCheck {
            id: "hardware_seat.secondary_fbdev",
            category: "hardware_seat",
            status: CheckStatus::Warn,
            summary: "Framebuffer console (`fbcon`) is bound to a secondary GPU".to_owned(),
            detail,
            remediation: Some(
                "Set `nvidia_drm.fbdev=0` (or restrict `fbcon=map:...`) so the secondary GPU can enter RTD3 `D3cold`"
                    .to_owned(),
            ),
        });
    }

    Some(DoctorCheck {
        id: "hardware_seat.secondary_fbdev",
        category: "hardware_seat",
        status: CheckStatus::Pass,
        summary: "No framebuffer console bound to a secondary GPU".to_owned(),
        detail,
        remediation: None,
    })
}

fn secondary_pci_buses(cards: &[SysfsCard]) -> Vec<String> {
    let multi_gpu = cards.len() > 1;
    cards
        .iter()
        .filter(|card| !card.boot_vga && (multi_gpu || card.is_nvidia()))
        .filter_map(|card| card.pci_bus_id.clone())
        .collect()
}

fn find_bound_secondary_framebuffers(
    graphics_dir: &Path,
    secondary_buses: &[String],
) -> Vec<String> {
    if secondary_buses.is_empty() {
        return Vec::new();
    }
    let Ok(entries) = fs::read_dir(graphics_dir) else {
        return Vec::new();
    };
    let mut bound = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_fb_node_name(&name) {
            continue;
        }
        let Some(bus) = symlink_basename(&entry.path().join("device")) else {
            continue;
        };
        if secondary_buses
            .iter()
            .any(|target| target.eq_ignore_ascii_case(&bus))
        {
            bound.push(format!("{name} ({bus})"));
        }
    }
    bound.sort();
    bound
}

fn scan_sysfs_cards(drm_dir: &Path) -> Vec<SysfsCard> {
    let Ok(entries) = fs::read_dir(drm_dir) else {
        return Vec::new();
    };
    let mut cards: Vec<(u32, String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let idx = parse_card_index(&name)?;
            Some((idx, name, entry.path()))
        })
        .collect();
    cards.sort_by_key(|(idx, _, _)| *idx);

    cards
        .into_iter()
        .map(|(_, name, card_dir)| read_sysfs_card(name, &card_dir))
        .collect()
}

fn read_sysfs_card(name: String, card_dir: &Path) -> SysfsCard {
    let device_dir = card_dir.join("device");
    SysfsCard {
        name,
        render_name: find_render_node_name(&device_dir),
        pci_bus_id: symlink_basename(&device_dir),
        driver: symlink_basename(&device_dir.join("driver")).unwrap_or_default(),
        vendor_id: read_trimmed(&device_dir.join("vendor")).map(|v| v.to_ascii_lowercase()),
        boot_vga: read_trimmed(&device_dir.join("boot_vga")).is_some_and(|v| v == "1"),
        runtime_status: read_trimmed(&device_dir.join("power/runtime_status")),
        power_state: read_trimmed(&device_dir.join("power_state")),
    }
}

fn find_render_node_name(device_dir: &Path) -> Option<String> {
    let Ok(entries) = fs::read_dir(device_dir.join("drm")) else {
        return None;
    };
    let mut renders: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            name.starts_with("renderD").then_some(name)
        })
        .collect();
    renders.sort();
    renders.into_iter().next()
}

fn parse_card_index(name: &str) -> Option<u32> {
    let suffix = name.strip_prefix("card")?;
    if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    suffix.parse().ok()
}

fn is_fb_node_name(name: &str) -> bool {
    name.strip_prefix("fb").is_some_and(is_ascii_digits)
}

fn is_ascii_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn parse_nvidia_major_version(raw: &str) -> Option<u32> {
    raw.split_whitespace().find_map(|token| {
        let (major_str, rest) = token.split_once('.')?;
        let minor_str = rest.split('.').next()?;
        if is_ascii_digits(major_str) && is_ascii_digits(minor_str) {
            major_str.parse::<u32>().ok()
        } else {
            None
        }
    })
}

fn load_icd_match_strings(paths: &[PathBuf]) -> Vec<String> {
    let mut corpus = Vec::new();
    for path in paths {
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            corpus.push(name.to_ascii_lowercase());
        }
        let Ok(text) = fs::read_to_string(path) else {
            continue;
        };
        if let Ok(json) = serde_json::from_str::<Value>(&text)
            && let Some(lib) = json
                .get("ICD")
                .and_then(|icd| icd.get("library_path"))
                .and_then(Value::as_str)
        {
            corpus.push(lib.to_ascii_lowercase());
        }
    }
    corpus
}

fn find_missing_vendor_icds(cards: &[SysfsCard], icd_corpus: &[String]) -> Vec<&'static str> {
    let mut missing = Vec::new();
    for card in cards {
        let Some((package, needles)) = required_icd_for_card(card) else {
            continue;
        };
        let covered = icd_corpus
            .iter()
            .any(|entry| needles.iter().any(|needle| entry.contains(needle)));
        if !covered && !missing.contains(&package) {
            missing.push(package);
        }
    }
    missing
}

fn required_icd_for_card(card: &SysfsCard) -> Option<(&'static str, &'static [&'static str])> {
    let driver = card.driver.as_str();
    let vendor = card.vendor_id.as_deref();
    if matches!(driver, "i915" | "xe") || vendor == Some(VENDOR_INTEL) {
        return Some(("vulkan-intel", &["intel", "anv", "hasvk"]));
    }
    if matches!(driver, "amdgpu" | "radeon") || vendor == Some(VENDOR_AMD) {
        return Some(("vulkan-radeon", &["radeon", "radv", "amdvlk", "amd"]));
    }
    if driver == "nouveau" {
        return Some(("vulkan-nouveau", &["nouveau", "nvk"]));
    }
    if matches!(driver, "nvidia-drm" | "nvidia") || vendor == Some(VENDOR_NVIDIA) {
        return Some(("nvidia-utils", &["nvidia"]));
    }
    None
}

fn symlink_basename(path: &Path) -> Option<String> {
    fs::read_link(path)
        .ok()
        .and_then(|target| target.file_name().map(|n| n.to_string_lossy().into_owned()))
}

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|content| content.trim().to_owned())
        .filter(|s| !s.is_empty())
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use tempfile::TempDir;

    use super::*;
    use crate::doctor::DoctorContext;

    struct CardFixture<'a> {
        card: &'a str,
        render: &'a str,
        pci_bus: &'a str,
        driver: &'a str,
        vendor: &'a str,
        boot_vga: bool,
        runtime_status: &'a str,
        power_state: &'a str,
    }

    fn write_nvidia_module(sys_dir: &Path, modeset: &str, version: &str, fbdev: Option<&str>) {
        let params = sys_dir.join("module/nvidia_drm/parameters");
        fs::create_dir_all(&params).expect("nvidia_drm params");
        fs::write(params.join("modeset"), format!("{modeset}\n")).expect("modeset");
        if let Some(fbdev_val) = fbdev {
            fs::write(params.join("fbdev"), format!("{fbdev_val}\n")).expect("fbdev");
        }
        let nvidia_mod = sys_dir.join("module/nvidia");
        fs::create_dir_all(&nvidia_mod).expect("nvidia mod");
        fs::write(nvidia_mod.join("version"), format!("{version}\n")).expect("version");
    }

    fn install_card(sys_dir: &Path, pci_root: &Path, spec: CardFixture<'_>) -> PathBuf {
        let dev_dir = pci_root.join(spec.pci_bus);
        let driver_dir = pci_root.join("drivers").join(spec.driver);
        fs::create_dir_all(dev_dir.join("power")).expect("power dir");
        fs::create_dir_all(dev_dir.join("drm").join(spec.render)).expect("render dir");
        fs::create_dir_all(&driver_dir).expect("driver dir");
        fs::write(dev_dir.join("vendor"), format!("{}\n", spec.vendor)).expect("vendor");
        fs::write(
            dev_dir.join("boot_vga"),
            if spec.boot_vga { "1\n" } else { "0\n" },
        )
        .expect("boot_vga");
        fs::write(
            dev_dir.join("power/runtime_status"),
            format!("{}\n", spec.runtime_status),
        )
        .expect("runtime_status");
        fs::write(
            dev_dir.join("power_state"),
            format!("{}\n", spec.power_state),
        )
        .expect("power_state");
        symlink(&driver_dir, dev_dir.join("driver")).expect("driver link");

        let card_dir = sys_dir.join("class/drm").join(spec.card);
        fs::create_dir_all(&card_dir).expect("card dir");
        symlink(&dev_dir, card_dir.join("device")).expect("device link");
        dev_dir
    }

    fn write_icd(dir: &Path, name: &str, lib: &str) -> PathBuf {
        fs::create_dir_all(dir).expect("icd dir");
        let path = dir.join(name);
        fs::write(
            &path,
            format!(r#"{{"file_format_version":"1.0.0","ICD":{{"library_path":"{lib}"}}}}"#),
        )
        .expect("write icd");
        path
    }

    fn find<'a>(checks: &'a [DoctorCheck], id: &str) -> &'a DoctorCheck {
        checks
            .iter()
            .find(|c| c.id == id)
            .unwrap_or_else(|| panic!("missing check {id}"))
    }

    fn test_ctx(sys_dir: PathBuf) -> DoctorContext {
        let mut ctx = DoctorContext::from_env(None);
        ctx.sys_dir = sys_dir;
        ctx
    }

    #[test]
    fn nvidia_modeset_disabled_and_pre_555_driver_report_fail_and_warn() {
        let tmp = TempDir::new().expect("tempdir");
        let sys_dir = tmp.path().join("sys");
        write_nvidia_module(
            &sys_dir,
            "N",
            "NVRM version: NVIDIA UNIX x86_64 Kernel Module  550.90.07  Fri May 31 2024",
            Some("Y"),
        );

        let checks = check_multi_gpu(&test_ctx(sys_dir), &[]);
        let modeset = find(&checks, "hardware_seat.nvidia_modeset");
        assert_eq!(modeset.status, CheckStatus::Fail);
        assert!(
            modeset
                .remediation
                .as_deref()
                .is_some_and(|r| r.contains("nvidia-drm.modeset=1"))
        );

        let sync = find(&checks, "hardware_seat.nvidia_explicit_sync");
        assert_eq!(sync.status, CheckStatus::Warn);
        assert!(sync.summary.contains("550"));
    }

    fn build_optimus_fixture(tmp: &Path) -> (PathBuf, PathBuf) {
        let sys_dir = tmp.join("sys");
        let pci_root = tmp.join("pci");
        write_nvidia_module(&sys_dir, "Y", "555.58.02", Some("Y"));
        let _igpu = install_card(
            &sys_dir,
            &pci_root,
            CardFixture {
                card: "card0",
                render: "renderD128",
                pci_bus: "0000:00:02.0",
                driver: "i915",
                vendor: "0x8086",
                boot_vga: true,
                runtime_status: "active",
                power_state: "D0",
            },
        );
        let dgpu_dev = install_card(
            &sys_dir,
            &pci_root,
            CardFixture {
                card: "card1",
                render: "renderD129",
                pci_bus: "0000:01:00.0",
                driver: "nvidia-drm",
                vendor: "0x10de",
                boot_vga: false,
                runtime_status: "suspended",
                power_state: "D3cold",
            },
        );
        (sys_dir, dgpu_dev)
    }

    #[test]
    fn optimus_topology_reports_power_states_missing_icds_and_secondary_fbdev() {
        let tmp = TempDir::new().expect("tempdir");
        let (sys_dir, dgpu_dev) = build_optimus_fixture(tmp.path());

        let fb1 = sys_dir.join("class/graphics/fb1");
        fs::create_dir_all(&fb1).expect("fb1");
        symlink(&dgpu_dev, fb1.join("device")).expect("fb1 device link");
        let fbcon = sys_dir.join("class/graphics/fbcon");
        fs::create_dir_all(&fbcon).expect("fbcon");
        symlink(&dgpu_dev, fbcon.join("device")).expect("fbcon device link");

        let icd_dir = tmp.path().join("icd");
        let intel_icd = write_icd(
            &icd_dir,
            "intel_icd.x86_64.json",
            "/usr/lib/libvulkan_intel.so",
        );

        let checks = check_multi_gpu(&test_ctx(sys_dir.clone()), std::slice::from_ref(&intel_icd));
        assert_eq!(
            find(&checks, "hardware_seat.nvidia_modeset").status,
            CheckStatus::Pass
        );
        assert_eq!(
            find(&checks, "hardware_seat.nvidia_explicit_sync").status,
            CheckStatus::Pass
        );

        let topo = find(&checks, "hardware_seat.multi_gpu_topology");
        assert_eq!(topo.status, CheckStatus::Warn);
        assert!(topo.summary.contains("nvidia-utils"));
        let detail = topo.detail.as_deref().expect("topology detail");
        assert!(detail.contains("D0") && detail.contains("D3cold") && detail.contains("suspended"));
        assert!(detail.contains("renderD128") && detail.contains("renderD129"));

        let fbdev = find(&checks, "hardware_seat.secondary_fbdev");
        assert_eq!(fbdev.status, CheckStatus::Warn);
        let fbdev_detail = fbdev.detail.as_deref().expect("fbdev detail");
        assert!(fbdev_detail.contains("fb1") && !fbdev_detail.contains("fbcon"));

        let nvidia_icd = write_icd(&icd_dir, "nvidia_icd.json", "libGLX_nvidia.so.0");
        let checks_with_both = check_multi_gpu(&test_ctx(sys_dir), &[intel_icd, nvidia_icd]);
        assert_eq!(
            find(&checks_with_both, "hardware_seat.multi_gpu_topology").status,
            CheckStatus::Pass
        );
    }
}
