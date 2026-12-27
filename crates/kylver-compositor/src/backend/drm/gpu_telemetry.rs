// SPDX-License-Identifier: MIT

use std::collections::HashMap;

use kylver_core::{GpuClass, OutputId};
use kylver_gpu::CrossGpuPresentationTier;
use kylver_protocol::ipc::{GpuDeviceClass, GpuRole, GpuSummary};
use smithay::backend::drm::{DrmNode, NodeType};

use super::{
    gpu_state::DrmGpuSlot,
    runtime::{DrmOutputSlot, DrmRuntime},
};
use crate::state::KylverState;

pub(super) struct PrimaryGpuTelemetry<'a> {
    pub(super) node: DrmNode,
    pub(super) adapter_name: Option<&'a str>,
    pub(super) explicit_sync: bool,
}

struct GpuTelemetryInput<'a> {
    is_primary: bool,
    primary_adapter_name: Option<&'a str>,
    primary_explicit_sync: bool,
    card_path: String,
    render_path: Option<String>,
    pci_bus_id: Option<String>,
    driver: String,
    device_class: GpuDeviceClass,
    active_tier: Option<CrossGpuPresentationTier>,
    active_has_transfer_ctx: bool,
    secondary_supports_in_fence: bool,
    connected_outputs: Vec<String>,
}

fn to_protocol_device_class(class: Option<GpuClass>) -> GpuDeviceClass {
    match class {
        Some(GpuClass::Integrated) => GpuDeviceClass::Integrated,
        Some(GpuClass::Discrete) => GpuDeviceClass::Discrete,
        Some(GpuClass::Virtual) => GpuDeviceClass::Virtual,
        Some(GpuClass::DumbOnly | GpuClass::Stub) => GpuDeviceClass::DumbOnly,
        None => GpuDeviceClass::Unknown,
    }
}

fn summarize_gpu(input: GpuTelemetryInput<'_>) -> GpuSummary {
    let (role, presentation_tier, adapter_name, explicit_sync) = if input.is_primary {
        let adapter = input
            .primary_adapter_name
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned);
        (
            GpuRole::PrimaryRender,
            Some("local".to_owned()),
            adapter,
            input.primary_explicit_sync,
        )
    } else if let Some(tier) = input.active_tier {
        let explicit_sync = match tier {
            CrossGpuPresentationTier::ZeroCopy(_) => {
                input.primary_explicit_sync && input.secondary_supports_in_fence
            }
            CrossGpuPresentationTier::GpuBlit => input.active_has_transfer_ctx,
            CrossGpuPresentationTier::CpuFallback => false,
        };
        (
            GpuRole::SecondaryDisplay,
            Some(tier.as_str().to_owned()),
            None,
            explicit_sync,
        )
    } else {
        (GpuRole::Dormant, None, None, false)
    };

    GpuSummary {
        card_path: input.card_path,
        render_path: input.render_path,
        pci_bus_id: input.pci_bus_id,
        driver: input.driver,
        adapter_name,
        role,
        device_class: input.device_class,
        presentation_tier,
        explicit_sync,
        connected_outputs: input.connected_outputs,
    }
}

pub(super) fn build_gpu_summaries(
    primary: PrimaryGpuTelemetry<'_>,
    gpus: &HashMap<DrmNode, DrmGpuSlot>,
    outputs: &std::collections::BTreeMap<OutputId, DrmOutputSlot>,
) -> Vec<GpuSummary> {
    let mut connected_by_gpu: HashMap<DrmNode, Vec<String>> = HashMap::new();
    let mut in_fence_by_gpu: HashMap<DrmNode, bool> = HashMap::new();
    for slot in outputs.values() {
        connected_by_gpu
            .entry(slot.gpu_node)
            .or_default()
            .push(slot.name.clone());
        let entry = in_fence_by_gpu.entry(slot.gpu_node).or_insert(false);
        *entry |= slot.supports_in_fence;
    }
    for names in connected_by_gpu.values_mut() {
        names.sort();
    }

    let mut summaries: Vec<GpuSummary> = gpus
        .iter()
        .map(|(&node, slot)| {
            let active = slot.active();
            let render_path = (slot.meta.render_node.ty() == NodeType::Render)
                .then(|| slot.meta.render_node.dev_path())
                .flatten()
                .map(|path| path.display().to_string());
            let secondary_supports_in_fence = in_fence_by_gpu.get(&node).copied().unwrap_or(true);

            summarize_gpu(GpuTelemetryInput {
                is_primary: node == primary.node,
                primary_adapter_name: primary.adapter_name,
                primary_explicit_sync: primary.explicit_sync,
                card_path: slot.meta.card_path.display().to_string(),
                render_path,
                pci_bus_id: slot.meta.pci_bus_id.clone(),
                driver: slot.meta.driver.clone(),
                device_class: to_protocol_device_class(slot.meta.gpu_class),
                active_tier: active.map(|gpu| gpu.presentation_tier),
                active_has_transfer_ctx: active.is_some_and(|gpu| gpu.transfer_ctx.is_some()),
                secondary_supports_in_fence,
                connected_outputs: connected_by_gpu.remove(&node).unwrap_or_default(),
            })
        })
        .collect();

    summaries.sort_by(|a, b| a.card_path.cmp(&b.card_path));
    summaries
}

pub(super) fn sync_gpu_telemetry(rt: &mut DrmRuntime) -> bool {
    let primary_ctx = rt.panel_host.context();
    let summaries = build_gpu_summaries(
        PrimaryGpuTelemetry {
            node: rt.primary_node,
            adapter_name: Some(primary_ctx.capabilities().adapter_name.as_str()),
            explicit_sync: primary_ctx.supports_explicit_sync(),
        },
        &rt.gpus,
        &rt.outputs,
    );
    let mut changed = rt.state.sync_gpu_summaries(summaries);

    for slot in rt.outputs.values() {
        let pci_slot = rt
            .gpus
            .get(&slot.gpu_node)
            .and_then(|gpu| gpu.meta.pci_bus_id.clone());
        if rt
            .state
            .set_output_gpu_telemetry(slot.output_id, pci_slot, slot.direct_scanout_hits)
        {
            changed = true;
        }
    }
    changed
}

pub(super) fn sync_gpu_telemetry_and_notify(rt: &mut DrmRuntime) {
    if sync_gpu_telemetry(rt) {
        rt.state.push_shell_state_snapshot();
    }
}

pub(super) fn sync_output_direct_scanout_hits(
    state: &mut KylverState,
    output_id: OutputId,
    hits: u64,
) {
    if let Some(managed) = state.outputs.get_mut(output_id) {
        managed.info.direct_scanout_hits = hits;
    }
}

#[cfg(test)]
mod tests {
    use kylver_gpu::ZeroCopyVariant;

    use super::*;

    #[test]
    fn summarize_gpu_covers_primary_secondary_and_dormant() {
        let mut summaries = [
            summarize_gpu(GpuTelemetryInput {
                is_primary: false,
                primary_adapter_name: None,
                primary_explicit_sync: false,
                card_path: "/dev/dri/card2".to_owned(),
                render_path: Some("/dev/dri/renderD130".to_owned()),
                pci_bus_id: Some("0000:02:00.0".to_owned()),
                driver: "nvidia-drm".to_owned(),
                device_class: to_protocol_device_class(Some(GpuClass::Discrete)),
                active_tier: None,
                active_has_transfer_ctx: false,
                secondary_supports_in_fence: false,
                connected_outputs: Vec::new(),
            }),
            summarize_gpu(GpuTelemetryInput {
                is_primary: false,
                primary_adapter_name: None,
                primary_explicit_sync: false,
                card_path: "/dev/dri/card1".to_owned(),
                render_path: Some("/dev/dri/renderD129".to_owned()),
                pci_bus_id: Some("0000:01:00.0".to_owned()),
                driver: "amdgpu".to_owned(),
                device_class: to_protocol_device_class(Some(GpuClass::Discrete)),
                active_tier: Some(CrossGpuPresentationTier::GpuBlit),
                active_has_transfer_ctx: true,
                secondary_supports_in_fence: true,
                connected_outputs: vec!["HDMI-A-1".to_owned()],
            }),
            summarize_gpu(GpuTelemetryInput {
                is_primary: true,
                primary_adapter_name: Some("Intel(R) Iris(R) Xe Graphics"),
                primary_explicit_sync: true,
                card_path: "/dev/dri/card0".to_owned(),
                render_path: Some("/dev/dri/renderD128".to_owned()),
                pci_bus_id: Some("0000:00:02.0".to_owned()),
                driver: "i915".to_owned(),
                device_class: to_protocol_device_class(Some(GpuClass::Integrated)),
                active_tier: None,
                active_has_transfer_ctx: false,
                secondary_supports_in_fence: true,
                connected_outputs: vec!["eDP-1".to_owned()],
            }),
        ];
        summaries.sort_by(|a, b| a.card_path.cmp(&b.card_path));

        assert_eq!(summaries[0].role, GpuRole::PrimaryRender);
        assert_eq!(summaries[0].device_class, GpuDeviceClass::Integrated);
        assert_eq!(summaries[0].presentation_tier.as_deref(), Some("local"));
        assert_eq!(
            summaries[0].adapter_name.as_deref(),
            Some("Intel(R) Iris(R) Xe Graphics")
        );
        assert!(summaries[0].explicit_sync);

        assert_eq!(summaries[1].role, GpuRole::SecondaryDisplay);
        assert_eq!(summaries[1].device_class, GpuDeviceClass::Discrete);
        assert_eq!(summaries[1].presentation_tier.as_deref(), Some("gpu-blit"));
        assert!(summaries[1].explicit_sync);
        assert_eq!(summaries[1].connected_outputs, vec!["HDMI-A-1".to_owned()]);

        assert_eq!(summaries[2].role, GpuRole::Dormant);
        assert_eq!(summaries[2].device_class, GpuDeviceClass::Discrete);
        assert_eq!(summaries[2].presentation_tier, None);
        assert!(!summaries[2].explicit_sync);
        assert!(summaries[2].connected_outputs.is_empty());
    }

    #[test]
    fn zero_copy_explicit_sync_follows_primary_and_in_fence_capability() {
        let base = |primary_explicit_sync: bool, secondary_supports_in_fence: bool| {
            summarize_gpu(GpuTelemetryInput {
                is_primary: false,
                primary_adapter_name: None,
                primary_explicit_sync,
                card_path: "/dev/dri/card1".to_owned(),
                render_path: Some("/dev/dri/renderD129".to_owned()),
                pci_bus_id: Some("0000:01:00.0".to_owned()),
                driver: "amdgpu".to_owned(),
                device_class: to_protocol_device_class(Some(GpuClass::Discrete)),
                active_tier: Some(CrossGpuPresentationTier::ZeroCopy(
                    ZeroCopyVariant::DisplayAllocated,
                )),
                active_has_transfer_ctx: false,
                secondary_supports_in_fence,
                connected_outputs: vec!["DP-1".to_owned()],
            })
        };

        let synced = base(true, true);
        assert_eq!(synced.presentation_tier.as_deref(), Some("zero-copy"));
        assert!(synced.explicit_sync);
        assert!(!base(true, false).explicit_sync);
        assert!(!base(false, true).explicit_sync);
    }

    #[test]
    fn sync_gpu_state_reports_change_only_for_summaries_or_pci_slot() {
        let display =
            smithay::reexports::wayland_server::Display::<KylverState>::new().expect("display");
        let mut state = KylverState::new(
            display.handle(),
            "wayland-gpu-telemetry-test".to_owned(),
            kylver_core::Size::new(1920, 1080),
            true,
            None,
            None,
            None,
        )
        .expect("state");
        let summary = vec![GpuSummary {
            card_path: "/dev/dri/card0".to_owned(),
            render_path: Some("/dev/dri/renderD128".to_owned()),
            pci_bus_id: Some("0000:00:02.0".to_owned()),
            driver: "i915".to_owned(),
            adapter_name: Some("Intel Iris Xe".to_owned()),
            role: GpuRole::PrimaryRender,
            device_class: GpuDeviceClass::Integrated,
            presentation_tier: Some("local".to_owned()),
            explicit_sync: true,
            connected_outputs: vec!["eDP-1".to_owned()],
        }];

        assert!(state.sync_gpu_summaries(summary.clone()));
        let rev_after_first = state.state_revision;
        assert!(!state.sync_gpu_summaries(summary));
        assert_eq!(state.state_revision, rev_after_first);

        let out_id = state
            .outputs
            .iter()
            .next()
            .map(|m| m.id)
            .expect("primary output id");
        assert!(state.set_output_gpu_telemetry(out_id, Some("0000:00:02.0".to_owned()), 1));
        assert!(!state.set_output_gpu_telemetry(out_id, Some("0000:00:02.0".to_owned()), 99));
        assert_eq!(
            state
                .outputs
                .get(out_id)
                .expect("output")
                .info
                .direct_scanout_hits,
            99
        );
        assert!(state.set_output_gpu_telemetry(out_id, Some("0000:01:00.0".to_owned()), 100));
    }

    #[test]
    fn device_class_maps_all_gpu_classes() {
        assert_eq!(
            to_protocol_device_class(Some(GpuClass::Integrated)),
            GpuDeviceClass::Integrated
        );
        assert_eq!(
            to_protocol_device_class(Some(GpuClass::Discrete)),
            GpuDeviceClass::Discrete
        );
        assert_eq!(
            to_protocol_device_class(Some(GpuClass::Virtual)),
            GpuDeviceClass::Virtual
        );
        assert_eq!(
            to_protocol_device_class(Some(GpuClass::DumbOnly)),
            GpuDeviceClass::DumbOnly
        );
        assert_eq!(
            to_protocol_device_class(Some(GpuClass::Stub)),
            GpuDeviceClass::DumbOnly
        );
        assert_eq!(to_protocol_device_class(None), GpuDeviceClass::Unknown);
    }
}
