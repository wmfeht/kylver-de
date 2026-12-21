// SPDX-License-Identifier: MIT

use std::env;
use std::fs::{DirBuilder, File};
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, MetadataExt};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, ensure};
use kylver_protocol::automation::{Operation, Reply};
use rustix::fs::{AtFlags, Mode, OFlags, open, openat, unlinkat};
use serde_json::json;

const FILE: &str = "journal.jsonl";
const LIMIT: u64 = 1 << 20;
static NEXT_CALL: AtomicU64 = AtomicU64::new(1);

fn directory() -> Result<File> {
    let root = env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".local/state")))
        .context("missing state directory")?;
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

pub fn clear() -> Result<()> {
    let dir = directory()?;
    match unlinkat(dir, FILE, AtFlags::empty()) {
        Ok(()) | Err(rustix::io::Errno::NOENT) => Ok(()),
        Err(error) => Err(error.into()),
    }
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
    ensure!(meta.len() + line.len() as u64 <= LIMIT, "journal full");
    file.write_all(line)?;
    file.flush()?;
    Ok(())
}

pub fn record(op: Operation, dry_run: bool, reply: &Reply) -> Result<()> {
    let kind = match (reply.ok, op.is_mutation()) {
        (false, _) => "refuse",
        (true, true) => "act",
        (true, false) => "observe",
    };
    let mut line = serde_json::to_vec(&json!({
        "at_ms": SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis(),
        "call": NEXT_CALL.fetch_add(1, Ordering::Relaxed),
        "kind": kind,
        "op": op,
        "dry_run": dry_run,
        "reason": reply.error.as_ref().map(|error| error.code),
    }))?;
    line.push(b'\n');
    append(&directory()?, &line)
}
