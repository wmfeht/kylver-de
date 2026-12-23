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
    OutcomeStrength, Timing, VERSION, read_frame, write_frame,
};
use serde_json::{Value, json};

use super::{Code, Connection, Host, fields, reply};

type Frame = Result<Option<Value>, FrameError>;

pub fn stdio(host: Host) -> Result<()> {
    serve_stdio(Connection::Waiting(host, None))
}

pub fn record_stdio(host: Host, output: PathBuf) -> Result<()> {
    ensure!(
        matches!(&host, Host::Isolated { clients: 0, apps } if !apps.is_empty()),
        "recording requires an isolated application with --clients 0"
    );
    validate_output(&output)?;
    serve_stdio(Connection::Waiting(host, Some(output)))
}

fn validate_output(path: &Path) -> Result<()> {
    let parent = path.parent().context("missing recording directory")?;
    ensure!(
        path.is_absolute()
            && path.extension().is_some_and(|ext| ext == "mp4")
            && path
                .symlink_metadata()
                .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
            && parent.canonicalize()? == parent,
        "recording requires a new absolute .mp4 path without symlinks"
    );
    crate::isolation::private_directory(parent)
}

fn serve_stdio(connection: Connection) -> Result<()> {
    serve(
        &mut io::stdin().lock(),
        &mut io::stdout().lock(),
        None,
        connection,
    )
}

pub fn socket(path: &Path, host: Host) -> Result<()> {
    let parent = path.parent().context("socket needs private parent")?;
    let metadata = fs::symlink_metadata(parent)?;
    ensure!(
        metadata.is_dir()
            && metadata.uid() == rustix::process::getuid().as_raw()
            && metadata.mode() & 0o777 == 0o700,
        "socket requires a private 0700 directory"
    );
    let (mut reader, first) = accept_session(path, &host)?;
    let mut client = reader.get_ref().try_clone()?;
    serve(
        &mut reader,
        &mut client,
        Some(first),
        Connection::Waiting(host, None),
    )
}

fn accept_session(path: &Path, host: &Host) -> io::Result<(BufReader<UnixStream>, Frame)> {
    let listener = UnixListener::bind(path)?;
    let original = fs::symlink_metadata(path)?;
    if !original.file_type().is_socket() {
        return Err(io::Error::other("socket path replaced during bind"));
    }
    let accepted = fs::set_permissions(path, Permissions::from_mode(0o600))
        .and_then(|()| wait_for_session(&listener, host));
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
    host: &Host,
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
        let _ = write_frame(reader.get_mut(), &probe_reply(host), MAX_REPLY_BYTES);
    }
}

fn probe_reply(host: &Host) -> kylver_protocol::automation::Reply {
    let (environment, isolation, timing) = match host {
        Host::Isolated { apps, .. } => (
            Environment::Isolated,
            Isolation::Isolated,
            crate::isolated::Isolated::default_timing(!apps.is_empty()),
        ),
        Host::Offline { .. } => (Environment::Offline, Isolation::Offline, Timing::Virtual),
    };
    reply(
        1.into(),
        fields(Hello {
            version: VERSION,
            session: "driver-probe".into(),
            environment,
            timing,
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
    mut connection: Connection,
) -> Result<()> {
    loop {
        let frame = first
            .take()
            .unwrap_or_else(|| read_frame(reader, MAX_REQUEST_BYTES));
        let response = match frame {
            Ok(Some(value)) => connection.dispatch(value),
            Ok(None) => {
                return match &mut connection {
                    Connection::Waiting(_, Some(_)) => anyhow::bail!("recording never started"),
                    Connection::Isolated(session) => session.finish_recording(),
                    _ => Ok(()),
                };
            }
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

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;
    use crate::session::App;

    #[test]
    fn recording_requires_explicit_apps_without_fixture_clients() {
        for host in [
            Host::Offline {
                decisions_socket: None,
            },
            Host::Isolated {
                clients: 0,
                apps: vec![],
            },
            Host::Isolated {
                clients: 2,
                apps: vec![App::Zenity],
            },
        ] {
            let error = record_stdio(host, "/tmp/movie.mp4".into()).expect_err("invalid host");
            assert!(error.to_string().contains("--clients 0"));
        }
    }

    #[test]
    fn recording_accepts_only_fresh_private_output() {
        let root = tempfile::tempdir().expect("private output");
        let dir = root.path().join("recordings");
        fs::create_dir(&dir).expect("directory");
        let file = dir.join("session.mp4");
        fs::set_permissions(&dir, Permissions::from_mode(0o755)).expect("public");
        assert!(validate_output(&file).is_err());
        fs::set_permissions(&dir, Permissions::from_mode(0o700)).expect("private");
        validate_output(&file).expect("fresh destination");
        assert!(validate_output(&dir.join("file.png")).is_err());
        let link = root.path().join("link");
        symlink(&dir, &link).expect("linked directory");
        assert!(validate_output(&link.join("movie.mp4")).is_err());
        symlink(dir.join("missing"), &file).expect("dangling symlink");
        assert!(validate_output(&file).is_err());
        fs::remove_file(&file).expect("unlink");
        fs::write(&file, "old").expect("create existing");
        assert!(validate_output(&file).is_err());
    }

    #[test]
    fn recording_requires_both_grants_before_launch_and_a_completed_session() {
        for grants in [json!([]), json!(["capture"]), json!(["inspect"])] {
            let mut request = Vec::new();
            let hello = json!({"op":"hello","id":1,"version":1,"request":grants});
            write_frame(&mut request, &hello, MAX_REQUEST_BYTES).expect("hello");
            let host = Host::Isolated {
                clients: 0,
                apps: vec![App::Zenity],
            };
            let mut output = Vec::new();
            let pending = Connection::Waiting(host, Some("/tmp/no.mp4".into()));
            assert!(serve(&mut request.as_slice(), &mut output, None, pending).is_err());
            let reply: Value = serde_json::from_slice(&output).expect("denied");
            assert_eq!(reply["error"]["code"], "denied");
        }
    }

    #[test]
    fn recording_cannot_be_requested_via_hello() {
        let host = Host::Isolated {
            clients: 0,
            apps: vec![App::Zenity],
        };
        let reply = Connection::Waiting(host, None).dispatch(json!({
            "op":"hello", "id":1, "version":1, "request":["inspect","capture"], "record":"/tmp/file.mp4"
        }));
        assert_eq!(
            reply.error.expect("unexpected field").code,
            Code::InvalidArgument
        );
    }
}
