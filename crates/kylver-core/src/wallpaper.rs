// SPDX-License-Identifier: MIT

pub use kylver_tokens::{
    MonitorIdentity, NormalizedRect, SpanSlice, ThemeWallpaperSelection, WallpaperFit,
    WallpaperMode, compute_span_slice_from_crop, normalized_to_pixel_rect,
};

use crate::{Rect, monitor_selector_specificity, normalize_rect_in_output};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WallpaperSource {
    Default,
    Fallback,
    Override,
    Span,
    Mirror,
}

impl WallpaperSource {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Fallback => "fallback",
            Self::Override => "override",
            Self::Span => "span",
            Self::Mirror => "mirror",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedWallpaper {
    pub path: Option<String>,
    pub fit: WallpaperFit,
    pub crop: Option<NormalizedRect>,
    pub source: WallpaperSource,
}

#[derive(Debug, Clone, Copy)]
pub struct OutputWallpaperInput<'a> {
    pub logical_rect: Rect,
    pub identity: &'a MonitorIdentity,
    pub saved_id: Option<&'a str>,
}

#[must_use]
pub fn compute_span_bbox(rects: &[Rect]) -> Option<Rect> {
    let mut iter = rects
        .iter()
        .copied()
        .filter(|r| r.width > 0.0 && r.height > 0.0);
    let first = iter.next()?;
    let mut min_x = f64::from(first.x);
    let mut min_y = f64::from(first.y);
    let mut max_x = f64::from(first.x) + f64::from(first.width);
    let mut max_y = f64::from(first.y) + f64::from(first.height);
    for rect in iter {
        let rx = f64::from(rect.x);
        let ry = f64::from(rect.y);
        min_x = min_x.min(rx);
        min_y = min_y.min(ry);
        max_x = max_x.max(rx + f64::from(rect.width));
        max_y = max_y.max(ry + f64::from(rect.height));
    }
    let width = (max_x - min_x).max(1.0) as f32;
    let height = (max_y - min_y).max(1.0) as f32;
    Some(Rect::new(min_x as f32, min_y as f32, width, height))
}

#[must_use]
pub fn compute_span_output_rect(output_rect: Rect, bbox: Rect) -> NormalizedRect {
    normalize_rect_in_output(output_rect, bbox)
}

#[must_use]
pub fn compute_span_slice(
    output_rect: Rect,
    bbox: Rect,
    src_size: (u32, u32),
    fit: WallpaperFit,
) -> Option<SpanSlice> {
    let output_crop = compute_span_output_rect(output_rect, bbox);
    compute_span_slice_from_crop(
        output_crop,
        (
            f64::from(bbox.width.max(1.0)),
            f64::from(bbox.height.max(1.0)),
        ),
        src_size,
        fit,
    )
}

#[must_use]
pub fn resolve_span_source<'a>(
    selection: &'a ThemeWallpaperSelection,
    fallback_path: Option<&'a str>,
    fallback_fit: WallpaperFit,
) -> (Option<&'a str>, WallpaperFit) {
    if let Some((path, fit)) = selection.span_image() {
        return (Some(path), fit);
    }
    let clean_fallback = fallback_path.map(str::trim).filter(|s| !s.is_empty());
    (clean_fallback, fallback_fit)
}

#[must_use]
pub fn resolve_output_wallpaper(
    selection: &ThemeWallpaperSelection,
    fallback_path: Option<&str>,
    fallback_fit: WallpaperFit,
    target: OutputWallpaperInput<'_>,
    all_independent_rects: &[Rect],
) -> ResolvedWallpaper {
    let default_pair = selection.default_image().map_or_else(
        || {
            (
                fallback_path.map(str::trim).filter(|s| !s.is_empty()),
                fallback_fit,
            )
        },
        |(p, f)| (Some(p), f),
    );
    match selection.mode {
        WallpaperMode::Same => ResolvedWallpaper {
            path: default_pair.0.map(str::to_owned),
            fit: default_pair.1,
            crop: None,
            source: WallpaperSource::Default,
        },
        WallpaperMode::PerMonitor => {
            let matched = selection
                .outputs
                .iter()
                .enumerate()
                .filter(|(_, entry)| !entry.path.trim().is_empty())
                .filter_map(|(idx, entry)| {
                    monitor_selector_specificity(&entry.monitor, target.identity, target.saved_id)
                        .map(|rank| (rank, idx, entry))
                })
                .max_by_key(|(rank, idx, _)| (*rank, *idx))
                .map(|(_, _, entry)| entry);
            if let Some(entry) = matched {
                ResolvedWallpaper {
                    path: Some(entry.path.trim().to_owned()),
                    fit: entry.fit,
                    crop: None,
                    source: WallpaperSource::Override,
                }
            } else {
                ResolvedWallpaper {
                    path: default_pair.0.map(str::to_owned),
                    fit: default_pair.1,
                    crop: None,
                    source: WallpaperSource::Fallback,
                }
            }
        }
        WallpaperMode::Span => {
            let (path, fit) = resolve_span_source(selection, fallback_path, fallback_fit);
            let crop = if all_independent_rects.len() >= 2 {
                compute_span_bbox(all_independent_rects)
                    .map(|bbox| compute_span_output_rect(target.logical_rect, bbox))
            } else {
                None
            };
            ResolvedWallpaper {
                path: path.map(str::to_owned),
                fit,
                crop,
                source: if crop.is_some() {
                    WallpaperSource::Span
                } else {
                    WallpaperSource::Default
                },
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use kylver_tokens::{MonitorSelector, OutputWallpaperEntry, WallpaperImage};

    use super::*;

    fn approx_eq(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    #[test]
    fn span_slice_side_by_side_cover_and_stretch() {
        let left = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        let right = Rect::new(1920.0, 0.0, 1920.0, 1080.0);
        let bbox = compute_span_bbox(&[left, right]).expect("bbox");
        assert_eq!(bbox, Rect::new(0.0, 0.0, 3840.0, 1080.0));

        let ls = compute_span_slice(left, bbox, (3840, 1080), WallpaperFit::Cover).expect("left");
        let rs = compute_span_slice(right, bbox, (3840, 1080), WallpaperFit::Cover).expect("right");
        assert!(approx_eq(ls.src_crop.x, 0.0));
        assert!(approx_eq(ls.src_crop.width, 0.5));
        assert!(approx_eq(rs.src_crop.x, 0.5));
        assert!(approx_eq(rs.src_crop.width, 0.5));
        assert!(approx_eq(ls.dst_rect.width, 1.0));
        assert!(approx_eq(rs.dst_rect.width, 1.0));

        let cover_wide =
            compute_span_slice(left, bbox, (1920, 1080), WallpaperFit::Cover).expect("cover wide");
        assert!(approx_eq(cover_wide.src_crop.x, 0.0));
        assert!(approx_eq(cover_wide.src_crop.width, 0.5));
        assert!(approx_eq(cover_wide.src_crop.y, 0.25));
        assert!(approx_eq(cover_wide.src_crop.height, 0.5));

        let stretch =
            compute_span_slice(right, bbox, (1000, 1000), WallpaperFit::Stretch).expect("stretch");
        assert!(approx_eq(stretch.src_crop.x, 0.5));
        assert!(approx_eq(stretch.src_crop.width, 0.5));
        assert!(approx_eq(stretch.src_crop.y, 0.0));
        assert!(approx_eq(stretch.src_crop.height, 1.0));
    }

    #[test]
    fn span_slice_mixed_scale_and_l_shape_contain() {
        let edp = Rect::new(0.0, 1093.0, 1707.0, 1067.0);
        let uhd = Rect::new(1707.0, 0.0, 3840.0, 2160.0);
        let bbox = compute_span_bbox(&[edp, uhd]).expect("bbox");
        assert!(approx_eq(bbox.width, 5547.0));
        assert!(approx_eq(bbox.height, 2160.0));

        let edp_crop = compute_span_output_rect(edp, bbox);
        assert!(approx_eq(edp_crop.x, 0.0));
        assert!(approx_eq(edp_crop.width, 1707.0 / 5547.0));
        assert!(approx_eq(edp_crop.y, 1093.0 / 2160.0));

        let slice = compute_span_slice(edp, bbox, (1920, 1080), WallpaperFit::Contain)
            .expect("contain overlaps");
        assert!(slice.dst_rect.y > 0.0 || slice.dst_rect.x > 0.0 || slice.src_crop.width > 0.0);
        assert!(slice.src_crop.x + slice.src_crop.width <= 1.0 + 1e-5);
        assert!(slice.dst_rect.y + slice.dst_rect.height <= 1.0 + 1e-5);
    }

    #[test]
    fn span_single_output_degenerates_to_no_crop() {
        let sel = ThemeWallpaperSelection {
            mode: WallpaperMode::Span,
            span: Some(WallpaperImage {
                path: "/wp/wide.png".to_owned(),
                fit: WallpaperFit::Cover,
            }),
            ..ThemeWallpaperSelection::default()
        };
        let only = Rect::new(0.0, 0.0, 2560.0, 1440.0);
        let ident = MonitorIdentity::connector_only("DP-1");
        let resolved = resolve_output_wallpaper(
            &sel,
            Some("/wp/fallback.png"),
            WallpaperFit::Contain,
            OutputWallpaperInput {
                logical_rect: only,
                identity: &ident,
                saved_id: None,
            },
            &[only],
        );
        assert_eq!(resolved.path.as_deref(), Some("/wp/wide.png"));
        assert_eq!(resolved.fit, WallpaperFit::Cover);
        assert_eq!(resolved.crop, None);
        assert_eq!(resolved.source, WallpaperSource::Default);
    }

    #[test]
    fn per_monitor_prefers_specific_selector_and_falls_back() {
        let sel = ThemeWallpaperSelection {
            mode: WallpaperMode::PerMonitor,
            path: "/wp/default.png".to_owned(),
            fit: WallpaperFit::Contain,
            outputs: vec![
                OutputWallpaperEntry {
                    monitor: MonitorSelector::by_connector("DP-1"),
                    path: "/wp/connector.png".to_owned(),
                    fit: WallpaperFit::Cover,
                },
                OutputWallpaperEntry {
                    monitor: MonitorSelector::by_id("desk-main"),
                    path: "/wp/saved-id.png".to_owned(),
                    fit: WallpaperFit::Stretch,
                },
            ],
            ..ThemeWallpaperSelection::default()
        };
        let rect = Rect::new(0.0, 0.0, 1920.0, 1080.0);
        let dp1 = MonitorIdentity::connector_only("DP-1");
        let dp2 = MonitorIdentity::connector_only("DP-2");

        let by_id = resolve_output_wallpaper(
            &sel,
            Some("/wp/theme.png"),
            WallpaperFit::Center,
            OutputWallpaperInput {
                logical_rect: rect,
                identity: &dp1,
                saved_id: Some("desk-main"),
            },
            &[rect],
        );
        assert_eq!(by_id.path.as_deref(), Some("/wp/saved-id.png"));
        assert_eq!(by_id.fit, WallpaperFit::Stretch);
        assert_eq!(by_id.source, WallpaperSource::Override);

        let fallback = resolve_output_wallpaper(
            &sel,
            Some("/wp/theme.png"),
            WallpaperFit::Center,
            OutputWallpaperInput {
                logical_rect: rect,
                identity: &dp2,
                saved_id: None,
            },
            &[rect],
        );
        assert_eq!(fallback.path.as_deref(), Some("/wp/default.png"));
        assert_eq!(fallback.fit, WallpaperFit::Contain);
        assert_eq!(fallback.source, WallpaperSource::Fallback);
    }

    #[test]
    fn span_center_and_non_overlapping_l_shape_return_none_outside_image() {
        let left = Rect::new(0.0, 0.0, 1000.0, 1000.0);
        let right = Rect::new(1000.0, 0.0, 2000.0, 1000.0);
        let bbox = compute_span_bbox(&[left, right]).expect("bbox");
        let tiny_centered = compute_span_slice(left, bbox, (400, 200), WallpaperFit::Center);
        assert!(tiny_centered.is_none());

        let left_half = Rect::new(0.0, 0.0, 2000.0, 1000.0);
        let right_half = Rect::new(2000.0, 0.0, 2000.0, 1000.0);
        let sym_bbox = compute_span_bbox(&[left_half, right_half]).expect("sym bbox");
        let center_overlap =
            compute_span_slice(left_half, sym_bbox, (2000, 500), WallpaperFit::Center)
                .expect("overlaps center");
        assert!(approx_eq(center_overlap.src_crop.x, 0.0));
        assert!(approx_eq(center_overlap.src_crop.width, 0.5));
        assert!(approx_eq(center_overlap.dst_rect.x, 0.5));
        assert!(approx_eq(center_overlap.dst_rect.width, 0.5));
    }
}
