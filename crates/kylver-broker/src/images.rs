// SPDX-License-Identifier: MIT

use std::collections::VecDeque;
use std::ffi::CString;
use std::fmt::Write as _;
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::OwnedFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use base64::prelude::*;
use kylver_protocol::automation::{
    Delivery, ErrorCode, ImageDescriptor, ImageSource, MAX_INLINE_PNG_BYTES, MAX_REPLY_BYTES,
    Reply, command::ImageRead,
};
use rustix::fs::{AtFlags, Dir, FileType, Mode, OFlags, fstat, open, openat, statat, unlinkat};
use rustix::io::Errno;
use rustix::process::geteuid;
use serde_json::{Value, json};

#[cfg(test)]
mod tests;

pub const EXPORT_LEASE: Duration = Duration::from_secs(30);
pub const MAX_HANDLES: usize = 4;
pub const MAX_EXPORTS: usize = 4;
const REPLY_ENVELOPE_RESERVE: usize = 800;
const MAX_CREATE_ATTEMPTS: usize = 4;
const MAX_SWEEP_DEPTH: usize = 4;

#[derive(Debug, PartialEq, Eq)]
pub enum ImageError {
    Code(ErrorCode),
    Size { bytes: usize, limit: usize },
}

impl From<ErrorCode> for ImageError {
    fn from(code: ErrorCode) -> Self {
        Self::Code(code)
    }
}

impl ImageError {
    pub fn into_reply(self, id: Value) -> Reply {
        match self {
            Self::Code(code) => Reply::failure(id, code, "image delivery refused"),
            Self::Size { bytes, limit } => {
                let mut reply = Reply::failure(id, ErrorCode::ImageTooLarge, "image too large");
                if let Some(error) = &mut reply.error {
                    error.details.insert("bytes".into(), bytes.into());
                    error.details.insert("limit".into(), limit.into());
                }
                reply
            }
        }
    }
}

pub struct DeliveryRequest<'a> {
    pub mode: Delivery,
    pub capture_id: &'a str,
    pub png: Vec<u8>,
    pub now: Instant,
    pub deadline: Instant,
}

#[derive(Clone, Copy, Debug)]
pub struct ReadContext {
    pub now: Instant,
    pub alive: bool,
}

struct Handle {
    id: String,
    png: Vec<u8>,
    expires_at: Instant,
}

struct Export {
    dir: Option<OwnedFd>,
    name: String,
    expires_at: Instant,
}

impl Drop for Export {
    fn drop(&mut self) {
        if let Some(dir) = self.dir.take() {
            unlink_entry(&dir, &self.name);
        }
    }
}

struct StagedFile {
    dir: Option<OwnedFd>,
    name: String,
    file: Option<File>,
}

impl StagedFile {
    fn disarm(mut self, expires_at: Instant) -> Export {
        drop(self.file.take());
        Export {
            dir: self.dir.take(),
            name: std::mem::take(&mut self.name),
            expires_at,
        }
    }
}

impl Drop for StagedFile {
    fn drop(&mut self) {
        drop(self.file.take());
        if let Some(dir) = self.dir.take() {
            unlink_entry(&dir, &self.name);
        }
    }
}

#[derive(Default)]
pub struct ImageStore {
    handles: VecDeque<Handle>,
    exports: Vec<Export>,
    export_dir: Option<PathBuf>,
}

impl Drop for ImageStore {
    fn drop(&mut self) {
        self.purge();
    }
}

impl ImageStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_export_dir(export_dir: PathBuf) -> Self {
        Self {
            handles: VecDeque::new(),
            exports: Vec::new(),
            export_dir: Some(export_dir),
        }
    }

    pub fn handle_count(&self) -> usize {
        self.handles.len()
    }

    pub fn export_count(&self) -> usize {
        self.exports.len()
    }

    pub fn supports_file(&self) -> bool {
        self.export_dir
            .as_deref()
            .is_some_and(|dir| open_verified_dir(dir).is_ok())
    }

    pub fn prune_expired(&mut self, now: Instant) {
        self.handles.retain(|handle| now < handle.expires_at);
        self.exports.retain(|export| now < export.expires_at);
    }

    pub fn purge(&mut self) {
        self.handles.clear();
        self.exports.clear();
    }

    pub fn deliver(
        &mut self,
        request: DeliveryRequest<'_>,
        mut authorize: impl FnMut() -> Result<(), ErrorCode>,
        build_result: impl FnOnce(ImageDescriptor) -> Result<Value, ErrorCode>,
    ) -> Result<Value, ImageError> {
        if request.now >= request.deadline {
            self.purge();
            return Err(ImageError::Code(ErrorCode::Revoked));
        }
        self.prune_expired(request.now);
        self.check_authority(&mut authorize)?;
        match request.mode {
            Delivery::Inline => self.deliver_inline(request, authorize, build_result),
            Delivery::Handle => self.deliver_handle(request, authorize, build_result),
            Delivery::File => self.deliver_file(request, authorize, build_result),
        }
    }

    pub fn read(
        &mut self,
        request: &ImageRead,
        context: ReadContext,
        mut authorize: impl FnMut() -> Result<(), ErrorCode>,
    ) -> Result<Value, ErrorCode> {
        if !context.alive {
            self.purge();
            return Err(ErrorCode::Revoked);
        }
        self.prune_expired(context.now);
        if let Err(code) = authorize() {
            if matches!(code, ErrorCode::Denied | ErrorCode::Revoked) {
                self.purge();
            }
            return Err(code);
        }
        let handle = self
            .handles
            .iter()
            .find(|handle| handle.id == request.handle)
            .ok_or(ErrorCode::StaleCapture)?;
        let size = request.max_bytes.unwrap_or(MAX_INLINE_PNG_BYTES);
        let end = read_end(request.offset, size, handle.png.len())?;
        Ok(json!({
            "encoding": "base64",
            "data": BASE64_STANDARD.encode(&handle.png[request.offset..end]),
            "offset": request.offset,
            "bytes": end - request.offset,
            "next_offset": (end < handle.png.len()).then_some(end),
        }))
    }

    fn check_authority(
        &mut self,
        authorize: &mut impl FnMut() -> Result<(), ErrorCode>,
    ) -> Result<(), ImageError> {
        if let Err(code) = authorize() {
            if matches!(code, ErrorCode::Denied | ErrorCode::Revoked) {
                self.purge();
            }
            return Err(ImageError::Code(code));
        }
        Ok(())
    }

    fn deliver_inline(
        &mut self,
        request: DeliveryRequest<'_>,
        mut authorize: impl FnMut() -> Result<(), ErrorCode>,
        build_result: impl FnOnce(ImageDescriptor) -> Result<Value, ErrorCode>,
    ) -> Result<Value, ImageError> {
        let source = encode_inline(&request.png)?;
        let result = build_checked(request.png.len(), source, build_result)?;
        self.check_authority(&mut authorize)?;
        Ok(result)
    }

    fn deliver_handle(
        &mut self,
        request: DeliveryRequest<'_>,
        mut authorize: impl FnMut() -> Result<(), ErrorCode>,
        build_result: impl FnOnce(ImageDescriptor) -> Result<Value, ErrorCode>,
    ) -> Result<Value, ImageError> {
        let id = format!("p{}", request.capture_id);
        let source = ImageSource::Handle { handle: id.clone() };
        let result = build_checked(request.png.len(), source, build_result)?;
        self.check_authority(&mut authorize)?;
        let (expires_at, _) = lease_expiry(request.now, request.deadline);
        self.handles.retain(|h| h.id != id);
        if self.handles.len() >= MAX_HANDLES {
            self.handles.pop_front();
        }
        self.handles.push_back(Handle {
            id,
            png: request.png,
            expires_at,
        });
        Ok(result)
    }

    fn deliver_file(
        &mut self,
        request: DeliveryRequest<'_>,
        mut authorize: impl FnMut() -> Result<(), ErrorCode>,
        build_result: impl FnOnce(ImageDescriptor) -> Result<Value, ErrorCode>,
    ) -> Result<Value, ImageError> {
        if self.exports.len() >= MAX_EXPORTS {
            return Err(ImageError::Code(ErrorCode::Unavailable));
        }
        let export_dir = self
            .export_dir
            .as_deref()
            .ok_or(ImageError::Code(ErrorCode::Unavailable))?;
        export_dir
            .to_str()
            .ok_or(ImageError::Code(ErrorCode::Unavailable))?;
        let (expires_at, expires_in_s) = lease_expiry(request.now, request.deadline);
        let staged = stage_export(export_dir, &request.png)?;
        let path = export_dir
            .join(&staged.name)
            .to_str()
            .ok_or(ImageError::Code(ErrorCode::Unavailable))?
            .to_owned();
        let source = ImageSource::File { path, expires_in_s };
        let result = build_checked(request.png.len(), source, build_result)?;
        self.check_authority(&mut authorize)?;
        self.exports.push(staged.disarm(expires_at));
        Ok(result)
    }
}

pub fn sweep_stale_exports(root: &Path) -> Result<usize, ErrorCode> {
    if !root.is_absolute() {
        return Err(ErrorCode::Unavailable);
    }
    let fd = match open(
        root,
        OFlags::DIRECTORY | OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(Errno::NOENT) => return Ok(0),
        Err(_) => return Err(ErrorCode::Unavailable),
    };
    verify_dir_fd(&fd)?;
    sweep_dir(&fd, 0)
}

fn sweep_dir(dir_fd: &OwnedFd, depth: usize) -> Result<usize, ErrorCode> {
    if depth > MAX_SWEEP_DEPTH {
        return Err(ErrorCode::Unavailable);
    }
    let names = read_entry_names(dir_fd)?;
    let my_uid = geteuid().as_raw();
    let mut removed = 0;
    for name in names {
        removed += sweep_entry(dir_fd, &name, my_uid, depth)?;
    }
    Ok(removed)
}

fn read_entry_names(dir_fd: &OwnedFd) -> Result<Vec<CString>, ErrorCode> {
    let dir = Dir::read_from(dir_fd).map_err(|_| ErrorCode::Unavailable)?;
    let mut names = Vec::new();
    for entry in dir {
        let entry = entry.map_err(|_| ErrorCode::Unavailable)?;
        let bytes = entry.file_name().to_bytes();
        if bytes != b"." && bytes != b".." {
            names.push(entry.file_name().to_owned());
        }
    }
    Ok(names)
}

fn sweep_entry(
    dir_fd: &OwnedFd,
    name: &CString,
    my_uid: u32,
    depth: usize,
) -> Result<usize, ErrorCode> {
    let stat = match statat(dir_fd, name.as_c_str(), AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) => stat,
        Err(Errno::NOENT) => return Ok(0),
        Err(_) => return Err(ErrorCode::Unavailable),
    };
    let kind = FileType::from_raw_mode(stat.st_mode);
    if kind.is_dir() {
        if stat.st_uid != my_uid {
            return Err(ErrorCode::Unavailable);
        }
        let child = match openat(
            dir_fd,
            name.as_c_str(),
            OFlags::DIRECTORY | OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(Errno::NOENT) => return Ok(0),
            Err(_) => return Err(ErrorCode::Unavailable),
        };
        verify_dir_fd(&child)?;
        let nested = sweep_dir(&child, depth + 1)?;
        drop(child);
        match unlinkat(dir_fd, name.as_c_str(), AtFlags::REMOVEDIR) {
            Ok(()) => Ok(nested + 1),
            Err(Errno::NOENT) => Ok(nested),
            Err(_) => Err(ErrorCode::Unavailable),
        }
    } else {
        match unlinkat(dir_fd, name.as_c_str(), AtFlags::empty()) {
            Ok(()) => Ok(1),
            Err(Errno::NOENT) => Ok(0),
            Err(_) => Err(ErrorCode::Unavailable),
        }
    }
}

fn encode_inline(png: &[u8]) -> Result<ImageSource, ImageError> {
    if png.len() > MAX_INLINE_PNG_BYTES {
        return Err(ImageError::Size {
            bytes: png.len(),
            limit: MAX_INLINE_PNG_BYTES,
        });
    }
    Ok(ImageSource::Inline {
        encoding: "base64".into(),
        data: BASE64_STANDARD.encode(png),
    })
}

fn build_checked(
    bytes: usize,
    source: ImageSource,
    build_result: impl FnOnce(ImageDescriptor) -> Result<Value, ErrorCode>,
) -> Result<Value, ImageError> {
    let result = build_result(ImageDescriptor {
        mime: "image/png".to_owned(),
        bytes,
        source,
    })?;
    check_reply_size(&result)?;
    Ok(result)
}

fn check_reply_size(result: &Value) -> Result<(), ImageError> {
    // Reserve the largest escaped request ID, reply envelope, and trailing newline.
    let bytes = serde_json::to_vec(result)
        .map_err(|_| ErrorCode::Internal)?
        .len()
        + REPLY_ENVELOPE_RESERVE;
    if bytes > MAX_REPLY_BYTES {
        return Err(ImageError::Size {
            bytes,
            limit: MAX_REPLY_BYTES,
        });
    }
    Ok(())
}

fn lease_expiry(now: Instant, deadline: Instant) -> (Instant, u64) {
    let expires_at = (now + EXPORT_LEASE).min(deadline);
    let secs = expires_at.saturating_duration_since(now).as_secs().max(1);
    (expires_at, secs)
}

fn open_verified_dir(path: &Path) -> Result<OwnedFd, ErrorCode> {
    if !path.is_absolute() {
        return Err(ErrorCode::Unavailable);
    }
    let fd = open(
        path,
        OFlags::DIRECTORY | OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )
    .map_err(|_| ErrorCode::Unavailable)?;
    verify_dir_fd(&fd)?;
    Ok(fd)
}

fn verify_dir_fd(fd: &OwnedFd) -> Result<(), ErrorCode> {
    let stat = fstat(fd).map_err(|_| ErrorCode::Unavailable)?;
    check_dir_stat(
        FileType::from_raw_mode(stat.st_mode).is_dir(),
        stat.st_uid,
        geteuid().as_raw(),
        stat.st_mode,
    )
}

fn read_end(offset: usize, size: usize, total: usize) -> Result<usize, ErrorCode> {
    if size == 0 {
        return Err(ErrorCode::InvalidArgument);
    }
    if size > MAX_INLINE_PNG_BYTES {
        return Err(ErrorCode::InvalidArgument);
    }
    if offset > total {
        return Err(ErrorCode::InvalidArgument);
    }
    Ok(offset.saturating_add(size).min(total))
}

fn check_dir_stat(is_dir: bool, uid: u32, expected_uid: u32, mode: u32) -> Result<(), ErrorCode> {
    if !is_dir {
        return Err(ErrorCode::Unavailable);
    }
    if uid != expected_uid {
        return Err(ErrorCode::Unavailable);
    }
    if mode & 0o777 != 0o700 {
        return Err(ErrorCode::Unavailable);
    }
    Ok(())
}

fn check_file_meta(meta: &std::fs::Metadata, expected_uid: u32) -> Result<(), ErrorCode> {
    if !meta.is_file() {
        return Err(ErrorCode::Unavailable);
    }
    if meta.uid() != expected_uid {
        return Err(ErrorCode::Unavailable);
    }
    if meta.mode() & 0o777 != 0o600 {
        return Err(ErrorCode::Unavailable);
    }
    if meta.nlink() != 1 {
        return Err(ErrorCode::Unavailable);
    }
    Ok(())
}

fn stage_export(export_dir: &Path, png: &[u8]) -> Result<StagedFile, ErrorCode> {
    let dir = open_verified_dir(export_dir)?;
    let (name, file) = create_exclusive_file(&dir)?;
    let mut staged = StagedFile {
        dir: Some(dir),
        name,
        file: Some(file),
    };
    let Some(file) = staged.file.as_mut() else {
        return Err(ErrorCode::Unavailable);
    };
    let meta = file.metadata().map_err(|_| ErrorCode::Unavailable)?;
    check_file_meta(&meta, geteuid().as_raw())?;
    write_and_verify(file, png)?;
    Ok(staged)
}

fn create_exclusive_file(dir: &OwnedFd) -> Result<(String, File), ErrorCode> {
    let flags = OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    for _ in 0..MAX_CREATE_ATTEMPTS {
        let name = random_filename()?;
        match openat(dir, name.as_str(), flags, Mode::RUSR | Mode::WUSR) {
            Ok(fd) => return Ok((name, File::from(fd))),
            Err(Errno::EXIST) => continue,
            Err(_) => return Err(ErrorCode::Unavailable),
        }
    }
    Err(ErrorCode::Unavailable)
}

fn write_and_verify(file: &mut File, png: &[u8]) -> Result<(), ErrorCode> {
    file.write_all(png).map_err(|_| ErrorCode::Unavailable)?;
    file.flush().map_err(|_| ErrorCode::Unavailable)?;
    let meta = file.metadata().map_err(|_| ErrorCode::Unavailable)?;
    let expected = u64::try_from(png.len()).map_err(|_| ErrorCode::Unavailable)?;
    if meta.len() != expected {
        return Err(ErrorCode::Unavailable);
    }
    Ok(())
}

fn random_filename() -> Result<String, ErrorCode> {
    let mut bytes = [0u8; 16];
    File::open("/dev/urandom")
        .and_then(|mut urandom| urandom.read_exact(&mut bytes))
        .map_err(|_| ErrorCode::Unavailable)?;
    let mut name = String::with_capacity(36);
    for byte in bytes {
        let _ = write!(name, "{byte:02x}");
    }
    name.push_str(".png");
    Ok(name)
}

fn unlink_entry(dir: &OwnedFd, name: &str) {
    let _ = unlinkat(dir, name, AtFlags::empty());
}
