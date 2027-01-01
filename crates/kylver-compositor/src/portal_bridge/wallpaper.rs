// SPDX-License-Identifier: MIT

use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{BufReader, Read},
    os::{fd::AsRawFd, unix::fs::OpenOptionsExt},
    path::{Component, Path},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
};

#[cfg(test)]
use std::sync::{Condvar, Mutex};

use image::{ImageFormat, ImageReader, Limits};
use kylver_protocol::wayland::server::{
    kylver_portal_bridge_manager_v1::WallpaperTarget,
    kylver_portal_wallpaper_request_v1::{ErrorCode, KylverPortalWallpaperRequestV1},
};
use kylver_tokens::{ThemeSnapshot, ThemeStore};
use smithay::reexports::wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, New, Resource, WEnum, backend::ClientId,
};
use tracing::{debug, warn};

use crate::state::KylverState;

pub const MAX_PORTAL_WALLPAPER_PATH_BYTES: usize = 4096;
pub const MAX_PORTAL_WALLPAPER_FILE_BYTES: u64 = 64 * 1024 * 1024;
pub const MAX_PORTAL_WALLPAPER_DIM: u32 = 16_384;
pub const MAX_PORTAL_WALLPAPER_ALLOC_BYTES: u64 = 256 * 1024 * 1024;
pub const MAX_CONCURRENT_WALLPAPER_REQUESTS: usize = 8;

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

enum WallpaperJobOutcome {
    Persisted {
        target: PortalWallpaperTarget,
        snapshot: Arc<ThemeSnapshot>,
    },
    InMemory {
        target: PortalWallpaperTarget,
        canonical_path: String,
    },
    Cancelled,
    Failed(WallpaperFailure),
}

struct WallpaperJob {
    job_seq: u64,
    app_id: String,
    raw_path: String,
    target: PortalWallpaperTarget,
    theme_store: ThemeStore,
    cancelled: Arc<AtomicBool>,
    #[cfg(test)]
    test_gate: Option<Arc<WorkerGate>>,
}

struct WallpaperJobDone {
    job_seq: u64,
    app_id: String,
    outcome: WallpaperJobOutcome,
}

#[derive(Debug)]
struct InFlightHandle {
    resource: KylverPortalWallpaperRequestV1,
    cancelled: Arc<AtomicBool>,
}

struct ActiveJobGuard(Arc<AtomicUsize>);

impl Drop for ActiveJobGuard {
    fn drop(&mut self) {
        let _ = self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct WorkerGate {
    state: Mutex<(bool, bool)>,
    cvar: Condvar,
}

#[cfg(test)]
impl WorkerGate {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn enter_and_wait(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.0 = true;
        self.cvar.notify_all();
        while !guard.1 {
            guard = self
                .cvar
                .wait(guard)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    pub(crate) fn wait_until_entered(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while !guard.0 {
            guard = self
                .cvar
                .wait(guard)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    pub(crate) fn release(&self) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.1 = true;
        self.cvar.notify_all();
    }
}

#[derive(Debug)]
pub(crate) struct PortalWallpaperJobs {
    next_seq: u64,
    last_applied_seq: u64,
    active_jobs: Arc<AtomicUsize>,
    in_flight: HashMap<u64, InFlightHandle>,
    job_tx: Option<mpsc::Sender<WallpaperJob>>,
    worker: Option<std::thread::JoinHandle<()>>,
    result_tx: mpsc::Sender<WallpaperJobDone>,
    result_rx: mpsc::Receiver<WallpaperJobDone>,
    #[cfg(test)]
    next_test_gate: Option<Arc<WorkerGate>>,
}

impl Default for PortalWallpaperJobs {
    fn default() -> Self {
        let (result_tx, result_rx) = mpsc::channel();
        Self {
            next_seq: 1,
            last_applied_seq: 0,
            active_jobs: Arc::new(AtomicUsize::new(0)),
            in_flight: HashMap::new(),
            job_tx: None,
            worker: None,
            result_tx,
            result_rx,
            #[cfg(test)]
            next_test_gate: None,
        }
    }
}

impl Drop for PortalWallpaperJobs {
    fn drop(&mut self) {
        for entry in self.in_flight.values() {
            entry.cancelled.store(true, Ordering::Release);
        }
        #[cfg(test)]
        if let Some(gate) = self.next_test_gate.take() {
            gate.release();
        }
        self.job_tx.take();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl PortalWallpaperJobs {
    #[must_use]
    pub(crate) fn has_in_flight(&self) -> bool {
        !self.in_flight.is_empty() || self.active_jobs.load(Ordering::Acquire) > 0
    }

    #[cfg(test)]
    pub(crate) fn set_next_job_gate(&mut self, gate: Arc<WorkerGate>) {
        self.next_test_gate = Some(gate);
    }

    #[cfg(test)]
    pub(crate) fn inject_completed_persisted_for_test(
        &mut self,
        job_seq: u64,
        app_id: String,
        target: PortalWallpaperTarget,
        snapshot: Arc<ThemeSnapshot>,
    ) {
        let _ = self.result_tx.send(WallpaperJobDone {
            job_seq,
            app_id,
            outcome: WallpaperJobOutcome::Persisted { target, snapshot },
        });
    }

    #[cfg(test)]
    pub(crate) fn active_job_count(&self) -> usize {
        self.active_jobs.load(Ordering::Acquire)
    }

    fn prune_dead(&mut self) {
        self.in_flight.retain(|_, entry| {
            if entry.resource.is_alive() {
                true
            } else {
                entry.cancelled.store(true, Ordering::Release);
                false
            }
        });
    }

    fn cancel_by_resource(&mut self, resource: &KylverPortalWallpaperRequestV1) {
        self.in_flight.retain(|_, entry| {
            if entry.resource.id() == resource.id() || !entry.resource.is_alive() {
                entry.cancelled.store(true, Ordering::Release);
                false
            } else {
                true
            }
        });
    }

    fn ensure_worker(&mut self) -> Result<&mpsc::Sender<WallpaperJob>, std::io::Error> {
        if self.job_tx.is_none() {
            let (job_tx, job_rx) = mpsc::channel();
            let result_tx = self.result_tx.clone();
            let active_jobs = Arc::clone(&self.active_jobs);
            let worker = std::thread::Builder::new()
                .name("kylver-portal-wp".to_owned())
                .spawn(move || worker_loop(job_rx, result_tx, active_jobs))?;
            self.job_tx = Some(job_tx);
            self.worker = Some(worker);
        }
        Ok(self.job_tx.as_ref().expect("worker sender initialized"))
    }
}

fn worker_loop(
    job_rx: mpsc::Receiver<WallpaperJob>,
    result_tx: mpsc::Sender<WallpaperJobDone>,
    active_jobs: Arc<AtomicUsize>,
) {
    while let Ok(job) = job_rx.recv() {
        let _active_guard = ActiveJobGuard(Arc::clone(&active_jobs));
        #[cfg(test)]
        if let Some(gate) = job.test_gate.as_ref() {
            gate.enter_and_wait();
        }
        let outcome = run_wallpaper_job(job.raw_path, job.target, job.theme_store, &job.cancelled);
        let _ = result_tx.send(WallpaperJobDone {
            job_seq: job.job_seq,
            app_id: job.app_id,
            outcome,
        });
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

fn resolve_open_fd_canonical_path(file: &File) -> Result<String, WallpaperFailure> {
    let fd_link = format!("/proc/self/fd/{}", file.as_raw_fd());
    let resolved = fs::read_link(&fd_link).map_err(|err| {
        WallpaperFailure::new(
            ErrorCode::InvalidPath,
            format!("failed to resolve opened wallpaper fd: {err}"),
        )
    })?;
    if resolved
        .as_os_str()
        .as_encoded_bytes()
        .ends_with(b" (deleted)")
    {
        return Err(WallpaperFailure::new(
            ErrorCode::InvalidPath,
            "wallpaper file was unlinked before validation completed",
        ));
    }
    let path_str = resolved.to_str().ok_or_else(|| {
        WallpaperFailure::new(ErrorCode::InvalidPath, "wallpaper path is not valid UTF-8")
    })?;
    if path_str.len() > MAX_PORTAL_WALLPAPER_PATH_BYTES || path_str.chars().any(char::is_control) {
        return Err(WallpaperFailure::new(
            ErrorCode::InvalidPath,
            "resolved wallpaper path exceeds limits or contains control characters",
        ));
    }
    Ok(path_str.to_owned())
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
    target: PortalWallpaperTarget,
) -> Result<String, WallpaperFailure> {
    let path = validate_path_syntax(raw_path)?;
    if !is_allowed_portal_extension(path) {
        return Err(WallpaperFailure::new(
            ErrorCode::UnsupportedFormat,
            "unsupported wallpaper file extension",
        ));
    }
    let (file, file_len) = open_regular_no_follow(path)?;
    let canonical = resolve_open_fd_canonical_path(&file)?;
    validate_image_header(file, file_len)?;
    let _ = target;
    Ok(canonical)
}

fn run_wallpaper_job(
    raw_path: String,
    target: PortalWallpaperTarget,
    theme_store: ThemeStore,
    cancelled: &AtomicBool,
) -> WallpaperJobOutcome {
    if cancelled.load(Ordering::Acquire) {
        return WallpaperJobOutcome::Cancelled;
    }
    let canonical_path = match validate_wallpaper_request(&raw_path, target) {
        Ok(path) => path,
        Err(err) => return WallpaperJobOutcome::Failed(err),
    };
    if theme_store.wallpaper_state_path().is_some() {
        let active_preset = theme_store.snapshot().active_preset.clone();
        let clear_theme_toml = matches!(
            target,
            PortalWallpaperTarget::Background | PortalWallpaperTarget::Both
        );
        if cancelled.load(Ordering::Acquire) {
            return WallpaperJobOutcome::Cancelled;
        }
        if let Err(err) =
            theme_store.persist_user_wallpaper_update(&active_preset, clear_theme_toml, |entry| {
                crate::state::apply_portal_wallpaper_target(entry, target, &canonical_path);
            })
        {
            warn!(wallpaper = %canonical_path, error = %err, "failed to persist portal wallpaper");
            return WallpaperJobOutcome::Failed(WallpaperFailure::new(
                ErrorCode::ApplyFailed,
                err.to_string(),
            ));
        }
        let snapshot = theme_store.reload();
        WallpaperJobOutcome::Persisted { target, snapshot }
    } else if cancelled.load(Ordering::Acquire) {
        WallpaperJobOutcome::Cancelled
    } else {
        WallpaperJobOutcome::InMemory {
            target,
            canonical_path,
        }
    }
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
    let Some(target) = PortalWallpaperTarget::from_wire(args.target) else {
        req_resource.failed(
            ErrorCode::InvalidTarget,
            "unknown wallpaper target value".to_owned(),
        );
        return;
    };
    let jobs = &mut state.portal_bridge.wallpaper_jobs;
    jobs.prune_dead();
    // Bound by live worker jobs rather than Wayland handle count so destroyed handles cannot bypass the cap.
    if jobs.active_jobs.load(Ordering::Acquire) >= MAX_CONCURRENT_WALLPAPER_REQUESTS {
        debug!(
            client_id = ?client.id(),
            app_id = %app_id,
            "rejected portal wallpaper request at concurrency limit"
        );
        req_resource.failed(
            ErrorCode::LimitExceeded,
            "maximum concurrent wallpaper requests reached".to_owned(),
        );
        return;
    }

    if let Err(err) = jobs.ensure_worker() {
        warn!(client_id = ?client.id(), app_id = %app_id, error = %err, "failed to spawn wallpaper validation worker");
        if req_resource.is_alive() {
            req_resource.failed(
                ErrorCode::ApplyFailed,
                "failed to spawn wallpaper worker thread".to_owned(),
            );
        }
        return;
    }

    let Some(job_seq) = jobs.next_seq.checked_add(1).map(|next| {
        let cur = jobs.next_seq;
        jobs.next_seq = next;
        cur
    }) else {
        req_resource.failed(
            ErrorCode::LimitExceeded,
            "wallpaper request sequence exhausted".to_owned(),
        );
        return;
    };
    let cancelled = Arc::new(AtomicBool::new(false));
    #[cfg(test)]
    let test_gate = jobs.next_test_gate.take();
    jobs.active_jobs.fetch_add(1, Ordering::AcqRel);
    jobs.in_flight.insert(
        job_seq,
        InFlightHandle {
            resource: req_resource.clone(),
            cancelled: Arc::clone(&cancelled),
        },
    );

    let job = WallpaperJob {
        job_seq,
        app_id: app_id.clone(),
        raw_path: args.path,
        target,
        theme_store: state.theme_store.clone(),
        cancelled,
        #[cfg(test)]
        test_gate,
    };
    let send_res = jobs
        .job_tx
        .as_ref()
        .expect("worker sender initialized")
        .send(job);
    if send_res.is_err() {
        let _ = jobs.in_flight.remove(&job_seq);
        let _ = jobs.active_jobs.fetch_sub(1, Ordering::AcqRel);
        jobs.job_tx = None;
        jobs.worker = None;
        warn!(client_id = ?client.id(), app_id = %app_id, "wallpaper validation worker exited unexpectedly");
        if req_resource.is_alive() {
            req_resource.failed(
                ErrorCode::ApplyFailed,
                "wallpaper worker thread unavailable".to_owned(),
            );
        }
    }
}

pub(crate) fn poll_completed_wallpaper_jobs(state: &mut KylverState) -> bool {
    let mut completed = Vec::new();
    while let Ok(done) = state.portal_bridge.wallpaper_jobs.result_rx.try_recv() {
        completed.push(done);
    }
    let mut changed = false;
    for done in completed {
        let req_entry = state
            .portal_bridge
            .wallpaper_jobs
            .in_flight
            .remove(&done.job_seq);
        match done.outcome {
            WallpaperJobOutcome::Persisted { target, snapshot } => {
                // Keep compositor state synced with what was written even if the handle was destroyed post-persist.
                if done.job_seq > state.portal_bridge.wallpaper_jobs.last_applied_seq {
                    state.portal_bridge.wallpaper_jobs.last_applied_seq = done.job_seq;
                    let _ = state.finish_portal_wallpaper_snapshot(snapshot);
                    changed = true;
                }
                if let Some(entry) = req_entry
                    && entry.resource.is_alive()
                {
                    debug!(app_id = %done.app_id, target = target.as_str(), "applied portal wallpaper request");
                    entry.resource.done();
                }
            }
            WallpaperJobOutcome::InMemory {
                target,
                canonical_path,
            } => {
                if let Some(entry) = req_entry
                    && entry.resource.is_alive()
                {
                    if done.job_seq > state.portal_bridge.wallpaper_jobs.last_applied_seq {
                        state.portal_bridge.wallpaper_jobs.last_applied_seq = done.job_seq;
                        state.apply_in_memory_portal_wallpaper(canonical_path, target);
                        changed = true;
                    }
                    debug!(app_id = %done.app_id, target = target.as_str(), "applied in-memory portal wallpaper request");
                    entry.resource.done();
                }
            }
            WallpaperJobOutcome::Cancelled => {
                debug!(app_id = %done.app_id, job_seq = done.job_seq, "skipped cancelled portal wallpaper request");
            }
            WallpaperJobOutcome::Failed(err) => {
                if let Some(entry) = req_entry
                    && entry.resource.is_alive()
                {
                    debug!(
                        app_id = %done.app_id,
                        code = ?err.code,
                        error = %err.message,
                        "rejected portal wallpaper request"
                    );
                    entry.resource.failed(err.code, err.message);
                }
            }
        }
    }
    changed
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
        state: &mut Self,
        _client_id: ClientId,
        resource: &KylverPortalWallpaperRequestV1,
        _data: &(),
    ) {
        state
            .portal_bridge
            .wallpaper_jobs
            .cancel_by_resource(resource);
    }
}
