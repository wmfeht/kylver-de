// SPDX-License-Identifier: MIT

use kylver_gpu::{DrmFormatModifier, ScanoutFormatModifier};
use smithay::{
    backend::allocator::{Format, Fourcc, Modifier},
    reexports::wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1::TrancheFlags,
    wayland::dmabuf::{DmabufFeedback, DmabufFeedbackBuilder},
};
use std::collections::HashSet;
use tracing::warn;

/// Converts Vulkan-probed [`DrmFormatModifier`] entries (`VulkanHostContext::drm_format_modifiers`)
/// into deduplicated Smithay [`Format`] pairs suitable for `zwp_linux_dmabuf_v1` advertisement.
///
/// Only entries with `sampleable == true` and a valid DRM [`Fourcc`] are included, preserving
/// first-seen order.
#[must_use]
pub fn vulkan_dmabuf_formats(modifiers: &[DrmFormatModifier]) -> Vec<Format> {
    let mut seen = HashSet::with_capacity(modifiers.len());
    let mut formats = Vec::with_capacity(modifiers.len());

    for entry in modifiers {
        if !entry.sampleable {
            continue;
        }
        let Ok(code) = Fourcc::try_from(entry.fourcc) else {
            continue;
        };
        let format = Format {
            code,
            modifier: Modifier::from(entry.modifier),
        };
        if seen.insert(format) {
            formats.push(format);
        }
    }

    formats
}

/// Filters KMS primary-plane [`ScanoutFormatModifier`] pairs to those that are also present in
/// `sampleable_formats`, deduplicated in first-seen order.
///
/// Intersecting with Vulkan sampleable formats guarantees every scanout-tranche buffer can also
/// fall back to Vulkan GPU compositing in a single frame whenever a shell overlay appears.
#[must_use]
pub fn vulkan_scanout_tranche_formats(
    scanout_formats: &[ScanoutFormatModifier],
    sampleable_formats: &[Format],
) -> Vec<Format> {
    let allowed: HashSet<Format> = sampleable_formats.iter().copied().collect();
    let mut seen = HashSet::with_capacity(scanout_formats.len());
    let mut result = Vec::with_capacity(scanout_formats.len());

    for entry in scanout_formats {
        let Ok(code) = Fourcc::try_from(entry.fourcc) else {
            continue;
        };
        let format = Format {
            code,
            modifier: Modifier::from(entry.modifier),
        };
        if allowed.contains(&format) && seen.insert(format) {
            result.push(format);
        }
    }

    result
}

/// Builds the Smithay [`Format`] list and optional v4 [`DmabufFeedback`] from Vulkan-probed format
/// modifiers, optional KMS primary-plane scanout formats, and optional DRM render/primary node
/// `dev_t` (`rdev`).
///
/// When both `main_device_rdev` and non-empty `scanout_formats` (intersected with Vulkan sampleable
/// formats) are supplied, the returned [`DmabufFeedback`] includes a highest-priority
/// [`TrancheFlags::Scanout`] tranche followed by the default Vulkan sampleable tranche.
#[must_use]
pub fn build_vulkan_dmabuf_feedback(
    modifiers: &[DrmFormatModifier],
    scanout_formats: Option<&[ScanoutFormatModifier]>,
    main_device_rdev: Option<u64>,
) -> (Vec<Format>, Option<DmabufFeedback>) {
    let formats = vulkan_dmabuf_formats(modifiers);
    if formats.is_empty() {
        return (formats, None);
    }

    let feedback = main_device_rdev.and_then(|rdev| {
        let mut builder = DmabufFeedbackBuilder::new(rdev, formats.iter().copied());
        if let Some(scanout) = scanout_formats {
            let scanout_tranche = vulkan_scanout_tranche_formats(scanout, &formats);
            if !scanout_tranche.is_empty() {
                builder = builder.add_preference_tranche(
                    rdev,
                    Some(TrancheFlags::Scanout),
                    scanout_tranche,
                );
            }
        }
        match builder.build() {
            Ok(fb) => Some(fb),
            Err(err) => {
                warn!(error = %err, "failed to build Vulkan zwp_linux_dmabuf_v1 feedback table");
                None
            }
        }
    });

    (formats, feedback)
}
