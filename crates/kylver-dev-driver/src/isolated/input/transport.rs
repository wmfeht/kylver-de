// SPDX-License-Identifier: MIT

use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::fd::AsFd;
use std::process::Child;
use std::time::{Duration, Instant};

use kylver_protocol::automation::write_frame;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use serde::Serialize;

use super::Code;

const HOST_TIMEOUT: Duration = Duration::from_secs(2);
const DEFAULT_FRAME_BYTES: usize = 4096;

pub(in crate::isolated) struct ExchangeWindow {
    pub(in crate::isolated) submit_by: Instant,
    pub(in crate::isolated) reply_timeout: Duration,
}

impl ExchangeWindow {
    fn until(submit_by: Instant) -> Self {
        Self {
            submit_by,
            reply_timeout: HOST_TIMEOUT,
        }
    }

    fn default_window() -> Self {
        Self::until(Instant::now() + HOST_TIMEOUT)
    }
}

struct FrameSpec<'a> {
    window: &'a ExchangeWindow,
    limit: usize,
}

fn ready(fd: &impl AsFd, event: PollFlags, deadline: Instant) -> io::Result<()> {
    let remaining = deadline
        .checked_duration_since(Instant::now())
        .ok_or(io::ErrorKind::TimedOut)?;
    let timeout = Timespec::try_from(remaining).map_err(|_| io::ErrorKind::TimedOut)?;
    let mut fds = [PollFd::new(fd, event)];
    if poll(&mut fds, Some(&timeout))? == 0 {
        return Err(io::ErrorKind::TimedOut.into());
    }
    if !fds[0].revents().contains(event) {
        return Err(io::ErrorKind::BrokenPipe.into());
    }
    Ok(())
}

struct Timed<R>(R, Instant);

impl<R: Read + AsFd> Read for Timed<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        ready(&self.0, PollFlags::IN, self.1)?;
        self.0.read(buf)
    }
}

pub(super) fn encode_request(request: &impl Serialize, limit: usize) -> Result<Vec<u8>, Code> {
    let mut encoded = Vec::new();
    write_frame(&mut encoded, request, limit).map_err(|_| Code::InvalidArgument)?;
    Ok(encoded)
}

pub(in crate::isolated) fn exchange<T>(
    child: &mut Child,
    request: &impl Serialize,
    receive: impl FnOnce(&mut dyn BufRead) -> Option<T>,
) -> Result<Option<T>, Code> {
    exchange_for(child, request, ExchangeWindow::default_window(), receive)
}

pub(super) fn exchange_bounded<T>(
    child: &mut Child,
    request: &impl Serialize,
    limit: usize,
    receive: impl FnOnce(&mut dyn BufRead) -> Option<T>,
) -> Result<Option<T>, Code> {
    let window = ExchangeWindow::default_window();
    let spec = FrameSpec {
        window: &window,
        limit,
    };
    exchange_with_spec(child, request, spec, receive)
}

pub(in crate::isolated) fn exchange_until<T>(
    child: &mut Child,
    request: &impl Serialize,
    submit_by: Instant,
    receive: impl FnOnce(&mut dyn BufRead) -> Option<T>,
) -> Result<Option<T>, Code> {
    exchange_for(child, request, ExchangeWindow::until(submit_by), receive)
}

pub(in crate::isolated) fn exchange_for<T>(
    child: &mut Child,
    request: &impl Serialize,
    window: ExchangeWindow,
    receive: impl FnOnce(&mut dyn BufRead) -> Option<T>,
) -> Result<Option<T>, Code> {
    let spec = FrameSpec {
        window: &window,
        limit: DEFAULT_FRAME_BYTES,
    };
    exchange_with_spec(child, request, spec, receive)
}

fn exchange_with_spec<T>(
    child: &mut Child,
    request: &impl Serialize,
    spec: FrameSpec<'_>,
    receive: impl FnOnce(&mut dyn BufRead) -> Option<T>,
) -> Result<Option<T>, Code> {
    let encoded = encode_request(request, spec.limit)?;
    let tx = child.stdin.as_ref().ok_or(Code::Unavailable)?;
    let writable = ready(tx, PollFlags::OUT, spec.window.submit_by);
    if Instant::now() >= spec.window.submit_by {
        return Err(Code::Timeout);
    }
    writable.map_err(|_| Code::Unavailable)?;
    // Drain a submitted request even if the wait expires, so its reply and clock stay in sync.
    let deadline = Instant::now() + spec.window.reply_timeout;
    let mut tx = child.stdin.take().ok_or(Code::Unavailable)?;
    let rx = child.stdout.take().ok_or(Code::Unavailable)?;
    // Retire both ends on any uncertain reply so a delayed response cannot acknowledge the next request.
    if tx.write_all(&encoded).and_then(|()| tx.flush()).is_err() {
        return Ok(None);
    }
    let mut reader = BufReader::new(Timed(rx, deadline));
    let Some(answer) = receive(&mut reader) else {
        return Ok(None);
    };
    if !reader.buffer().is_empty() || Instant::now() >= deadline {
        return Ok(None);
    }
    child.stdin = Some(tx);
    child.stdout = Some(reader.into_inner().0);
    Ok(Some(answer))
}

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_protocol::automation::{FrameError, read_frame};
    use serde::Deserialize;
    use serde_json::{Value, json};
    use std::os::unix::net::UnixStream;
    use std::process::{Command as Process, Stdio};

    #[derive(Debug, PartialEq, Deserialize)]
    #[serde(tag = "status", rename_all = "lowercase", deny_unknown_fields)]
    enum Reply {
        Accepted {},
    }

    #[test]
    fn isolated_wait_drains_late_host_acknowledgement_before_retry() {
        let mut child = Process::new("/bin/sh")
            .args([
                "-c",
                r#"read -r req || exit 1
                /usr/bin/sleep 0.1
                echo '{"status":"advanced","virtual_ms":16}'
                read -r req || exit 2
                echo '{"status":"sampled","frame_id":42}'"#,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("mock host");
        let read = |reader: &mut dyn BufRead| read_frame::<Value>(reader, 128).ok().flatten();
        let deadline = Instant::now() + Duration::from_millis(50);
        let advance = exchange_until(&mut child, &json!({"advance_ms":16}), deadline, read);
        assert!(Instant::now() >= deadline);
        let sample = exchange(&mut child, &json!({"sample":7}), read);
        drop(child.stdin.take());
        let status = child.wait().expect("mock status");
        assert_eq!(
            advance,
            Ok(Some(json!({"status":"advanced","virtual_ms":16})))
        );
        assert_eq!(sample, Ok(Some(json!({"status":"sampled","frame_id":42}))));
        assert!(status.success());
    }

    #[test]
    fn incomplete_reply_stops_at_the_deadline() {
        let (rx, mut tx) = UnixStream::pair().expect("test socket pair");
        tx.write_all(b"{").expect("partial response");
        let mut reader = BufReader::new(Timed(rx, Instant::now() + Duration::from_millis(10)));
        assert!(matches!(
            read_frame::<Reply>(&mut reader, 128),
            Err(FrameError::Io(err)) if err.kind() == io::ErrorKind::TimedOut
        ));
    }
}
