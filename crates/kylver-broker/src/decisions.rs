// SPDX-License-Identifier: MIT

use std::fs::{self, Permissions};
use std::io::BufReader;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use kylver_broker::gemini::Gemini;
use kylver_protocol::automation::{
    decisions::{MAX_FRAME_BYTES, Ranking, Request, Response},
    read_frame, write_frame,
};
use kylver_protocol::ipc::broker::TrustedExecutable;
use rustix::event::{PollFd, PollFlags, Timespec, poll};

use crate::{Reader, SESSION_LIFETIME, decisions_config::Config, private_directory};

const UNAVAILABLE: &str = "decisions provider unavailable";

pub fn run(socket: &Path, config: Option<&Path>) -> Result<()> {
    let config = Config::load(config)?;
    let key = config.api_key().context(UNAVAILABLE)?;
    let timeout = Duration::from_millis(config.timeout_ms);
    let provider =
        Gemini::new(&config.model, key, timeout, config.send_crop).context(UNAVAILABLE)?;
    let driver = TrustedExecutable::sibling("kylver-dev-driver", None)
        .context("missing sibling kylver-dev-driver")?;
    let stream = accept_once(socket)?;
    serve(&stream, &driver, &config, |request| provider.rank(request))
}

struct Endpoint<'a> {
    path: &'a Path,
    identity: (u64, u64),
}

impl Drop for Endpoint<'_> {
    fn drop(&mut self) {
        if self
            .path
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_socket() && (m.dev(), m.ino()) == self.identity)
        {
            let _ = fs::remove_file(self.path);
        }
    }
}

fn accept_once(path: &Path) -> Result<UnixStream> {
    private_directory(path.parent().context("missing socket directory")?)?;
    let listener = UnixListener::bind(path)?;
    let metadata = path.symlink_metadata()?;
    ensure!(metadata.file_type().is_socket(), "invalid decisions socket");
    let _endpoint = Endpoint {
        path,
        identity: (metadata.dev(), metadata.ino()),
    };
    fs::set_permissions(path, Permissions::from_mode(0o600))?;
    listener.set_nonblocking(true)?;
    let timeout = Timespec {
        tv_sec: SESSION_LIFETIME.as_secs() as _,
        tv_nsec: 0,
    };
    let mut fds = [PollFd::new(&listener, PollFlags::IN)];
    ensure!(
        poll(&mut fds, Some(&timeout))? != 0,
        "decisions socket expired"
    );
    let (client, _) = listener.accept()?;
    Ok(client)
}

fn active(peer: &UnixStream, driver: &TrustedExecutable, deadline: Instant) -> bool {
    let mut fds = [PollFd::new(peer, PollFlags::RDHUP)];
    Instant::now() < deadline
        && driver.authenticates(peer)
        && matches!(poll(&mut fds, Some(&Timespec::default())), Ok(0))
}

fn serve(
    mut stream: &UnixStream,
    driver: &TrustedExecutable,
    config: &Config,
    mut rank: impl FnMut(&Request) -> Option<Ranking>,
) -> Result<()> {
    let deadline = Instant::now() + SESSION_LIFETIME;
    ensure!(
        config.enabled && driver.authenticates(stream),
        "decisions denied"
    );
    stream.set_write_timeout(Some(Duration::from_secs(1)))?;
    let mut reader = BufReader::new(Reader {
        stream,
        deadline,
        owner: None,
    });
    for _ in 0..config.max_requests {
        let Some(mut request) = read_frame::<Request>(&mut reader, MAX_FRAME_BYTES)? else {
            break;
        };
        if !config.send_crop {
            request.png_base64 = None;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining <= Duration::from_millis(config.timeout_ms)
            || !active(stream, driver, deadline)
        {
            break;
        }
        let ranking = if request.is_valid() {
            rank(&request).filter(|ranking| request.accepts(ranking))
        } else {
            None
        };
        if !active(stream, driver, deadline) {
            break;
        }
        write_frame(&mut stream, &Response { ranking }, MAX_FRAME_BYTES)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
