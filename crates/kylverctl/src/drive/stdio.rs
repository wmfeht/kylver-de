// SPDX-License-Identifier: MIT

use std::io;
use std::os::fd::AsFd;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::time::Duration;

use kylver_protocol::automation::{
    ErrorCode, FrameError, MAX_REPLY_BYTES, Operation, Reply, Request, read_frame, write_frame,
};
use serde_json::Value;

use super::{Connection, Options};

type Input = Result<Option<Value>, FrameError>;

struct Pipes {
    limits: SyncSender<usize>,
    input: Receiver<Input>,
    output: SyncSender<Reply>,
    flushed: Receiver<io::Result<()>>,
}

impl Pipes {
    fn new() -> io::Result<Self> {
        let (limits, read_limits) = mpsc::sync_channel(1);
        let (read, input) = mpsc::sync_channel(1);
        std::thread::Builder::new().spawn(move || {
            let mut stdin = io::stdin().lock();
            for limit in read_limits {
                if read.send(read_frame(&mut stdin, limit)).is_err() {
                    break;
                }
            }
        })?;
        let (output, replies) = mpsc::sync_channel::<Reply>(1);
        let (written, flushed) = mpsc::sync_channel(1);
        let mut stdout = std::fs::File::from(io::stdout().as_fd().try_clone_to_owned()?);
        std::thread::Builder::new().spawn(move || {
            for reply in replies {
                let result =
                    write_frame(&mut stdout, &reply, MAX_REPLY_BYTES).map_err(io::Error::other);
                if written.send(result).is_err() {
                    break;
                }
            }
        })?;
        Ok(Self {
            limits,
            input,
            output,
            flushed,
        })
    }

    fn read(&self, connection: &mut Connection) -> io::Result<Input> {
        self.limits
            .send(connection.limits().max_request_bytes)
            .map_err(io::Error::other)?;
        loop {
            match self.input.recv_timeout(Duration::from_millis(250)) {
                Ok(frame) => return Ok(frame),
                Err(RecvTimeoutError::Timeout) => connection.check_idle()?,
                Err(RecvTimeoutError::Disconnected) => return Err(io::ErrorKind::BrokenPipe.into()),
            }
        }
    }

    fn write(&self, reply: Reply) -> io::Result<()> {
        self.output
            .send(reply)
            .map_err(|_| io::ErrorKind::BrokenPipe)?;
        self.flushed
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| io::ErrorKind::TimedOut)?
    }
}

pub(super) fn relay(options: &Options, mut connection: Connection) -> io::Result<bool> {
    let pipes = Pipes::new()?;
    loop {
        let (reply, fatal) = match pipes.read(&mut connection)? {
            Ok(None) => return Ok(true),
            Ok(Some(frame)) => process(frame, options, &mut connection),
            Err(FrameError::Io(error)) => return Err(error),
            Err(FrameError::TooLarge) => (
                Reply::failure(Value::Null, ErrorCode::FrameTooLarge, "request too large"),
                true,
            ),
            Err(FrameError::Malformed) => (
                Reply::failure(
                    Value::Null,
                    ErrorCode::MalformedFrame,
                    "invalid JSON object",
                ),
                false,
            ),
        };
        pipes.write(reply)?;
        if fatal {
            return Ok(false);
        }
    }
}

fn process(frame: Value, options: &Options, connection: &mut Connection) -> (Reply, bool) {
    let id = frame.get("id").cloned().unwrap_or_default();
    let Ok(mut request) = serde_json::from_value::<Request>(frame) else {
        return (
            Reply::failure(id, ErrorCode::Unsupported, "unknown request"),
            false,
        );
    };
    options.enforce(&mut request);
    let reply = match connection.exchange(&request) {
        Ok(reply) => reply,
        Err(code) => return (Reply::failure(id, code, "automation exchange failed"), true),
    };
    let fatal = (!reply.ok && request.op == Operation::Hello)
        || reply.error.as_ref().is_some_and(|error| {
            matches!(
                error.code,
                ErrorCode::Revoked
                    | ErrorCode::SessionLocked
                    | ErrorCode::FrameTooLarge
                    | ErrorCode::UnsupportedVersion
            )
        });
    (reply, fatal)
}
