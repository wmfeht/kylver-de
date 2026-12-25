// SPDX-License-Identifier: MIT

use std::env;
use std::fs::{DirBuilder, File};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use kylver_protocol::automation::{ErrorCode, Limits, Operation, Reply, Status};
use rustix::fs::{AtFlags, Mode, OFlags, open, openat, unlinkat};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[cfg(test)]
mod tests;

const FILE: &str = "journal.jsonl";
const LIMIT: u64 = 1 << 20;
static NEXT_CALL: AtomicU64 = AtomicU64::new(1);

#[derive(Serialize)]
struct Entry {
    at_ms: u128,
    call: u64,
    kind: &'static str,
    op: Operation,
    outcome: Option<Status>,
    dry_run: bool,
    completed_steps: Option<usize>,
    reason: Option<ErrorCode>,
}

fn state_root() -> Result<PathBuf> {
    let root = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state")))
        .context("missing state directory")?;
    ensure!(root.is_absolute(), "expected absolute state directory");
    Ok(root)
}

fn open_directory(root: &Path) -> Result<File> {
    ensure!(root.is_absolute(), "expected absolute state directory");
    let path = root.join("kylver-broker");
    DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(&path)?;
    let dir = File::from(open(
        &path,
        OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW,
        Mode::empty(),
    )?);
    check_metadata(&dir.metadata()?, 0o700)?;
    dir.try_lock()?;
    Ok(dir)
}

fn check_metadata(meta: &std::fs::Metadata, mode: u32) -> Result<()> {
    ensure!(
        meta.uid() == rustix::process::geteuid().as_raw() && meta.mode() & 0o777 == mode,
        "expected private journal"
    );
    Ok(())
}

fn clear_in(root: &Path) -> Result<()> {
    let dir = open_directory(root)?;
    match unlinkat(dir, FILE, AtFlags::empty()) {
        Ok(()) | Err(rustix::io::Errno::NOENT) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

pub fn clear() -> Result<()> {
    clear_in(&state_root()?)
}

fn append(dir: &File, line: &[u8]) -> Result<()> {
    let flags = OFlags::WRONLY
        | OFlags::APPEND
        | OFlags::CREATE
        | OFlags::CLOEXEC
        | OFlags::NONBLOCK
        | OFlags::NOFOLLOW;
    let mut file = File::from(openat(dir, FILE, flags, Mode::RUSR | Mode::WUSR)?);
    let meta = file.metadata()?;
    ensure!(
        meta.is_file() && meta.nlink() == 1,
        "expected a regular journal file"
    );
    check_metadata(&meta, 0o600)?;
    ensure!(
        meta.len()
            .checked_add(line.len() as u64)
            .is_some_and(|total| total <= LIMIT),
        "journal full"
    );
    file.write_all(line)?;
    file.flush()?;
    Ok(())
}

fn allowlisted_outcome(reply: &Reply) -> Option<Status> {
    reply
        .fields
        .get("status")
        .and_then(|value| Status::deserialize(value).ok())
}

fn allowlisted_completed_steps(op: Operation, reply: &Reply) -> Option<usize> {
    if op != Operation::Sequence {
        return None;
    }
    let steps = reply.fields.get("completed")?.as_array()?;
    let max = Limits::default().max_sequence_steps;
    if steps.len() > max {
        return None;
    }
    let contiguous = steps
        .iter()
        .enumerate()
        .all(|(expected, value)| value.as_u64() == Some(expected as u64));
    contiguous.then_some(steps.len())
}

fn allowlisted_reason(reply: &Reply) -> Option<ErrorCode> {
    reply.error.as_ref().map(|error| error.code).or_else(|| {
        reply
            .fields
            .get("reason")
            .and_then(|value| ErrorCode::deserialize(value).ok())
    })
}

fn format_entry(op: Operation, dry_run: bool, reply: &Reply) -> Result<Vec<u8>> {
    let kind = match (reply.ok, op.is_mutation()) {
        (false, _) => "refuse",
        (true, true) => "act",
        (true, false) => "observe",
    };
    let entry = Entry {
        at_ms: SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
        call: NEXT_CALL.fetch_add(1, Ordering::Relaxed),
        kind,
        op,
        outcome: allowlisted_outcome(reply),
        dry_run,
        completed_steps: allowlisted_completed_steps(op, reply),
        reason: allowlisted_reason(reply),
    };
    let mut line = serde_json::to_vec(&entry)?;
    line.push(b'\n');
    Ok(line)
}

fn record_in(root: &Path, op: Operation, dry_run: bool, reply: &Reply) -> Result<()> {
    let line = format_entry(op, dry_run, reply)?;
    append(&open_directory(root)?, &line)
}

pub fn record(op: Operation, dry_run: bool, reply: &Reply) -> Result<()> {
    record_in(&state_root()?, op, dry_run, reply)
}

fn record_or_flag_in(root: &Path, op: Operation, dry_run: bool, reply: &mut Reply) {
    if record_in(root, op, dry_run, reply).is_err() {
        reply
            .fields
            .insert("journal_error".into(), Value::Bool(true));
    }
}

pub fn record_or_flag(op: Operation, dry_run: bool, reply: &mut Reply) {
    match state_root() {
        Ok(root) => record_or_flag_in(&root, op, dry_run, reply),
        Err(_) => {
            reply
                .fields
                .insert("journal_error".into(), Value::Bool(true));
        }
    }
}
