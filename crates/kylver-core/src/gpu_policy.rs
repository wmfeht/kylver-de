// SPDX-License-Identifier: MIT

mod feedback;
mod names;

pub use feedback::{
    DmabufFormatPair, FeedbackTranche, FeedbackTrancheKind, SurfaceDmabufFeedbackPlan,
    SurfaceFeedbackInput, SurfaceOverlayState, plan_surface_dmabuf_feedback,
};
pub use names::{
    card_suffix_for_path, disambiguate_connector_name, disambiguate_connector_names,
    is_internal_panel_connector, parse_drm_devices_env, parse_hex_sysfs_u32,
};

use kylver_tokens::{DEFAULT_PRIMARY_GPU, GpuConfig};
use serde::{Deserialize, Serialize};

const VENDOR_INTEL: u32 = 0x8086;
const VENDOR_AMD: u32 = 0x1002;
const VENDOR_NVIDIA: u32 = 0x10de;
const PCI_CLASS_3D_CONTROLLER: u32 = 0x030200;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GpuClass {
    Integrated,
    Discrete,
    Virtual,
    DumbOnly,
    Stub,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CrossGpuPresentationTier {
    ZeroCopy,
    GpuBlit,
    CpuFallback,
}

impl CrossGpuPresentationTier {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ZeroCopy => "zero-copy",
            Self::GpuBlit => "gpu-blit",
            Self::CpuFallback => "cpu-fallback",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuCandidate {
    pub card_path: String,
    pub render_path: Option<String>,
    pub pci_bus_id: Option<String>,
    pub by_path: Option<String>,
    pub vendor_id: Option<u32>,
    pub pci_class: Option<u32>,
    pub driver: String,
    pub boot_vga: bool,
    pub connected_connectors: Vec<String>,
    pub has_internal_panel: bool,
}

impl GpuCandidate {
    #[must_use]
    pub fn class(&self) -> GpuClass {
        classify_gpu_candidate(self)
    }

    #[must_use]
    pub fn matches_spec(&self, raw_spec: &str) -> bool {
        candidate_matches_spec(self, raw_spec)
    }

    fn matches_path(&self, spec: &str) -> bool {
        if self.card_path == spec || card_suffix_for_path(&self.card_path) == spec {
            return true;
        }
        if self.render_path.as_deref() == Some(spec) || self.by_path.as_deref() == Some(spec) {
            return true;
        }
        self.pci_bus_id
            .as_deref()
            .is_some_and(|bus| bus.eq_ignore_ascii_case(spec))
    }

    fn driver_is_any(&self, names: &[&str]) -> bool {
        let driver = self.driver.trim();
        names.iter().any(|name| driver.eq_ignore_ascii_case(name))
    }

    fn is_stub(&self) -> bool {
        self.driver_is_any(&["simpledrm", "vesafb", "efifb"])
    }

    fn is_dumb_only(&self) -> bool {
        self.render_path.is_none() || self.driver_is_any(&["evdi", "udl", "vkms"])
    }

    fn is_virtual(&self) -> bool {
        self.driver_is_any(&[
            "virtio-pci",
            "virtio_gpu",
            "virtio-gpu",
            "vmwgfx",
            "qxl",
            "bochs-drm",
            "vboxvideo",
            "hyperv_drm",
            "cirrus",
        ])
    }

    fn is_nvidia(&self) -> bool {
        self.vendor_id == Some(VENDOR_NVIDIA)
            || self.driver_is_any(&["nvidia-drm", "nvidia", "nouveau"])
    }

    fn is_3d_controller(&self) -> bool {
        self.pci_class
            .is_some_and(|class| (class & 0x00ff_ff00) == PCI_CLASS_3D_CONTROLLER)
    }

    fn is_intel(&self) -> bool {
        self.vendor_id == Some(VENDOR_INTEL) || self.driver_is_any(&["i915", "xe"])
    }

    fn is_integrated_amd(&self) -> bool {
        let is_amd =
            self.vendor_id == Some(VENDOR_AMD) || self.driver_is_any(&["amdgpu", "radeon"]);
        // Without a PCI device ID table, boot_vga is the only sysfs hint separating AMD APUs from dGPUs.
        is_amd && self.boot_vga
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuPolicyOverrides<'a> {
    pub cli_primary: Option<&'a str>,
    pub env_primary: Option<&'a str>,
    pub cli_devices: &'a [String],
    pub env_devices: Option<&'a str>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GpuSelectionPolicy {
    pub primary: Option<String>,
    pub devices: Vec<String>,
}

impl GpuSelectionPolicy {
    #[must_use]
    pub fn from_config_and_overrides(
        config: &GpuConfig,
        overrides: GpuPolicyOverrides<'_>,
    ) -> Self {
        let parsed_env_devices = overrides
            .env_devices
            .map(parse_drm_devices_env)
            .unwrap_or_default();
        let cleaned_cli = clean_device_list(overrides.cli_devices);
        let devices = if !cleaned_cli.is_empty() {
            cleaned_cli
        } else if !parsed_env_devices.is_empty() {
            parsed_env_devices.clone()
        } else {
            clean_device_list(&config.devices)
        };
        let first_env_device = parsed_env_devices.first().map(String::as_str);
        let primary = [
            overrides.cli_primary,
            overrides.env_primary,
            first_env_device,
            Some(config.primary.as_str()),
        ]
        .into_iter()
        .flatten()
        .find_map(GpuDeviceSpec::parse)
        .and_then(GpuDeviceSpec::into_spec);
        Self { primary, devices }
    }

    #[must_use]
    pub fn select_primary(&self, candidates: &[GpuCandidate]) -> Option<usize> {
        select_primary_render_gpu(candidates, self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GpuDeviceSpec<'a> {
    Auto,
    Device(&'a str),
}

impl<'a> GpuDeviceSpec<'a> {
    fn parse(raw: &'a str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            None
        } else if trimmed.eq_ignore_ascii_case(DEFAULT_PRIMARY_GPU) {
            Some(Self::Auto)
        } else {
            Some(Self::Device(trimmed))
        }
    }

    fn into_spec(self) -> Option<String> {
        match self {
            Self::Auto => None,
            Self::Device(spec) => Some(spec.to_owned()),
        }
    }
}

fn clean_device_list(specs: &[String]) -> Vec<String> {
    specs
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}

#[must_use]
pub fn classify_gpu_candidate(candidate: &GpuCandidate) -> GpuClass {
    if candidate.is_stub() {
        return GpuClass::Stub;
    }
    if candidate.is_dumb_only() {
        return GpuClass::DumbOnly;
    }
    if candidate.is_virtual() {
        return GpuClass::Virtual;
    }
    classify_hardware_gpu(candidate)
}

fn classify_hardware_gpu(candidate: &GpuCandidate) -> GpuClass {
    if candidate.is_nvidia() || candidate.is_3d_controller() {
        return GpuClass::Discrete;
    }
    if candidate.is_intel() || candidate.is_integrated_amd() {
        return GpuClass::Integrated;
    }
    GpuClass::Discrete
}

const fn class_priority(class: GpuClass) -> u8 {
    match class {
        GpuClass::Integrated => 0,
        GpuClass::Discrete => 1,
        GpuClass::Virtual => 2,
        GpuClass::DumbOnly => 3,
        GpuClass::Stub => 4,
    }
}

fn is_render_capable(class: GpuClass) -> bool {
    !matches!(class, GpuClass::DumbOnly | GpuClass::Stub)
}

#[must_use]
pub fn candidate_matches_spec(candidate: &GpuCandidate, raw_spec: &str) -> bool {
    let spec = raw_spec.trim();
    if spec.is_empty() {
        return false;
    }
    if spec.eq_ignore_ascii_case("igpu") {
        return classify_gpu_candidate(candidate) == GpuClass::Integrated;
    }
    if spec.eq_ignore_ascii_case("dgpu") {
        return classify_gpu_candidate(candidate) == GpuClass::Discrete;
    }
    candidate.matches_path(spec)
}

#[must_use]
pub fn select_primary_render_gpu(
    candidates: &[GpuCandidate],
    policy: &GpuSelectionPolicy,
) -> Option<usize> {
    if candidates.is_empty() {
        return None;
    }
    let classes: Vec<GpuClass> = candidates.iter().map(classify_gpu_candidate).collect();
    let eligible = eligible_candidate_indices(candidates, &classes, policy);

    match_explicit_primary(candidates, &classes, &eligible, policy)
        .or_else(|| pick_internal_panel_gpu(candidates, &classes, &eligible))
        .or_else(|| pick_boot_vga_gpu(candidates, &classes, &eligible))
        .or_else(|| pick_most_connected_render_gpu(candidates, &classes, &eligible))
        .or_else(|| pick_fallback_gpu(&classes, &eligible, candidates.len()))
}

fn eligible_candidate_indices(
    candidates: &[GpuCandidate],
    classes: &[GpuClass],
    policy: &GpuSelectionPolicy,
) -> Vec<usize> {
    let allowlisted = if policy.devices.is_empty() {
        (0..candidates.len()).collect()
    } else {
        let matched: Vec<usize> = candidates
            .iter()
            .enumerate()
            .filter(|(_, c)| {
                policy
                    .devices
                    .iter()
                    .any(|spec| candidate_matches_spec(c, spec))
            })
            .map(|(idx, _)| idx)
            .collect();
        if matched.is_empty() {
            (0..candidates.len()).collect()
        } else {
            matched
        }
    };

    let non_stub: Vec<usize> = allowlisted
        .iter()
        .copied()
        .filter(|&idx| classes[idx] != GpuClass::Stub)
        .collect();
    if non_stub.is_empty() {
        allowlisted
    } else {
        non_stub
    }
}

fn match_explicit_primary(
    candidates: &[GpuCandidate],
    classes: &[GpuClass],
    eligible: &[usize],
    policy: &GpuSelectionPolicy,
) -> Option<usize> {
    let spec = policy
        .primary
        .as_deref()
        .and_then(GpuDeviceSpec::parse)
        .and_then(GpuDeviceSpec::into_spec)?;
    let matching_render = eligible.iter().copied().find(|&idx| {
        is_render_capable(classes[idx]) && candidate_matches_spec(&candidates[idx], &spec)
    });
    matching_render.or_else(|| {
        eligible
            .iter()
            .copied()
            .find(|&idx| candidate_matches_spec(&candidates[idx], &spec))
    })
}

fn pick_internal_panel_gpu(
    candidates: &[GpuCandidate],
    classes: &[GpuClass],
    eligible: &[usize],
) -> Option<usize> {
    eligible
        .iter()
        .copied()
        .filter(|&idx| is_render_capable(classes[idx]) && candidates[idx].has_internal_panel)
        .min_by_key(|&idx| {
            (
                class_priority(classes[idx]),
                std::cmp::Reverse(candidates[idx].connected_connectors.len()),
                idx,
            )
        })
}

fn pick_boot_vga_gpu(
    candidates: &[GpuCandidate],
    classes: &[GpuClass],
    eligible: &[usize],
) -> Option<usize> {
    let any_render_connected = eligible.iter().copied().any(|idx| {
        is_render_capable(classes[idx]) && !candidates[idx].connected_connectors.is_empty()
    });
    eligible
        .iter()
        .copied()
        .filter(|&idx| is_render_capable(classes[idx]) && candidates[idx].boot_vga)
        .find(|&idx| !candidates[idx].connected_connectors.is_empty() || !any_render_connected)
}

fn pick_most_connected_render_gpu(
    candidates: &[GpuCandidate],
    classes: &[GpuClass],
    eligible: &[usize],
) -> Option<usize> {
    eligible
        .iter()
        .copied()
        .filter(|&idx| {
            is_render_capable(classes[idx]) && !candidates[idx].connected_connectors.is_empty()
        })
        .min_by_key(|&idx| {
            (
                std::cmp::Reverse(candidates[idx].connected_connectors.len()),
                class_priority(classes[idx]),
                idx,
            )
        })
}

fn pick_fallback_gpu(classes: &[GpuClass], eligible: &[usize], total: usize) -> Option<usize> {
    eligible
        .iter()
        .copied()
        .filter(|&idx| is_render_capable(classes[idx]))
        .min_by_key(|&idx| (class_priority(classes[idx]), idx))
        .or_else(|| eligible.first().copied())
        .or((total > 0).then_some(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestGpu {
        card: &'static str,
        render: Option<&'static str>,
        bus: Option<&'static str>,
        driver: &'static str,
        vendor: Option<u32>,
        pci_class: Option<u32>,
    }

    impl TestGpu {
        const INTEL: Self = Self {
            card: "/dev/dri/card0",
            render: Some("/dev/dri/renderD128"),
            bus: Some("0000:00:02.0"),
            driver: "i915",
            vendor: Some(VENDOR_INTEL),
            pci_class: Some(0x030000),
        };
        const NVIDIA: Self = Self {
            card: "/dev/dri/card1",
            render: Some("/dev/dri/renderD129"),
            bus: Some("0000:01:00.0"),
            driver: "nvidia-drm",
            vendor: Some(VENDOR_NVIDIA),
            pci_class: Some(0x030000),
        };
        const AMD: Self = Self {
            card: "/dev/dri/card0",
            render: Some("/dev/dri/renderD128"),
            bus: Some("0000:0c:00.0"),
            driver: "amdgpu",
            vendor: Some(VENDOR_AMD),
            pci_class: Some(0x030000),
        };
        const SIMPLEDRM: Self = Self {
            card: "/dev/dri/card0",
            render: None,
            bus: None,
            driver: "simpledrm",
            vendor: None,
            pci_class: None,
        };

        fn build(self, boot_vga: bool, connectors: &[&str]) -> GpuCandidate {
            let connected: Vec<String> = connectors.iter().map(|s| (*s).to_owned()).collect();
            let has_internal_panel = connected.iter().any(|c| is_internal_panel_connector(c));
            GpuCandidate {
                card_path: self.card.to_owned(),
                render_path: self.render.map(str::to_owned),
                pci_bus_id: self.bus.map(str::to_owned),
                by_path: self.bus.map(|b| format!("/dev/dri/by-path/pci-{b}-card")),
                vendor_id: self.vendor,
                pci_class: self.pci_class,
                driver: self.driver.to_owned(),
                boot_vga,
                connected_connectors: connected,
                has_internal_panel,
            }
        }
    }

    #[test]
    fn classifies_gpu_classes_from_sysfs_metadata() {
        assert_eq!(
            TestGpu::INTEL.build(true, &[]).class(),
            GpuClass::Integrated
        );
        assert_eq!(
            TestGpu::NVIDIA.build(false, &[]).class(),
            GpuClass::Discrete
        );
        assert_eq!(
            TestGpu::SIMPLEDRM.build(true, &["Unknown-1"]).class(),
            GpuClass::Stub
        );
        for driver in ["evdi", "udl", "vkms"] {
            let dumb = TestGpu {
                card: "/dev/dri/card2",
                render: None,
                bus: None,
                driver,
                vendor: None,
                pci_class: None,
            }
            .build(false, &["DVI-I-1"]);
            assert_eq!(dumb.class(), GpuClass::DumbOnly);
        }
        let virt = TestGpu {
            card: "/dev/dri/card0",
            render: Some("/dev/dri/renderD128"),
            bus: None,
            driver: "virtio-pci",
            vendor: None,
            pci_class: None,
        }
        .build(false, &[]);
        assert_eq!(virt.class(), GpuClass::Virtual);
        let intel_3d = GpuCandidate {
            pci_class: Some(0x030200),
            ..TestGpu::INTEL.build(false, &[])
        };
        assert_eq!(intel_3d.class(), GpuClass::Discrete);
    }

    #[test]
    fn selects_igpu_on_standard_optimus_and_dgpu_in_muxed_mode() {
        let optimus = [
            TestGpu::NVIDIA.build(false, &["HDMI-A-1", "DP-1"]),
            TestGpu::INTEL.build(true, &["eDP-1"]),
        ];
        assert_eq!(
            GpuSelectionPolicy::default().select_primary(&optimus),
            Some(1)
        );

        let muxed = [
            TestGpu::INTEL.build(false, &[]),
            TestGpu::NVIDIA.build(true, &["eDP-1"]),
        ];
        assert_eq!(
            GpuSelectionPolicy::default().select_primary(&muxed),
            Some(1)
        );
    }

    #[test]
    fn desktop_bios_boot_vga_mismatch_selects_dgpu_with_displays() {
        let candidates = [
            TestGpu::AMD.build(true, &[]),
            TestGpu::NVIDIA.build(false, &["DP-1", "HDMI-A-1"]),
        ];
        assert_eq!(
            GpuSelectionPolicy::default().select_primary(&candidates),
            Some(1)
        );
    }

    #[test]
    fn simpledrm_is_filtered_when_real_kms_exists_and_kept_when_alone() {
        let stub = TestGpu::SIMPLEDRM.build(true, &["Unknown-1"]);
        let with_real = [stub.clone(), TestGpu::NVIDIA.build(false, &["DP-1"])];
        assert_eq!(
            GpuSelectionPolicy::default().select_primary(&with_real),
            Some(1)
        );

        let alone = [stub];
        assert_eq!(
            GpuSelectionPolicy::default().select_primary(&alone),
            Some(0)
        );
    }

    #[test]
    fn explicit_overrides_honor_precedence_and_fall_back_when_absent() {
        let candidates = [
            TestGpu::INTEL.build(true, &["eDP-1"]),
            TestGpu::NVIDIA.build(false, &["HDMI-A-1"]),
        ];
        let cfg = GpuConfig {
            primary: "igpu".to_owned(),
            ..GpuConfig::default()
        };

        let cli_policy = GpuSelectionPolicy::from_config_and_overrides(
            &cfg,
            GpuPolicyOverrides {
                cli_primary: Some("0000:01:00.0"),
                env_primary: Some("igpu"),
                ..GpuPolicyOverrides::default()
            },
        );
        assert_eq!(cli_policy.select_primary(&candidates), Some(1));

        let by_path_policy = GpuSelectionPolicy::from_config_and_overrides(
            &GpuConfig::default(),
            GpuPolicyOverrides {
                env_primary: Some("/dev/dri/by-path/pci-0000:01:00.0-card"),
                ..GpuPolicyOverrides::default()
            },
        );
        assert_eq!(by_path_policy.select_primary(&candidates), Some(1));

        let dgpu_policy = GpuSelectionPolicy {
            primary: Some("dgpu".to_owned()),
            devices: Vec::new(),
        };
        assert_eq!(dgpu_policy.select_primary(&candidates), Some(1));

        let drm_devices_policy = GpuSelectionPolicy::from_config_and_overrides(
            &GpuConfig::default(),
            GpuPolicyOverrides {
                env_devices: Some(
                    "/dev/dri/by-path/pci-0000:01:00.0-card:/dev/dri/by-path/pci-0000:00:02.0-card",
                ),
                ..GpuPolicyOverrides::default()
            },
        );
        assert_eq!(drm_devices_policy.select_primary(&candidates), Some(1));

        let absent_policy = GpuSelectionPolicy {
            primary: Some("0000:99:00.0".to_owned()),
            devices: Vec::new(),
        };
        assert_eq!(absent_policy.select_primary(&candidates), Some(0));
    }

    #[test]
    fn explicit_auto_override_stops_chain_before_saved_config() {
        let candidates = [
            TestGpu::INTEL.build(true, &["eDP-1"]),
            TestGpu::NVIDIA.build(false, &["HDMI-A-1"]),
        ];
        let saved = GpuConfig {
            primary: "0000:01:00.0".to_owned(),
            ..GpuConfig::default()
        };

        let cli_auto = GpuSelectionPolicy::from_config_and_overrides(
            &saved,
            GpuPolicyOverrides {
                cli_primary: Some("auto"),
                env_primary: Some("dgpu"),
                ..GpuPolicyOverrides::default()
            },
        );
        assert_eq!(cli_auto.primary, None);
        assert_eq!(cli_auto.select_primary(&candidates), Some(0));

        let env_auto = GpuSelectionPolicy::from_config_and_overrides(
            &saved,
            GpuPolicyOverrides {
                env_primary: Some("AUTO"),
                env_devices: Some("/dev/dri/card1:/dev/dri/card0"),
                ..GpuPolicyOverrides::default()
            },
        );
        assert_eq!(env_auto.primary, None);
        assert_eq!(env_auto.select_primary(&candidates), Some(0));
    }

    #[test]
    fn internal_panel_tie_break_prefers_igpu_over_dgpu_with_more_outputs() {
        let candidates = [
            TestGpu::NVIDIA.build(false, &["eDP-1", "HDMI-A-1", "DP-1"]),
            TestGpu::INTEL.build(true, &["eDP-1"]),
        ];
        assert_eq!(
            GpuSelectionPolicy::default().select_primary(&candidates),
            Some(1)
        );
    }
}
