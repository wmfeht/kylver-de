// SPDX-License-Identifier: MIT

mod decisions;
mod decisions_config;
mod journal;
mod readiness;
mod sandbox;
mod session;

use std::env;
use std::io::{self, BufReader, Read};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use kylver_protocol::automation::{
    ErrorCode, FrameError, MAX_REPLY_BYTES, MAX_REQUEST_BYTES, Reply, read_frame, write_frame,
};
use kylver_protocol::ipc::{bind_listener, verify_peer_uid};
use serde_json::Value;

use session::Session;

const MAX_CLIENTS: usize = 16;
const SESSION_LIFETIME: Duration = Duration::from_secs(120);

const USAGE: &str = "usage: kylver-broker [--clear-journal | \
    --check-decisions [--decisions-config PATH] | \
    --decisions-socket PATH --allow-remote-decisions [--decisions-config PATH]]";

fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [] => {}
        [flag] if flag == "--clear-journal" => return journal::clear(),
        [flag] if flag == "--check-decisions" => return decisions_config::check(None),
        [flag, option, path] if flag == "--check-decisions" && option == "--decisions-config" => {
            return decisions_config::check(Some(Path::new(path)));
        }
        [flag, socket, consent, rest @ ..]
            if flag == "--decisions-socket" && consent == "--allow-remote-decisions" =>
        {
            let config = match rest {
                [] => None,
                [option, path] if option == "--decisions-config" => Some(Path::new(path)),
                _ => anyhow::bail!(USAGE),
            };
            return decisions::run(Path::new(socket), config);
        }
        [flag] if flag == "--help" => {
            println!("{USAGE}");
            return Ok(());
        }
        _ => anyhow::bail!(USAGE),
    }
    let runtime =
        PathBuf::from(env::var_os("XDG_RUNTIME_DIR").context("missing runtime directory")?);
    private_directory(&runtime)?;
    let listener = bind_listener(&runtime.join("kylver-broker.sock"))?;
    let slots = Arc::new(());
    for client in listener.incoming() {
        let stream = client?;
        if Arc::strong_count(&slots) > MAX_CLIENTS || verify_peer_uid(&stream).is_err() {
            continue;
        }
        let guard = slots.clone();
        std::thread::Builder::new().spawn(move || {
            let _slot = guard;
            let _ = serve(stream);
        })?;
    }
    Ok(())
}

fn private_directory(path: &Path) -> Result<()> {
    let meta = path.symlink_metadata()?;
    ensure!(
        path.is_absolute()
            && meta.is_dir()
            && meta.uid() == rustix::process::geteuid().as_raw()
            && meta.mode() & 0o777 == 0o700,
        "expected a private directory"
    );
    Ok(())
}

struct Reader<'a> {
    stream: &'a UnixStream,
    deadline: Instant,
    owner: Option<&'a UnixStream>,
}

impl Read for Reader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        if let Some(owner) = self.owner {
            sandbox::wait(owner, self.stream, remaining)?;
        }
        self.stream.set_read_timeout(Some(remaining))?;
        self.stream.read(buf)
    }
}

fn serve(stream: UnixStream) -> Result<()> {
    let deadline = Instant::now() + SESSION_LIFETIME;
    serve_session(&stream, deadline, Session::new(deadline), None)
}

fn serve_session(
    mut stream: &UnixStream,
    deadline: Instant,
    mut session: Session,
    owner: Option<&UnixStream>,
) -> Result<()> {
    let mut can_mint = owner.is_none();
    let mut reader = BufReader::new(Reader {
        stream,
        owner,
        deadline,
    });
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    loop {
        let reply = match read_frame::<Value>(&mut reader, MAX_REQUEST_BYTES) {
            Ok(Some(value))
                if can_mint && value == sandbox::request() && reader.buffer().is_empty() =>
            {
                return sandbox::mint(stream, deadline);
            }
            Ok(Some(value)) => {
                if let Some(launcher) = owner {
                    sandbox::check_owner(launcher)?;
                }
                session.dispatch(value)
            }
            Ok(None) => return Ok(()),
            Err(FrameError::Io(e)) => return Err(e.into()),
            Err(FrameError::TooLarge) => {
                Reply::failure(Value::Null, ErrorCode::FrameTooLarge, "request too large")
            }
            Err(FrameError::Malformed) => {
                Reply::failure(Value::Null, ErrorCode::MalformedFrame, "malformed request")
            }
        };
        can_mint = false;
        if let Some(launcher) = owner {
            sandbox::check_owner(launcher)?;
        }
        write_frame(&mut stream, &reply, MAX_REPLY_BYTES)?;
        if reply.error.is_some_and(|error| {
            matches!(
                error.code,
                ErrorCode::FrameTooLarge | ErrorCode::UnsupportedVersion | ErrorCode::Revoked
            )
        }) {
            return Ok(());
        }
    }
}
