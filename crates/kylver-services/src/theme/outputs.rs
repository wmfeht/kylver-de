// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;
use std::path::PathBuf;

use kylver_core::{
    MonitorIdentity, OutputWallpaperInput, Rect, WallpaperSource, resolve_output_wallpaper,
};
use kylver_protocol::ipc::OutputSummary;
use kylver_tokens::{ThemeSnapshot, WallpaperMode};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WallpaperOutputTarget {
    pub name: String,
    pub wallpaper: Option<String>,
    pub source: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WallpaperOutputsInfo {
    pub available: bool,
    pub mode: String,
    pub default_wallpaper: Option<String>,
    pub span_wallpaper: Option<String>,
    pub outputs: Vec<WallpaperOutputTarget>,
    pub mirrored: BTreeMap<String, String>,
}

fn canonicalize_wallpaper_path(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let path = std::fs::canonicalize(trimmed).unwrap_or_else(|_| PathBuf::from(trimmed));
    Some(path.to_string_lossy().into_owned())
}

fn output_logical_rect(out: &OutputSummary) -> Rect {
    let scale = (out.scale_120.max(1) as f32) / 120.0;
    let (pw, ph) = if out.transform % 2 == 1 {
        (out.height, out.width)
    } else {
        (out.width, out.height)
    };
    Rect::new(
        out.x as f32,
        out.y as f32,
        (pw as f32 / scale).max(1.0),
        (ph as f32 / scale).max(1.0),
    )
}

fn output_identity(out: &OutputSummary) -> MonitorIdentity {
    let serial = out.serial.trim();
    MonitorIdentity {
        connector_name: out.name.trim().to_owned(),
        serial: serial.to_owned(),
        edid_valid: !serial.is_empty(),
        ..MonitorIdentity::default()
    }
}

fn resolve_target_entry(
    out: &OutputSummary,
    theme: &ThemeSnapshot,
    default_wallpaper: Option<&str>,
    all_rects: &[Rect],
) -> WallpaperOutputTarget {
    let identity = output_identity(out);
    let resolved = resolve_output_wallpaper(
        &theme.wallpaper_config,
        theme.tokens.wallpaper.as_deref(),
        theme.tokens.wallpaper_fit,
        OutputWallpaperInput {
            logical_rect: output_logical_rect(out),
            identity: &identity,
            saved_id: None,
        },
        all_rects,
    );
    let live_path = out
        .wallpaper
        .as_deref()
        .and_then(canonicalize_wallpaper_path);
    let (wallpaper, source) = match live_path {
        Some(live) => {
            let source = if theme.wallpaper_config.mode == WallpaperMode::PerMonitor {
                if resolved.source == WallpaperSource::Override
                    || default_wallpaper != Some(live.as_str())
                {
                    WallpaperSource::Override
                } else {
                    WallpaperSource::Fallback
                }
            } else {
                resolved.source
            };
            (Some(live), source)
        }
        None => (
            resolved
                .path
                .as_deref()
                .and_then(canonicalize_wallpaper_path),
            resolved.source,
        ),
    };
    WallpaperOutputTarget {
        name: out.name.trim().to_owned(),
        wallpaper,
        source: source.as_str().to_owned(),
    }
}

#[must_use]
pub fn resolve_wallpaper_outputs(
    outputs: &[OutputSummary],
    theme: &ThemeSnapshot,
) -> WallpaperOutputsInfo {
    let default_wallpaper = theme
        .wallpaper_config
        .default_image()
        .map(|(p, _)| p)
        .or(theme.tokens.wallpaper.as_deref())
        .and_then(canonicalize_wallpaper_path);
    let span_wallpaper = theme
        .wallpaper_config
        .span_image()
        .map(|(p, _)| p)
        .or(theme.tokens.wallpaper.as_deref())
        .and_then(canonicalize_wallpaper_path);

    let mut mirrored = BTreeMap::new();
    let mut independent = Vec::new();
    for out in outputs {
        let name = out.name.trim();
        if name.is_empty() || !out.enabled {
            continue;
        }
        if let Some(mirror_of) = out
            .mirror_of
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            mirrored.insert(name.to_owned(), mirror_of.to_owned());
            continue;
        }
        independent.push(out);
    }

    let all_rects: Vec<Rect> = independent.iter().map(|o| output_logical_rect(o)).collect();
    let targets = independent
        .into_iter()
        .map(|out| resolve_target_entry(out, theme, default_wallpaper.as_deref(), &all_rects))
        .collect();

    WallpaperOutputsInfo {
        available: !outputs.is_empty(),
        mode: theme.wallpaper_config.mode.as_str().to_owned(),
        default_wallpaper,
        span_wallpaper,
        outputs: targets,
        mirrored,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_tokens::{MonitorSelector, OutputWallpaperEntry, ThemeWallpaperSelection};

    fn output(name: &str, x: i32) -> OutputSummary {
        OutputSummary {
            name: name.to_owned(),
            width: 1920,
            height: 1080,
            x,
            enabled: true,
            ..OutputSummary::default()
        }
    }

    fn theme_with_per_monitor(default_wp: &str, edp_override: &str) -> ThemeSnapshot {
        ThemeSnapshot {
            tokens: kylver_tokens::SemanticTokens {
                wallpaper: Some(default_wp.to_owned()),
                ..kylver_tokens::SemanticTokens::default()
            },
            revision: 1,
            active_preset: "nord".to_owned(),
            wallpaper_config: ThemeWallpaperSelection {
                mode: WallpaperMode::PerMonitor,
                path: default_wp.to_owned(),
                outputs: vec![OutputWallpaperEntry {
                    monitor: MonitorSelector::by_connector("eDP-1"),
                    path: edp_override.to_owned(),
                    fit: kylver_tokens::WallpaperFit::Cover,
                }],
                ..ThemeWallpaperSelection::default()
            },
        }
    }

    #[test]
    fn resolves_independent_fallback_and_override_outputs_from_theme_config() {
        let outputs = vec![output("DP-1", 0), output("eDP-1", 1920)];
        let theme = theme_with_per_monitor("/wp/a.png", "/wp/b.png");
        let info = resolve_wallpaper_outputs(&outputs, &theme);

        assert!(info.available);
        assert_eq!(info.mode, "per-monitor");
        assert_eq!(info.default_wallpaper.as_deref(), Some("/wp/a.png"));
        assert!(info.mirrored.is_empty());
        assert_eq!(
            info.outputs,
            vec![
                WallpaperOutputTarget {
                    name: "DP-1".to_owned(),
                    wallpaper: Some("/wp/a.png".to_owned()),
                    source: "fallback".to_owned(),
                },
                WallpaperOutputTarget {
                    name: "eDP-1".to_owned(),
                    wallpaper: Some("/wp/b.png".to_owned()),
                    source: "override".to_owned(),
                },
            ]
        );
    }

    #[test]
    fn excludes_mirrored_and_disabled_outputs_and_records_mirror_map() {
        let mut mirrored = output("HDMI-A-1", 0);
        mirrored.mirror_of = Some("DP-1".to_owned());
        let mut disabled = output("DP-2", 3840);
        disabled.enabled = false;
        let outputs = vec![output("DP-1", 0), mirrored, disabled];
        let theme = theme_with_per_monitor("/wp/a.png", "/wp/b.png");
        let info = resolve_wallpaper_outputs(&outputs, &theme);

        assert!(info.available);
        assert_eq!(info.outputs.len(), 1);
        assert_eq!(info.outputs[0].name, "DP-1");
        assert_eq!(
            info.mirrored.get("HDMI-A-1").map(String::as_str),
            Some("DP-1")
        );
        assert!(!info.mirrored.contains_key("DP-2"));
    }

    #[test]
    fn prefers_live_output_wallpaper_and_handles_empty_or_all_disabled_lists() {
        let mut edp = output("eDP-1", 1920);
        edp.wallpaper = Some("/wp/live-edid.png".to_owned());
        let theme = theme_with_per_monitor("/wp/a.png", "/wp/b.png");
        let info = resolve_wallpaper_outputs(&[output("DP-1", 0), edp], &theme);
        assert_eq!(
            info.outputs[1].wallpaper.as_deref(),
            Some("/wp/live-edid.png")
        );
        assert_eq!(info.outputs[1].source, "override");

        let empty = resolve_wallpaper_outputs(&[], &theme);
        assert!(!empty.available);
        assert!(empty.outputs.is_empty());

        let mut only_disabled = output("DP-1", 0);
        only_disabled.enabled = false;
        let disabled_info = resolve_wallpaper_outputs(&[only_disabled], &theme);
        assert!(disabled_info.available);
        assert!(disabled_info.outputs.is_empty());
    }

    #[test]
    fn resolves_span_mode_and_same_mode() {
        let mut theme = theme_with_per_monitor("/wp/a.png", "/wp/b.png");
        theme.wallpaper_config.mode = WallpaperMode::Span;
        theme.wallpaper_config.span = Some(kylver_tokens::WallpaperImage {
            path: "/wp/span.png".to_owned(),
            fit: kylver_tokens::WallpaperFit::Cover,
        });
        let span_single = resolve_wallpaper_outputs(&[output("DP-1", 0)], &theme);
        assert_eq!(span_single.span_wallpaper.as_deref(), Some("/wp/span.png"));
        assert_eq!(
            span_single.outputs[0].wallpaper.as_deref(),
            Some("/wp/span.png")
        );
        assert_eq!(span_single.outputs[0].source, "default");

        let span_multi =
            resolve_wallpaper_outputs(&[output("DP-1", 0), output("eDP-1", 1920)], &theme);
        assert_eq!(
            span_multi.outputs[0].wallpaper.as_deref(),
            Some("/wp/span.png")
        );
        assert_eq!(span_multi.outputs[0].source, "span");
        assert_eq!(span_multi.outputs[1].source, "span");

        theme.wallpaper_config.mode = WallpaperMode::Same;
        let same_info =
            resolve_wallpaper_outputs(&[output("DP-1", 0), output("eDP-1", 1920)], &theme);
        assert_eq!(same_info.outputs[0].wallpaper.as_deref(), Some("/wp/a.png"));
        assert_eq!(same_info.outputs[1].wallpaper.as_deref(), Some("/wp/a.png"));
        assert_eq!(same_info.outputs[0].source, "default");
    }

    #[test]
    fn canonicalizes_existing_wallpaper_paths_for_matching() {
        let dir = tempfile::tempdir().expect("tempdir");
        let real = dir.path().join("a.png");
        std::fs::write(&real, b"png").expect("write");
        let link = dir.path().join("a-link.png");
        std::os::unix::fs::symlink(&real, &link).expect("symlink");
        let real_canon = std::fs::canonicalize(&real).expect("canon");

        let theme = theme_with_per_monitor(&link.to_string_lossy(), "/wp/b.png");
        let info = resolve_wallpaper_outputs(&[output("DP-1", 0)], &theme);
        assert_eq!(
            info.default_wallpaper.as_deref(),
            Some(real_canon.to_string_lossy().as_ref())
        );
        assert_eq!(
            info.outputs[0].wallpaper.as_deref(),
            Some(real_canon.to_string_lossy().as_ref())
        );
    }
}
