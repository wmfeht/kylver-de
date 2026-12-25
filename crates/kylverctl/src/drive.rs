// SPDX-License-Identifier: MIT

mod sandbox;
mod stdio;
pub(crate) mod transport;

use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, ValueEnum};
use kylver_protocol::automation::{
    ErrorCode, MAX_REPLY_BYTES, MAX_REQUEST_BYTES, Operation, Reply, Request, VERSION, read_frame,
    write_frame,
};
use serde_json::{Map, Value, json};

use transport::Connection;

#[derive(Args, Debug, Clone, PartialEq)]
pub struct Options {
    #[arg(long, required_unless_present_any=["verb","sandbox"], conflicts_with_all=["verb","request"], help="Relay one JSON object per line, starting with hello")]
    stdio: bool,
    #[arg(long, requires="command", conflicts_with_all=["verb","params","stdio","dry_run","journal","request"], help="Run a command from /usr with only a single-use broker endpoint (requires bubblewrap)")]
    sandbox: bool,
    #[arg(long, help = "Rehearse the entire session without delivering actions")]
    dry_run: bool,
    #[arg(long, help = "Enable the broker's private metadata journal")]
    journal: bool,
    #[arg(
        long,
        value_name = "CAPABILITY",
        help = "Request a capability for a one-shot session (repeatable)"
    )]
    request: Vec<String>,
    #[arg(value_enum)]
    verb: Option<Verb>,
    #[arg(
        requires = "verb",
        value_name = "JSON",
        help = "Operation parameters as a JSON object"
    )]
    params: Option<String>,
    #[arg(last=true, requires="sandbox", value_name="COMMAND", num_args=1..)]
    command: Vec<std::ffi::OsString>,
}

#[derive(ValueEnum, Debug, Clone, Copy, PartialEq)]
enum Verb {
    Snapshot,
    Inspect,
    Find,
    Act,
    Window,
    Desktop,
    Screenshot,
    Zoom,
    Wait,
}

impl From<Verb> for Operation {
    fn from(verb: Verb) -> Self {
        match verb {
            Verb::Snapshot => Self::DesktopSnapshot,
            Verb::Inspect => Self::UiInspect,
            Verb::Find => Self::UiFind,
            Verb::Act => Self::UiAct,
            Verb::Window => Self::WindowManage,
            Verb::Desktop => Self::DesktopManage,
            Verb::Screenshot => Self::UiScreenshot,
            Verb::Zoom => Self::UiZoom,
            Verb::Wait => Self::UiWait,
        }
    }
}

pub fn socket_path(explicit: Option<PathBuf>) -> Option<PathBuf> {
    explicit
        .or_else(|| std::env::var_os("KYLVER_BROKER_SOCKET").map(PathBuf::from))
        .or_else(|| {
            std::env::var_os("XDG_RUNTIME_DIR")
                .filter(|s| !s.is_empty())
                .map(|p| PathBuf::from(p).join("kylver-broker.sock"))
        })
}

pub(crate) fn hello() -> Request {
    Request {
        id: 1.into(),
        op: Operation::Hello,
        args: Map::from_iter([("version".into(), VERSION.into())]),
    }
}

impl Options {
    fn enforce(&self, request: &mut Request) {
        if self.dry_run && (request.op == Operation::Hello || request.op.is_mutation()) {
            request.args.insert("dry_run".into(), true.into());
        }
        if self.journal && request.op == Operation::Hello {
            request.args.insert("journal".into(), true.into());
        }
    }

    fn one_shot(&self, connection: &mut Connection, verb: Verb) -> Result<Reply, ErrorCode> {
        let line = format!("{}\n", self.params.as_deref().unwrap_or("{}"));
        let mut bytes = line.as_bytes();
        let mut args = read_frame::<Map<String, Value>>(&mut bytes, MAX_REQUEST_BYTES)
            .map_err(|_| ErrorCode::InvalidArgument)?
            .ok_or(ErrorCode::InvalidArgument)?;
        if !bytes.is_empty() || args.contains_key("id") || args.contains_key("op") {
            return Err(ErrorCode::InvalidArgument);
        }
        let op: Operation = verb.into();
        if op.is_mutation() {
            args.entry("request_id")
                .or_insert_with(|| "one-shot".into());
        }
        let mut handshake = hello();
        handshake.args.insert("request".into(), json!(self.request));
        self.enforce(&mut handshake);
        let reply = connection
            .exchange(&handshake)
            .map_err(|error| error.code)?;
        if !reply.ok {
            return Ok(reply);
        }
        let mut request = Request {
            id: 2.into(),
            op,
            args,
        };
        self.enforce(&mut request);
        Ok(connection
            .exchange(&request)
            .unwrap_or_else(|error| error.reply(&request)))
    }
}

pub fn execute(
    options: &Options,
    explicit: Option<PathBuf>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> ExitCode {
    let result = run(options, explicit, out);
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(error) => {
            let _ = writeln!(err, "automation session failed ({})", error.kind());
            ExitCode::FAILURE
        }
    }
}

fn run(options: &Options, explicit: Option<PathBuf>, out: &mut impl Write) -> io::Result<bool> {
    let path = socket_path(explicit).ok_or(io::ErrorKind::NotFound)?;
    let mut connection = Connection::open(&path)?;
    if options.sandbox {
        return sandbox::launch(&mut connection, &path, &options.command);
    }
    let Some(verb) = options.verb else {
        return stdio::relay(options, connection);
    };
    let reply = options
        .one_shot(&mut connection, verb)
        .unwrap_or_else(|code| Reply::failure(Value::Null, code, "one-shot request failed"));
    write_frame(out, &reply, MAX_REPLY_BYTES).map_err(io::Error::other)?;
    Ok(reply.ok)
}
