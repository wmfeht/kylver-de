// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GpuRole {
    PrimaryRender,
    SecondaryDisplay,
    Dormant,
}

impl GpuRole {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PrimaryRender => "primary-render",
            Self::SecondaryDisplay => "secondary-display",
            Self::Dormant => "dormant",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::PrimaryRender => "Primary render",
            Self::SecondaryDisplay => "Secondary display",
            Self::Dormant => "Dormant",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum GpuDeviceClass {
    #[default]
    Unknown,
    Integrated,
    Discrete,
    Virtual,
    DumbOnly,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuSummary {
    pub card_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub render_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pci_bus_id: Option<String>,
    pub driver: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_name: Option<String>,
    pub role: GpuRole,
    #[serde(default)]
    pub device_class: GpuDeviceClass,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation_tier: Option<String>,
    #[serde(default)]
    pub explicit_sync: bool,
    #[serde(default)]
    pub connected_outputs: Vec<String>,
}

impl GpuSummary {
    #[must_use]
    pub fn display_label(&self) -> String {
        let base = self
            .adapter_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .or_else(|| {
                let drv = self.driver.trim();
                (!drv.is_empty()).then_some(drv)
            })
            .unwrap_or(&self.card_path);
        let suffix = self
            .pci_bus_id
            .as_deref()
            .map(str::trim)
            .filter(|bus| !bus.is_empty())
            .or_else(|| {
                self.card_path
                    .rsplit('/')
                    .next()
                    .filter(|card| !card.is_empty())
            });
        match suffix {
            Some(s) => format!("{base} ({s})"),
            None => base.to_owned(),
        }
    }

    #[must_use]
    pub fn config_identifier(&self) -> String {
        self.pci_bus_id
            .as_deref()
            .map(str::trim)
            .filter(|bus| !bus.is_empty())
            .unwrap_or(self.card_path.as_str())
            .to_owned()
    }

    #[must_use]
    pub fn is_nvidia(&self) -> bool {
        let drv = self.driver.trim().to_ascii_lowercase();
        drv == "nvidia-drm" || drv == "nvidia"
    }

    #[must_use]
    pub fn has_render_node(&self) -> bool {
        self.render_path
            .as_deref()
            .is_some_and(|path| !path.trim().is_empty())
    }
}

#[must_use]
pub fn select_secondary_gpu(gpus: &[GpuSummary]) -> Option<&GpuSummary> {
    if gpus.len() <= 1 {
        return None;
    }
    let candidates = gpus.iter().filter(|gpu| is_discrete_offload_candidate(gpu));
    let mut best: Option<&GpuSummary> = None;
    for gpu in candidates {
        let replace = match best {
            None => true,
            Some(current) => gpu_offload_priority(gpu) < gpu_offload_priority(current),
        };
        if replace {
            best = Some(gpu);
        }
    }
    best
}

fn is_discrete_offload_candidate(gpu: &GpuSummary) -> bool {
    if gpu.role == GpuRole::PrimaryRender || !gpu.has_render_node() {
        return false;
    }
    !matches!(
        gpu.device_class,
        GpuDeviceClass::Integrated | GpuDeviceClass::Virtual | GpuDeviceClass::DumbOnly
    )
}

fn gpu_offload_priority(gpu: &GpuSummary) -> (u8, u8, u8) {
    let class_rank = match gpu.device_class {
        GpuDeviceClass::Discrete => 0,
        GpuDeviceClass::Unknown => 1,
        GpuDeviceClass::Integrated | GpuDeviceClass::Virtual | GpuDeviceClass::DumbOnly => 2,
    };
    let role_rank = match gpu.role {
        GpuRole::SecondaryDisplay => 0,
        GpuRole::Dormant => 1,
        GpuRole::PrimaryRender => 2,
    };
    let vendor_rank = if gpu.is_nvidia() { 0 } else { 1 };
    (class_rank, role_rank, vendor_rank)
}

#[must_use]
pub fn pci_bus_id_to_dri_prime(pci_bus_id: &str) -> String {
    let normalized = pci_bus_id.trim().replace([':', '.'], "_");
    format!("pci-{normalized}")
}

pub fn build_gpu_offload_env(gpu: &GpuSummary) -> Result<Vec<(&'static str, String)>, String> {
    if !gpu.has_render_node() {
        return Err(format!(
            "GPU {} ({}) has no render node for offload",
            gpu.card_path, gpu.driver
        ));
    }
    if gpu.is_nvidia() {
        return Ok(vec![
            ("__NV_PRIME_RENDER_OFFLOAD", "1".to_owned()),
            ("__GLX_VENDOR_LIBRARY_NAME", "nvidia".to_owned()),
            ("__VK_LAYER_NV_optimus", "NVIDIA_only".to_owned()),
            ("__NV_PRIME_RENDER_OFFLOAD_PROVIDER", "NVIDIA-G0".to_owned()),
        ]);
    }
    let pci_bus_id = gpu
        .pci_bus_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            format!(
                "Mesa GPU {} ({}) is missing a PCI bus ID; refusing ambiguous DRI_PRIME=1",
                gpu.card_path, gpu.driver
            )
        })?;
    Ok(vec![("DRI_PRIME", pci_bus_id_to_dri_prime(pci_bus_id))])
}

pub fn resolve_discrete_gpu_offload_env(
    gpus: &[GpuSummary],
) -> Result<Vec<(&'static str, String)>, String> {
    let gpu = select_secondary_gpu(gpus)
        .ok_or_else(|| "No secondary discrete GPU is available on this system".to_owned())?;
    build_gpu_offload_env(gpu)
}
