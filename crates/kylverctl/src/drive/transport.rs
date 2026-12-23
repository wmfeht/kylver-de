// SPDX-License-Identifier: MIT

use std::io::{self, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use kylver_protocol::automation::{
    Environment, ErrorCode, FrameError, Hello, Limits, Operation, OutcomeStrength, Reply, Request,
    VERSION, read_frame, write_frame,
};
use kylver_protocol::ipc::verify_peer_uid;
use serde_json::Value;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(20);

#[cfg(debug_assertions)]
fn exchange_timeout(request: &Request, audio_demo: bool) -> Duration {
    if audio_demo
        && request.op == Operation::UiInspect
        && request.args.len() == 1
        && request.args.get("scope").and_then(Value::as_str) == Some("audio.default_output")
    {
        Duration::from_secs(25)
    } else {
        EXCHANGE_TIMEOUT
    }
}

pub(crate) struct Connection {
    stream: BufReader<TimedStream>,
    limits: Limits,
    contract: Option<(Environment, OutcomeStrength)>,
    dry_run: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ExchangeError {
    pub code: ErrorCode,
    uncertain: bool,
}

pub(super) fn reply_id(id: &Value) -> Value {
    match id {
        Value::Number(_) => id.clone(),
        Value::String(s) if s.len() <= 128 => id.clone(),
        _ => Value::Null,
    }
}

impl ExchangeError {
    fn before_send(code: ErrorCode) -> Self {
        Self {
            code,
            uncertain: false,
        }
    }

    pub fn reply(self, request: &Request) -> Reply {
        let mut reply = Reply::failure(
            reply_id(&request.id),
            self.code,
            "automation exchange failed",
        );
        if request.op.is_mutation() {
            if let Some(Value::String(id)) = request.args.get("request_id")
                && id.len() <= 128
                && !id.trim().is_empty()
                && !id.chars().any(char::is_control)
            {
                reply.fields.insert("request_id".into(), id.clone().into());
            }
            if self.uncertain {
                reply.fields.insert("status".into(), "unknown".into());
            } else {
                reply.fields.insert("delivered".into(), false.into());
            }
        }
        reply
    }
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
            contract: None,
            dry_run: false,
        })
    }

    pub(super) fn reserve_endpoint(&mut self) -> io::Result<String> {
        let transport = self.stream.get_mut();
        transport.deadline = Instant::now() + CONNECT_TIMEOUT;
        let request = serde_json::json!({"op":"sandbox.open","id":1,"version":VERSION});
        write_frame(
            &mut transport.socket,
            &request,
            self.limits.max_request_bytes,
        )
        .map_err(io::Error::other)?;
        let reply = read_frame::<Reply>(&mut self.stream, self.limits.max_reply_bytes)
            .map_err(io::Error::other)?
            .ok_or(io::ErrorKind::UnexpectedEof)?;
        if !reply.ok
            || reply.error.is_some()
            || reply.id != 1
            || reply.fields.get("version") != Some(&Value::from(VERSION))
            || !self.stream.buffer().is_empty()
        {
            return Err(io::ErrorKind::InvalidData.into());
        }
        reply
            .fields
            .get("session")
            .and_then(Value::as_str)
            .filter(|id| {
                id.starts_with("agent")
                    && id.len() == 25
                    && id.bytes().all(|b| b.is_ascii_alphanumeric())
            })
            .map(String::from)
            .ok_or_else(|| io::ErrorKind::InvalidData.into())
    }

    pub(super) fn limits(&self) -> Limits {
        self.limits
    }

    pub(super) fn exchange(&mut self, request: &Request) -> Result<Reply, ExchangeError> {
        #[cfg(debug_assertions)]
        let timeout = exchange_timeout(
            request,
            kylver_protocol::ipc::broker::scene::audio_demo_requested(),
        );
        #[cfg(not(debug_assertions))]
        let timeout = EXCHANGE_TIMEOUT;
        self.exchange_with_timeout(request, timeout)
    }

    pub(crate) fn probe(&mut self, request: &Request) -> Result<Reply, ErrorCode> {
        self.exchange_with_timeout(request, CONNECT_TIMEOUT)
            .map_err(|error| error.code)
    }

    fn exchange_with_timeout(
        &mut self,
        request: &Request,
        timeout: Duration,
    ) -> Result<Reply, ExchangeError> {
        let frame = self.prepare(request).map_err(ExchangeError::before_send)?;
        // Only hello precedes negotiation. The isolated decoder accepts every timing mode.
        let (environment, ceiling) = self
            .contract
            .unwrap_or((Environment::Isolated, OutcomeStrength::Accepted));
        if let Err(code) = request.clone().decode(environment, ceiling) {
            return Ok(ExchangeError::before_send(code).reply(request));
        }
        let transport = self.stream.get_mut();
        transport.deadline = Instant::now() + timeout;
        transport
            .socket
            .write_all(&frame)
            .map_err(|err| ExchangeError::before_send(transport_error(FrameError::Io(err))))?;
        self.receive(request).map_err(|code| ExchangeError {
            code,
            uncertain: request.op.is_mutation()
                && !self.dry_run
                && request.args.get("dry_run") != Some(&Value::Bool(true)),
        })
    }

    fn prepare(&self, request: &Request) -> Result<Vec<u8>, ErrorCode> {
        let hello = request.op == Operation::Hello;
        if hello == self.contract.is_some() {
            return Err(ErrorCode::InvalidArgument);
        }
        if hello && request.args.get("version") != Some(&Value::from(VERSION)) {
            return Err(ErrorCode::UnsupportedVersion);
        }
        let mut frame = Vec::new();
        write_frame(&mut frame, request, self.limits.max_request_bytes).map_err(transport_error)?;
        Ok(frame)
    }

    fn receive(&mut self, request: &Request) -> Result<Reply, ErrorCode> {
        let reply = read_frame::<Reply>(&mut self.stream, self.limits.max_reply_bytes)
            .map_err(transport_error)?
            .ok_or(ErrorCode::Unavailable)?;
        if request.id != reply.id
            || reply.ok == reply.error.is_some()
            || !self.stream.buffer().is_empty()
        {
            return Err(ErrorCode::MalformedFrame);
        }
        if request.op == Operation::Hello && reply.ok {
            self.negotiate(request, &reply)?;
            self.dry_run = request.args.get("dry_run") == Some(&Value::Bool(true));
        }
        Ok(reply)
    }

    fn negotiate(&mut self, request: &Request, reply: &Reply) -> Result<(), ErrorCode> {
        let hello: Hello = serde_json::from_value(Value::Object(reply.fields.clone()))
            .map_err(|_| ErrorCode::MalformedFrame)?;
        if hello.version != VERSION {
            return Err(ErrorCode::UnsupportedVersion);
        }
        if !hello.timing.supports(hello.environment)
            || request.args.get("timing").is_some_and(|timing| {
                !timing.is_null() && reply.fields.get("timing") != Some(timing)
            })
            || hello.session.is_empty()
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
        self.contract = Some((hello.environment, hello.max_outcome_strength));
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

    #[cfg(debug_assertions)]
    #[test]
    fn audio_demo_timeout_is_limited_to_the_explicit_inspection() {
        let mut request: Request = serde_json::from_value(serde_json::json!({
            "id": 2, "op": "ui.inspect", "scope": "audio.default_output"
        }))
        .expect("request");
        assert_eq!(exchange_timeout(&request, false), Duration::from_secs(20));
        assert_eq!(exchange_timeout(&request, true), Duration::from_secs(25));
        request.op = Operation::UiAct;
        assert_eq!(exchange_timeout(&request, true), EXCHANGE_TIMEOUT);
        request.op = Operation::UiInspect;
        request.args.insert("ref".into(), "speaker".into());
        assert_eq!(exchange_timeout(&request, true), EXCHANGE_TIMEOUT);
        request.args.remove("ref");
        request.args.insert("scope".into(), "status_bar".into());
        assert_eq!(exchange_timeout(&request, true), EXCHANGE_TIMEOUT);
    }

    #[test]
    fn stalled_reply_times_out_and_releases_the_socket() {
        let (socket, mut peer) = UnixStream::pair().expect("socket pair");
        let mut client = Connection {
            stream: BufReader::new(TimedStream {
                socket,
                deadline: Instant::now(),
            }),
            limits: Limits::default(),
            contract: Some((Environment::Live, OutcomeStrength::Accepted)),
            dry_run: false,
        };
        let request: Request = serde_json::from_value(serde_json::json!({
            "id": 9, "op":"ui.act", "request_id":"mute-1","ref":"d1","action":"set_muted","value":true
        }))
        .expect("request");
        let error = client
            .exchange_with_timeout(&request, Duration::from_millis(40))
            .expect_err("timeout");
        assert_eq!(error.code, ErrorCode::Timeout);
        let reply = error.reply(&request);
        assert_eq!(reply.id, 9);
        assert_eq!(reply.fields["request_id"], "mute-1");
        assert_eq!(reply.fields["status"], "unknown");
        assert!(!reply.fields.contains_key("delivered"));
        drop(client);
        let mut bytes = String::new();
        peer.read_to_string(&mut bytes).expect("EOF");
        assert_eq!(bytes.lines().count(), 1);
        assert_eq!(
            serde_json::from_str::<Request>(&bytes).expect("sent once"),
            request
        );
    }
}
