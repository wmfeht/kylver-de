// SPDX-License-Identifier: MIT

use std::collections::HashMap;

use kylver_core::OutputId;
use kylver_protocol::ipc::{GpuRole, GpuSummary};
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
    active_tier: Option<&'a str>,
    active_has_transfer_ctx: bool,
    connected_outputs: Vec<String>,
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
        (
            GpuRole::SecondaryDisplay,
            Some(tier.to_owned()),
            None,
            input.active_has_transfer_ctx,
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
    for slot in outputs.values() {
        connected_by_gpu
            .entry(slot.gpu_node)
            .or_default()
            .push(slot.name.clone());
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

            summarize_gpu(GpuTelemetryInput {
                is_primary: node == primary.node,
                primary_adapter_name: primary.adapter_name,
                primary_explicit_sync: primary.explicit_sync,
                card_path: slot.meta.card_path.display().to_string(),
                render_path,
                pci_bus_id: slot.meta.pci_bus_id.clone(),
                driver: slot.meta.driver.clone(),
                active_tier: active.map(|gpu| gpu.presentation_tier.as_str()),
                active_has_transfer_ctx: active.is_some_and(|gpu| gpu.transfer_ctx.is_some()),
                connected_outputs: connected_by_gpu.remove(&node).unwrap_or_default(),
            })
        })
        .collect();

    summaries.sort_by(|a, b| a.card_path.cmp(&b.card_path));
    summaries
}

pub(super) fn sync_gpu_telemetry(rt: &mut DrmRuntime) {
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
    rt.state.sync_gpu_summaries(summaries);

    for slot in rt.outputs.values() {
        let pci_slot = rt
            .gpus
            .get(&slot.gpu_node)
            .and_then(|gpu| gpu.meta.pci_bus_id.clone());
        rt.state
            .set_output_gpu_telemetry(slot.output_id, pci_slot, slot.direct_scanout_hits);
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
                active_tier: None,
                active_has_transfer_ctx: false,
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
                active_tier: Some("gpu-blit"),
                active_has_transfer_ctx: true,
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
                active_tier: Some("local"),
                active_has_transfer_ctx: false,
                connected_outputs: vec!["eDP-1".to_owned()],
            }),
        ];
        summaries.sort_by(|a, b| a.card_path.cmp(&b.card_path));

        assert_eq!(summaries[0].role, GpuRole::PrimaryRender);
        assert_eq!(summaries[0].presentation_tier.as_deref(), Some("local"));
        assert_eq!(
            summaries[0].adapter_name.as_deref(),
            Some("Intel(R) Iris(R) Xe Graphics")
        );
        assert!(summaries[0].explicit_sync);

        assert_eq!(summaries[1].role, GpuRole::SecondaryDisplay);
        assert_eq!(summaries[1].presentation_tier.as_deref(), Some("gpu-blit"));
        assert!(summaries[1].explicit_sync);
        assert_eq!(summaries[1].connected_outputs, vec!["HDMI-A-1".to_owned()]);

        assert_eq!(summaries[2].role, GpuRole::Dormant);
        assert_eq!(summaries[2].presentation_tier, None);
        assert!(!summaries[2].explicit_sync);
        assert!(summaries[2].connected_outputs.is_empty());
    }
}
