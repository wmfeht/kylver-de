// SPDX-License-Identifier: MIT

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use kylver_core::{
    GpuCandidate, GpuSelectionPolicy, candidate_matches_spec, is_internal_panel_connector,
    parse_hex_sysfs_u32, select_primary_render_gpu,
};
use smithay::backend::{
    drm::{DrmNode, NodeType},
    udev,
};
use tracing::warn;

const SYS_CLASS_DRM: &str = "/sys/class/drm";
const DEV_DRI: &str = "/dev/dri";

#[derive(Debug, Clone)]
pub(super) struct DiscoveredGpu {
    pub(super) primary_node: Option<DrmNode>,
    pub(super) render_node: Option<DrmNode>,
    pub(super) candidate: GpuCandidate,
}

// Sysfs-only discovery: never enumerate Vulkan or open `/dev/dri/cardX`, which
// would wake a D3cold discrete GPU via vendor ICD or driver ioctls.
pub(super) fn discover_seat_gpus(seat: &str) -> Vec<DiscoveredGpu> {
    let gpus = discover_seat_gpus_from_sysfs(Path::new(SYS_CLASS_DRM), Path::new(DEV_DRI));
    match udev::all_gpus(seat) {
        Ok(allowed) => filter_gpus_for_seat(gpus, &allowed),
        Err(err) => {
            warn!(
                seat,
                error = %err,
                "udev seat GPU enumeration failed; using unfiltered sysfs cards"
            );
            gpus
        }
    }
}

fn filter_gpus_for_seat(gpus: Vec<DiscoveredGpu>, allowed_paths: &[PathBuf]) -> Vec<DiscoveredGpu> {
    let allowed: HashSet<&Path> = allowed_paths.iter().map(PathBuf::as_path).collect();
    gpus.into_iter()
        .filter(|gpu| allowed.contains(Path::new(&gpu.candidate.card_path)))
        .collect()
}

pub(super) fn discover_seat_gpus_from_sysfs(
    sys_drm_dir: &Path,
    dev_dri_dir: &Path,
) -> Vec<DiscoveredGpu> {
    let Ok(entries) = fs::read_dir(sys_drm_dir) else {
        return Vec::new();
    };
    let mut cards: Vec<(u32, String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let index = parse_card_index(&name)?;
            Some((index, name, entry.path()))
        })
        .collect();
    cards.sort_by_key(|(index, _, _)| *index);

    cards
        .into_iter()
        .map(|(_, card_name, card_sys_dir)| {
            inspect_sysfs_card(sys_drm_dir, dev_dri_dir, &card_name, &card_sys_dir)
        })
        .collect()
}

#[derive(Debug, Clone)]
pub(super) struct SelectedGpu {
    pub(super) card_path: PathBuf,
    pub(super) primary_node: Option<DrmNode>,
    pub(super) render_node: Option<DrmNode>,
    pub(super) pci_bus_id: Option<String>,
    pub(super) driver: String,
    pub(super) boot_vga: bool,
    pub(super) gpu_class: Option<kylver_core::GpuClass>,
    pub(super) discovered_gpus: usize,
}

#[derive(Debug, Clone, Default)]
pub(super) struct SecondaryGpuFilter {
    pub(super) devices: Vec<String>,
    pub(super) has_non_stub_gpu: bool,
    pub(super) enforce_allowlist: bool,
}

impl SecondaryGpuFilter {
    pub(super) fn from_seat(candidates: &[GpuCandidate], devices: &[String]) -> Self {
        let has_non_stub_gpu = candidates
            .iter()
            .any(|c| c.class() != kylver_core::GpuClass::Stub);
        let enforce_allowlist =
            !devices.is_empty() && any_candidate_matches_allowlist(candidates, devices);
        Self {
            devices: devices.to_vec(),
            has_non_stub_gpu,
            enforce_allowlist,
        }
    }

    pub(super) fn accepts(&self, candidate: &GpuCandidate) -> bool {
        if self.has_non_stub_gpu && candidate.class() == kylver_core::GpuClass::Stub {
            return false;
        }
        if self.enforce_allowlist
            && !self
                .devices
                .iter()
                .any(|spec| candidate_matches_spec(candidate, spec))
        {
            return false;
        }
        true
    }
}

pub(super) struct SeatGpuSelection {
    pub(super) primary: SelectedGpu,
    pub(super) secondaries: Vec<DiscoveredGpu>,
    pub(super) secondary_gpu_filter: SecondaryGpuFilter,
    pub(super) allow_dormant_secondary: bool,
    pub(super) dormant_teardown_delay: std::time::Duration,
    pub(super) secondary_copy_mode: kylver_tokens::SecondaryCopyMode,
}

pub(super) fn is_dumb_only_gpu(render_node: Option<DrmNode>, driver: &str) -> bool {
    render_node.is_none()
        || ["evdi", "udl", "vkms", "simpledrm"]
            .iter()
            .any(|name| driver.trim().eq_ignore_ascii_case(name))
}

pub(super) fn discover_gpu_by_path(card_path: &Path) -> Option<DiscoveredGpu> {
    discover_gpu_by_path_from_sysfs(Path::new(SYS_CLASS_DRM), Path::new(DEV_DRI), card_path)
}

pub(super) fn discover_gpu_by_path_from_sysfs(
    sys_drm_dir: &Path,
    dev_dri_dir: &Path,
    card_path: &Path,
) -> Option<DiscoveredGpu> {
    let card_name = card_path.file_name()?.to_str()?;
    let _ = parse_card_index(card_name)?;
    let card_sys_dir = sys_drm_dir.join(card_name);
    if !card_sys_dir.exists() {
        return None;
    }
    Some(inspect_sysfs_card(
        sys_drm_dir,
        dev_dri_dir,
        card_name,
        &card_sys_dir,
    ))
}

// Reads `/sys/class/drm/cardX-*/status`, which is kernel-cached and safe for D3cold GPUs.
pub(super) fn cached_connected_connector_count(card_path: &Path) -> usize {
    let Some(card_name) = card_path.file_name().and_then(|n| n.to_str()) else {
        return 0;
    };
    read_cached_connected_connectors(Path::new(SYS_CLASS_DRM), card_name).len()
}

impl SelectedGpu {
    pub(super) fn resolve_drm_nodes(&self) -> anyhow::Result<(DrmNode, DrmNode)> {
        let primary_node = match self.primary_node {
            Some(node) => node,
            None => DrmNode::from_path(&self.card_path).map_err(|err| {
                anyhow::anyhow!(
                    "failed to resolve DrmNode for {}: {err}",
                    self.card_path.display()
                )
            })?,
        };
        let render_node = self
            .render_node
            .or_else(|| {
                primary_node
                    .node_with_type(NodeType::Render)
                    .and_then(Result::ok)
            })
            .unwrap_or(primary_node);
        Ok((primary_node, render_node))
    }
}

pub(super) fn choose_seat_drm_gpus(
    seat_name: &str,
    config: &crate::CompositorConfig,
    saved_monitors: &crate::monitors::MonitorConfigStore,
) -> anyhow::Result<SeatGpuSelection> {
    let policy = build_gpu_selection_policy(config, saved_monitors);
    let gpu_cfg = saved_monitors.gpu_config();
    let seat_gpus = discover_seat_gpus(seat_name);
    let primary = select_primary_gpu_from_discovered(&seat_gpus, &policy).map_or_else(
        || {
            super::connectors::discover_primary_gpu(seat_name).map(|card_path| SelectedGpu {
                card_path,
                primary_node: None,
                render_node: None,
                pci_bus_id: None,
                driver: String::new(),
                boot_vga: false,
                gpu_class: None,
                discovered_gpus: seat_gpus.len(),
            })
        },
        Ok,
    )?;
    let (secondaries, secondary_gpu_filter) =
        filter_secondary_gpus(seat_gpus, &primary.card_path.to_string_lossy(), &policy);
    Ok(SeatGpuSelection {
        primary,
        secondaries,
        secondary_gpu_filter,
        allow_dormant_secondary: gpu_cfg.allow_dormant_secondary,
        dormant_teardown_delay: std::time::Duration::from_millis(gpu_cfg.dormant_teardown_delay_ms),
        secondary_copy_mode: gpu_cfg.secondary_copy_mode,
    })
}

fn filter_secondary_gpus(
    seat_gpus: Vec<DiscoveredGpu>,
    primary_card_path: &str,
    policy: &GpuSelectionPolicy,
) -> (Vec<DiscoveredGpu>, SecondaryGpuFilter) {
    let candidates: Vec<GpuCandidate> = seat_gpus.iter().map(|g| g.candidate.clone()).collect();
    let filter = SecondaryGpuFilter::from_seat(&candidates, &policy.devices);
    let secondaries = seat_gpus
        .into_iter()
        .filter(|gpu| gpu.candidate.card_path != primary_card_path)
        .filter(|gpu| filter.accepts(&gpu.candidate))
        .collect();
    (secondaries, filter)
}

fn build_gpu_selection_policy(
    config: &crate::CompositorConfig,
    saved_monitors: &crate::monitors::MonitorConfigStore,
) -> GpuSelectionPolicy {
    GpuSelectionPolicy::from_config_and_overrides(
        saved_monitors.gpu_config(),
        kylver_core::GpuPolicyOverrides {
            cli_primary: config.primary_gpu.as_deref(),
            cli_devices: &config.drm_devices,
            env_devices: config.env_drm_devices.as_deref(),
            ..kylver_core::GpuPolicyOverrides::default()
        },
    )
}

pub(super) fn select_primary_gpu_from_discovered(
    gpus: &[DiscoveredGpu],
    policy: &GpuSelectionPolicy,
) -> Option<SelectedGpu> {
    let candidates: Vec<GpuCandidate> = gpus.iter().map(|gpu| gpu.candidate.clone()).collect();
    let idx = select_primary_render_gpu(&candidates, policy)?;
    let chosen = &gpus[idx];
    warn_unmatched_policy(policy, &candidates, &chosen.candidate);
    Some(SelectedGpu {
        card_path: PathBuf::from(&chosen.candidate.card_path),
        primary_node: chosen.primary_node,
        render_node: chosen.render_node,
        pci_bus_id: chosen.candidate.pci_bus_id.clone(),
        driver: chosen.candidate.driver.clone(),
        boot_vga: chosen.candidate.boot_vga,
        gpu_class: Some(kylver_core::classify_gpu_candidate(&chosen.candidate)),
        discovered_gpus: gpus.len(),
    })
}

fn warn_unmatched_policy(
    policy: &GpuSelectionPolicy,
    candidates: &[GpuCandidate],
    chosen: &GpuCandidate,
) {
    if !policy.devices.is_empty() && !any_candidate_matches_allowlist(candidates, &policy.devices) {
        warn!(
            devices = ?policy.devices,
            "requested DRM device allowlist matched no discovered cards; falling back to all cards"
        );
    }
    if let Some(ref requested) = policy.primary
        && !candidate_matches_spec(chosen, requested)
    {
        warn!(
            requested = %requested,
            selected = %chosen.card_path,
            "requested primary GPU override not found among eligible DRM cards; falling back"
        );
    }
}

fn any_candidate_matches_allowlist(candidates: &[GpuCandidate], allowlist: &[String]) -> bool {
    candidates.iter().any(|candidate| {
        allowlist
            .iter()
            .any(|spec| candidate_matches_spec(candidate, spec))
    })
}

fn parse_card_index(name: &str) -> Option<u32> {
    let suffix = name.strip_prefix("card")?;
    if suffix.is_empty() || !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    suffix.parse().ok()
}

fn inspect_sysfs_card(
    sys_drm_dir: &Path,
    dev_dri_dir: &Path,
    card_name: &str,
    card_sys_dir: &Path,
) -> DiscoveredGpu {
    let card_path_buf = dev_dri_dir.join(card_name);
    let primary_node = DrmNode::from_path(&card_path_buf).ok();
    let render_node =
        primary_node.and_then(|node| node.node_with_type(NodeType::Render).and_then(Result::ok));
    let device_dir = card_sys_dir.join("device");
    let pci_bus_id = symlink_basename(&device_dir);
    let by_path = pci_bus_id.as_deref().and_then(|bus| {
        let candidate = dev_dri_dir.join("by-path").join(format!("pci-{bus}-card"));
        candidate
            .exists()
            .then(|| candidate.to_string_lossy().into_owned())
    });
    let render_path = render_node
        .and_then(|node| node.dev_path())
        .map(|path| path.to_string_lossy().into_owned())
        .or_else(|| find_sysfs_render_path(&device_dir, dev_dri_dir));
    let vendor_id = read_trimmed(&device_dir.join("vendor")).and_then(|s| parse_hex_sysfs_u32(&s));
    let pci_class = read_trimmed(&device_dir.join("class")).and_then(|s| parse_hex_sysfs_u32(&s));
    let driver = symlink_basename(&device_dir.join("driver")).unwrap_or_default();
    let boot_vga = read_trimmed(&device_dir.join("boot_vga")).is_some_and(|v| v == "1");
    let connected_connectors = read_cached_connected_connectors(sys_drm_dir, card_name);
    let has_internal_panel = connected_connectors
        .iter()
        .any(|name| is_internal_panel_connector(name));

    DiscoveredGpu {
        primary_node,
        render_node,
        candidate: GpuCandidate {
            card_path: card_path_buf.to_string_lossy().into_owned(),
            render_path,
            pci_bus_id,
            by_path,
            vendor_id,
            pci_class,
            driver,
            boot_vga,
            connected_connectors,
            has_internal_panel,
        },
    }
}

fn find_sysfs_render_path(device_dir: &Path, dev_dri_dir: &Path) -> Option<String> {
    let entries = fs::read_dir(device_dir.join("drm")).ok()?;
    let mut renders: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            name.starts_with("renderD").then_some(name)
        })
        .collect();
    renders.sort();
    renders
        .into_iter()
        .next()
        .map(|name| dev_dri_dir.join(name).to_string_lossy().into_owned())
}

// Reads `/sys/class/drm/cardX-*/status`, which returns kernel-cached connector state
// (`READ_ONCE(connector->status)`) without triggering a hardware reprobe.
fn read_cached_connected_connectors(sys_drm_dir: &Path, card_name: &str) -> Vec<String> {
    let prefix = format!("{card_name}-");
    let Ok(entries) = fs::read_dir(sys_drm_dir) else {
        return Vec::new();
    };
    let mut connected: Vec<String> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let connector_name = name.strip_prefix(&prefix)?;
            let status = read_trimmed(&entry.path().join("status"))?;
            (status == "connected").then(|| connector_name.to_owned())
        })
        .collect();
    connected.sort();
    connected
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

    struct MockCardSpec<'a> {
        card: &'a str,
        render: Option<&'a str>,
        pci_bus: &'a str,
        vendor: &'a str,
        pci_class: &'a str,
        driver: &'a str,
        boot_vga: bool,
        connectors: &'a [(&'a str, &'a str)],
    }

    fn install_mock_card(sys_drm: &Path, dev_dri: &Path, pci_root: &Path, spec: MockCardSpec<'_>) {
        let dev_dir = pci_root.join(spec.pci_bus);
        let driver_dir = pci_root.join("drivers").join(spec.driver);
        fs::create_dir_all(&dev_dir).expect("pci dev dir");
        fs::create_dir_all(&driver_dir).expect("driver dir");
        fs::write(dev_dir.join("vendor"), format!("{}\n", spec.vendor)).expect("vendor");
        fs::write(dev_dir.join("class"), format!("{}\n", spec.pci_class)).expect("class");
        fs::write(
            dev_dir.join("boot_vga"),
            if spec.boot_vga { "1\n" } else { "0\n" },
        )
        .expect("boot_vga");
        symlink(&driver_dir, dev_dir.join("driver")).expect("driver symlink");

        if let Some(render) = spec.render {
            let drm_sub = dev_dir.join("drm").join(render);
            fs::create_dir_all(&drm_sub).expect("renderD sysfs");
        }

        let card_dir = sys_drm.join(spec.card);
        fs::create_dir_all(&card_dir).expect("card sysfs");
        symlink(&dev_dir, card_dir.join("device")).expect("device symlink");

        let by_path_dir = dev_dri.join("by-path");
        fs::create_dir_all(&by_path_dir).expect("by-path dir");
        let card_node = dev_dri.join(spec.card);
        fs::write(&card_node, b"").expect("card placeholder");
        symlink(
            &card_node,
            by_path_dir.join(format!("pci-{}-card", spec.pci_bus)),
        )
        .expect("by-path symlink");

        for &(conn_name, status) in spec.connectors {
            let conn_dir = sys_drm.join(format!("{}-{conn_name}", spec.card));
            fs::create_dir_all(&conn_dir).expect("connector sysfs");
            fs::write(conn_dir.join("status"), format!("{status}\n")).expect("status");
        }
    }

    #[test]
    fn discovers_optimus_sysfs_cards_and_selects_igpu_without_vulkan() {
        let tmp = TempDir::new().expect("tempdir");
        let sys_drm = tmp.path().join("sys/class/drm");
        let dev_dri = tmp.path().join("dev/dri");
        let pci_root = tmp.path().join("pci");
        fs::create_dir_all(&sys_drm).expect("sys_drm");
        fs::create_dir_all(&dev_dri).expect("dev_dri");

        install_mock_card(
            &sys_drm,
            &dev_dri,
            &pci_root,
            MockCardSpec {
                card: "card0",
                render: Some("renderD128"),
                pci_bus: "0000:00:02.0",
                vendor: "0x8086",
                pci_class: "0x030000",
                driver: "i915",
                boot_vga: true,
                connectors: &[("eDP-1", "connected"), ("DP-1", "disconnected")],
            },
        );
        install_mock_card(
            &sys_drm,
            &dev_dri,
            &pci_root,
            MockCardSpec {
                card: "card1",
                render: Some("renderD129"),
                pci_bus: "0000:01:00.0",
                vendor: "0x10de",
                pci_class: "0x030000",
                driver: "nvidia-drm",
                boot_vga: false,
                connectors: &[("HDMI-A-1", "connected")],
            },
        );

        let gpus = discover_seat_gpus_from_sysfs(&sys_drm, &dev_dri);
        assert_eq!(gpus.len(), 2);
        assert_eq!(gpus[0].candidate.driver, "i915");
        assert_eq!(gpus[0].candidate.vendor_id, Some(0x8086));
        assert_eq!(gpus[0].candidate.pci_class, Some(0x030000));
        assert_eq!(
            gpus[0].candidate.pci_bus_id.as_deref(),
            Some("0000:00:02.0")
        );
        assert!(
            gpus[0]
                .candidate
                .by_path
                .as_deref()
                .is_some_and(|p| p.ends_with("pci-0000:00:02.0-card"))
        );
        assert_eq!(gpus[0].candidate.connected_connectors, vec!["eDP-1"]);
        assert!(gpus[0].candidate.has_internal_panel);

        assert_eq!(gpus[1].candidate.driver, "nvidia-drm");
        assert_eq!(gpus[1].candidate.vendor_id, Some(0x10de));
        assert_eq!(gpus[1].candidate.connected_connectors, vec!["HDMI-A-1"]);
        assert!(!gpus[1].candidate.has_internal_panel);

        let selected = select_primary_gpu_from_discovered(&gpus, &GpuSelectionPolicy::default())
            .expect("selected primary");
        assert_eq!(selected.card_path, dev_dri.join("card0"));
        assert_eq!(selected.pci_bus_id.as_deref(), Some("0000:00:02.0"));
    }

    #[test]
    fn card_index_parser_rejects_connector_entries() {
        assert_eq!(parse_card_index("card0"), Some(0));
        assert_eq!(parse_card_index("card12"), Some(12));
        assert_eq!(parse_card_index("card0-HDMI-A-1"), None);
        assert_eq!(parse_card_index("renderD128"), None);
        assert_eq!(parse_card_index("card"), None);
    }

    #[test]
    fn env_drm_devices_overrides_saved_primary_gpu_through_compositor_config() {
        let tmp = TempDir::new().expect("tempdir");
        let sys_drm = tmp.path().join("sys/class/drm");
        let dev_dri = tmp.path().join("dev/dri");
        let pci_root = tmp.path().join("pci");
        fs::create_dir_all(&sys_drm).expect("sys_drm");
        fs::create_dir_all(&dev_dri).expect("dev_dri");

        install_mock_card(
            &sys_drm,
            &dev_dri,
            &pci_root,
            MockCardSpec {
                card: "card0",
                render: Some("renderD128"),
                pci_bus: "0000:00:02.0",
                vendor: "0x8086",
                pci_class: "0x030000",
                driver: "i915",
                boot_vga: true,
                connectors: &[("eDP-1", "connected")],
            },
        );
        install_mock_card(
            &sys_drm,
            &dev_dri,
            &pci_root,
            MockCardSpec {
                card: "card1",
                render: Some("renderD129"),
                pci_bus: "0000:01:00.0",
                vendor: "0x10de",
                pci_class: "0x030000",
                driver: "nvidia-drm",
                boot_vga: false,
                connectors: &[("HDMI-A-1", "connected")],
            },
        );

        let monitors_path = tmp.path().join("monitors.toml");
        let mut store = crate::monitors::MonitorConfigStore::load_from_path(&monitors_path);
        store.set_gpu_config(kylver_tokens::GpuConfig {
            primary: "0000:00:02.0".to_owned(),
            ..kylver_tokens::GpuConfig::default()
        });

        let env_list = format!(
            "{}:{}",
            dev_dri.join("card1").display(),
            dev_dri.join("card0").display()
        );
        let config = crate::CompositorConfig {
            env_drm_devices: Some(env_list),
            ..crate::CompositorConfig::default()
        };
        let policy = build_gpu_selection_policy(&config, &store);
        let gpus = discover_seat_gpus_from_sysfs(&sys_drm, &dev_dri);
        let selected = select_primary_gpu_from_discovered(&gpus, &policy).expect("selected");
        assert_eq!(selected.card_path, dev_dri.join("card1"));
        assert_eq!(selected.pci_bus_id.as_deref(), Some("0000:01:00.0"));
    }

    #[test]
    fn seat_filter_keeps_only_matching_cards() {
        let tmp = TempDir::new().expect("tempdir");
        let sys_drm = tmp.path().join("sys/class/drm");
        let dev_dri = tmp.path().join("dev/dri");
        let pci_root = tmp.path().join("pci");
        fs::create_dir_all(&sys_drm).expect("sys_drm");
        fs::create_dir_all(&dev_dri).expect("dev_dri");

        for (card, bus) in [("card0", "0000:00:02.0"), ("card1", "0000:01:00.0")] {
            install_mock_card(
                &sys_drm,
                &dev_dri,
                &pci_root,
                MockCardSpec {
                    card,
                    render: Some("renderD128"),
                    pci_bus: bus,
                    vendor: "0x8086",
                    pci_class: "0x030000",
                    driver: "i915",
                    boot_vga: card == "card0",
                    connectors: &[],
                },
            );
        }

        let all = discover_seat_gpus_from_sysfs(&sys_drm, &dev_dri);
        let only_card1 = filter_gpus_for_seat(all.clone(), &[dev_dri.join("card1")]);
        assert_eq!(only_card1.len(), 1);
        assert_eq!(
            only_card1[0].candidate.card_path,
            dev_dri.join("card1").to_string_lossy()
        );
        assert!(filter_gpus_for_seat(all, &[]).is_empty());
    }

    #[test]
    fn handles_malformed_sysfs_dangling_device_link_and_dumb_only_card() {
        let tmp = TempDir::new().expect("tempdir");
        let sys_drm = tmp.path().join("sys/class/drm");
        let dev_dri = tmp.path().join("dev/dri");
        let pci_root = tmp.path().join("pci");
        fs::create_dir_all(&sys_drm).expect("sys_drm");
        fs::create_dir_all(&dev_dri).expect("dev_dri");

        install_mock_card(
            &sys_drm,
            &dev_dri,
            &pci_root,
            MockCardSpec {
                card: "card0",
                render: Some("renderD128"),
                pci_bus: "0000:00:02.0",
                vendor: "not-hex",
                pci_class: "bogus",
                driver: "i915",
                boot_vga: true,
                connectors: &[],
            },
        );
        install_mock_card(
            &sys_drm,
            &dev_dri,
            &pci_root,
            MockCardSpec {
                card: "card1",
                render: None,
                pci_bus: "0000:02:00.0",
                vendor: "0x17e9",
                pci_class: "0x038000",
                driver: "evdi",
                boot_vga: false,
                connectors: &[("DVI-I-1", "connected")],
            },
        );
        let dangling_card = sys_drm.join("card2");
        fs::create_dir_all(&dangling_card).expect("card2");
        symlink(
            tmp.path().join("missing/0000:03:00.0"),
            dangling_card.join("device"),
        )
        .expect("dangling link");

        let gpus = discover_seat_gpus_from_sysfs(&sys_drm, &dev_dri);
        assert_eq!(gpus.len(), 3);
        assert_eq!(gpus[0].candidate.vendor_id, None);
        assert_eq!(gpus[0].candidate.pci_class, None);
        assert_eq!(gpus[1].candidate.render_path, None);
        assert_eq!(gpus[1].candidate.class(), kylver_core::GpuClass::DumbOnly);
        assert_eq!(
            gpus[2].candidate.pci_bus_id.as_deref(),
            Some("0000:03:00.0")
        );
        assert_eq!(gpus[2].candidate.by_path, None);
        assert_eq!(gpus[2].candidate.driver, "");
    }

    fn install_optimus_and_stub_fixture(sys_drm: &Path, dev_dri: &Path, pci_root: &Path) {
        fs::create_dir_all(sys_drm).expect("sys_drm");
        fs::create_dir_all(dev_dri).expect("dev_dri");
        let specs = [
            MockCardSpec {
                card: "card0",
                render: Some("renderD128"),
                pci_bus: "0000:00:02.0",
                vendor: "0x8086",
                pci_class: "0x030000",
                driver: "i915",
                boot_vga: true,
                connectors: &[("eDP-1", "connected")],
            },
            MockCardSpec {
                card: "card1",
                render: Some("renderD129"),
                pci_bus: "0000:01:00.0",
                vendor: "0x10de",
                pci_class: "0x030000",
                driver: "nvidia-drm",
                boot_vga: false,
                connectors: &[],
            },
            MockCardSpec {
                card: "card2",
                render: None,
                pci_bus: "0000:02:00.0",
                vendor: "0x1234",
                pci_class: "0x030000",
                driver: "simpledrm",
                boot_vga: false,
                connectors: &[],
            },
        ];
        for spec in specs {
            install_mock_card(sys_drm, dev_dri, pci_root, spec);
        }
    }

    #[test]
    fn filter_secondary_gpus_excludes_primary_stubs_and_honors_allowlist() {
        let tmp = TempDir::new().expect("tempdir");
        let sys_drm = tmp.path().join("sys/class/drm");
        let dev_dri = tmp.path().join("dev/dri");
        let pci_root = tmp.path().join("pci");
        install_optimus_and_stub_fixture(&sys_drm, &dev_dri, &pci_root);

        let gpus = discover_seat_gpus_from_sysfs(&sys_drm, &dev_dri);
        let primary_path = dev_dri.join("card0").to_string_lossy().into_owned();

        let (filtered, filter) =
            filter_secondary_gpus(gpus.clone(), &primary_path, &GpuSelectionPolicy::default());
        assert_eq!(
            (
                filtered.len(),
                filtered[0].candidate.driver.as_str(),
                filter.has_non_stub_gpu,
                filter.enforce_allowlist,
                filter.accepts(&gpus[2].candidate),
            ),
            (1, "nvidia-drm", true, false, false)
        );

        let allow_only_primary = GpuSelectionPolicy {
            primary: None,
            devices: vec!["0000:00:02.0".to_owned()],
        };
        let (empty, allow_filter) =
            filter_secondary_gpus(gpus.clone(), &primary_path, &allow_only_primary);
        assert_eq!(
            (
                empty.is_empty(),
                allow_filter.enforce_allowlist,
                allow_filter.accepts(&gpus[1].candidate),
                allow_filter.accepts(&gpus[2].candidate),
            ),
            (true, true, false, false)
        );
    }
}
