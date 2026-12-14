use super::*;

#[test]
fn validate_and_scale_screencopy_region_checks_bounds_and_scales_hidpi() {
    // 1x Normal exact match.
    assert_eq!(
        validate_and_scale_screencopy_region(
            [10, 20, 100, 50],
            CoreSize::new(1920, 1080),
            (1920, 1080),
            1.0,
            OutputTransform::Normal,
        ),
        Some([10, 20, 100, 50])
    );
    // 2x HiDPI scale maps logical region into physical pixels.
    assert_eq!(
        validate_and_scale_screencopy_region(
            [10, 20, 100, 50],
            CoreSize::new(1920, 1080),
            (3840, 2160),
            2.0,
            OutputTransform::Normal,
        ),
        Some([20, 40, 200, 100])
    );
    // 1.5x fractional HiDPI scale (1280x720 logical -> 1920x1080 physical).
    assert_eq!(
        validate_and_scale_screencopy_region(
            [10, 20, 100, 50],
            CoreSize::new(1280, 720),
            (1920, 1080),
            1.5,
            OutputTransform::Normal,
        ),
        Some([15, 30, 150, 75])
    );

    assert_fractional_and_rotated_crops();
    assert_invalid_regions();
}

fn assert_fractional_and_rotated_crops() {
    // 1.25x fractional HiDPI scale (1536x864 logical -> 1920x1080 physical), non-integer origin/extent.
    assert_eq!(
        validate_and_scale_screencopy_region(
            [10, 20, 100, 50],
            CoreSize::new(1536, 864),
            (1920, 1080),
            1.25,
            OutputTransform::Normal,
        ),
        Some([12, 25, 126, 63])
    );
    // Rotate90: physical 1920x1080 -> logical 1080x1920.
    // Logical (10, 20, 100, 50) -> physical x=[20..70], y=[1080-110..1080-10]=[970..1070].
    assert_eq!(
        validate_and_scale_screencopy_region(
            [10, 20, 100, 50],
            CoreSize::new(1080, 1920),
            (1920, 1080),
            1.0,
            OutputTransform::Rotate90,
        ),
        Some([20, 970, 50, 100])
    );
    // Rotate180: physical 1920x1080 -> logical 1920x1080.
    // Logical (10, 20, 100, 50) -> physical x=[1810..1910], y=[1010..1060].
    assert_eq!(
        validate_and_scale_screencopy_region(
            [10, 20, 100, 50],
            CoreSize::new(1920, 1080),
            (1920, 1080),
            1.0,
            OutputTransform::Rotate180,
        ),
        Some([1810, 1010, 100, 50])
    );
    // Rotate270: physical 1920x1080 -> logical 1080x1920.
    // Logical (10, 20, 100, 50) -> physical x=[1920-70..1920-20]=[1850..1900], y=[10..110].
    assert_eq!(
        validate_and_scale_screencopy_region(
            [10, 20, 100, 50],
            CoreSize::new(1080, 1920),
            (1920, 1080),
            1.0,
            OutputTransform::Rotate270,
        ),
        Some([1850, 10, 50, 100])
    );
    // Rotate90 + 1.5x fractional HiDPI: physical 1920x1080 -> logical 720x1280.
    // Logical (10, 20, 100, 50) -> physical x=[30..105], y=[915..1065].
    assert_eq!(
        validate_and_scale_screencopy_region(
            [10, 20, 100, 50],
            CoreSize::new(720, 1280),
            (1920, 1080),
            1.5,
            OutputTransform::Rotate90,
        ),
        Some([30, 915, 75, 150])
    );
}

fn assert_invalid_regions() {
    // Zero/negative sizes, negative origin, out-of-bounds, and overflow all return None.
    assert_eq!(
        validate_and_scale_screencopy_region(
            [0, 0, 0, 10],
            CoreSize::new(1280, 720),
            (1280, 720),
            1.0,
            OutputTransform::Normal,
        ),
        None
    );
    assert_eq!(
        validate_and_scale_screencopy_region(
            [0, 0, 10, -5],
            CoreSize::new(1280, 720),
            (1280, 720),
            1.0,
            OutputTransform::Normal,
        ),
        None
    );
    assert_eq!(
        validate_and_scale_screencopy_region(
            [-1, 0, 10, 10],
            CoreSize::new(1280, 720),
            (1280, 720),
            1.0,
            OutputTransform::Normal,
        ),
        None
    );
    assert_eq!(
        validate_and_scale_screencopy_region(
            [1200, 0, 100, 10],
            CoreSize::new(1280, 720),
            (1280, 720),
            1.0,
            OutputTransform::Normal,
        ),
        None
    );
    assert_eq!(
        validate_and_scale_screencopy_region(
            [i32::MAX, 0, 10, 10],
            CoreSize::new(1280, 720),
            (1280, 720),
            1.0,
            OutputTransform::Normal,
        ),
        None
    );
}
