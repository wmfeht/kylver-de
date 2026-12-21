// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn video_overlay() {
    assert_request(
        &["capture", "overlay", "--mode", "video"],
        ControlRequest::Capture {
            action: CaptureAction::Overlay {
                mode: Some(CaptureOverlayMode::Video),
            },
        },
    );
}

#[test]
fn screenshot_region_and_output_options() {
    assert_request(
        &[
            "capture",
            "screenshot",
            "--region",
            "100,50 640x480",
            "--cursor",
            "--no-clipboard",
            "-o",
            "/tmp/out.png",
        ],
        ControlRequest::Capture {
            action: CaptureAction::Screenshot {
                target: CaptureTarget::Region {
                    x: 100,
                    y: 50,
                    width: 640,
                    height: 480,
                },
                include_cursor: true,
                copy_to_clipboard: false,
                save_path: Some("/tmp/out.png".to_owned()),
                annotate: false,
            },
        },
    );
}

#[test]
fn screenshot_annotate_flag() {
    assert_request(
        &["capture", "screenshot", "--annotate"],
        ControlRequest::Capture {
            action: CaptureAction::Screenshot {
                target: CaptureTarget::FullScreen,
                include_cursor: false,
                copy_to_clipboard: true,
                save_path: None,
                annotate: true,
            },
        },
    );
}

#[test]
fn record_window_with_audio() {
    assert_request(
        &[
            "capture", "record", "start", "--window", "42", "--audio", "both", "--fps", "30",
        ],
        ControlRequest::Capture {
            action: CaptureAction::RecordStart {
                target: CaptureTarget::Window { id: 42 },
                include_cursor: true,
                audio: CaptureAudioMode::Both,
                fps: 30,
                save_path: None,
            },
        },
    );
}

#[test]
fn record_stop_and_capture_status() {
    assert_request(
        &["capture", "record", "stop"],
        ControlRequest::Capture {
            action: CaptureAction::RecordStop,
        },
    );
    assert_request(
        &["capture", "status"],
        ControlRequest::Capture {
            action: CaptureAction::Status,
        },
    );
}

#[test]
fn parses_capture_region_with_optional_whitespace() {
    let standard = ParsedRegion {
        x: 10,
        y: 20,
        width: 100,
        height: 200,
    };
    let negative = ParsedRegion {
        x: -10,
        y: -20,
        ..standard
    };
    let valid_cases = [
        ("10,20,100x200", standard),
        ("10, 20, 100x200", standard),
        ("10,20, 100x200", standard),
        ("-10, -20, 100X200", negative),
        ("10,20 100x200", standard),
        ("10, 20 100x200", standard),
        ("10,20  100x200", standard),
        (
            "  -5, 15   640x480  ",
            ParsedRegion {
                x: -5,
                y: 15,
                width: 640,
                height: 480,
            },
        ),
        ("10, 20  100 x 200", standard),
        ("-10,-20 100x200", negative),
        ("10,\t20\t100x200", standard),
        (" 10 , 20 , 100 x 200 ", standard),
    ];

    for (raw, expected) in valid_cases {
        assert_eq!(
            parse_capture_region(raw),
            Ok(expected),
            "expected valid region parse for `{raw}`"
        );
    }
}

#[test]
fn rejects_malformed_capture_regions() {
    let invalid_cases = [
        "",
        "   ",
        "10,20",
        "10,20,",
        "10,20,30,100x200",
        "10,20 30 100x200",
        "10,20,0x100",
        "10,20,100x0",
        "10,20 0x100",
        "10,20 100x0",
        "10 20 100x200",
        "10,20,100x200,300",
        "10,20 100x200 extra",
        "10, 100 x 200",
        "10,20,-100x200",
        "abc,20,100x200",
        "10,abc,100x200",
    ];

    for raw in invalid_cases {
        assert!(
            parse_capture_region(raw).is_err(),
            "expected malformed region `{raw}` to be rejected"
        );
    }
}
