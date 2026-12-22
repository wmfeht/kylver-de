// SPDX-License-Identifier: MIT

use std::fs::{self, Permissions};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use kylver_protocol::automation::{
    Environment, FrameError, Hello, Isolation, Limits, MAX_REPLY_BYTES, MAX_REQUEST_BYTES,
    OutcomeStrength, VERSION, read_frame, write_frame,
};
use serde_json::{Value, json};

use super::{Code, Connection, fields, reply};

type Frame = Result<Option<Value>, FrameError>;

pub fn stdio(isolated: bool, decisions_socket: Option<PathBuf>) -> Result<()> {
    serve(
        &mut io::stdin().lock(),
        &mut io::stdout().lock(),
        None,
        isolated,
        decisions_socket,
    )
}

pub fn socket(path: &Path, isolated: bool, decisions_socket: Option<PathBuf>) -> Result<()> {
    let parent = path.parent().context("socket needs private parent")?;
    let metadata = fs::symlink_metadata(parent)?;
    ensure!(
        metadata.is_dir()
            && metadata.uid() == rustix::process::getuid().as_raw()
            && metadata.mode() & 0o777 == 0o700,
        "socket requires a private 0700 directory"
    );
    let (mut reader, first) = accept_session(path, isolated)?;
    let mut client = reader.get_ref().try_clone()?;
    serve(
        &mut reader,
        &mut client,
        Some(first),
        isolated,
        decisions_socket,
    )
}

fn accept_session(path: &Path, isolated: bool) -> io::Result<(BufReader<UnixStream>, Frame)> {
    let listener = UnixListener::bind(path)?;
    let original = fs::symlink_metadata(path)?;
    if !original.file_type().is_socket() {
        return Err(io::Error::other("socket path replaced during bind"));
    }
    let accepted = fs::set_permissions(path, Permissions::from_mode(0o600))
        .and_then(|()| wait_for_session(&listener, isolated));
    if let Ok(current) = fs::symlink_metadata(path)
        && current.dev() == original.dev()
        && current.ino() == original.ino()
    {
        fs::remove_file(path)?;
    }
    accepted
}

fn wait_for_session(
    listener: &UnixListener,
    isolated: bool,
) -> io::Result<(BufReader<UnixStream>, Frame)> {
    let probe = json!({"id":1,"op":"hello","version":VERSION,"client_name":"kylverctl doctor --automation"});
    loop {
        let (client, _) = listener.accept()?;
        let credentials = rustix::net::sockopt::socket_peercred(&client)?;
        if credentials.uid != rustix::process::getuid() {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        client.set_read_timeout(Some(Duration::from_secs(120)))?;
        client.set_write_timeout(Some(Duration::from_secs(5)))?;
        let mut reader = BufReader::new(client);
        let first = read_frame(&mut reader, MAX_REQUEST_BYTES);
        if !matches!(&first, Ok(Some(value)) if *value == probe) {
            return Ok((reader, first));
        }
        // A diagnostic disconnect must not consume the fixture's single session.
        let _ = write_frame(reader.get_mut(), &probe_reply(isolated), MAX_REPLY_BYTES);
    }
}

fn probe_reply(isolated: bool) -> kylver_protocol::automation::Reply {
    let (environment, isolation) = if isolated {
        (Environment::Isolated, Isolation::Isolated)
    } else {
        (Environment::Offline, Isolation::Offline)
    };
    reply(
        1.into(),
        fields(Hello {
            version: VERSION,
            session: "driver-probe".into(),
            environment,
            isolation,
            max_outcome_strength: OutcomeStrength::Accepted,
            limits: Limits::default(),
            granted: Vec::new(),
            expires_in_s: 0,
            delivery_modes: Vec::new(),
        }),
    )
}

fn serve(
    reader: &mut impl BufRead,
    writer: &mut impl Write,
    mut first: Option<Frame>,
    isolated: bool,
    decisions_socket: Option<PathBuf>,
) -> Result<()> {
    let mut connection = Connection::Waiting {
        isolated,
        decisions_socket,
    };
    loop {
        let frame = first
            .take()
            .unwrap_or_else(|| read_frame(reader, MAX_REQUEST_BYTES));
        let response = match frame {
            Ok(Some(value)) => connection.dispatch(value),
            Ok(None) => return Ok(()),
            Err(FrameError::Io(err)) => return Err(err.into()),
            Err(FrameError::TooLarge) => reply(Value::Null, Err(Code::FrameTooLarge)),
            Err(FrameError::Malformed) => reply(Value::Null, Err(Code::MalformedFrame)),
        };
        let fatal = response
            .error
            .as_ref()
            .is_some_and(|e| matches!(e.code, Code::FrameTooLarge | Code::UnsupportedVersion));
        match write_frame(writer, &response, MAX_REPLY_BYTES) {
            Err(FrameError::TooLarge) => write_frame(
                writer,
                &reply(response.id, Err(Code::FrameTooLarge)),
                MAX_REPLY_BYTES,
            )?,
            result => result?,
        }
        ensure!(!fatal, "session closed");
    }
}
