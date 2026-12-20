// SPDX-License-Identifier: MIT

//! Real input.toml reload with a deterministic multi-size Xcursor fixture.
use crate::harness::Server;
use kylver_compositor::cursor_theme::CursorThemeCache;
use smithay::input::pointer::CursorIcon;
use std::{
    fs,
    path::PathBuf,
    thread,
    time::{Duration, Instant},
};
use tempfile::TempDir;

pub(super) fn check_hidpi_reload(mut server: Server, tmp: &TempDir, icons_dir: PathBuf) {
    let (initial_theme, initial_size) = server.state.effective_cursor_config();
    assert_eq!(initial_theme, "InitialTheme");
    assert_eq!(initial_size, 24);
    let gen_before = server.state.cursor_generation();

    let mut cache = CursorThemeCache::new(initial_theme, initial_size, vec![icons_dir]);
    assert_eq!(cache.generation(), 0);

    reload_input(tmp, &mut server, gen_before);
    assert_eq!(
        server.state.cursor_generation(),
        gen_before + 1,
        "cursor_generation must increment on [cursor] change"
    );
    let (new_theme, new_size) = server.state.effective_cursor_config();
    assert_eq!(new_theme, "MyTheme");
    assert_eq!(new_size, 32);

    // Sync `CursorThemeCache` and resolve 2.0x HiDPI (`scale_120 = 240`) -> native 64px frame!
    assert!(
        cache.reload(new_theme, new_size),
        "CursorThemeCache::reload must report change"
    );
    assert_eq!(cache.generation(), 1);
    assert_hidpi_frame(&mut cache);
}

pub(super) fn write_theme(tmp: &TempDir) -> PathBuf {
    let icons_dir = tmp.path().join("icons");
    let my_theme_cursors = icons_dir.join("MyTheme/cursors");
    fs::create_dir_all(&my_theme_cursors).expect("create synthetic cursor theme dir");

    // Deterministic multi-size Xcursor fixture with distinct 32px (1x) and 64px (2x) frames.
    let xcursor_bytes = build_synthetic_xcursor(&[
        SyntheticXcursorFrame {
            nominal: 32,
            w: 32,
            h: 32,
            xhot: 4,
            yhot: 5,
            bgra: [0x11, 0x22, 0x33, 0xff],
        },
        SyntheticXcursorFrame {
            nominal: 64,
            w: 64,
            h: 64,
            xhot: 8,
            yhot: 10,
            bgra: [0xaa, 0xbb, 0xcc, 0xff],
        },
    ]);
    fs::write(my_theme_cursors.join("default"), xcursor_bytes).expect("write synthetic Xcursor");

    icons_dir
}

fn reload_input(tmp: &TempDir, server: &mut Server, gen_before: u64) {
    // Mutate temp `input.toml` on disk and poll `input_watcher` via `poll_config_reloads()`.
    let input_toml_path = tmp.path().join("input.toml");
    fs::write(
        &input_toml_path,
        "[cursor]\ntheme = \"MyTheme\"\nsize = 32\n",
    )
    .expect("mutate temp input.toml");

    let deadline = Instant::now() + Duration::from_secs(3);
    while server.state.cursor_generation() == gen_before {
        server.state.poll_config_reloads();
        if server.state.cursor_generation() > gen_before {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for input_watcher to reload input.toml and bump cursor_generation"
        );
        thread::sleep(Duration::from_millis(25));
    }
}

fn assert_hidpi_frame(cache: &mut CursorThemeCache) {
    let sprite = cache.get_for_scale(CursorIcon::Default, 240).clone();
    assert_eq!(
        (sprite.width, sprite.height),
        (64, 64),
        "2.0x scale on 32px cursor must resolve native 64x64 frame"
    );
    assert_eq!(
        (sprite.logical_width, sprite.logical_height),
        (32, 32),
        "logical dimensions must remain 32x32"
    );
    assert_eq!((sprite.hotspot_x, sprite.hotspot_y), (8, 10));
    assert_eq!((sprite.logical_hotspot_x, sprite.logical_hotspot_y), (4, 5));
    assert_eq!(sprite.scale_120, 240);
    assert_eq!(
        &sprite.argb8888_premul[0..4],
        &[0xaa, 0xbb, 0xcc, 0xff],
        "must pick exact native 64px Xcursor frame rather than resampling 32px frame"
    );
}
struct SyntheticXcursorFrame {
    nominal: u32,
    w: u32,
    h: u32,
    xhot: u32,
    yhot: u32,
    bgra: [u8; 4],
}

fn build_synthetic_xcursor(frames: &[SyntheticXcursorFrame]) -> Vec<u8> {
    const XCURSOR_IMAGE_TYPE: u32 = 0xfffd_0002;
    let ntoc = u32::try_from(frames.len()).expect("frame count fits u32");
    let header_len = 16_u32;
    let toc_len = ntoc * 12;
    let mut next_pos = header_len + toc_len;

    let mut out = Vec::new();
    out.extend_from_slice(b"Xcur");
    out.extend_from_slice(&header_len.to_le_bytes());
    out.extend_from_slice(&0x0001_0000_u32.to_le_bytes());
    out.extend_from_slice(&ntoc.to_le_bytes());

    let mut offsets = Vec::with_capacity(frames.len());
    for frame in frames {
        offsets.push(next_pos);
        out.extend_from_slice(&XCURSOR_IMAGE_TYPE.to_le_bytes());
        out.extend_from_slice(&frame.nominal.to_le_bytes());
        out.extend_from_slice(&next_pos.to_le_bytes());
        next_pos += 36 + frame.w * frame.h * 4;
    }

    for (idx, frame) in frames.iter().enumerate() {
        assert_eq!(out.len(), offsets[idx] as usize);
        out.extend_from_slice(&36_u32.to_le_bytes());
        out.extend_from_slice(&XCURSOR_IMAGE_TYPE.to_le_bytes());
        out.extend_from_slice(&frame.nominal.to_le_bytes());
        out.extend_from_slice(&1_u32.to_le_bytes());
        out.extend_from_slice(&frame.w.to_le_bytes());
        out.extend_from_slice(&frame.h.to_le_bytes());
        out.extend_from_slice(&frame.xhot.to_le_bytes());
        out.extend_from_slice(&frame.yhot.to_le_bytes());
        out.extend_from_slice(&0_u32.to_le_bytes());
        for _ in 0..(frame.w * frame.h) {
            out.extend_from_slice(&frame.bgra);
        }
    }
    out
}
