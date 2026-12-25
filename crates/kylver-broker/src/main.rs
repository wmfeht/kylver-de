// SPDX-License-Identifier: MIT

mod decisions;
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

use kylver_broker::{decisions_config, journal};
use session::Session;

const MAX_CLIENTS: usize = 16;
const SESSION_LIFETIME: Duration = Duration::from_secs(120);

const USAGE: &str = "usage: kylver-broker [--clear-journal | \
    --check-decisions [--decisions-config PATH] | \
    --decisions-socket PATH --allow-remote-decisions [--decisions-config PATH]]";

fn main() -> Result<()> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    run_cli(&args)
}

fn run_cli(args: &[std::ffi::OsString]) -> Result<()> {
    if let Some(result) = maybe_run_demo_cli(args) {
        return result;
    }
    let strs: Vec<_> = args.iter().map(|s| s.to_str()).collect();
    match strs.as_slice() {
        [] => listen(Session::new),
        [Some("--clear-journal")] => journal::clear(),
        [Some("--check-decisions")] => decisions_config::check(None),
        [
            Some("--check-decisions"),
            Some("--decisions-config"),
            Some(path),
        ] => decisions_config::check(Some(Path::new(path))),
        [
            Some("--decisions-socket"),
            Some(socket),
            Some("--allow-remote-decisions"),
            rest @ ..,
        ] => run_decisions_cli(Path::new(socket), &args[args.len() - rest.len()..]),
        [Some("--help")] => print_help(),
        _ => anyhow::bail!(USAGE),
    }
}

fn maybe_run_demo_cli(args: &[std::ffi::OsString]) -> Option<Result<()>> {
    #[cfg(debug_assertions)]
    {
        let [flag] = args else {
            return None;
        };
        let ctor: fn(Instant) -> Session = match flag.to_str()? {
            "--demo-audio-inspection" => Session::audio_demo,
            "--demo-panel-inspection" => Session::panel_demo,
            "--demo-launcher-inspection" => Session::launcher_demo,
            "--demo-window-inspection" => Session::window_demo,
            _ => return None,
        };
        Some(listen(ctor))
    }
    #[cfg(not(debug_assertions))]
    {
        let _ = args;
        None
    }
}

fn run_decisions_cli(socket: &Path, rest: &[std::ffi::OsString]) -> Result<()> {
    let config = match rest {
        [] => None,
        [option, path] if option == "--decisions-config" => Some(Path::new(path)),
        _ => anyhow::bail!(USAGE),
    };
    decisions::run(socket, config)
}

fn print_help() -> Result<()> {
    println!("{USAGE}");
    #[cfg(debug_assertions)]
    println!(
        "       kylver-broker --demo-audio-inspection | --demo-panel-inspection | --demo-launcher-inspection | --demo-window-inspection"
    );
    Ok(())
}

fn listen(new_session: fn(Instant) -> Session) -> Result<()> {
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
            let deadline = Instant::now() + SESSION_LIFETIME;
            let _ = serve_session(&stream, deadline, new_session(deadline), None);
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

enum FrameOutcome {
    Reply(Reply),
    Handled,
    Close,
}

fn is_fatal_reply(reply: &Reply) -> bool {
    reply.error.as_ref().is_some_and(|error| {
        matches!(
            error.code,
            ErrorCode::FrameTooLarge | ErrorCode::UnsupportedVersion | ErrorCode::Revoked
        )
    })
}

fn maybe_handle_demo(
    stream: &UnixStream,
    deadline: Instant,
    session: &mut Session,
    value: &Value,
) -> Result<bool> {
    #[cfg(debug_assertions)]
    {
        if let Some((id, name)) = session.take_audio_request(value)
            && kylver_broker::consent::deliver_audio_demo(stream, name, id, deadline)?
        {
            return Ok(true);
        }
        if session.deliver_panel(stream, value)? || session.deliver_window(stream, value)? {
            return Ok(true);
        }
    }
    #[cfg(not(debug_assertions))]
    let _ = (stream, deadline, session, value);
    Ok(false)
}

struct SessionLoop<'a> {
    stream: &'a UnixStream,
    deadline: Instant,
    session: Session,
    owner: Option<&'a UnixStream>,
}

fn is_sandbox_mint(
    can_mint: bool,
    buffered_empty: bool,
    frame: &Result<Option<Value>, FrameError>,
) -> bool {
    can_mint && buffered_empty && matches!(frame, Ok(Some(v)) if v == &sandbox::request())
}

fn handle_frame(
    ctx: &mut SessionLoop<'_>,
    frame: Result<Option<Value>, FrameError>,
) -> Result<FrameOutcome> {
    let value = match frame {
        Ok(Some(value)) => value,
        Ok(None) => return Ok(FrameOutcome::Close),
        Err(FrameError::Io(e)) => return Err(e.into()),
        Err(FrameError::TooLarge) => {
            return Ok(FrameOutcome::Reply(Reply::failure(
                Value::Null,
                ErrorCode::FrameTooLarge,
                "request too large",
            )));
        }
        Err(FrameError::Malformed) => {
            return Ok(FrameOutcome::Reply(Reply::failure(
                Value::Null,
                ErrorCode::MalformedFrame,
                "malformed request",
            )));
        }
    };
    if let Some(launcher) = ctx.owner {
        sandbox::check_owner(launcher)?;
    } else if maybe_handle_demo(ctx.stream, ctx.deadline, &mut ctx.session, &value)? {
        return Ok(FrameOutcome::Handled);
    }
    Ok(FrameOutcome::Reply(ctx.session.dispatch(value)))
}

fn serve_session(
    mut stream: &UnixStream,
    deadline: Instant,
    mut session: Session,
    owner: Option<&UnixStream>,
) -> Result<()> {
    session.set_client(stream.try_clone().ok());
    let mut ctx = SessionLoop {
        stream,
        deadline,
        session,
        owner,
    };
    let mut can_mint = owner.is_none();
    let mut reader = BufReader::new(Reader {
        stream,
        owner,
        deadline,
    });
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    loop {
        let frame = read_frame::<Value>(&mut reader, MAX_REQUEST_BYTES);
        if is_sandbox_mint(can_mint, reader.buffer().is_empty(), &frame) {
            return sandbox::mint(stream, deadline);
        }
        let reply = match handle_frame(&mut ctx, frame)? {
            FrameOutcome::Reply(reply) => reply,
            FrameOutcome::Handled => {
                can_mint = false;
                continue;
            }
            FrameOutcome::Close => return Ok(()),
        };
        can_mint = false;
        if let Some(launcher) = owner {
            sandbox::check_owner(launcher)?;
        }
        write_frame(&mut stream, &reply, MAX_REPLY_BYTES)?;
        if is_fatal_reply(&reply) {
            return Ok(());
        }
    }
}
