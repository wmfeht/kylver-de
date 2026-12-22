// SPDX-License-Identifier: MIT

use std::fs::{self, Permissions};
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use kylver_protocol::automation::{
    FrameError, MAX_REPLY_BYTES, MAX_REQUEST_BYTES, read_frame, write_frame,
};
use serde_json::Value;

use super::{Code, Connection, reply};

pub fn stdio(isolated: bool, decisions_socket: Option<PathBuf>) -> Result<()> {
    serve(
        &mut io::stdin().lock(),
        &mut io::stdout().lock(),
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
    let mut client = accept_once(path)?;
    let credentials = rustix::net::sockopt::socket_peercred(&client)?;
    ensure!(credentials.uid == rustix::process::getuid(), "invalid peer");
    client.set_read_timeout(Some(Duration::from_secs(120)))?;
    client.set_write_timeout(Some(Duration::from_secs(5)))?;
    serve(
        &mut BufReader::new(client.try_clone()?),
        &mut client,
        isolated,
        decisions_socket,
    )
}

fn accept_once(path: &Path) -> io::Result<UnixStream> {
    let listener = UnixListener::bind(path)?;
    let original = fs::symlink_metadata(path)?;
    if !original.file_type().is_socket() {
        return Err(io::Error::other("socket path replaced during bind"));
    }
    let accepted =
        fs::set_permissions(path, Permissions::from_mode(0o600)).and_then(|()| listener.accept());
    if let Ok(current) = fs::symlink_metadata(path)
        && current.dev() == original.dev()
        && current.ino() == original.ino()
    {
        fs::remove_file(path)?;
    }
    accepted.map(|(client, _)| client)
}

fn serve(
    reader: &mut impl BufRead,
    writer: &mut impl Write,
    isolated: bool,
    decisions_socket: Option<PathBuf>,
) -> Result<()> {
    let mut connection = Connection::Waiting {
        isolated,
        decisions_socket,
    };
    loop {
        let response = match read_frame(reader, MAX_REQUEST_BYTES) {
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
