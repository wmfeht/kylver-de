// SPDX-License-Identifier: MIT

use kylver_gpu::ShmPixelFormat;

use super::*;

fn invalid_shm_cases(valid: BufferData) -> Vec<(BufferData, usize)> {
    vec![
        (BufferData { width: -1, ..valid }, 1024),
        (
            BufferData {
                height: -2,
                ..valid
            },
            1024,
        ),
        (
            BufferData {
                stride: -16,
                ..valid
            },
            1024,
        ),
        (
            BufferData {
                offset: -4,
                ..valid
            },
            1024,
        ),
        (BufferData { width: 0, ..valid }, 1024),
        (BufferData { height: 0, ..valid }, 1024),
        (
            BufferData {
                stride: 28,
                ..valid
            },
            1024,
        ),
        (
            BufferData {
                width: i32::MAX,
                stride: i32::MAX,
                height: 1,
                offset: 0,
                format: wl_shm::Format::Argb8888,
            },
            usize::MAX,
        ),
        (valid, 64 + 40 * 4 - 1),
        (
            BufferData {
                format: wl_shm::Format::Rgb565,
                ..valid
            },
            1024,
        ),
    ]
}

#[test]
fn validate_shm_copy_params_rejects_negative_zero_overflow_and_unsupported_formats() {
    let valid = BufferData {
        offset: 64,
        width: 8,
        height: 4,
        stride: 40,
        format: wl_shm::Format::Argb8888,
    };
    let ok = validate_shm_copy_params(valid, 64 + 40 * 4).expect("valid shm params");
    assert_eq!(
        (
            ok.width,
            ok.height,
            ok.stride,
            ok.offset,
            ok.byte_len,
            ok.format
        ),
        (8, 4, 40, 64, 160, ShmPixelFormat::Argb8888)
    );
    for (data, pool_len) in invalid_shm_cases(valid) {
        assert!(validate_shm_copy_params(data, pool_len).is_err());
    }
}
