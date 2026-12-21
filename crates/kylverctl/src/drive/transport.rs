// SPDX-License-Identifier: MIT

use std::io::{self, BufReader, Read};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use kylver_protocol::automation::{
    ErrorCode, FrameError, Hello, Limits, Operation, Reply, Request, VERSION, read_frame,
    write_frame,
};
use kylver_protocol::ipc::verify_peer_uid;
use serde_json::Value;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(20);

pub(crate) struct Connection {
    stream: BufReader<TimedStream>,
    limits: Limits,
    ready: bool,
}

struct TimedStream {
    socket: UnixStream,
    deadline: Instant,
}

impl Read for TimedStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let remaining = self
            .deadline
            .checked_duration_since(Instant::now())
            .ok_or(io::ErrorKind::TimedOut)?;
        self.socket.set_read_timeout(Some(remaining))?;
        self.socket.read(buf)
    }
}

fn transport_error(error: FrameError) -> ErrorCode {
    match error {
        FrameError::TooLarge => ErrorCode::FrameTooLarge,
        FrameError::Malformed => ErrorCode::MalformedFrame,
        FrameError::Io(err)
            if matches!(
                err.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ) =>
        {
            ErrorCode::Timeout
        }
        FrameError::Io(_) => ErrorCode::Unavailable,
    }
}

impl Connection {
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let path = path.to_path_buf();
        let (send, recv) = mpsc::sync_channel(1);
        std::thread::Builder::new().spawn(move || {
            let _ = send.send(UnixStream::connect(path));
        })?;
        let socket = recv
            .recv_timeout(CONNECT_TIMEOUT)
            .map_err(|_| io::ErrorKind::TimedOut)??;
        verify_peer_uid(&socket).map_err(|_| io::ErrorKind::PermissionDenied)?;
        socket.set_write_timeout(Some(CONNECT_TIMEOUT))?;
        Ok(Self {
            stream: BufReader::new(TimedStream {
                socket,
                deadline: Instant::now(),
            }),
            limits: Limits::default(),
            ready: false,
        })
    }

    pub(super) fn limits(&self) -> Limits {
        self.limits
    }

    pub(crate) fn exchange(&mut self, request: &Request) -> Result<Reply, ErrorCode> {
        self.exchange_with_timeout(request, EXCHANGE_TIMEOUT)
    }

    pub(crate) fn probe(&mut self, request: &Request) -> Result<Reply, ErrorCode> {
        self.exchange_with_timeout(request, CONNECT_TIMEOUT)
    }

    fn exchange_with_timeout(
        &mut self,
        request: &Request,
        timeout: Duration,
    ) -> Result<Reply, ErrorCode> {
        let hello = request.op == Operation::Hello;
        if hello == self.ready {
            return Err(ErrorCode::InvalidArgument);
        }
        if hello && request.args.get("version") != Some(&Value::from(VERSION)) {
            return Err(ErrorCode::UnsupportedVersion);
        }
        self.send(request, timeout)?;
        let reply = read_frame::<Reply>(&mut self.stream, self.limits.max_reply_bytes)
            .map_err(transport_error)?
            .ok_or(ErrorCode::Unavailable)?;
        if request.id != reply.id
            || reply.ok == reply.error.is_some()
            || !self.stream.buffer().is_empty()
        {
            return Err(ErrorCode::MalformedFrame);
        }
        if hello && reply.ok {
            self.negotiate(&reply)?;
        }
        Ok(reply)
    }

    fn send(&mut self, request: &Request, timeout: Duration) -> Result<(), ErrorCode> {
        let transport = self.stream.get_mut();
        transport.deadline = Instant::now() + timeout;
        write_frame(
            &mut transport.socket,
            request,
            self.limits.max_request_bytes,
        )
        .map_err(transport_error)
    }

    fn negotiate(&mut self, reply: &Reply) -> Result<(), ErrorCode> {
        let hello: Hello = serde_json::from_value(Value::Object(reply.fields.clone()))
            .map_err(|_| ErrorCode::MalformedFrame)?;
        if hello.version != VERSION {
            return Err(ErrorCode::UnsupportedVersion);
        }
        if hello.session.is_empty()
            || hello.limits.max_reply_bytes == 0
            || hello.limits.max_request_bytes == 0
        {
            return Err(ErrorCode::MalformedFrame);
        }
        self.limits.max_request_bytes = self
            .limits
            .max_request_bytes
            .min(hello.limits.max_request_bytes);
        self.limits.max_reply_bytes = self
            .limits
            .max_reply_bytes
            .min(hello.limits.max_reply_bytes);
        self.ready = true;
        Ok(())
    }

    pub(super) fn check_idle(&mut self) -> io::Result<()> {
        let socket = &mut self.stream.get_mut().socket;
        socket.set_nonblocking(true)?;
        let result = socket.read(&mut [0u8]);
        socket.set_nonblocking(false)?;
        match result {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Ok(()),
            _ => Err(io::ErrorKind::ConnectionAborted.into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stalled_reply_times_out_and_releases_the_socket() {
        let (socket, mut peer) = UnixStream::pair().expect("socket pair");
        let mut client = Connection {
            stream: BufReader::new(TimedStream {
                socket,
                deadline: Instant::now(),
            }),
            limits: Limits::default(),
            ready: false,
        };
        let result =
            client.exchange_with_timeout(&crate::drive::hello(), Duration::from_millis(40));
        assert_eq!(result, Err(ErrorCode::Timeout));
        drop(client);
        let mut bytes = String::new();
        peer.read_to_string(&mut bytes).expect("EOF");
        assert_eq!(bytes.lines().count(), 1);
    }
}
