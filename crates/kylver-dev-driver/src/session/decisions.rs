// SPDX-License-Identifier: MIT

use std::io::{self, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use kylver_protocol::automation::{
    decisions::{MAX_FRAME_BYTES, Ranking, Request, Response},
    read_frame, write_frame,
};
use kylver_protocol::ipc::broker::TrustedExecutable;
use rustix::net::{AddressFamily, SocketAddrUnix, SocketFlags, SocketType, connect, socket_with};

pub(super) struct Client {
    path: Option<PathBuf>,
    stream: Option<UnixStream>,
}

impl Client {
    pub(super) fn new(path: Option<&Path>) -> Self {
        Self {
            path: path.map(Path::to_owned),
            stream: None,
        }
    }

    pub(super) fn rank(&mut self, request: &Request) -> Option<Ranking> {
        if !request.is_valid() {
            return None;
        }
        let deadline = Instant::now() + Duration::from_secs(9);
        let stream = match self.stream.take() {
            Some(stream) => stream,
            None => connect_broker(&self.path.take()?)?,
        };
        let mut exchange = Exchange { stream, deadline };
        write_frame(&mut exchange, request, MAX_FRAME_BYTES).ok()?;
        let mut reader = BufReader::new(exchange);
        let response: Response = read_frame(&mut reader, MAX_FRAME_BYTES).ok()??;
        if !reader.buffer().is_empty() || Instant::now() >= deadline {
            return None;
        }
        self.stream = Some(reader.into_inner().stream);
        response.ranking.filter(|ranking| request.accepts(ranking))
    }
}

fn connect_broker(path: &Path) -> Option<UnixStream> {
    let broker = TrustedExecutable::sibling("kylver-broker", None)?;
    let address = SocketAddrUnix::new(path).ok()?;
    let fd = socket_with(
        AddressFamily::UNIX,
        SocketType::STREAM,
        SocketFlags::CLOEXEC | SocketFlags::NONBLOCK,
        None,
    )
    .ok()?;
    connect(&fd, &address).ok()?;
    let stream = UnixStream::from(fd);
    if !broker.authenticates(&stream) {
        return None;
    }
    stream.set_nonblocking(false).ok()?;
    Some(stream)
}

struct Exchange {
    stream: UnixStream,
    deadline: Instant,
}

impl Exchange {
    fn remaining(&self) -> io::Result<Duration> {
        self.deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| io::ErrorKind::TimedOut.into())
    }
}

impl Read for Exchange {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(Some(self.remaining()?))?;
        self.stream.read(buf)
    }
}

impl Write for Exchange {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(Some(self.remaining()?))?;
        self.stream.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}
