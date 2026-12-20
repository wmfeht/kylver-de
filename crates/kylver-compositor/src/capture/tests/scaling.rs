// SPDX-License-Identifier: MIT

use super::super::{CoreSize, OutputTransform, region::OutputMapping};

const FULL_HD: OutputMapping = OutputMapping {
    logical_size: CoreSize::new(1920, 1080),
    physical_size: (1920, 1080),
    scale: 1.0,
    transform: OutputTransform::Normal,
};

#[test]
fn validate_and_scale_screencopy_region_checks_bounds_and_scales_hidpi() {
    // 1x Normal exact match.
    let region = [10, 20, 100, 50];
    assert_eq!(FULL_HD.map_region(region), Some([10, 20, 100, 50]));
    // 2x HiDPI scale maps logical region into physical pixels.
    let hidpi = OutputMapping {
        physical_size: (3840, 2160),
        scale: 2.0,
        ..FULL_HD
    };
    assert_eq!(hidpi.map_region(region), Some([20, 40, 200, 100]));
    // 1.5x fractional HiDPI scale (1280x720 logical -> 1920x1080 physical).
    let fractional = OutputMapping {
        logical_size: CoreSize::new(1280, 720),
        scale: 1.5,
        ..FULL_HD
    };
    assert_eq!(fractional.map_region(region), Some([15, 30, 150, 75]));

    assert_fractional_and_rotated_crops(region);
    assert_invalid_regions();
}

fn assert_fractional_and_rotated_crops(region: [i32; 4]) {
    // 1.25x fractional HiDPI scale (1536x864 logical -> 1920x1080 physical), non-integer origin/extent.
    let fractional = OutputMapping {
        logical_size: CoreSize::new(1536, 864),
        scale: 1.25,
        ..FULL_HD
    };
    assert_eq!(fractional.map_region(region), Some([12, 25, 126, 63]));
    // Rotate90: physical 1920x1080 -> logical 1080x1920.
    // Logical (10, 20, 100, 50) -> physical x=[20..70], y=[1080-110..1080-10]=[970..1070].
    let rotate90 = OutputMapping {
        logical_size: CoreSize::new(1080, 1920),
        transform: OutputTransform::Rotate90,
        ..FULL_HD
    };
    assert_eq!(rotate90.map_region(region), Some([20, 970, 50, 100]));
    // Rotate180: physical 1920x1080 -> logical 1920x1080.
    // Logical (10, 20, 100, 50) -> physical x=[1810..1910], y=[1010..1060].
    let rotate180 = OutputMapping {
        transform: OutputTransform::Rotate180,
        ..FULL_HD
    };
    assert_eq!(rotate180.map_region(region), Some([1810, 1010, 100, 50]));
    // Rotate270: physical 1920x1080 -> logical 1080x1920.
    // Logical (10, 20, 100, 50) -> physical x=[1920-70..1920-20]=[1850..1900], y=[10..110].
    let rotate270 = OutputMapping {
        logical_size: CoreSize::new(1080, 1920),
        transform: OutputTransform::Rotate270,
        ..FULL_HD
    };
    assert_eq!(rotate270.map_region(region), Some([1850, 10, 50, 100]));
    // Rotate90 + 1.5x fractional HiDPI: physical 1920x1080 -> logical 720x1280.
    // Logical (10, 20, 100, 50) -> physical x=[30..105], y=[915..1065].
    let fractional_rotate90 = OutputMapping {
        logical_size: CoreSize::new(720, 1280),
        scale: 1.5,
        transform: OutputTransform::Rotate90,
        ..FULL_HD
    };
    assert_eq!(
        fractional_rotate90.map_region(region),
        Some([30, 915, 75, 150])
    );
}

fn assert_invalid_regions() {
    const HD: OutputMapping = OutputMapping {
        logical_size: CoreSize::new(1280, 720),
        physical_size: (1280, 720),
        ..FULL_HD
    };
    // Zero/negative sizes, negative origin, out-of-bounds, and overflow all return None.
    assert_eq!(HD.map_region([0, 0, 0, 10]), None);
    assert_eq!(HD.map_region([0, 0, 10, -5]), None);
    assert_eq!(HD.map_region([-1, 0, 10, 10]), None);
    assert_eq!(HD.map_region([1200, 0, 100, 10]), None);
    assert_eq!(HD.map_region([i32::MAX, 0, 10, 10]), None);
}
