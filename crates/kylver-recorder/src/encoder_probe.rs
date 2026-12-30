// SPDX-License-Identifier: MIT

use kylver_protocol::recorder::{RecorderGpuInfo, RecorderProbeResult, RecordingRingFormat};

use crate::libav;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EncoderChoice {
    pub encoder: String,
    pub backend: String,
    pub zero_copy: bool,
    pub ring_format: RecordingRingFormat,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProbeCapabilities {
    pub has_vaapi_h264: bool,
    pub has_vaapi_hevc: bool,
    pub has_vaapi_av1: bool,
    pub has_vulkan_h264: bool,
    pub has_vulkan_hevc: bool,
    pub has_vulkan_av1: bool,
    pub vulkan_video_compiled_in: bool,
    pub has_libx264: bool,
    pub has_libx265: bool,
    pub libav_available: bool,
}

impl ProbeCapabilities {
    #[must_use]
    pub fn can_use_vaapi(&self, gpu: &RecorderGpuInfo) -> bool {
        !gpu.is_nvidia && !gpu.is_software && gpu.render_node_path.is_some()
    }

    #[must_use]
    pub fn can_use_vulkan_video(&self, gpu: &RecorderGpuInfo) -> bool {
        self.vulkan_video_compiled_in && !gpu.is_software && gpu.render_node_path.is_some()
    }
}

#[must_use]
pub fn select_sdr_encoder(caps: &ProbeCapabilities, gpu: &RecorderGpuInfo) -> EncoderChoice {
    if caps.can_use_vaapi(gpu) && caps.has_vaapi_h264 {
        return EncoderChoice {
            encoder: "h264_vaapi".to_owned(),
            backend: "vaapi".to_owned(),
            zero_copy: true,
            ring_format: RecordingRingFormat::Nv12,
        };
    }
    if caps.can_use_vulkan_video(gpu) && caps.has_vulkan_h264 {
        return EncoderChoice {
            encoder: "h264_vulkan".to_owned(),
            backend: "vulkan".to_owned(),
            zero_copy: true,
            ring_format: RecordingRingFormat::Nv12,
        };
    }
    EncoderChoice {
        encoder: "libx264".to_owned(),
        backend: if caps.libav_available {
            "software".to_owned()
        } else {
            "mock".to_owned()
        },
        zero_copy: false,
        ring_format: RecordingRingFormat::MemFdAbgr8888,
    }
}

#[must_use]
pub fn select_hdr10_encoder(
    caps: &ProbeCapabilities,
    gpu: &RecorderGpuInfo,
) -> Option<EncoderChoice> {
    if caps.can_use_vaapi(gpu) {
        if caps.has_vaapi_hevc {
            return Some(EncoderChoice {
                encoder: "hevc_vaapi".to_owned(),
                backend: "vaapi".to_owned(),
                zero_copy: true,
                ring_format: RecordingRingFormat::P010,
            });
        }
        if caps.has_vaapi_av1 {
            return Some(EncoderChoice {
                encoder: "av1_vaapi".to_owned(),
                backend: "vaapi".to_owned(),
                zero_copy: true,
                ring_format: RecordingRingFormat::P010,
            });
        }
    }
    if caps.can_use_vulkan_video(gpu) {
        if caps.has_vulkan_hevc {
            return Some(EncoderChoice {
                encoder: "hevc_vulkan".to_owned(),
                backend: "vulkan".to_owned(),
                zero_copy: true,
                ring_format: RecordingRingFormat::P010,
            });
        }
        if caps.has_vulkan_av1 {
            return Some(EncoderChoice {
                encoder: "av1_vulkan".to_owned(),
                backend: "vulkan".to_owned(),
                zero_copy: true,
                ring_format: RecordingRingFormat::P010,
            });
        }
    }
    if caps.has_libx265 {
        return Some(EncoderChoice {
            encoder: "libx265".to_owned(),
            backend: if caps.libav_available {
                "software".to_owned()
            } else {
                "mock".to_owned()
            },
            zero_copy: false,
            ring_format: RecordingRingFormat::MemFdXbgr2101010,
        });
    }
    None
}

#[must_use]
pub fn build_probe_result(caps: &ProbeCapabilities, gpu: &RecorderGpuInfo) -> RecorderProbeResult {
    let sdr = select_sdr_encoder(caps, gpu);
    let hdr10 = select_hdr10_encoder(caps, gpu);
    let vaapi_supported = caps.can_use_vaapi(gpu)
        && (caps.has_vaapi_h264 || caps.has_vaapi_hevc || caps.has_vaapi_av1);
    let vulkan_video_supported = caps.can_use_vulkan_video(gpu)
        && (caps.has_vulkan_h264 || caps.has_vulkan_hevc || caps.has_vulkan_av1);
    let fallback_notice = if !caps.libav_available {
        Some("kylver-recorder built without libav; using mock encoder backend".to_owned())
    } else if !sdr.zero_copy && !gpu.is_software && gpu.render_node_path.is_some() {
        if gpu.is_nvidia && !caps.vulkan_video_compiled_in {
            Some(
                "Vulkan Video requires FFmpeg >= 7.1; falling back to software encoding".to_owned(),
            )
        } else {
            Some(
                "No hardware video encoder available; falling back to software encoding".to_owned(),
            )
        }
    } else {
        None
    };

    RecorderProbeResult {
        sdr_encoder: sdr.encoder,
        sdr_backend: sdr.backend,
        sdr_zero_copy: sdr.zero_copy,
        sdr_ring_format: sdr.ring_format,
        hdr10_encoder: hdr10.as_ref().map(|c| c.encoder.clone()),
        hdr10_backend: hdr10.as_ref().map(|c| c.backend.clone()),
        hdr10_zero_copy: hdr10.as_ref().is_some_and(|c| c.zero_copy),
        hdr10_ring_format: hdr10.as_ref().map(|c| c.ring_format),
        vulkan_video_supported,
        vaapi_supported,
        libav_available: caps.libav_available,
        fallback_notice,
    }
}

#[must_use]
pub fn probe_capabilities(gpu: &RecorderGpuInfo) -> ProbeCapabilities {
    let node = gpu.render_node_path.as_deref();
    let vulkan_video_compiled_in = libav::vulkan_video_compiled_in();
    let can_vaapi = !gpu.is_nvidia && !gpu.is_software && node.is_some();
    let can_vulkan = vulkan_video_compiled_in && !gpu.is_software && node.is_some();

    ProbeCapabilities {
        has_vaapi_h264: can_vaapi && libav::probe_encoder("h264_vaapi", node),
        has_vaapi_hevc: can_vaapi && libav::probe_encoder("hevc_vaapi", node),
        has_vaapi_av1: can_vaapi && libav::probe_encoder("av1_vaapi", node),
        has_vulkan_h264: can_vulkan && libav::probe_encoder("h264_vulkan", node),
        has_vulkan_hevc: can_vulkan && libav::probe_encoder("hevc_vulkan", node),
        has_vulkan_av1: can_vulkan && libav::probe_encoder("av1_vulkan", node),
        vulkan_video_compiled_in,
        has_libx264: libav::probe_encoder("libx264", None),
        has_libx265: libav::probe_encoder("libx265", None),
        libav_available: libav::libav_available(),
    }
}

#[must_use]
pub fn probe_system(gpu: &RecorderGpuInfo) -> RecorderProbeResult {
    let caps = probe_capabilities(gpu);
    build_probe_result(&caps, gpu)
}

#[must_use]
pub fn is_hardware_encoder(encoder: &str) -> bool {
    encoder.ends_with("_vaapi") || encoder.ends_with("_vulkan")
}

#[must_use]
pub fn encoder_backend_name(encoder: &str) -> &'static str {
    if encoder.ends_with("_vaapi") {
        "vaapi"
    } else if encoder.ends_with("_vulkan") {
        "vulkan"
    } else if libav::libav_available() {
        "software"
    } else {
        "mock"
    }
}

#[must_use]
pub const fn software_fallback_encoder(is_hdr10: bool) -> &'static str {
    if is_hdr10 { "libx265" } else { "libx264" }
}

#[must_use]
pub fn resolve_ring_format(
    requested: RecordingRingFormat,
    encoder: &str,
    is_hdr10: bool,
) -> RecordingRingFormat {
    if requested != RecordingRingFormat::Auto {
        return requested;
    }
    if is_hardware_encoder(encoder) {
        if is_hdr10 {
            RecordingRingFormat::P010
        } else {
            RecordingRingFormat::Nv12
        }
    } else if is_hdr10 {
        RecordingRingFormat::MemFdXbgr2101010
    } else {
        RecordingRingFormat::MemFdAbgr8888
    }
}

#[cfg(test)]
#[must_use]
fn is_ffmpeg_vulkan_video_supported(major: u32, minor: u32, micro: u32) -> bool {
    (major, minor, micro) >= (61, 19, 100)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn full_caps(vulkan_compiled: bool) -> ProbeCapabilities {
        ProbeCapabilities {
            has_vaapi_h264: true,
            has_vaapi_hevc: true,
            has_vaapi_av1: true,
            has_vulkan_h264: true,
            has_vulkan_hevc: true,
            has_vulkan_av1: true,
            vulkan_video_compiled_in: vulkan_compiled,
            has_libx264: true,
            has_libx265: true,
            libav_available: true,
        }
    }

    #[test]
    fn amd_intel_prefers_vaapi_then_vulkan_then_software() {
        let gpu = RecorderGpuInfo {
            render_node_path: Some("/dev/dri/renderD128".to_owned()),
            is_nvidia: false,
            is_software: false,
        };
        let caps = full_caps(true);
        let sdr = select_sdr_encoder(&caps, &gpu);
        assert_eq!(sdr.encoder, "h264_vaapi");
        assert_eq!(sdr.backend, "vaapi");
        assert!(sdr.zero_copy);
        assert_eq!(sdr.ring_format, RecordingRingFormat::Nv12);

        let hdr = select_hdr10_encoder(&caps, &gpu).expect("hdr10");
        assert_eq!(hdr.encoder, "hevc_vaapi");
        assert_eq!(hdr.ring_format, RecordingRingFormat::P010);

        let mut no_vaapi = caps.clone();
        no_vaapi.has_vaapi_h264 = false;
        no_vaapi.has_vaapi_hevc = false;
        no_vaapi.has_vaapi_av1 = false;
        assert_eq!(select_sdr_encoder(&no_vaapi, &gpu).encoder, "h264_vulkan");
        assert_eq!(
            select_hdr10_encoder(&no_vaapi, &gpu)
                .expect("hdr10")
                .encoder,
            "hevc_vulkan"
        );

        let no_vulkan = ProbeCapabilities {
            vulkan_video_compiled_in: false,
            ..no_vaapi
        };
        assert_eq!(select_sdr_encoder(&no_vulkan, &gpu).encoder, "libx264");
        assert_eq!(
            select_hdr10_encoder(&no_vulkan, &gpu)
                .expect("hdr10")
                .encoder,
            "libx265"
        );
    }

    #[test]
    fn nvidia_uses_vulkan_video_only_and_never_cuda_or_nvenc() {
        let nvidia = RecorderGpuInfo {
            render_node_path: Some("/dev/dri/renderD129".to_owned()),
            is_nvidia: true,
            is_software: false,
        };
        let caps_71 = full_caps(true);
        let res_71 = build_probe_result(&caps_71, &nvidia);
        assert_eq!(res_71.sdr_encoder, "h264_vulkan");
        assert_eq!(res_71.hdr10_encoder.as_deref(), Some("hevc_vulkan"));
        assert!(!res_71.vaapi_supported);
        assert!(res_71.vulkan_video_supported);
        assert!(!res_71.sdr_encoder.contains("nvenc"));

        let caps_6x = full_caps(false);
        let res_6x = build_probe_result(&caps_6x, &nvidia);
        assert_eq!(res_6x.sdr_encoder, "libx264");
        assert_eq!(res_6x.hdr10_encoder.as_deref(), Some("libx265"));
        assert!(!res_6x.sdr_zero_copy);
        assert!(!res_6x.vulkan_video_supported);
        assert!(
            res_6x
                .fallback_notice
                .as_deref()
                .is_some_and(|n| n.contains("7.1"))
        );
    }

    #[test]
    fn software_and_headless_always_select_software_memfd() {
        let sw = RecorderGpuInfo {
            render_node_path: Some("/dev/dri/renderD128".to_owned()),
            is_nvidia: false,
            is_software: true,
        };
        let headless = RecorderGpuInfo::default();
        let caps = full_caps(true);
        for gpu in [&sw, &headless] {
            let res = build_probe_result(&caps, gpu);
            assert_eq!(res.sdr_encoder, "libx264");
            assert_eq!(res.sdr_ring_format, RecordingRingFormat::MemFdAbgr8888);
            assert!(!res.sdr_zero_copy);
            assert_eq!(res.hdr10_encoder.as_deref(), Some("libx265"));
            assert_eq!(
                res.hdr10_ring_format,
                Some(RecordingRingFormat::MemFdXbgr2101010)
            );
        }
    }

    #[test]
    fn ffmpeg_version_gate_matches_7_1_threshold() {
        assert!(!is_ffmpeg_vulkan_video_supported(60, 31, 102));
        assert!(!is_ffmpeg_vulkan_video_supported(61, 18, 100));
        assert!(is_ffmpeg_vulkan_video_supported(61, 19, 100));
        assert!(is_ffmpeg_vulkan_video_supported(62, 0, 100));
    }

    #[test]
    fn resolve_ring_format_maps_auto_and_preserves_explicit() {
        assert_eq!(
            resolve_ring_format(RecordingRingFormat::Auto, "h264_vaapi", false),
            RecordingRingFormat::Nv12
        );
        assert_eq!(
            resolve_ring_format(RecordingRingFormat::Auto, "hevc_vulkan", true),
            RecordingRingFormat::P010
        );
        assert_eq!(
            resolve_ring_format(RecordingRingFormat::Auto, "libx264", false),
            RecordingRingFormat::MemFdAbgr8888
        );
        assert_eq!(
            resolve_ring_format(RecordingRingFormat::Auto, "libx265", true),
            RecordingRingFormat::MemFdXbgr2101010
        );
        assert_eq!(
            resolve_ring_format(RecordingRingFormat::Xrgb8888, "h264_vaapi", false),
            RecordingRingFormat::Xrgb8888
        );
    }
}
