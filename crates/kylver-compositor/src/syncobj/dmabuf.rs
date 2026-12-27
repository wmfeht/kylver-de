// SPDX-License-Identifier: MIT

use kylver_core::DmabufFormatPair;
use kylver_gpu::{DrmFormatModifier, ScanoutFormatModifier};
use smithay::{
    backend::allocator::{Format, Fourcc, Modifier},
    reexports::wayland_protocols::wp::linux_dmabuf::zv1::server::zwp_linux_dmabuf_feedback_v1::TrancheFlags,
    wayland::dmabuf::{DmabufFeedback, DmabufFeedbackBuilder},
};
use std::collections::HashSet;
use tracing::warn;

#[must_use]
pub fn dmabuf_formats_to_pairs(formats: &[Format]) -> Vec<DmabufFormatPair> {
    formats
        .iter()
        .map(|f| DmabufFormatPair::new(f.code as u32, u64::from(f.modifier)))
        .collect()
}

#[must_use]
pub fn scanout_formats_to_pairs(formats: &[ScanoutFormatModifier]) -> Vec<DmabufFormatPair> {
    formats
        .iter()
        .map(|f| DmabufFormatPair::new(f.fourcc, f.modifier))
        .collect()
}

#[must_use]
pub fn default_feedback_fourccs(formats: &[Format]) -> HashSet<u32> {
    formats.iter().map(|f| f.code as u32).collect()
}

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
