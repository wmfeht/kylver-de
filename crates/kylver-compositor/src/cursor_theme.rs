//! System XCursor theme loader and per-[`CursorIcon`] sprite cache (100% safe Rust, zero
//! external cursor-parsing dependencies).
//!
//! Resolves the user's XCursor theme (`$XCURSOR_THEME`, falling back through `default` / `Adwaita`
//! / `breeze` / `breeze-dark` and `index.theme` `Inherits=` chains) at `$XCURSOR_SIZE` (default
//! `24` logical pixels so Wayland and XWayland cursors stay identically sized on HiDPI outputs),
//! with built-in crisp fallback sprites for common shapes when no system icon theme is installed.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use smithay::input::pointer::CursorIcon;

use crate::ssd_input::SsdCursorIcon;

/// Default logical cursor size in pixels when `XCURSOR_SIZE` is unset (matches standard desktop
/// `24px` XCursor nominal size and prevents `libXcursor` from inflating to `height / 48` on 4K).
pub const DEFAULT_CURSOR_SIZE: u32 = 24;

/// Minimum allowed `XCURSOR_SIZE` after clamping.
const MIN_CURSOR_SIZE: u32 = 16;

/// Maximum allowed `XCURSOR_SIZE` after clamping.
const MAX_CURSOR_SIZE: u32 = 64;

/// Hard safety ceiling on parsed XCursor image dimensions to reject malformed files.
const MAX_XCURSOR_IMAGE_DIM: u32 = 256;

/// Maximum `index.theme` inheritance depth to guard against cyclic theme definitions.
const MAX_THEME_INHERIT_DEPTH: usize = 8;

/// XCursor TOC chunk type for 32-bit premultiplied ARGB image frames (`XCURSOR_IMAGE_TYPE`).
const XCURSOR_IMAGE_TYPE: u32 = 0xfffd_0002;

/// Built-in default pointer fallback width.
pub const FALLBACK_CURSOR_WIDTH: i32 = 16;

/// Built-in default pointer fallback height.
pub const FALLBACK_CURSOR_HEIGHT: i32 = 22;

/// Resolved cursor sprite ready for both KMS hardware cursor upload (premultiplied LE ARGB8888 /
/// BGRA bytes) and `StageBSceneHost` software cursor compositing (premultiplied RGBA8 bytes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorSprite {
    /// Logical width in pixels (`>= 1`).
    pub width: u32,
    /// Logical height in pixels (`>= 1`).
    pub height: u32,
    /// Horizontal hotspot offset from the top-left corner in pixels.
    pub hotspot_x: i32,
    /// Vertical hotspot offset from the top-left corner in pixels.
    pub hotspot_y: i32,
    /// Premultiplied `RGBA8` pixels (`[R, G, B, A]` per pixel) for `wgpu` `ShmTextureCache`.
    pub rgba8_premul: Vec<u8>,
    /// Premultiplied little-endian `ARGB8888` pixels (`[B, G, R, A]` per pixel) for DRM KMS
    /// cursor dumb buffers and X11 `X11Wm::set_cursor`.
    pub argb8888_premul: Vec<u8>,
}

impl CursorSprite {
    fn from_argb8888_premul(
        width: u32,
        height: u32,
        hotspot_x: i32,
        hotspot_y: i32,
        argb8888_premul: Vec<u8>,
    ) -> Self {
        let mut rgba8_premul = Vec::with_capacity(argb8888_premul.len());
        for px in argb8888_premul.as_chunks::<4>().0 {
            // LE ARGB8888 is `[B, G, R, A]` -> premultiplied RGBA8 is `[R, G, B, A]`.
            rgba8_premul.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
        }
        Self {
            width,
            height,
            hotspot_x,
            hotspot_y,
            rgba8_premul,
            argb8888_premul,
        }
    }

    fn from_straight_rgba8(
        width: u32,
        height: u32,
        hotspot_x: i32,
        hotspot_y: i32,
        straight_rgba: &[u8],
    ) -> Self {
        let mut rgba8_premul = Vec::with_capacity(straight_rgba.len());
        let mut argb8888_premul = Vec::with_capacity(straight_rgba.len());
        for px in straight_rgba.as_chunks::<4>().0 {
            let a = px[3];
            let pr = ((u16::from(px[0]) * u16::from(a) + 127) / 255) as u8;
            let pg = ((u16::from(px[1]) * u16::from(a) + 127) / 255) as u8;
            let pb = ((u16::from(px[2]) * u16::from(a) + 127) / 255) as u8;
            rgba8_premul.extend_from_slice(&[pr, pg, pb, a]);
            argb8888_premul.extend_from_slice(&[pb, pg, pr, a]);
        }
        Self {
            width,
            height,
            hotspot_x,
            hotspot_y,
            rgba8_premul,
            argb8888_premul,
        }
    }
}

/// Returns the effective cursor nominal size from `$XCURSOR_SIZE` (clamped to `16..=64`),
/// defaulting to [`DEFAULT_CURSOR_SIZE`] (`24`).
#[must_use]
pub fn effective_cursor_size() -> u32 {
    std::env::var("XCURSOR_SIZE")
        .ok()
        .and_then(|raw| raw.trim().parse::<u32>().ok())
        .map_or(DEFAULT_CURSOR_SIZE, |s| {
            s.clamp(MIN_CURSOR_SIZE, MAX_CURSOR_SIZE)
        })
}

/// Returns the effective XCursor theme name from `$XCURSOR_THEME`, falling back to `"default"`.
#[must_use]
pub fn effective_cursor_theme_name() -> String {
    std::env::var("XCURSOR_THEME")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "default".to_owned())
}

/// Maps an [`SsdCursorIcon`] (window titlebar / border hover) to its Wayland [`CursorIcon`].
#[must_use]
pub const fn ssd_cursor_to_cursor_icon(icon: SsdCursorIcon) -> CursorIcon {
    match icon {
        SsdCursorIcon::Default => CursorIcon::Default,
        SsdCursorIcon::Grab => CursorIcon::Grab,
        SsdCursorIcon::Pointer => CursorIcon::Pointer,
        SsdCursorIcon::ResizeN => CursorIcon::NResize,
        SsdCursorIcon::ResizeS => CursorIcon::SResize,
        SsdCursorIcon::ResizeE => CursorIcon::EResize,
        SsdCursorIcon::ResizeW => CursorIcon::WResize,
        SsdCursorIcon::ResizeNE => CursorIcon::NeResize,
        SsdCursorIcon::ResizeNW => CursorIcon::NwResize,
        SsdCursorIcon::ResizeSE => CursorIcon::SeResize,
        SsdCursorIcon::ResizeSW => CursorIcon::SwResize,
    }
}

/// Lazy in-memory cache resolving Wayland [`CursorIcon`]s to system XCursor [`CursorSprite`]s
/// with built-in crisp vector/pixel fallbacks.
#[derive(Debug)]
pub struct CursorThemeCache {
    theme_name: String,
    target_size: u32,
    search_dirs: Vec<PathBuf>,
    theme_chain: Vec<String>,
    sprites: HashMap<CursorIcon, CursorSprite>,
}

impl Default for CursorThemeCache {
    fn default() -> Self {
        Self::from_env()
    }
}

impl CursorThemeCache {
    /// Creates a new [`CursorThemeCache`] configured from `$XCURSOR_THEME` and `$XCURSOR_SIZE`.
    #[must_use]
    pub fn from_env() -> Self {
        Self::new(
            effective_cursor_theme_name(),
            effective_cursor_size(),
            default_icon_search_dirs(),
        )
    }

    /// Creates a [`CursorThemeCache`] with explicit theme name, nominal pixel size, and icon
    /// search directories (deterministic for tests).
    #[must_use]
    pub fn new(theme_name: String, target_size: u32, search_dirs: Vec<PathBuf>) -> Self {
        let clamped_size = target_size.clamp(MIN_CURSOR_SIZE, MAX_CURSOR_SIZE);
        let theme_chain = resolve_theme_chain(&theme_name, &search_dirs);
        Self {
            theme_name,
            target_size: clamped_size,
            search_dirs,
            theme_chain,
            sprites: HashMap::new(),
        }
    }

    /// Returns the resolved nominal cursor size in pixels.
    #[must_use]
    pub const fn target_size(&self) -> u32 {
        self.target_size
    }

    /// Returns the configured theme name.
    #[must_use]
    pub fn theme_name(&self) -> &str {
        &self.theme_name
    }

    /// Looks up (or lazily loads and caches) the [`CursorSprite`] for `icon`.
    pub fn get(&mut self, icon: CursorIcon) -> &CursorSprite {
        if !self.sprites.contains_key(&icon) {
            let sprite = self
                .load_from_system_themes(icon)
                .unwrap_or_else(|| fallback_cursor_sprite(icon));
            self.sprites.insert(icon, sprite);
        }
        self.sprites
            .get(&icon)
            .expect("sprite was just inserted into CursorThemeCache")
    }

    fn load_from_system_themes(&self, icon: CursorIcon) -> Option<CursorSprite> {
        let mut names: Vec<&str> = Vec::with_capacity(1 + icon.alt_names().len());
        names.push(icon.name());
        names.extend_from_slice(icon.alt_names());

        for theme in &self.theme_chain {
            for dir in &self.search_dirs {
                let cursors_dir = dir.join(theme).join("cursors");
                if !cursors_dir.is_dir() {
                    continue;
                }
                for name in &names {
                    let path = cursors_dir.join(name);
                    if let Ok(bytes) = fs::read(&path)
                        && let Some(sprite) = parse_xcursor_best_frame(&bytes, self.target_size)
                    {
                        return Some(sprite);
                    }
                }
            }
        }
        None
    }
}

fn default_icon_search_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        let home = PathBuf::from(home);
        dirs.push(home.join(".icons"));
        dirs.push(home.join(".local/share/icons"));
    }
    if let Some(xdg_data_home) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(xdg_data_home).join("icons");
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    }
    if let Some(xdg_data_dirs) = std::env::var_os("XDG_DATA_DIRS").filter(|v| !v.is_empty()) {
        for base in std::env::split_paths(&xdg_data_dirs) {
            let p = base.join("icons");
            if !dirs.contains(&p) {
                dirs.push(p);
            }
        }
    }
    for standard in ["/usr/local/share/icons", "/usr/share/icons"] {
        let p = PathBuf::from(standard);
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    }
    dirs
}

fn resolve_theme_chain(primary: &str, search_dirs: &[PathBuf]) -> Vec<String> {
    let mut chain = Vec::new();
    let mut visited = HashSet::new();
    let mut queue = Vec::new();
    queue.push(primary.to_owned());
    for fallback in ["default", "Adwaita", "breeze", "breeze-dark"] {
        if fallback != primary {
            queue.push(fallback.to_owned());
        }
    }

    let mut idx = 0;
    while idx < queue.len() && chain.len() < MAX_THEME_INHERIT_DEPTH * 2 {
        let name = queue[idx].clone();
        idx += 1;
        if name.is_empty() || !visited.insert(name.clone()) {
            continue;
        }
        chain.push(name.clone());

        for dir in search_dirs {
            let index_path = dir.join(&name).join("index.theme");
            if let Some(inherits) = read_theme_inherits(&index_path) {
                for parent in inherits {
                    if !visited.contains(&parent) {
                        queue.insert(idx, parent);
                    }
                }
                break;
            }
        }
    }
    chain
}

fn read_theme_inherits(path: &Path) -> Option<Vec<String>> {
    let content = fs::read_to_string(path).ok()?;
    for line in content.lines() {
        let trimmed = line.trim();
        if let Some(rest) = trimmed.strip_prefix("Inherits=") {
            let parents: Vec<String> = rest
                .split([',', ';'])
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect();
            if !parents.is_empty() {
                return Some(parents);
            }
        }
    }
    None
}

/// Parses an XCursor binary file (`"Xcur"`) and returns the first image frame whose nominal size
/// is closest to `target_size` (preferring sizes `<= target_size` on exact distance ties).
#[must_use]
pub fn parse_xcursor_best_frame(data: &[u8], target_size: u32) -> Option<CursorSprite> {
    if data.len() < 16 || &data[0..4] != b"Xcur" {
        return None;
    }
    let header_len = usize::try_from(read_u32_le(data, 4)?).ok()?;
    let ntoc = usize::try_from(read_u32_le(data, 12)?).ok()?;
    if header_len < 16 || header_len > data.len() {
        return None;
    }
    let toc_bytes = ntoc.checked_mul(12)?;
    if header_len.checked_add(toc_bytes)? > data.len() {
        return None;
    }

    // Pick the best matching nominal size among all image TOC entries.
    let mut best_pos: Option<(u32, u32, usize)> = None; // (distance, nominal_size, pos)
    for i in 0..ntoc {
        let off = header_len + i * 12;
        let chunk_type = read_u32_le(data, off)?;
        if chunk_type != XCURSOR_IMAGE_TYPE {
            continue;
        }
        let nominal_size = read_u32_le(data, off + 4)?;
        let pos = usize::try_from(read_u32_le(data, off + 8)?).ok()?;
        let dist = nominal_size.abs_diff(target_size);
        let better = match best_pos {
            None => true,
            Some((best_dist, best_nom, _)) => {
                dist < best_dist || (dist == best_dist && nominal_size < best_nom)
            }
        };
        if better {
            best_pos = Some((dist, nominal_size, pos));
        }
    }

    let (_, _, pos) = best_pos?;
    // Image chunk header is 9 × u32 (36 bytes):
    // header_len, type, subtype, version, width, height, xhot, yhot, delay.
    if pos.checked_add(36)? > data.len() {
        return None;
    }
    let chunk_header = usize::try_from(read_u32_le(data, pos)?).ok()?;
    let chunk_type = read_u32_le(data, pos + 4)?;
    if chunk_header < 36 || chunk_type != XCURSOR_IMAGE_TYPE {
        return None;
    }
    let width = read_u32_le(data, pos + 16)?;
    let height = read_u32_le(data, pos + 20)?;
    let xhot = i32::try_from(read_u32_le(data, pos + 24)?).ok()?;
    let yhot = i32::try_from(read_u32_le(data, pos + 28)?).ok()?;
    if width == 0 || height == 0 || width > MAX_XCURSOR_IMAGE_DIM || height > MAX_XCURSOR_IMAGE_DIM
    {
        return None;
    }

    let pixel_bytes = usize::try_from(width)
        .ok()?
        .checked_mul(usize::try_from(height).ok()?)?
        .checked_mul(4)?;
    let pixel_start = pos.checked_add(chunk_header)?;
    let pixel_end = pixel_start.checked_add(pixel_bytes)?;
    if pixel_end > data.len() {
        return None;
    }

    let clamped_xhot = xhot.clamp(0, i32::try_from(width).unwrap_or(1) - 1);
    let clamped_yhot = yhot.clamp(0, i32::try_from(height).unwrap_or(1) - 1);
    Some(CursorSprite::from_argb8888_premul(
        width,
        height,
        clamped_xhot,
        clamped_yhot,
        data[pixel_start..pixel_end].to_vec(),
    ))
}

fn read_u32_le(data: &[u8], offset: usize) -> Option<u32> {
    let bytes: [u8; 4] = data.get(offset..offset + 4)?.try_into().ok()?;
    Some(u32::from_le_bytes(bytes))
}

/// Generates a crisp built-in fallback [`CursorSprite`] for `icon` when no system XCursor theme
/// file is available.
#[must_use]
pub fn fallback_cursor_sprite(icon: CursorIcon) -> CursorSprite {
    match icon {
        CursorIcon::Pointer => rasterize_ascii_sprite(
            &[
                ".....XX.........",
                "....X..X........",
                "....X..X........",
                "....X..X........",
                "....X..XXX......",
                "....X..X..XXX...",
                "..XXX..X..X..XX.",
                ".X..X..X..X..X.X",
                ".X..X........X.X",
                "..X.X..........X",
                "..X............X",
                "...X...........X",
                "...X..........X.",
                "....X.........X.",
                "....X........X..",
                ".....X.......X..",
                ".....XXXXXXXX...",
                "................",
            ],
            5,
            1,
        ),
        CursorIcon::Text | CursorIcon::VerticalText => rasterize_ascii_sprite(
            &[
                "...XXXX.XXXX....",
                "...X...X...X....",
                "....XXX.XXX.....",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "....XXX.XXX.....",
                "...X...X...X....",
                "...XXXX.XXXX....",
            ],
            7,
            9,
        ),
        CursorIcon::Grab | CursorIcon::Grabbing | CursorIcon::Move | CursorIcon::AllScroll => {
            rasterize_ascii_sprite(
                &[
                    ".......XX.......",
                    "......X..X......",
                    ".....X....X.....",
                    "....XXX..XXX....",
                    "......X..X......",
                    "..XX..X..X..XX..",
                    ".X..XXX..XXX..X.",
                    "X..............X",
                    "X..............X",
                    ".X..XXX..XXX..X.",
                    "..XX..X..X..XX..",
                    "......X..X......",
                    "....XXX..XXX....",
                    ".....X....X.....",
                    "......X..X......",
                    ".......XX.......",
                ],
                7,
                7,
            )
        }
        CursorIcon::EResize
        | CursorIcon::WResize
        | CursorIcon::EwResize
        | CursorIcon::ColResize => rasterize_ascii_sprite(
            &[
                "................",
                "................",
                "................",
                "................",
                "....XX....XX....",
                "...X.X....X.X...",
                "..X..XXXXXX..X..",
                ".X............X.",
                "X..............X",
                ".X............X.",
                "..X..XXXXXX..X..",
                "...X.X....X.X...",
                "....XX....XX....",
                "................",
                "................",
                "................",
            ],
            7,
            8,
        ),
        CursorIcon::NResize
        | CursorIcon::SResize
        | CursorIcon::NsResize
        | CursorIcon::RowResize => rasterize_ascii_sprite(
            &[
                ".......XX.......",
                "......X..X......",
                ".....X....X.....",
                "....X......X....",
                "...XXX....XXX...",
                ".....X....X.....",
                ".....X....X.....",
                ".....X....X.....",
                ".....X....X.....",
                ".....X....X.....",
                ".....X....X.....",
                "...XXX....XXX...",
                "....X......X....",
                ".....X....X.....",
                "......X..X......",
                ".......XX.......",
            ],
            7,
            7,
        ),
        CursorIcon::Crosshair | CursorIcon::Cell => rasterize_ascii_sprite(
            &[
                "......XXX.......",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "XXXXXXX.XXXXXXX.",
                "X.............X.",
                "XXXXXXX.XXXXXXX.",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "......X.X.......",
                "......XXX.......",
                "................",
            ],
            7,
            7,
        ),
        _ => {
            let rgba = crate::backend::scene::default_cursor_rgba();
            CursorSprite::from_straight_rgba8(
                u32::try_from(FALLBACK_CURSOR_WIDTH).unwrap_or(16),
                u32::try_from(FALLBACK_CURSOR_HEIGHT).unwrap_or(22),
                0,
                0,
                &rgba,
            )
        }
    }
}

fn rasterize_ascii_sprite(pattern: &[&str], hotspot_x: i32, hotspot_y: i32) -> CursorSprite {
    let h = pattern.len();
    let w = pattern.first().map_or(1, |row| row.len());
    let mut straight = vec![0_u8; w * h * 4];
    for (y, row) in pattern.iter().enumerate() {
        let bytes = row.as_bytes();
        let first_x = bytes.iter().position(|&b| b == b'X');
        let last_x = bytes.iter().rposition(|&b| b == b'X');
        for (x, &ch) in bytes.iter().enumerate() {
            let idx = (y * w + x) * 4;
            if ch == b'X' {
                straight[idx] = 11;
                straight[idx + 1] = 14;
                straight[idx + 2] = 20;
                straight[idx + 3] = 255;
            } else if let (Some(lo), Some(hi)) = (first_x, last_x)
                && x > lo
                && x < hi
            {
                let left_walls = bytes[..x].iter().filter(|&&b| b == b'X').count();
                if left_walls % 2 == 1 {
                    straight[idx] = 244;
                    straight[idx + 1] = 247;
                    straight[idx + 2] = 252;
                    straight[idx + 3] = 255;
                }
            }
        }
    }
    CursorSprite::from_straight_rgba8(
        u32::try_from(w).unwrap_or(16),
        u32::try_from(h).unwrap_or(16),
        hotspot_x,
        hotspot_y,
        &straight,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    struct SyntheticFrame {
        nominal: u32,
        w: u32,
        h: u32,
        xhot: u32,
        yhot: u32,
        bgra: [u8; 4],
    }

    fn build_synthetic_xcursor(frames: &[SyntheticFrame]) -> Vec<u8> {
        let header_len: u32 = 16;
        let ntoc = u32::try_from(frames.len()).expect("frame count fits u32");
        let mut out = Vec::new();
        out.extend_from_slice(b"Xcur");
        out.extend_from_slice(&header_len.to_le_bytes());
        out.extend_from_slice(&0x0001_0000_u32.to_le_bytes());
        out.extend_from_slice(&ntoc.to_le_bytes());

        let toc_start = out.len();
        out.resize(toc_start + frames.len() * 12, 0);

        for (i, frame) in frames.iter().enumerate() {
            let pos = u32::try_from(out.len()).expect("pos fits u32");
            let toc_off = toc_start + i * 12;
            out[toc_off..toc_off + 4].copy_from_slice(&XCURSOR_IMAGE_TYPE.to_le_bytes());
            out[toc_off + 4..toc_off + 8].copy_from_slice(&frame.nominal.to_le_bytes());
            out[toc_off + 8..toc_off + 12].copy_from_slice(&pos.to_le_bytes());

            out.extend_from_slice(&36_u32.to_le_bytes());
            out.extend_from_slice(&XCURSOR_IMAGE_TYPE.to_le_bytes());
            out.extend_from_slice(&frame.nominal.to_le_bytes());
            out.extend_from_slice(&1_u32.to_le_bytes());
            out.extend_from_slice(&frame.w.to_le_bytes());
            out.extend_from_slice(&frame.h.to_le_bytes());
            out.extend_from_slice(&frame.xhot.to_le_bytes());
            out.extend_from_slice(&frame.yhot.to_le_bytes());
            out.extend_from_slice(&50_u32.to_le_bytes());
            for _ in 0..(frame.w * frame.h) {
                out.extend_from_slice(&frame.bgra);
            }
        }
        out
    }

    #[test]
    fn parse_xcursor_selects_closest_nominal_size_and_swizzles_bgra_to_rgba() {
        let data = build_synthetic_xcursor(&[
            SyntheticFrame {
                nominal: 24,
                w: 24,
                h: 24,
                xhot: 7,
                yhot: 5,
                bgra: [0x10, 0x20, 0x30, 0xff],
            },
            SyntheticFrame {
                nominal: 48,
                w: 48,
                h: 48,
                xhot: 14,
                yhot: 10,
                bgra: [0x40, 0x50, 0x60, 0xff],
            },
        ]);
        let sprite = parse_xcursor_best_frame(&data, 24).expect("parse 24px frame");
        assert_eq!((sprite.width, sprite.height), (24, 24));
        assert_eq!((sprite.hotspot_x, sprite.hotspot_y), (7, 5));
        assert_eq!(&sprite.argb8888_premul[0..4], &[0x10, 0x20, 0x30, 0xff]);
        assert_eq!(&sprite.rgba8_premul[0..4], &[0x30, 0x20, 0x10, 0xff]);
    }

    #[test]
    fn parse_xcursor_rejects_corrupt_and_oversized_headers() {
        assert!(parse_xcursor_best_frame(b"not-xcur", 24).is_none());
        let huge = build_synthetic_xcursor(&[SyntheticFrame {
            nominal: 24,
            w: 512,
            h: 512,
            xhot: 0,
            yhot: 0,
            bgra: [0, 0, 0, 255],
        }]);
        assert!(parse_xcursor_best_frame(&huge, 24).is_none());
    }

    #[test]
    fn cursor_theme_cache_returns_distinct_sprites_for_default_and_pointer() {
        let mut cache = CursorThemeCache::new("nonexistent-theme".to_owned(), 24, Vec::new());
        let def = cache.get(CursorIcon::Default).clone();
        let ptr = cache.get(CursorIcon::Pointer).clone();
        assert_ne!(
            def.rgba8_premul, ptr.rgba8_premul,
            "Pointer (hand) fallback sprite must differ from Default arrow"
        );
        assert_eq!((ptr.hotspot_x, ptr.hotspot_y), (5, 1));
    }

    #[test]
    fn cursor_theme_cache_follows_index_theme_inherits() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let default_dir = tmp.path().join("default");
        fs::create_dir_all(&default_dir).expect("mkdir default");
        fs::write(
            default_dir.join("index.theme"),
            "[Icon Theme]\nInherits=MyTheme\n",
        )
        .expect("write index.theme");
        let cursors_dir = tmp.path().join("MyTheme/cursors");
        fs::create_dir_all(&cursors_dir).expect("mkdir cursors");
        let bytes = build_synthetic_xcursor(&[SyntheticFrame {
            nominal: 24,
            w: 24,
            h: 24,
            xhot: 7,
            yhot: 5,
            bgra: [1, 2, 3, 255],
        }]);
        fs::write(cursors_dir.join("pointer"), bytes).expect("write pointer cursor");

        let mut cache =
            CursorThemeCache::new("default".to_owned(), 24, vec![tmp.path().to_path_buf()]);
        let sprite = cache.get(CursorIcon::Pointer);
        assert_eq!((sprite.width, sprite.height), (24, 24));
        assert_eq!((sprite.hotspot_x, sprite.hotspot_y), (7, 5));
        assert_eq!(&sprite.rgba8_premul[0..4], &[3, 2, 1, 255]);
    }
}
