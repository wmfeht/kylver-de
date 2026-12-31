// SPDX-License-Identifier: MIT

use std::{
    fs::{self, File, OpenOptions},
    io::{BufReader, Read},
    os::unix::fs::OpenOptionsExt,
    path::{Component, Path},
};

use image::{ImageFormat, ImageReader, Limits};
use kylver_protocol::wayland::server::{
    kylver_portal_bridge_manager_v1::WallpaperTarget,
    kylver_portal_wallpaper_request_v1::{ErrorCode, KylverPortalWallpaperRequestV1},
};
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, New, Resource, WEnum, backend::ClientId,
};
use tracing::debug;

use crate::state::KylverState;

pub const MAX_PORTAL_WALLPAPER_PATH_BYTES: usize = 4096;
pub const MAX_PORTAL_WALLPAPER_FILE_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_PORTAL_WALLPAPER_DIM: u32 = 16_384;
pub const MAX_PORTAL_WALLPAPER_ALLOC_BYTES: u64 = 256 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PortalWallpaperTarget {
    Background,
    Lockscreen,
    Both,
}

impl PortalWallpaperTarget {
    #[must_use]
    pub const fn from_wire(target: WEnum<WallpaperTarget>) -> Option<Self> {
        match target {
            WEnum::Value(WallpaperTarget::Background) => Some(Self::Background),
            WEnum::Value(WallpaperTarget::Lockscreen) => Some(Self::Lockscreen),
            WEnum::Value(WallpaperTarget::Both) => Some(Self::Both),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Background => "background",
            Self::Lockscreen => "lockscreen",
            Self::Both => "both",
        }
    }
}

struct WallpaperFailure {
    code: ErrorCode,
    message: String,
}

impl WallpaperFailure {
    fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

fn validate_path_syntax(raw: &str) -> Result<&Path, WallpaperFailure> {
    if raw.is_empty() || raw.len() > MAX_PORTAL_WALLPAPER_PATH_BYTES {
        return Err(WallpaperFailure::new(
            ErrorCode::InvalidPath,
            "wallpaper path must be non-empty and within length limits",
        ));
    }
    if raw.chars().any(char::is_control) {
        return Err(WallpaperFailure::new(
            ErrorCode::InvalidPath,
            "wallpaper path must not contain control characters",
        ));
    }
    let path = Path::new(raw);
    if !path.is_absolute() {
        return Err(WallpaperFailure::new(
            ErrorCode::InvalidPath,
            "wallpaper path must be absolute",
        ));
    }
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(WallpaperFailure::new(
            ErrorCode::InvalidPath,
            "wallpaper path must not contain parent traversal components",
        ));
    }
    Ok(path)
}

fn is_allowed_portal_extension(path: &Path) -> bool {
    let Some(ext) = path.extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "bmp" | "gif"
    )
}

fn is_allowed_portal_format(format: ImageFormat) -> bool {
    matches!(
        format,
        ImageFormat::Png
            | ImageFormat::Jpeg
            | ImageFormat::WebP
            | ImageFormat::Bmp
            | ImageFormat::Gif
    )
}

fn open_regular_no_follow(path: &Path) -> Result<(File, u64), WallpaperFailure> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .map_err(|err| {
            let detail = if err.raw_os_error() == Some(libc::ELOOP) {
                "refusing symlink wallpaper path".to_owned()
            } else {
                format!("failed to open wallpaper file: {err}")
            };
            WallpaperFailure::new(ErrorCode::InvalidPath, detail)
        })?;
    let meta = file.metadata().map_err(|err| {
        WallpaperFailure::new(
            ErrorCode::InvalidPath,
            format!("failed to stat wallpaper file: {err}"),
        )
    })?;
    if !meta.file_type().is_file() {
        return Err(WallpaperFailure::new(
            ErrorCode::InvalidPath,
            "wallpaper path must refer to a regular file",
        ));
    }
    let len = meta.len();
    if len == 0 {
        return Err(WallpaperFailure::new(
            ErrorCode::UnsupportedFormat,
            "wallpaper file is empty",
        ));
    }
    if len > MAX_PORTAL_WALLPAPER_FILE_BYTES {
        return Err(WallpaperFailure::new(
            ErrorCode::FileTooLarge,
            format!("wallpaper file exceeds {MAX_PORTAL_WALLPAPER_FILE_BYTES} byte limit"),
        ));
    }
    Ok((file, len))
}

fn validate_image_header(file: File, file_len: u64) -> Result<(), WallpaperFailure> {
    let bounded = file.take(file_len.min(MAX_PORTAL_WALLPAPER_FILE_BYTES));
    let mut reader = ImageReader::new(BufReader::new(bounded))
        .with_guessed_format()
        .map_err(|err| {
            WallpaperFailure::new(
                ErrorCode::UnsupportedFormat,
                format!("failed to detect wallpaper image format: {err}"),
            )
        })?;
    let Some(format) = reader.format() else {
        return Err(WallpaperFailure::new(
            ErrorCode::UnsupportedFormat,
            "unrecognized wallpaper image format",
        ));
    };
    if !is_allowed_portal_format(format) {
        return Err(WallpaperFailure::new(
            ErrorCode::UnsupportedFormat,
            format!("unsupported wallpaper image format: {format:?}"),
        ));
    }
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_PORTAL_WALLPAPER_DIM);
    limits.max_image_height = Some(MAX_PORTAL_WALLPAPER_DIM);
    limits.max_alloc = Some(MAX_PORTAL_WALLPAPER_ALLOC_BYTES);
    reader.limits(limits);
    let (width, height) = reader.into_dimensions().map_err(|err| {
        WallpaperFailure::new(
            ErrorCode::UnsupportedFormat,
            format!("invalid wallpaper image header: {err}"),
        )
    })?;
    if !(1..=MAX_PORTAL_WALLPAPER_DIM).contains(&width)
        || !(1..=MAX_PORTAL_WALLPAPER_DIM).contains(&height)
    {
        return Err(WallpaperFailure::new(
            ErrorCode::UnsupportedFormat,
            format!("wallpaper dimensions out of bounds: {width}x{height}"),
        ));
    }
    let decoded_bytes = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or_else(|| {
            WallpaperFailure::new(
                ErrorCode::UnsupportedFormat,
                "wallpaper image dimensions overflow allocation bounds",
            )
        })?;
    if decoded_bytes > MAX_PORTAL_WALLPAPER_ALLOC_BYTES {
        return Err(WallpaperFailure::new(
            ErrorCode::UnsupportedFormat,
            format!("wallpaper dimensions {width}x{height} exceed memory budget"),
        ));
    }
    Ok(())
}

fn validate_wallpaper_request(
    raw_path: &str,
    raw_target: WEnum<WallpaperTarget>,
) -> Result<(String, PortalWallpaperTarget), WallpaperFailure> {
    let target = PortalWallpaperTarget::from_wire(raw_target).ok_or_else(|| {
        WallpaperFailure::new(ErrorCode::InvalidTarget, "unknown wallpaper target value")
    })?;
    let path = validate_path_syntax(raw_path)?;
    if !is_allowed_portal_extension(path) {
        return Err(WallpaperFailure::new(
            ErrorCode::UnsupportedFormat,
            "unsupported wallpaper file extension",
        ));
    }
    let (file, file_len) = open_regular_no_follow(path)?;
    validate_image_header(file, file_len)?;
    let canonical = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    Ok((canonical.to_string_lossy().into_owned(), target))
}

pub(super) struct SetWallpaperArgs {
    pub(super) app_id: String,
    pub(super) path: String,
    pub(super) target: WEnum<WallpaperTarget>,
}

pub(super) fn handle_set_wallpaper(
    state: &mut KylverState,
    client: &Client,
    id: New<KylverPortalWallpaperRequestV1>,
    args: SetWallpaperArgs,
    data_init: &mut DataInit<'_, KylverState>,
) {
    let req_resource = data_init.init(id, ());
    let app_id = super::truncate_utf8(&args.app_id, super::MAX_PORTAL_INHIBIT_TEXT_BYTES);
    let outcome =
        validate_wallpaper_request(&args.path, args.target).and_then(|(canonical_path, target)| {
            state
                .set_validated_wallpaper_target(canonical_path, target)
                .map(|_| target)
                .map_err(|err| WallpaperFailure::new(ErrorCode::ApplyFailed, err))
        });
    if !req_resource.is_alive() {
        return;
    }
    match outcome {
        Ok(target) => {
            debug!(
                client_id = ?client.id(),
                app_id = %app_id,
                target = target.as_str(),
                "applied portal wallpaper request"
            );
            req_resource.done();
        }
        Err(err) => {
            debug!(
                client_id = ?client.id(),
                app_id = %app_id,
                code = ?err.code,
                error = %err.message,
                "rejected portal wallpaper request"
            );
            req_resource.failed(err.code, err.message);
        }
    }
}

impl Dispatch<KylverPortalWallpaperRequestV1, ()> for KylverState {
    fn request(
        _state: &mut Self,
        _client: &Client,
        _resource: &KylverPortalWallpaperRequestV1,
        _request: kylver_protocol::wayland::server::kylver_portal_wallpaper_request_v1::Request,
        _data: &(),
        _dhandle: &DisplayHandle,
        _data_init: &mut DataInit<'_, Self>,
    ) {
    }

    fn destroyed(
        _state: &mut Self,
        _client_id: ClientId,
        _resource: &KylverPortalWallpaperRequestV1,
        _data: &(),
    ) {
    }
}
