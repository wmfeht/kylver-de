//! System Tray service hosting `org.kde.StatusNotifierWatcher`, querying
//! `org.kde.StatusNotifierItem` properties/pixmaps, and bridging `com.canonical.dbusmenu`.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{SystemTime, UNIX_EPOCH};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex as AsyncMutex;
use zbus::fdo::{DBusProxy, PropertiesProxy};
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, MatchRule, MessageStream, Proxy};

use crate::ServiceError;
use crate::config::{kylver_cache_dir, write_file_atomic_private};
pub use crate::icon_lookup::{
    default_xdg_icon_dirs, detect_active_icon_themes, detect_active_icon_themes_from,
    is_symbolic_icon, resolve_xdg_icon, resolve_xdg_icon_with_themes,
};

/// StatusNotifierWatcher well-known D-Bus service name.
pub const SNW_BUS_NAME: &str = "org.kde.StatusNotifierWatcher";
/// StatusNotifierWatcher D-Bus object path.
pub const SNW_OBJECT_PATH: &str = "/StatusNotifierWatcher";
/// StatusNotifierItem D-Bus interface name.
pub const SNI_INTERFACE: &str = "org.kde.StatusNotifierItem";
/// Default StatusNotifierItem D-Bus object path when omitted by the registering app.
pub const SNI_DEFAULT_PATH: &str = "/StatusNotifierItem";
/// Canonical DBusMenu interface name.
pub const DBUSMENU_INTERFACE: &str = "com.canonical.dbusmenu";

/// Canonical `StatusNotifierItem.Status` visibility state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum TrayStatus {
    /// Item is passive and normally hidden from the bar.
    Passive,
    /// Item is active and visible in the tray.
    #[default]
    Active,
    /// Item requests urgent user attention (often using an alternate icon).
    NeedsAttention,
}

impl TrayStatus {
    /// Parses a StatusNotifierItem `Status` string (`"Passive"`, `"Active"`, `"NeedsAttention"`).
    #[must_use]
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "passive" => Self::Passive,
            "needsattention" | "needs-attention" | "needs_attention" => Self::NeedsAttention,
            _ => Self::Active,
        }
    }
}

/// Metadata extracted from a StatusNotifierItem ARGB32 `IconPixmap` entry.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrayPixmapMeta {
    /// Pixmap width in pixels.
    pub width: i32,
    /// Pixmap height in pixels.
    pub height: i32,
    /// Total byte length of the transmitted pixel buffer.
    pub byte_len: usize,
    /// `true` if dimensions are within bounds and `byte_len >= width * height * 4`.
    pub has_pixels: bool,
}

/// Recursive menu entry parsed from `com.canonical.dbusmenu.GetLayout`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrayMenuItem {
    /// DBusMenu integer item ID.
    pub id: i32,
    /// Display label text.
    pub label: String,
    /// Whether the menu item is clickable.
    pub enabled: bool,
    /// Whether the menu item should be shown.
    pub visible: bool,
    /// Optional freedesktop icon name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_name: Option<String>,
    /// Optional toggle type (`"checkmark"` or `"radio"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toggle_type: Option<String>,
    /// Optional toggle state (`0` = off, `1` = on, `-1` = indeterminate).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toggle_state: Option<i32>,
    /// `true` when this entry represents a visual separator line.
    pub is_separator: bool,
    /// Nested submenu items.
    #[serde(default)]
    pub children: Vec<TrayMenuItem>,
}

/// Serializable state for a single StatusNotifierItem in the tray.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrayItem {
    /// Unique watcher registration key (`<bus_name><object_path>`).
    pub service_key: String,
    /// D-Bus bus name owning this SNI object.
    pub bus_name: String,
    /// D-Bus connection owner Unix PID resolved via `org.freedesktop.DBus.GetConnectionUnixProcessID`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_pid: Option<u32>,
    /// D-Bus object path (typically `/StatusNotifierItem`).
    pub object_path: String,
    /// Application-reported `Id` property (e.g. `"steam"`, `"nm-applet"`).
    pub id: String,
    /// Human-readable title (`Title` property).
    pub title: String,
    /// Visibility status (`Passive`, `Active`, `NeedsAttention`).
    pub status: TrayStatus,
    /// Optional freedesktop icon name (`IconName` property).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_name: Option<String>,
    /// Optional app-supplied icon theme root (`IconThemePath` property).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_theme_path: Option<String>,
    /// Resolved on-disk icon path when found via XDG icon lookup or cached pixmap PNG.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_path: Option<String>,
    /// `true` when the icon follows the freedesktop `*-symbolic` naming convention and should be
    /// tinted with the active bar foreground color.
    pub is_symbolic: bool,
    /// Best ARGB32 pixmap metadata when `IconPixmap` is populated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pixmap: Option<TrayPixmapMeta>,
    /// Tooltip title (`ToolTip.2`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tooltip_title: Option<String>,
    /// Tooltip body (`ToolTip.3`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tooltip_description: Option<String>,
    /// Whether primary click should open the menu instead of `Activate` (`ItemIsMenu`).
    pub item_is_menu: bool,
    /// Optional `com.canonical.dbusmenu` object path (`Menu` property).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub menu_path: Option<String>,
}

impl TrayItem {
    /// Best tooltip label for bar hover display (`tooltip_title || title || id`).
    #[must_use]
    pub fn display_tooltip(&self) -> &str {
        if let Some(tip) = self.tooltip_title.as_deref()
            && !tip.trim().is_empty()
        {
            return tip;
        }
        if !self.title.trim().is_empty() {
            return &self.title;
        }
        &self.id
    }
}

/// Snapshot of all registered tray items exposed through [`crate::ShellSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TraySnapshot {
    /// Whether the session D-Bus tray watcher or client connection is active.
    pub available: bool,
    /// `true` when this process owns `org.kde.StatusNotifierWatcher`.
    pub watcher_hosted: bool,
    /// All registered StatusNotifierItems sorted deterministically by `(id, service_key)`.
    pub items: Vec<TrayItem>,
}

impl TraySnapshot {
    /// Serializes this snapshot to a JSON value.
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).unwrap_or(serde_json::Value::Null)
    }

    /// Serializes just the tray items array to a JSON value.
    #[must_use]
    pub fn items_json(&self) -> serde_json::Value {
        serde_json::to_value(&self.items).unwrap_or(serde_json::Value::Array(Vec::new()))
    }
}

/// Returns `true` for tray app IDs owned natively by `kylver-shell` bar indicators (filtered out
/// of the generic tray when deduplication is requested).
#[must_use]
pub fn is_shell_owned_tray_id(id: &str) -> bool {
    matches!(
        id.trim().to_ascii_lowercase().as_str(),
        "nm-applet" | "blueman" | "blueman-tray"
    )
}

/// Filters tray items according to SNI visibility (`Passive` hidden) and optional shell-owned
/// duplicate suppression.
#[must_use]
pub fn filter_visible_items(items: &[TrayItem], exclude_shell_owned: bool) -> Vec<TrayItem> {
    items
        .iter()
        .filter(|item| item.status != TrayStatus::Passive)
        .filter(|item| !exclude_shell_owned || !is_shell_owned_tray_id(&item.id))
        .cloned()
        .collect()
}

/// Splits an SNI registration entry (`"org.foo.Bar/StatusNotifierItem"`, `":1.42/org/..."`, or
/// `"org.foo.Bar"`) into `(bus_name, object_path)`.
#[must_use]
pub fn parse_sni_service_key(service: &str, sender: Option<&str>) -> Option<(String, String)> {
    let trimmed = service.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('/') {
        let bus = sender?.trim();
        if bus.is_empty() {
            return None;
        }
        return Some((bus.to_owned(), trimmed.to_owned()));
    }
    if let Some((bus, rest)) = trimmed.split_once('/') {
        if bus.is_empty() {
            return None;
        }
        return Some((bus.to_owned(), format!("/{rest}")));
    }
    Some((trimmed.to_owned(), SNI_DEFAULT_PATH.to_owned()))
}

/// Formats a canonical watcher registration key `<bus_name><object_path>`.
#[must_use]
pub fn format_sni_service_key(bus_name: &str, object_path: &str) -> String {
    let path = if object_path.starts_with('/') {
        object_path
    } else {
        SNI_DEFAULT_PATH
    };
    format!("{bus_name}{path}")
}

const MAX_PIXMAP_DIMENSION: u32 = 4096;

fn has_complete_pixels(width: i32, height: i32, byte_len: usize) -> bool {
    let Ok(w) = u32::try_from(width) else {
        return false;
    };
    let Ok(h) = u32::try_from(height) else {
        return false;
    };
    if w == 0 || h == 0 || w > MAX_PIXMAP_DIMENSION || h > MAX_PIXMAP_DIMENSION {
        return false;
    }
    usize::try_from(w)
        .ok()
        .and_then(|wu| usize::try_from(h).ok().and_then(|hu| wu.checked_mul(hu)))
        .and_then(|px| px.checked_mul(4))
        .is_some_and(|need| byte_len >= need)
}

/// Selects the best ARGB32 pixmap entry from `IconPixmap` / `AttentionIconPixmap`, preferring
/// complete pixel buffers with the smallest dimension `>= 48px` (crisp at 2x HiDPI) or otherwise
/// the largest available positive-dimension pixmap.
#[must_use]
pub fn select_best_pixmap_entry(pixmaps: &[(i32, i32, Vec<u8>)]) -> Option<&(i32, i32, Vec<u8>)> {
    const TARGET_HIDPI_PIXMAP_PX: i32 = 48;
    pixmaps
        .iter()
        .filter(|(w, h, data)| *w > 0 && *h > 0 && !data.is_empty())
        .min_by_key(|(w, h, data)| {
            let invalid_rank = u8::from(!has_complete_pixels(*w, *h, data.len()));
            let max_dim = (*w).max(*h);
            let size_rank = if max_dim >= TARGET_HIDPI_PIXMAP_PX {
                (0u8, max_dim - TARGET_HIDPI_PIXMAP_PX)
            } else {
                (1u8, TARGET_HIDPI_PIXMAP_PX - max_dim)
            };
            (invalid_rank, size_rank)
        })
}

/// Selects the best ARGB32 pixmap metadata from `IconPixmap`.
#[must_use]
pub fn select_best_pixmap(pixmaps: &[(i32, i32, Vec<u8>)]) -> Option<TrayPixmapMeta> {
    let best = select_best_pixmap_entry(pixmaps)?;
    Some(TrayPixmapMeta {
        width: best.0,
        height: best.1,
        byte_len: best.2.len(),
        has_pixels: has_complete_pixels(best.0, best.1, best.2.len()),
    })
}

/// Converts network-byte-order ARGB32 (as transmitted by SNI `IconPixmap`) to RGBA8888.
#[must_use]
pub fn argb32_to_rgba8888(argb: &[u8]) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(argb.len());
    for &[a, r, g, b] in argb.as_chunks::<4>().0 {
        rgba.push(r);
        rgba.push(g);
        rgba.push(b);
        rgba.push(a);
    }
    rgba
}

const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

fn crc32_ieee(parts: &[&[u8]]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for part in parts {
        for &byte in *part {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    const MOD_ADLER: u32 = 65_521;
    let mut s1: u32 = 1;
    let mut s2: u32 = 0;
    for &byte in data {
        s1 = (s1 + u32::from(byte)) % MOD_ADLER;
        s2 = (s2 + s1) % MOD_ADLER;
    }
    (s2 << 16) | s1
}

fn write_png_chunk(out: &mut Vec<u8>, chunk_type: [u8; 4], data: &[u8]) {
    let len = u32::try_from(data.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&chunk_type);
    out.extend_from_slice(data);
    let crc = crc32_ieee(&[&chunk_type, data]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// Encodes straight RGBA8888 pixel data into a standards-compliant 8-bit RGBA PNG using
/// uncompressed DEFLATE stored blocks inside a zlib stream.
#[must_use]
pub fn encode_rgba_png(width: u32, height: u32, rgba: &[u8]) -> Option<Vec<u8>> {
    if width == 0 || height == 0 || width > MAX_PIXMAP_DIMENSION || height > MAX_PIXMAP_DIMENSION {
        return None;
    }
    let w = usize::try_from(width).ok()?;
    let h = usize::try_from(height).ok()?;
    let row_bytes = w.checked_mul(4)?;
    let expected_rgba = row_bytes.checked_mul(h)?;
    if rgba.len() < expected_rgba {
        return None;
    }

    let raw_len = row_bytes.checked_add(1)?.checked_mul(h)?;
    let mut raw = Vec::with_capacity(raw_len);
    for row in 0..h {
        raw.push(0u8);
        let start = row * row_bytes;
        raw.extend_from_slice(&rgba[start..start + row_bytes]);
    }

    const MAX_STORED_BLOCK: usize = 65_535;
    let num_blocks = raw.len().div_ceil(MAX_STORED_BLOCK).max(1);
    let mut zlib = Vec::with_capacity(2 + raw.len() + num_blocks * 5 + 4);
    zlib.push(0x78);
    zlib.push(0x01);

    let mut offset = 0usize;
    while offset < raw.len() {
        let remaining = raw.len() - offset;
        let block_len = remaining.min(MAX_STORED_BLOCK);
        let is_final = offset + block_len >= raw.len();
        zlib.push(u8::from(is_final));
        let len_u16 = u16::try_from(block_len).ok()?;
        let nlen_u16 = !len_u16;
        zlib.extend_from_slice(&len_u16.to_le_bytes());
        zlib.extend_from_slice(&nlen_u16.to_le_bytes());
        zlib.extend_from_slice(&raw[offset..offset + block_len]);
        offset += block_len;
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8;
    ihdr[9] = 6;
    ihdr[10] = 0;
    ihdr[11] = 0;
    ihdr[12] = 0;

    let mut png = Vec::with_capacity(8 + 25 + 12 + zlib.len() + 12);
    png.extend_from_slice(&PNG_SIGNATURE);
    write_png_chunk(&mut png, *b"IHDR", &ihdr);
    write_png_chunk(&mut png, *b"IDAT", &zlib);
    write_png_chunk(&mut png, *b"IEND", &[]);
    Some(png)
}

const MAX_CACHED_TRAY_ICONS: usize = 256;

/// Default cache directory for PNG files synthesized from SNI `IconPixmap` / `AttentionIconPixmap`
/// buffers (`$XDG_CACHE_HOME/kylver/tray-icons` or `~/.cache/kylver/tray-icons`).
#[must_use]
pub fn default_tray_icon_cache_dir() -> PathBuf {
    kylver_cache_dir()
        .map(|d| d.join("tray-icons"))
        .unwrap_or_else(|| {
            std::env::temp_dir()
                .join(format!("kylver-{}", std::process::id()))
                .join("tray-icons")
        })
}

fn is_nonempty_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() > 0)
}

fn prune_tray_icon_cache(cache_dir: &Path, max_entries: usize, keep: &Path) {
    if cache_dir.as_os_str().is_empty() {
        return;
    }
    let Ok(read_dir) = std::fs::read_dir(cache_dir) else {
        return;
    };
    let mut pngs: Vec<(SystemTime, PathBuf)> = Vec::new();
    for entry in read_dir.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("png") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
        pngs.push((mtime, path));
    }
    if pngs.len() <= max_entries {
        return;
    }
    pngs.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let to_remove = pngs.len() - max_entries;
    let mut removed = 0usize;
    for (_, path) in pngs {
        if removed >= to_remove {
            break;
        }
        if path == keep {
            continue;
        }
        if std::fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
}

fn fnv1a_128_pixmap_hash(width: u32, height: u32, argb_bytes: &[u8]) -> String {
    const OFFSET_BASIS: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
    const PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;
    let mut hash = OFFSET_BASIS;
    for byte in width
        .to_be_bytes()
        .into_iter()
        .chain(height.to_be_bytes())
        .chain(argb_bytes.iter().copied())
    {
        hash ^= u128::from(byte);
        hash = hash.wrapping_mul(PRIME);
    }
    format!("{hash:032x}")
}

/// Converts a big-endian ARGB32 SNI pixmap into an RGBA8 PNG and caches it atomically under
/// `cache_dir/<hash>.png`.
///
/// # Errors
/// Returns [`ServiceError`] if the pixmap dimensions or byte length are invalid, or if disk I/O
/// fails.
pub fn cache_pixmap_png(
    cache_dir: &Path,
    width: i32,
    height: i32,
    argb32: &[u8],
) -> Result<PathBuf, ServiceError> {
    if cache_dir.as_os_str().is_empty() {
        return Err(ServiceError::InvalidArgs(
            "tray icon cache directory is empty".to_owned(),
        ));
    }
    if !has_complete_pixels(width, height, argb32.len()) {
        return Err(ServiceError::InvalidArgs(format!(
            "invalid SNI pixmap dimensions or length: {width}x{height} ({} bytes)",
            argb32.len()
        )));
    }
    let w = u32::try_from(width)
        .map_err(|_| ServiceError::InvalidArgs(format!("invalid pixmap width: {width}")))?;
    let h = u32::try_from(height)
        .map_err(|_| ServiceError::InvalidArgs(format!("invalid pixmap height: {height}")))?;
    let pixel_bytes = usize::try_from(w)
        .ok()
        .and_then(|wu| usize::try_from(h).ok().and_then(|hu| wu.checked_mul(hu)))
        .and_then(|px| px.checked_mul(4))
        .ok_or_else(|| ServiceError::InvalidArgs("pixmap byte size overflow".to_owned()))?;
    let exact_argb = &argb32[..pixel_bytes];

    let hash = fnv1a_128_pixmap_hash(w, h, exact_argb);
    let dest = cache_dir.join(format!("{hash}.png"));
    if is_nonempty_file(&dest) {
        return Ok(dest);
    }

    let rgba = argb32_to_rgba8888(exact_argb);
    let png_bytes = encode_rgba_png(w, h, &rgba)
        .ok_or_else(|| ServiceError::InvalidArgs("failed to encode pixmap as PNG".to_owned()))?;

    write_file_atomic_private(&dest, &png_bytes)?;
    prune_tray_icon_cache(cache_dir, MAX_CACHED_TRAY_ICONS, &dest);
    Ok(dest)
}

/// Inputs extracted from `org.kde.StatusNotifierItem` properties for icon resolution.
#[derive(Clone, Copy, Debug, Default)]
pub struct SniIconInput<'a> {
    /// Current item status (`NeedsAttention` prefers attention icon properties).
    pub status: TrayStatus,
    /// Optional `IconName` property.
    pub icon_name: Option<&'a str>,
    /// Optional `AttentionIconName` property.
    pub attention_icon_name: Option<&'a str>,
    /// Optional app-supplied `IconThemePath`.
    pub icon_theme_path: Option<&'a str>,
    /// Optional `IconPixmap` array.
    pub icon_pixmaps: Option<&'a [(i32, i32, Vec<u8>)]>,
    /// Optional `AttentionIconPixmap` array.
    pub attention_icon_pixmaps: Option<&'a [(i32, i32, Vec<u8>)]>,
}

/// Resolved icon metadata produced from SNI icon names and/or ARGB32 pixmap fallbacks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedTrayIcon {
    /// Resolved on-disk SVG/PNG path, if available.
    pub icon_path: Option<String>,
    /// `true` when the icon follows freedesktop `*-symbolic` naming.
    pub is_symbolic: bool,
    /// Best pixmap metadata, if any pixmap was supplied.
    pub pixmap: Option<TrayPixmapMeta>,
}

/// Resolves the effective on-disk `icon_path` for an SNI item, honoring `NeedsAttention` icons
/// and falling back to caching `AttentionIconPixmap` / `IconPixmap` as an atomic PNG under
/// `cache_dir`.
#[must_use]
pub fn resolve_sni_icon(
    input: &SniIconInput<'_>,
    icon_dirs: &[PathBuf],
    active_themes: &[String],
    cache_dir: &Path,
) -> ResolvedTrayIcon {
    let mut icon_path: Option<String> = None;
    let mut is_symbolic = false;
    let mut best_pixmap_meta: Option<TrayPixmapMeta> = None;

    let try_pixmap =
        |pixmaps: Option<&[(i32, i32, Vec<u8>)]>| -> (Option<String>, Option<TrayPixmapMeta>) {
            let Some(list) = pixmaps else {
                return (None, None);
            };
            let Some(best) = select_best_pixmap_entry(list) else {
                return (None, None);
            };
            let meta = TrayPixmapMeta {
                width: best.0,
                height: best.1,
                byte_len: best.2.len(),
                has_pixels: has_complete_pixels(best.0, best.1, best.2.len()),
            };
            let cached_path = if meta.has_pixels {
                match cache_pixmap_png(cache_dir, best.0, best.1, &best.2) {
                    Ok(path) => Some(path.to_string_lossy().into_owned()),
                    Err(err) => {
                        tracing::debug!(error = %err, "failed to cache SNI pixmap PNG");
                        None
                    }
                }
            } else {
                None
            };
            (cached_path, Some(meta))
        };

    if input.status == TrayStatus::NeedsAttention {
        if let Some(att_name) = input.attention_icon_name.filter(|s| !s.trim().is_empty())
            && let Some(resolved) = resolve_xdg_icon_with_themes(
                att_name,
                input.icon_theme_path,
                icon_dirs,
                active_themes,
            )
        {
            let path_str = resolved.to_string_lossy().into_owned();
            is_symbolic = is_symbolic_icon(att_name) || is_symbolic_icon(&path_str);
            icon_path = Some(path_str);
        }
        if icon_path.is_none() {
            let (cached, meta) = try_pixmap(input.attention_icon_pixmaps);
            if cached.is_some() || best_pixmap_meta.is_none() {
                best_pixmap_meta = meta;
            }
            if let Some(path_str) = cached {
                icon_path = Some(path_str);
                is_symbolic = false;
            }
        }
    }

    if icon_path.is_none()
        && let Some(name) = input.icon_name.filter(|s| !s.trim().is_empty())
        && let Some(resolved) =
            resolve_xdg_icon_with_themes(name, input.icon_theme_path, icon_dirs, active_themes)
    {
        let path_str = resolved.to_string_lossy().into_owned();
        is_symbolic = is_symbolic_icon(name) || is_symbolic_icon(&path_str);
        icon_path = Some(path_str);
    }

    if icon_path.is_none() {
        let (cached, meta) = try_pixmap(input.icon_pixmaps);
        if cached.is_some() || best_pixmap_meta.is_none() {
            best_pixmap_meta = meta;
        }
        if let Some(path_str) = cached {
            icon_path = Some(path_str);
            is_symbolic = false;
        }
    } else if best_pixmap_meta.as_ref().is_none_or(|m| !m.has_pixels)
        && let Some(meta) = input.icon_pixmaps.and_then(select_best_pixmap)
    {
        best_pixmap_meta = Some(meta);
    }

    if icon_path.is_none() {
        let fallback_name = if input.status == TrayStatus::NeedsAttention {
            input
                .attention_icon_name
                .filter(|s| !s.trim().is_empty())
                .or_else(|| input.icon_name.filter(|s| !s.trim().is_empty()))
        } else {
            input.icon_name.filter(|s| !s.trim().is_empty())
        };
        is_symbolic = fallback_name.is_some_and(is_symbolic_icon);
    }

    ResolvedTrayIcon {
        icon_path,
        is_symbolic,
        pixmap: best_pixmap_meta,
    }
}

/// Raw `com.canonical.dbusmenu` layout node `(id, properties, children)`.
pub type RawDbusMenuNode = (i32, HashMap<String, OwnedValue>, Vec<OwnedValue>);

/// Parses a `com.canonical.dbusmenu` recursive layout tuple into [`TrayMenuItem`].
#[must_use]
pub fn parse_dbusmenu_node(raw: &RawDbusMenuNode) -> TrayMenuItem {
    let (id, props, raw_children) = raw;
    let label = prop_string(props, "label").unwrap_or_default();
    let enabled = prop_bool(props, "enabled").unwrap_or(true);
    let visible = prop_bool(props, "visible").unwrap_or(true);
    let icon_name = prop_string(props, "icon-name").filter(|s| !s.is_empty());
    let toggle_type = prop_string(props, "toggle-type").filter(|s| !s.is_empty());
    let toggle_state = prop_i32(props, "toggle-state");
    let is_separator = prop_string(props, "type")
        .as_deref()
        .is_some_and(|t| t.eq_ignore_ascii_case("separator"));

    let mut children = Vec::with_capacity(raw_children.len());
    for child_val in raw_children {
        if let Ok(child_node) = RawDbusMenuNode::try_from(child_val.clone()) {
            children.push(parse_dbusmenu_node(&child_node));
        }
    }

    TrayMenuItem {
        id: *id,
        label,
        enabled,
        visible,
        icon_name,
        toggle_type,
        toggle_state,
        is_separator,
        children,
    }
}

fn prop_string(props: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    let val = props.get(key)?;
    String::try_from(val.clone()).ok()
}

fn prop_bool(props: &HashMap<String, OwnedValue>, key: &str) -> Option<bool> {
    let val = props.get(key)?;
    bool::try_from(val).ok()
}

fn prop_i32(props: &HashMap<String, OwnedValue>, key: &str) -> Option<i32> {
    let val = props.get(key)?;
    i32::try_from(val).ok()
}

fn parse_pixmaps_value(val: &OwnedValue) -> Option<Vec<(i32, i32, Vec<u8>)>> {
    if let Ok(list) = Vec::<(i32, i32, Vec<u8>)>::try_from(val.clone()) {
        return Some(list);
    }
    let mut inner: &Value<'_> = val;
    while let Value::Value(v) = inner {
        inner = v;
    }
    let Value::Array(arr) = inner else {
        return None;
    };
    let mut out = Vec::with_capacity(arr.len());
    for elem in arr.iter() {
        let mut elem_inner = elem;
        while let Value::Value(v) = elem_inner {
            elem_inner = v;
        }
        let Value::Structure(s) = elem_inner else {
            continue;
        };
        let fields = s.fields();
        if fields.len() != 3 {
            continue;
        }
        let Ok(w) = i32::try_from(&fields[0]) else {
            continue;
        };
        let Ok(h) = i32::try_from(&fields[1]) else {
            continue;
        };
        let Value::Array(bytes_arr) = &fields[2] else {
            continue;
        };
        let mut bytes = Vec::with_capacity(bytes_arr.len());
        for b in bytes_arr.iter() {
            if let Ok(byte) = u8::try_from(b) {
                bytes.push(byte);
            }
        }
        out.push((w, h, bytes));
    }
    Some(out)
}

fn prop_pixmaps(
    props: &HashMap<String, OwnedValue>,
    key: &str,
) -> Option<Vec<(i32, i32, Vec<u8>)>> {
    let val = props.get(key)?;
    parse_pixmaps_value(val)
}

#[derive(Default)]
struct WatcherRegistry {
    items: BTreeMap<String, (String, String)>,
    hosts: Vec<String>,
}

mod watcher_iface {
    use super::*;

    pub(super) struct StatusNotifierWatcherObj {
        pub(super) registry: Arc<RwLock<WatcherRegistry>>,
        pub(super) changed_tx: tokio::sync::mpsc::UnboundedSender<()>,
    }

    #[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
    impl StatusNotifierWatcherObj {
        async fn register_status_notifier_item(
            &self,
            service: &str,
            #[zbus(header)] header: zbus::message::Header<'_>,
            #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        ) -> zbus::fdo::Result<()> {
            let sender = header.sender().map(|s| s.as_str());
            let Some((bus_name, object_path)) = parse_sni_service_key(service, sender) else {
                return Err(zbus::fdo::Error::InvalidArgs(format!(
                    "invalid StatusNotifierItem service identifier: {service}"
                )));
            };
            let key = format_sni_service_key(&bus_name, &object_path);
            let inserted = {
                let mut guard = self
                    .registry
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                guard
                    .items
                    .insert(key.clone(), (bus_name, object_path))
                    .is_none()
            };
            if inserted {
                let _ = Self::status_notifier_item_registered(&emitter, &key).await;
            }
            let _ = self.changed_tx.send(());
            Ok(())
        }

        async fn register_status_notifier_host(
            &self,
            service: &str,
            #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
        ) -> zbus::fdo::Result<()> {
            let trimmed = service.trim();
            if trimmed.is_empty() {
                return Ok(());
            }
            let added = {
                let mut guard = self
                    .registry
                    .write()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if !guard.hosts.iter().any(|h| h == trimmed) {
                    guard.hosts.push(trimmed.to_owned());
                    true
                } else {
                    false
                }
            };
            if added {
                let _ = Self::status_notifier_host_registered(&emitter).await;
            }
            Ok(())
        }

        #[zbus(property)]
        async fn registered_status_notifier_items(&self) -> Vec<String> {
            self.registry
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .items
                .keys()
                .cloned()
                .collect()
        }

        #[zbus(property)]
        async fn is_status_notifier_host_registered(&self) -> bool {
            true
        }

        #[zbus(property)]
        async fn protocol_version(&self) -> i32 {
            0
        }

        #[zbus(signal)]
        pub(super) async fn status_notifier_item_registered(
            emitter: &SignalEmitter<'_>,
            service: &str,
        ) -> zbus::Result<()>;

        #[zbus(signal)]
        pub(super) async fn status_notifier_item_unregistered(
            emitter: &SignalEmitter<'_>,
            service: &str,
        ) -> zbus::Result<()>;

        #[zbus(signal)]
        pub(super) async fn status_notifier_host_registered(
            emitter: &SignalEmitter<'_>,
        ) -> zbus::Result<()>;
    }
}

use watcher_iface::StatusNotifierWatcherObj;

struct TrayServiceInner {
    snapshot: RwLock<TraySnapshot>,
    connection: AsyncMutex<Option<Connection>>,
    icon_dirs: Vec<PathBuf>,
    icon_cache_dir: PathBuf,
}

/// Reactive System Tray service managing `StatusNotifierWatcher`, SNI items, and DBusMenu trees.
#[derive(Clone)]
pub struct TrayService {
    inner: Arc<TrayServiceInner>,
}

impl TrayService {
    /// Creates a new offline/initial [`TrayService`] without touching D-Bus.
    #[must_use]
    pub fn offline() -> Self {
        Self::with_icon_paths(default_xdg_icon_dirs(), default_tray_icon_cache_dir())
    }

    /// Creates an offline [`TrayService`] with explicit icon search directories and pixmap cache
    /// directory (useful for isolated tests or custom `ServicePaths`).
    #[must_use]
    pub fn with_icon_paths(icon_dirs: Vec<PathBuf>, icon_cache_dir: PathBuf) -> Self {
        Self {
            inner: Arc::new(TrayServiceInner {
                snapshot: RwLock::new(TraySnapshot::default()),
                connection: AsyncMutex::new(None),
                icon_dirs,
                icon_cache_dir,
            }),
        }
    }

    /// Returns a cloned snapshot of the current tray state.
    #[must_use]
    pub fn snapshot(&self) -> TraySnapshot {
        self.inner
            .snapshot
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Replaces the in-memory snapshot (useful for deterministic headless tests or mock injection).
    pub fn set_snapshot(&self, snapshot: TraySnapshot) {
        *self
            .inner
            .snapshot
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = snapshot;
    }

    /// Starts the async session D-Bus watcher (`org.kde.StatusNotifierWatcher` host or client
    /// fallback) on `rt`. Never blocks the caller.
    pub fn start(
        &self,
        rt: &tokio::runtime::Handle,
        running: Arc<AtomicBool>,
        on_change: impl Fn(TraySnapshot) + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let service = self.clone();
        let on_change = Arc::new(on_change);
        rt.spawn(async move {
            let conn = match Connection::session().await {
                Ok(c) => c,
                Err(err) => {
                    tracing::debug!(error = %err, "session D-Bus unavailable; tray service offline");
                    return;
                }
            };
            *service.inner.connection.lock().await = Some(conn.clone());

            let registry = Arc::new(RwLock::new(WatcherRegistry::default()));
            let (changed_tx, mut changed_rx) = tokio::sync::mpsc::unbounded_channel();

            let watcher_hosted = match conn
                .object_server()
                .at(
                    SNW_OBJECT_PATH,
                    StatusNotifierWatcherObj {
                        registry: Arc::clone(&registry),
                        changed_tx: changed_tx.clone(),
                    },
                )
                .await
            {
                Ok(_) => match conn.request_name(SNW_BUS_NAME).await {
                    Ok(_) => true,
                    Err(err) => {
                        tracing::debug!(
                            error = %err,
                            "another StatusNotifierWatcher already owns the name; using client mode"
                        );
                        false
                    }
                },
                Err(err) => {
                    tracing::warn!(error = %err, "failed to export StatusNotifierWatcher object");
                    false
                }
            };

            if !watcher_hosted
                && let Ok(snw_proxy) =
                    Proxy::new(&conn, SNW_BUS_NAME, SNW_OBJECT_PATH, SNW_BUS_NAME).await
            {
                let host_name = format!("org.kde.StatusNotifierHost-kylver-{}", std::process::id());
                let _ = snw_proxy
                    .call_method("RegisterStatusNotifierHost", &(host_name.as_str(),))
                    .await;
                if let Ok(existing) = snw_proxy
                    .get_property::<Vec<String>>("RegisteredStatusNotifierItems")
                    .await
                {
                    let mut guard = registry
                        .write()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    for raw in existing {
                        if let Some((bus, path)) = parse_sni_service_key(&raw, None) {
                            let key = format_sni_service_key(&bus, &path);
                            guard.items.insert(key, (bus, path));
                        }
                    }
                }
            }

            service
                .refresh_from_registry(&conn, &registry, watcher_hosted, false, &on_change)
                .await;

            let dbus_proxy = DBusProxy::new(&conn).await.ok();
            let mut owner_stream = match &dbus_proxy {
                Some(p) => p.receive_name_owner_changed().await.ok(),
                None => None,
            };

            let mut sni_signal_stream = match MatchRule::builder()
                .msg_type(zbus::message::Type::Signal)
                .interface(SNI_INTERFACE)
            {
                Ok(builder) => MessageStream::for_match_rule(builder.build(), &conn, Some(64))
                    .await
                    .ok(),
                Err(_) => None,
            };

            let snw_proxy = if !watcher_hosted {
                Proxy::new(&conn, SNW_BUS_NAME, SNW_OBJECT_PATH, SNW_BUS_NAME)
                    .await
                    .ok()
            } else {
                None
            };
            let mut reg_stream = match &snw_proxy {
                Some(p) => p.receive_signal("StatusNotifierItemRegistered").await.ok(),
                None => None,
            };
            let mut unreg_stream = match &snw_proxy {
                Some(p) => p
                    .receive_signal("StatusNotifierItemUnregistered")
                    .await
                    .ok(),
                None => None,
            };

            let mut changed_rx_open = true;

            while running.load(Ordering::Acquire) {
                let any_bus_stream = owner_stream.is_some()
                    || sni_signal_stream.is_some()
                    || reg_stream.is_some()
                    || unreg_stream.is_some();
                if !any_bus_stream && !changed_rx_open {
                    break;
                }

                tokio::select! {
                    recv_opt = async {
                        if changed_rx_open {
                            changed_rx.recv().await
                        } else {
                            std::future::pending().await
                        }
                    } => {
                        match recv_opt {
                            Some(()) => {
                                service
                                    .refresh_from_registry(&conn, &registry, watcher_hosted, false, &on_change)
                                    .await;
                            }
                            None => {
                                changed_rx_open = false;
                            }
                        }
                    }
                    sig_opt = async {
                        match owner_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match sig_opt {
                            Some(sig) => {
                                if let Ok(args) = sig.args() {
                                    let gone = args.new_owner().as_ref().is_none_or(|o| o.is_empty());
                                    if gone {
                                        let dead_name = args.name().as_str();
                                        let removed_keys = remove_items_for_bus(&registry, dead_name);
                                        if !removed_keys.is_empty() {
                                            if watcher_hosted
                                                && let Ok(iface_ref) = conn
                                                    .object_server()
                                                    .interface::<_, StatusNotifierWatcherObj>(SNW_OBJECT_PATH)
                                                    .await
                                            {
                                                let emitter = iface_ref.signal_emitter();
                                                for key in &removed_keys {
                                                    let _ = StatusNotifierWatcherObj::status_notifier_item_unregistered(
                                                        emitter,
                                                        key,
                                                    )
                                                    .await;
                                                }
                                            }
                                            service
                                                .refresh_from_registry(&conn, &registry, watcher_hosted, false, &on_change)
                                                .await;
                                        }
                                    }
                                }
                            }
                            None => {
                                owner_stream = None;
                            }
                        }
                    }
                    sni_opt = async {
                        match sni_signal_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match sni_opt {
                            Some(Ok(msg)) => {
                                let header = msg.header();
                                let member = header.member().map(|m| m.as_str());
                                let is_icon_signal = matches!(
                                    member,
                                    Some(
                                        "NewIcon"
                                            | "NewIconThemePath"
                                            | "NewOverlayIcon"
                                            | "NewAttentionIcon"
                                    )
                                );
                                let is_sni_change = is_icon_signal
                                    || matches!(
                                        member,
                                        Some("NewStatus" | "NewTitle" | "NewToolTip")
                                    );
                                if is_sni_change {
                                    // Force-notify on icon signals so apps that overwrite a fixed
                                    // icon file in place still trigger a bar/panel redraw and
                                    // file-stamp reload in `ScaledImagePool`.
                                    service
                                        .refresh_from_registry(
                                            &conn,
                                            &registry,
                                            watcher_hosted,
                                            is_icon_signal,
                                            &on_change,
                                        )
                                        .await;
                                }
                            }
                            Some(Err(_)) => {}
                            None => {
                                sni_signal_stream = None;
                            }
                        }
                    }
                    reg_opt = async {
                        match reg_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match reg_opt {
                            Some(msg) => {
                                if let Ok(raw) = msg.body().deserialize::<String>()
                                    && let Some((bus, path)) = parse_sni_service_key(&raw, None)
                                {
                                    let key = format_sni_service_key(&bus, &path);
                                    registry
                                        .write()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                                        .items
                                        .insert(key, (bus, path));
                                    service
                                        .refresh_from_registry(&conn, &registry, watcher_hosted, false, &on_change)
                                        .await;
                                }
                            }
                            None => {
                                reg_stream = None;
                            }
                        }
                    }
                    unreg_opt = async {
                        match unreg_stream.as_mut() {
                            Some(s) => s.next().await,
                            None => std::future::pending().await,
                        }
                    } => {
                        match unreg_opt {
                            Some(msg) => {
                                if let Ok(raw) = msg.body().deserialize::<String>() {
                                    {
                                        let mut guard = registry
                                            .write()
                                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                                        guard.items.remove(&raw);
                                        if let Some((bus, path)) = parse_sni_service_key(&raw, None) {
                                            guard.items.remove(&format_sni_service_key(&bus, &path));
                                        }
                                    }
                                    service
                                        .refresh_from_registry(&conn, &registry, watcher_hosted, false, &on_change)
                                        .await;
                                }
                            }
                            None => {
                                unreg_stream = None;
                            }
                        }
                    }
                }
            }
            *service.inner.connection.lock().await = None;
        })
    }

    async fn refresh_from_registry(
        &self,
        conn: &Connection,
        registry: &Arc<RwLock<WatcherRegistry>>,
        watcher_hosted: bool,
        force_notify: bool,
        on_change: &Arc<impl Fn(TraySnapshot) + Send + Sync + 'static>,
    ) {
        let entries: Vec<(String, String, String)> = registry
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .items
            .iter()
            .map(|(k, (b, p))| (k.clone(), b.clone(), p.clone()))
            .collect();

        let dbus_proxy = DBusProxy::new(conn).await.ok();
        let mut items = Vec::with_capacity(entries.len());
        for (service_key, bus_name, object_path) in entries {
            if let Some(item) = self
                .fetch_sni_item(
                    conn,
                    dbus_proxy.as_ref(),
                    &service_key,
                    &bus_name,
                    &object_path,
                )
                .await
            {
                items.push(item);
            }
        }
        items.sort_by(|a, b| {
            a.id.cmp(&b.id)
                .then_with(|| a.service_key.cmp(&b.service_key))
        });

        let next = TraySnapshot {
            available: true,
            watcher_hosted,
            items,
        };
        let changed = {
            let mut guard = self
                .inner
                .snapshot
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if *guard != next {
                *guard = next.clone();
                true
            } else {
                false
            }
        };
        if changed || force_notify {
            on_change(next);
        }
    }

    async fn fetch_sni_item(
        &self,
        conn: &Connection,
        dbus_proxy: Option<&DBusProxy<'_>>,
        service_key: &str,
        bus_name: &str,
        object_path: &str,
    ) -> Option<TrayItem> {
        let props_proxy = PropertiesProxy::builder(conn)
            .destination(bus_name.to_owned())
            .ok()?
            .path(object_path.to_owned())
            .ok()?
            .build()
            .await
            .ok()?;

        let iface = zbus::names::InterfaceName::try_from(SNI_INTERFACE).ok()?;
        let all = match props_proxy.get_all(iface.clone()).await {
            Ok(map) => map,
            Err(_) => {
                let mut map = HashMap::new();
                for prop in [
                    "Id",
                    "Title",
                    "Status",
                    "IconName",
                    "AttentionIconName",
                    "IconThemePath",
                    "IconPixmap",
                    "AttentionIconPixmap",
                    "ToolTip",
                    "ItemIsMenu",
                    "Menu",
                ] {
                    if let Ok(val) = props_proxy.get(iface.clone(), prop).await {
                        map.insert(prop.to_owned(), val);
                    }
                }
                if map.is_empty() {
                    return None;
                }
                map
            }
        };

        let id = prop_string(&all, "Id").unwrap_or_else(|| service_key.to_owned());
        let title = prop_string(&all, "Title").unwrap_or_else(|| id.clone());
        let status = prop_string(&all, "Status")
            .map(|s| TrayStatus::parse(&s))
            .unwrap_or(TrayStatus::Active);
        let icon_name = prop_string(&all, "IconName").filter(|s| !s.is_empty());
        let attention_icon_name = prop_string(&all, "AttentionIconName").filter(|s| !s.is_empty());
        let icon_theme_path = prop_string(&all, "IconThemePath").filter(|s| !s.is_empty());

        let mut icon_pixmaps = prop_pixmaps(&all, "IconPixmap");
        let mut attention_icon_pixmaps = if status == TrayStatus::NeedsAttention {
            prop_pixmaps(&all, "AttentionIconPixmap")
        } else {
            None
        };

        let active_themes = detect_active_icon_themes();
        let mut resolved = resolve_sni_icon(
            &SniIconInput {
                status,
                icon_name: icon_name.as_deref(),
                attention_icon_name: attention_icon_name.as_deref(),
                icon_theme_path: icon_theme_path.as_deref(),
                icon_pixmaps: icon_pixmaps.as_deref(),
                attention_icon_pixmaps: attention_icon_pixmaps.as_deref(),
            },
            &self.inner.icon_dirs,
            &active_themes,
            &self.inner.icon_cache_dir,
        );

        if resolved.icon_path.is_none() {
            let mut fetched_new_pixmap = false;
            if status == TrayStatus::NeedsAttention
                && attention_icon_pixmaps.as_ref().is_none_or(Vec::is_empty)
                && let Ok(val) = props_proxy.get(iface.clone(), "AttentionIconPixmap").await
                && let Some(list) = parse_pixmaps_value(&val)
                && !list.is_empty()
            {
                attention_icon_pixmaps = Some(list);
                fetched_new_pixmap = true;
            }
            if icon_pixmaps.as_ref().is_none_or(Vec::is_empty)
                && let Ok(val) = props_proxy.get(iface.clone(), "IconPixmap").await
                && let Some(list) = parse_pixmaps_value(&val)
                && !list.is_empty()
            {
                icon_pixmaps = Some(list);
                fetched_new_pixmap = true;
            }
            if fetched_new_pixmap {
                resolved = resolve_sni_icon(
                    &SniIconInput {
                        status,
                        icon_name: icon_name.as_deref(),
                        attention_icon_name: attention_icon_name.as_deref(),
                        icon_theme_path: icon_theme_path.as_deref(),
                        icon_pixmaps: icon_pixmaps.as_deref(),
                        attention_icon_pixmaps: attention_icon_pixmaps.as_deref(),
                    },
                    &self.inner.icon_dirs,
                    &active_themes,
                    &self.inner.icon_cache_dir,
                );
            }
        }

        let ResolvedTrayIcon {
            icon_path,
            is_symbolic,
            pixmap,
        } = resolved;

        let (tooltip_title, tooltip_description) = all
            .get("ToolTip")
            .and_then(|v| {
                <(String, Vec<(i32, i32, Vec<u8>)>, String, String)>::try_from(v.clone()).ok()
            })
            .map_or((None, None), |(_, _, t, d)| {
                (
                    (!t.trim().is_empty()).then_some(t),
                    (!d.trim().is_empty()).then_some(d),
                )
            });

        let item_is_menu = prop_bool(&all, "ItemIsMenu").unwrap_or(false);
        let menu_path = all
            .get("Menu")
            .and_then(|v| OwnedObjectPath::try_from(v.clone()).ok())
            .map(|p| p.to_string())
            .filter(|p| !p.is_empty() && p != "/");

        let owner_pid = match (dbus_proxy, zbus::names::BusName::try_from(bus_name).ok()) {
            (Some(dbus), Some(parsed_bus)) => dbus
                .get_connection_unix_process_id(parsed_bus)
                .await
                .ok()
                .filter(|&pid| pid > 0),
            _ => None,
        };

        Some(TrayItem {
            service_key: service_key.to_owned(),
            bus_name: bus_name.to_owned(),
            owner_pid,
            object_path: object_path.to_owned(),
            id,
            title,
            status,
            icon_name,
            icon_theme_path,
            icon_path,
            is_symbolic,
            pixmap,
            tooltip_title,
            tooltip_description,
            item_is_menu,
            menu_path,
        })
    }

    fn find_item(&self, id_or_key: &str) -> Result<TrayItem, ServiceError> {
        let snap = self.snapshot();
        snap.items
            .into_iter()
            .find(|item| item.service_key == id_or_key || item.id == id_or_key)
            .ok_or_else(|| ServiceError::Dbus(format!("tray item not found: {id_or_key}")))
    }

    async fn connection(&self) -> Result<Connection, ServiceError> {
        self.inner
            .connection
            .lock()
            .await
            .clone()
            .ok_or_else(|| ServiceError::Dbus("tray D-Bus session is not connected".to_owned()))
    }

    /// Invokes `org.kde.StatusNotifierItem.Activate(x, y)`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the item or D-Bus session is unavailable.
    pub async fn activate(&self, id: &str, x: i32, y: i32) -> Result<(), ServiceError> {
        let item = self.find_item(id)?;
        let conn = self.connection().await?;
        let proxy = Proxy::new(&conn, item.bus_name, item.object_path, SNI_INTERFACE)
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        proxy
            .call_method("Activate", &(x, y))
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        Ok(())
    }

    /// Invokes `org.kde.StatusNotifierItem.SecondaryActivate(x, y)`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the item or D-Bus session is unavailable.
    pub async fn secondary_activate(&self, id: &str, x: i32, y: i32) -> Result<(), ServiceError> {
        let item = self.find_item(id)?;
        let conn = self.connection().await?;
        let proxy = Proxy::new(&conn, item.bus_name, item.object_path, SNI_INTERFACE)
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        proxy
            .call_method("SecondaryActivate", &(x, y))
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        Ok(())
    }

    /// Invokes `org.kde.StatusNotifierItem.Scroll(delta, orientation)`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the item or D-Bus session is unavailable.
    pub async fn scroll(
        &self,
        id: &str,
        delta: i32,
        orientation: &str,
    ) -> Result<(), ServiceError> {
        let item = self.find_item(id)?;
        let conn = self.connection().await?;
        let proxy = Proxy::new(&conn, item.bus_name, item.object_path, SNI_INTERFACE)
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        let orient = if orientation.eq_ignore_ascii_case("horizontal") {
            "horizontal"
        } else {
            "vertical"
        };
        proxy
            .call_method("Scroll", &(delta, orient))
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        Ok(())
    }

    /// Invokes `org.kde.StatusNotifierItem.ContextMenu(x, y)` (fallback for non-DBusMenu items).
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the item or D-Bus session is unavailable.
    pub async fn context_menu_fallback(
        &self,
        id: &str,
        x: i32,
        y: i32,
    ) -> Result<(), ServiceError> {
        let item = self.find_item(id)?;
        let conn = self.connection().await?;
        let proxy = Proxy::new(&conn, item.bus_name, item.object_path, SNI_INTERFACE)
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        proxy
            .call_method("ContextMenu", &(x, y))
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        Ok(())
    }

    /// Fetches the recursive `com.canonical.dbusmenu` layout tree for `id`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the item has no menu path or the D-Bus call fails.
    pub async fn open_dbusmenu(&self, id: &str) -> Result<TrayMenuItem, ServiceError> {
        let item = self.find_item(id)?;
        let menu_path = item
            .menu_path
            .ok_or_else(|| ServiceError::Dbus(format!("tray item '{id}' has no DBusMenu path")))?;
        let conn = self.connection().await?;
        let proxy = Proxy::new(&conn, item.bus_name, menu_path, DBUSMENU_INTERFACE)
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        let _ = proxy.call_method("AboutToShow", &(0i32,)).await;
        let reply = proxy
            .call_method("GetLayout", &(0i32, -1i32, Vec::<String>::new()))
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        let (_revision, root): (u32, RawDbusMenuNode) = reply
            .body()
            .deserialize()
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        Ok(parse_dbusmenu_node(&root))
    }

    /// Fires `com.canonical.dbusmenu.Event(menu_id, "clicked", 0, timestamp)` on `id`.
    ///
    /// # Errors
    /// Returns [`ServiceError`] if the item has no menu path or the D-Bus call fails.
    pub async fn click_menu_item(&self, id: &str, menu_id: i32) -> Result<(), ServiceError> {
        let item = self.find_item(id)?;
        let menu_path = item
            .menu_path
            .ok_or_else(|| ServiceError::Dbus(format!("tray item '{id}' has no DBusMenu path")))?;
        let conn = self.connection().await?;
        let proxy = Proxy::new(&conn, item.bus_name, menu_path, DBUSMENU_INTERFACE)
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0u32, |d| u32::try_from(d.as_secs()).unwrap_or(u32::MAX));
        proxy
            .call_method("Event", &(menu_id, "clicked", Value::I32(0), timestamp))
            .await
            .map_err(|e| ServiceError::Dbus(e.to_string()))?;
        Ok(())
    }
}

fn remove_items_for_bus(registry: &Arc<RwLock<WatcherRegistry>>, dead_bus: &str) -> Vec<String> {
    let mut guard = registry
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let keys: Vec<String> = guard
        .items
        .iter()
        .filter(|(_, (bus, _))| bus == dead_bus)
        .map(|(k, _)| k.clone())
        .collect();
    for key in &keys {
        guard.items.remove(key);
    }
    keys
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_sni_service_keys_and_filters_visible_items() {
        assert_eq!(
            parse_sni_service_key("/StatusNotifierItem", Some(":1.42")),
            Some((":1.42".to_owned(), "/StatusNotifierItem".to_owned()))
        );
        assert_eq!(
            parse_sni_service_key("org.foo.App/CustomPath", None),
            Some(("org.foo.App".to_owned(), "/CustomPath".to_owned()))
        );
        assert_eq!(
            parse_sni_service_key("org.foo.App", None),
            Some(("org.foo.App".to_owned(), SNI_DEFAULT_PATH.to_owned()))
        );
        assert_eq!(parse_sni_service_key("", None), None);

        let items = vec![
            TrayItem {
                service_key: ":1.1/StatusNotifierItem".to_owned(),
                bus_name: ":1.1".to_owned(),
                owner_pid: None,
                object_path: "/StatusNotifierItem".to_owned(),
                id: "steam".to_owned(),
                title: "Steam".to_owned(),
                status: TrayStatus::Active,
                icon_name: None,
                icon_theme_path: None,
                icon_path: None,
                is_symbolic: false,
                pixmap: None,
                tooltip_title: None,
                tooltip_description: None,
                item_is_menu: false,
                menu_path: None,
            },
            TrayItem {
                service_key: ":1.2/StatusNotifierItem".to_owned(),
                bus_name: ":1.2".to_owned(),
                owner_pid: None,
                object_path: "/StatusNotifierItem".to_owned(),
                id: "nm-applet".to_owned(),
                title: "Network".to_owned(),
                status: TrayStatus::Active,
                icon_name: None,
                icon_theme_path: None,
                icon_path: None,
                is_symbolic: false,
                pixmap: None,
                tooltip_title: None,
                tooltip_description: None,
                item_is_menu: false,
                menu_path: None,
            },
            TrayItem {
                service_key: ":1.3/StatusNotifierItem".to_owned(),
                bus_name: ":1.3".to_owned(),
                owner_pid: None,
                object_path: "/StatusNotifierItem".to_owned(),
                id: "hidden".to_owned(),
                title: "Hidden".to_owned(),
                status: TrayStatus::Passive,
                icon_name: None,
                icon_theme_path: None,
                icon_path: None,
                is_symbolic: false,
                pixmap: None,
                tooltip_title: None,
                tooltip_description: None,
                item_is_menu: false,
                menu_path: None,
            },
        ];

        let visible = filter_visible_items(&items, true);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].id, "steam");
    }

    #[test]
    fn encodes_and_caches_argb32_pixmap_as_valid_png() {
        let dir = tempfile::tempdir().expect("tempdir");
        // 2x2 opaque red ARGB32 pixels (A=255, R=255, G=0, B=0).
        let argb: Vec<u8> = [255u8, 255, 0, 0].repeat(4);
        let png_path = cache_pixmap_png(dir.path(), 2, 2, &argb).expect("cache pixmap");
        assert!(png_path.is_file());

        let decoded = image::open(&png_path)
            .expect("decode cached png")
            .to_rgba8();
        assert_eq!(decoded.dimensions(), (2, 2));
        assert_eq!(decoded.get_pixel(0, 0).0, [255, 0, 0, 255]);
    }

    #[test]
    fn empty_cache_dir_rejects_pixmap_caching_without_touching_cwd() {
        let argb: Vec<u8> = [255u8, 12, 34, 56].repeat(4);
        let hash = fnv1a_128_pixmap_hash(2, 2, &argb);
        let cwd_candidate = PathBuf::from(format!("{hash}.png"));
        assert!(!cwd_candidate.exists());

        let err = cache_pixmap_png(Path::new(""), 2, 2, &argb);
        assert!(err.is_err(), "empty cache_dir must reject caching");
        assert!(
            !cwd_candidate.exists(),
            "empty cache_dir must not write PNG into CWD"
        );
    }

    #[test]
    fn parses_dbusmenu_tree_recursively() {
        let mut child_props = HashMap::new();
        child_props.insert(
            "label".to_owned(),
            OwnedValue::from(zbus::zvariant::Str::from("Quit")),
        );
        child_props.insert("enabled".to_owned(), OwnedValue::from(true));

        let child_node = zbus::zvariant::StructureBuilder::new()
            .add_field(42i32)
            .add_field(child_props)
            .add_field(Vec::<Value<'_>>::new())
            .build()
            .expect("child struct");

        let root: RawDbusMenuNode = (
            0,
            HashMap::new(),
            vec![OwnedValue::try_from(Value::Structure(child_node)).expect("owned child")],
        );
        let parsed = parse_dbusmenu_node(&root);
        assert_eq!(parsed.id, 0);
        assert_eq!(parsed.children.len(), 1);
        assert_eq!(parsed.children[0].id, 42);
        assert_eq!(parsed.children[0].label, "Quit");
        assert!(parsed.children[0].enabled);
    }

    #[test]
    fn argb32_to_rgba8888_preserves_channels_and_straight_alpha() {
        // Network-byte-order ARGB32 pixels:
        // pixel 0: A=0x80 (128), R=0xFE (254), G=0x64 (100), B=0x10 (16)
        // pixel 1: A=0xFF (255), R=0x22 (34),  G=0xAA (170), B=0xEE (238)
        // pixel 2: A=0x00 (0),   R=0x00 (0),   G=0x00 (0),   B=0x00 (0)
        // pixel 3: A=0x40 (64),  R=0x12 (18),  G=0x34 (52),  B=0x56 (86)
        let argb = vec![
            0x80, 0xFE, 0x64, 0x10, 0xFF, 0x22, 0xAA, 0xEE, 0x00, 0x00, 0x00, 0x00, 0x40, 0x12,
            0x34, 0x56,
        ];
        let rgba = argb32_to_rgba8888(&argb);
        assert_eq!(
            rgba,
            vec![
                0xFE, 0x64, 0x10, 0x80, 0x22, 0xAA, 0xEE, 0xFF, 0x00, 0x00, 0x00, 0x00, 0x12, 0x34,
                0x56, 0x40,
            ]
        );

        let dir = tempfile::tempdir().expect("tempdir");
        let png_path = cache_pixmap_png(dir.path(), 2, 2, &argb).expect("cache pixmap");
        let decoded = image::open(&png_path)
            .expect("decode cached png")
            .to_rgba8();
        assert_eq!(decoded.dimensions(), (2, 2));
        assert_eq!(decoded.get_pixel(0, 0).0, [0xFE, 0x64, 0x10, 0x80]);
        assert_eq!(decoded.get_pixel(1, 0).0, [0x22, 0xAA, 0xEE, 0xFF]);
        assert_eq!(decoded.get_pixel(0, 1).0, [0x00, 0x00, 0x00, 0x00]);
        assert_eq!(decoded.get_pixel(1, 1).0, [0x12, 0x34, 0x56, 0x40]);
    }

    #[test]
    fn select_best_pixmap_entry_prefers_complete_hidpi_buffer() {
        let make = |w: i32, h: i32| (w, h, vec![0xFFu8; (w * h * 4) as usize]);
        let truncated_48 = (48, 48, vec![0xFFu8; 64]);

        let list = vec![
            make(16, 16),
            make(32, 32),
            truncated_48,
            make(64, 64),
            make(128, 128),
        ];
        let best = select_best_pixmap_entry(&list).expect("best pixmap");
        assert_eq!(
            (best.0, best.1),
            (64, 64),
            "must skip truncated 48x48 and pick smallest complete >= 48px"
        );

        let small_only = vec![make(16, 16), make(24, 24), make(32, 32)];
        let best_small = select_best_pixmap_entry(&small_only).expect("best small");
        assert_eq!(
            (best_small.0, best_small.1),
            (32, 32),
            "when all pixmaps are < 48px, must pick the largest"
        );
    }

    #[test]
    fn resolve_sni_icon_handles_theme_path_svg_svgz_xpm_fallback_and_dynamic_pixmap_updates() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let theme_dir = tmp.path().join("app-theme");
        let xdg_root = tmp.path().join("xdg-icons");
        let cache_dir = tmp.path().join("cache");
        std::fs::create_dir_all(&theme_dir).expect("mkdir theme_dir");
        std::fs::create_dir_all(xdg_root.join("hicolor/scalable/status")).expect("mkdir status");

        // 1. App-supplied IconThemePath with .svg icon takes precedence over system roots.
        let app_svg = theme_dir.join("discord-tray.svg");
        std::fs::write(
            &app_svg,
            br##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><circle cx="12" cy="12" r="10" fill="#5865F2"/></svg>"##,
        )
        .expect("write app svg");

        let resolved_svg = resolve_sni_icon(
            &SniIconInput {
                status: TrayStatus::Active,
                icon_name: Some("discord-tray"),
                icon_theme_path: Some(&format!("file://{}", theme_dir.display())),
                ..SniIconInput::default()
            },
            std::slice::from_ref(&xdg_root),
            &[],
            &cache_dir,
        );
        assert_eq!(
            resolved_svg.icon_path.as_deref(),
            Some(app_svg.to_string_lossy().as_ref())
        );
        assert!(!resolved_svg.is_symbolic);

        // 2. Symbolic .svgz icon is discovered and flagged as symbolic.
        let sym_svgz = xdg_root.join("hicolor/scalable/status/dropbox-symbolic.svgz");
        std::fs::write(&sym_svgz, b"\x1f\x8bplaceholder").expect("write svgz");
        let resolved_svgz = resolve_sni_icon(
            &SniIconInput {
                status: TrayStatus::Active,
                icon_name: Some("dropbox-symbolic"),
                ..SniIconInput::default()
            },
            std::slice::from_ref(&xdg_root),
            &[],
            &cache_dir,
        );
        assert_eq!(
            resolved_svgz.icon_path.as_deref(),
            Some(sym_svgz.to_string_lossy().as_ref())
        );
        assert!(resolved_svgz.is_symbolic);

        // 3. Undecodable .xpm icon is ignored so SNI IconPixmap fallback succeeds instead of
        //    producing a blank placeholder square.
        let legacy_xpm = xdg_root.join("hicolor/scalable/status/legacy-app.xpm");
        std::fs::write(&legacy_xpm, b"/* XPM */").expect("write xpm");
        let pixmap_v1 = vec![(2, 2, [0xFFu8, 0x10, 0x80, 0xF0].repeat(4))];
        let resolved_v1 = resolve_sni_icon(
            &SniIconInput {
                status: TrayStatus::Active,
                icon_name: Some("legacy-app"),
                icon_pixmaps: Some(&pixmap_v1),
                ..SniIconInput::default()
            },
            std::slice::from_ref(&xdg_root),
            &[],
            &cache_dir,
        );
        let path_v1 = resolved_v1
            .icon_path
            .clone()
            .expect("must fall back to cached IconPixmap PNG when only .xpm exists");
        assert!(
            path_v1.ends_with(".png"),
            "expected cached PNG, got {path_v1}"
        );
        assert!(Path::new(&path_v1).is_file());

        // 4. Dynamic IconPixmap update (e.g. unread badge) produces a new content-addressed path
        //    so downstream ScaledImagePool never serves stale cached pixels.
        let pixmap_v2 = vec![(2, 2, [0xFFu8, 0xF0, 0x20, 0x20].repeat(4))];
        let resolved_v2 = resolve_sni_icon(
            &SniIconInput {
                status: TrayStatus::Active,
                icon_name: Some("legacy-app"),
                icon_pixmaps: Some(&pixmap_v2),
                ..SniIconInput::default()
            },
            std::slice::from_ref(&xdg_root),
            &[],
            &cache_dir,
        );
        let path_v2 = resolved_v2
            .icon_path
            .clone()
            .expect("updated IconPixmap must cache");
        assert_ne!(
            path_v1, path_v2,
            "updated IconPixmap must invalidate cache with a distinct path"
        );
        let decoded_v2 = image::open(&path_v2).expect("decode v2").to_rgba8();
        assert_eq!(decoded_v2.get_pixel(0, 0).0, [0xF0, 0x20, 0x20, 0xFF]);

        // 5. NeedsAttention prefers AttentionIconPixmap over normal IconName.
        let att_pixmap = vec![(2, 2, [0xFFu8, 0xFF, 0xA0, 0x00].repeat(4))];
        let resolved_att = resolve_sni_icon(
            &SniIconInput {
                status: TrayStatus::NeedsAttention,
                icon_name: Some("discord-tray"),
                icon_theme_path: Some(&theme_dir.to_string_lossy()),
                attention_icon_pixmaps: Some(&att_pixmap),
                ..SniIconInput::default()
            },
            std::slice::from_ref(&xdg_root),
            &[],
            &cache_dir,
        );
        let att_path = resolved_att
            .icon_path
            .expect("attention pixmap must resolve");
        assert!(att_path.ends_with(".png"));
        assert_ne!(att_path, app_svg.to_string_lossy());
    }
}
