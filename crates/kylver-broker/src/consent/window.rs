// SPDX-License-Identifier: MIT

use std::io;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use kylver_protocol::automation::{ErrorCode, MAX_REPLY_BYTES, Reply, Request, write_frame};
use kylver_protocol::ipc::{
    broker::{TrustedExecutable, scene::path},
    default_socket_path,
};

use super::client::{Client, PROMPT_LIMIT, READ_WINDOW};
use crate::references::References;
use crate::scene::Channel;
use crate::window::{WindowInspection, WindowMode};

pub struct WindowSession {
    client: Client,
    deadline: Instant,
    window: WindowInspection,
    refs: References,
}

impl WindowSession {
    pub async fn request_focused(
        socket: &UnixStream,
        session: String,
        deadline: Instant,
        mode: WindowMode,
    ) -> Option<Self> {
        std::env::var_os("KYLVER_SOCKET").filter(|path| Path::new(path).is_absolute())?;
        let compositor = TrustedExecutable::sibling("kylver", None)?;
        let scene_path = path(&default_socket_path());
        let client = Client::pin(socket.try_clone().ok()?, session)?;
        let until = deadline.min(Instant::now() + PROMPT_LIMIT + Duration::from_secs(3));
        let request =
            Channel::consent_window(&scene_path, compositor, &client.socket, deadline, mode);
        let (watch, scene) = client.run(until, request).await.ok()??;
        let deadline = deadline.min(Instant::now() + READ_WINDOW);
        let window = WindowInspection::new(watch, scene, mode)?;
        let refs = client.authorize(window.access(), deadline)?;
        Some(Self {
            client,
            deadline,
            window,
            refs,
        })
    }

    pub fn surface(&self) -> &str {
        self.window.surface()
    }

    pub async fn deliver(&mut self, request: Request) -> io::Result<bool> {
        let id = request.id.clone();
        let query = self
            .window
            .query(&mut self.refs, &self.client.caller, request);
        let reply = match self.client.run(self.deadline, query).await {
            Ok(Ok(reply)) => reply,
            Ok(Err(ErrorCode::CursorExpired)) => {
                Reply::failure(id, ErrorCode::CursorExpired, "window cursor expired")
            }
            _ => return Ok(false),
        };
        let mut frame = Vec::new();
        write_frame(&mut frame, &reply, MAX_REPLY_BYTES).map_err(io::Error::other)?;
        if self.client.check(self.deadline).is_err() || !self.window.current() {
            return Ok(false);
        }
        super::write_once(&self.client.socket, &frame)?;
        Ok(true)
    }
}
