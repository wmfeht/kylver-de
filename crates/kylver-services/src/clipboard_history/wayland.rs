// SPDX-License-Identifier: MIT

use super::{
    ClipboardHistoryInner, MAX_IMAGE_BYTES, MAX_TEXT_BYTES, SUPPORTED_IMAGE_MIMES, ServiceError,
    WATCHER_RESTART_BACKOFF, WL_COPY_TIMEOUT, WL_PASTE_TIMEOUT, decode_clipboard_text,
    should_redact_clipboard_types,
};
use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, Mutex, atomic::Ordering};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug)]
pub(super) enum WatcherKind {
    Text,
    Image,
}

pub(super) fn run_watcher_loop(
    inner: Arc<ClipboardHistoryInner>,
    kind: WatcherKind,
    child_slot: Arc<Mutex<Option<Child>>>,
) {
    let mime_arg = match kind {
        WatcherKind::Text => "text",
        WatcherKind::Image => "image/png",
    };

    while inner.running.load(Ordering::Acquire) {
        let spawn_res = spawn_paste(
            &inner.wl_paste_program,
            &["--type", mime_arg, "--watch", "echo", "changed"],
        );
        let child = match spawn_res {
            Ok(c) => c,
            Err(err) => {
                tracing::debug!(
                    watcher = mime_arg,
                    error = %err,
                    "wl-paste watcher spawn failed; backing off"
                );
                if inner.stop_signal.wait_timeout(WATCHER_RESTART_BACKOFF) {
                    break;
                }
                continue;
            }
        };

        watch_child(&inner, kind, &child_slot, child);
        if !inner.running.load(Ordering::Acquire) {
            break;
        }
        if inner.stop_signal.wait_timeout(WATCHER_RESTART_BACKOFF) {
            break;
        }
    }
}

fn spawn_paste(program: &str, args: &[&str]) -> std::io::Result<Child> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env_remove("WAYLAND_SOCKET");
    crate::parent_death::configure_parent_death_signal(&mut cmd);
    cmd.spawn()
}

fn watch_child(
    inner: &ClipboardHistoryInner,
    kind: WatcherKind,
    child_slot: &Mutex<Option<Child>>,
    mut child: Child,
) {
    let stdout = child.stdout.take();
    *child_slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(child);

    if let Some(out) = stdout {
        read_changes(inner, kind, out);
    }

    if let Some(mut c) = child_slot
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .take()
    {
        let _ = c.kill();
        let _ = c.wait();
    }
}

fn read_changes(inner: &ClipboardHistoryInner, kind: WatcherKind, out: impl Read) {
    let mut reader = BufReader::new(out);
    let mut line = String::new();
    while inner.running.load(Ordering::Acquire) {
        line.clear();
        if !matches!(reader.read_line(&mut line), Ok(n) if n > 0) {
            break;
        }
        if inner.running.load(Ordering::Acquire) {
            capture_current_selection(inner, kind);
        }
    }
}

fn query_offered_types(wl_paste_program: &str) -> Option<Vec<String>> {
    let types_bytes = run_wl_paste_bounded(
        wl_paste_program,
        &["--list-types"],
        WL_PASTE_TIMEOUT,
        64 * 1024,
    )
    .ok()?;
    let types_str = String::from_utf8_lossy(&types_bytes);
    if should_redact_clipboard_types(&types_str) {
        return None;
    }
    Some(
        types_str
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect(),
    )
}

fn capture_current_selection(inner: &ClipboardHistoryInner, kind: WatcherKind) {
    let Some(offered) = query_offered_types(&inner.wl_paste_program) else {
        return;
    };

    match kind {
        WatcherKind::Text => capture_text(inner, &offered),
        WatcherKind::Image => capture_image(inner, &offered),
    }
}

// Check sensitivity again after reading: the selection can change during wl-paste.
fn read_selection(
    program: &str,
    args: &[&str],
    max_bytes: usize,
) -> Option<(Vec<u8>, Vec<String>)> {
    let raw = run_wl_paste_bounded(program, args, WL_PASTE_TIMEOUT, max_bytes).ok()?;
    let post_offered = query_offered_types(program)?;
    Some((raw, post_offered))
}

fn capture_text(inner: &ClipboardHistoryInner, offered: &[String]) {
    let has_text = offered
        .iter()
        .any(|m| m.starts_with("text/") || m == "UTF8_STRING" || m == "STRING");
    if !has_text {
        return;
    }
    if let Some((raw, post_offered)) = read_selection(
        &inner.wl_paste_program,
        &["--type", "text", "--no-newline"],
        MAX_TEXT_BYTES,
    ) {
        let text = decode_clipboard_text(&raw);
        let _ = inner.record_text(&text, &post_offered);
    }
}

fn capture_image(inner: &ClipboardHistoryInner, offered: &[String]) {
    let Some(&mime) = SUPPORTED_IMAGE_MIMES
        .iter()
        .find(|&&m| offered.iter().any(|o| o == m))
    else {
        return;
    };
    if let Some((raw, post_offered)) =
        read_selection(&inner.wl_paste_program, &["--type", mime], MAX_IMAGE_BYTES)
    {
        let _ = inner.record_image(mime, &raw, &post_offered);
    }
}

fn run_wl_paste_bounded(
    program: &str,
    args: &[&str],
    timeout: Duration,
    max_bytes: usize,
) -> Result<Vec<u8>, ServiceError> {
    let mut child = spawn_paste(program, args)?;

    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| ServiceError::Watch("wl-paste missing stdout pipe".to_owned()))?;

    let reader_handle = thread::spawn(move || -> std::io::Result<Vec<u8>> {
        let mut buf = Vec::new();
        let mut limited = (&mut stdout).take((max_bytes as u64).saturating_add(1));
        limited.read_to_end(&mut buf)?;
        Ok(buf)
    });

    let status = wait_bounded(&mut child, timeout)?;

    let bytes = reader_handle
        .join()
        .map_err(|_| ServiceError::Watch("wl-paste reader thread panicked".to_owned()))??;

    let Some(st) = status else {
        return Err(ServiceError::Watch("wl-paste timed out".to_owned()));
    };
    if !st.success() || bytes.len() > max_bytes {
        return Err(ServiceError::Watch(format!(
            "wl-paste exited unsuccessfully ({st})"
        )));
    }
    Ok(bytes)
}

fn wait_bounded(child: &mut Child, timeout: Duration) -> std::io::Result<Option<ExitStatus>> {
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break Some(st);
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        thread::sleep(Duration::from_millis(10));
    };
    Ok(status)
}

pub(super) fn run_wl_copy(
    program: &str,
    mime: Option<&str>,
    bytes: &[u8],
) -> Result<(), ServiceError> {
    run_wl_copy_bounded(copy_command(program, mime, None), bytes, WL_COPY_TIMEOUT)
}

pub(super) fn copy_command(
    program: &str,
    mime: Option<&str>,
    wayland_display: Option<&str>,
) -> Command {
    let mut cmd = Command::new(program);
    if let Some(m) = mime {
        cmd.args(["--type", m]);
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_remove("WAYLAND_SOCKET");
    if let Some(wd) = wayland_display.filter(|s| !s.is_empty()) {
        cmd.env("WAYLAND_DISPLAY", wd);
    }
    cmd
}

pub(super) fn run_wl_copy_bounded(
    mut cmd: Command,
    bytes: &[u8],
    timeout: Duration,
) -> Result<(), ServiceError> {
    let mut child = cmd.spawn()?;

    if let Some(mut stdin) = child.stdin.take() {
        let write_result = stdin.write_all(bytes).and_then(|()| stdin.flush());
        drop(stdin);
        if let Err(err) = write_result {
            let _ = child.kill();
            let _ = child.wait();
            return Err(err.into());
        }
    }

    let status = wait_bounded(&mut child, timeout)?;

    let Some(st) = status else {
        return Err(ServiceError::Watch("wl-copy timed out".to_owned()));
    };
    if !st.success() {
        return Err(ServiceError::Watch(format!("wl-copy failed ({st})")));
    }
    Ok(())
}
