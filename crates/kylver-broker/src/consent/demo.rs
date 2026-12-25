// SPDX-License-Identifier: MIT

use super::*;
use crate::grants::{Access, Caller, Grants, Target};
use crate::scene::{ActivityWatch, readiness};
use kylver_protocol::automation::{Capability, MAX_REPLY_BYTES, Reply, write_frame};
use kylver_protocol::ipc::{
    broker::{TrustedExecutable, readiness_path, scene},
    default_socket_path,
};
use serde_json::Value;
use std::io;
use std::num::NonZeroU64;

pub fn deliver_audio_demo(
    socket: &UnixStream,
    session: String,
    id: Value,
    deadline: Instant,
) -> io::Result<bool> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(async {
        let host = Host {
            rehearsal: scene::audio_demo_requested(),
            address: Address::session().ok()?,
            shell: std::env::current_exe().ok()?.with_file_name("kylver-shell"),
            control: default_socket_path(),
            compositor: TrustedExecutable::sibling("kylver", None)?,
        };
        host.deliver(
            socket,
            DeliverRequest {
                session,
                id,
                deadline,
            },
        )
        .await
    });
    result.transpose().map(|written| written.is_some())
}

struct Host {
    rehearsal: bool,
    address: Address,
    shell: PathBuf,
    control: PathBuf,
    compositor: TrustedExecutable,
}

struct DeliverRequest {
    session: String,
    id: Value,
    deadline: Instant,
}

impl Host {
    async fn deliver(self, socket: &UnixStream, req: DeliverRequest) -> Option<io::Result<()>> {
        let DeliverRequest {
            session,
            id,
            deadline,
        } = req;
        let prompt_deadline = deadline.min(Instant::now() + PROMPT_LIMIT);
        let (ticket_limit, stop_window) = if self.rehearsal {
            (
                Duration::from_secs(scene::AUDIO_DEMO_TICKET_SECONDS),
                Duration::from_secs(scene::AUDIO_DEMO_STOP_SECONDS),
            )
        } else {
            (Duration::from_secs(3), Duration::from_secs(1))
        };
        let deadline = deadline.min(prompt_deadline + ticket_limit);
        let target = super::AuthTarget {
            address: self.address,
            socket,
            expected: &self.shell,
            deadline,
        };
        let request = authenticated(target, async move |channel| {
            let display = timeout_at(
                prompt_deadline.into(),
                Display::connect(self.control, self.compositor),
            )
            .await
            .ok()??;
            if Instant::now() >= prompt_deadline || !display.owns_shell(&channel.shell.peer) {
                return None;
            }
            if self.rehearsal {
                eprintln!("Audio demo prompt requested");
            }
            let prompt = channel.prompt("BeginAudioInspection");
            let ticket = timeout_at(prompt_deadline.into(), prompt).await.ok()??;
            let Some(ticket) = NonZeroU64::new(ticket.body().deserialize().ok()?) else {
                eprintln!("Audio inspection not approved");
                return None;
            };
            let until = deadline.min(Instant::now() + ticket_limit);
            if self.rehearsal {
                eprintln!("Audio demo approved");
            }
            let caller = channel.client.caller(channel.socket, session)?;
            let approval = Approval {
                channel,
                caller,
                ticket,
                until,
            };
            timeout_at(until.into(), approval.inspect(display, id, stop_window))
                .await
                .ok()?
        });
        timeout_at(deadline.into(), request).await.ok()?
    }
}

impl Channel<'_> {
    async fn read_audio(&self, ticket: NonZeroU64) -> Option<(bool, u32)> {
        let reply = self
            .shell
            .call(
                self.bus.inner().connection(),
                "ReadAudioInspection",
                &ticket.get(),
            )
            .await?;
        let (muted, volume) = reply.body().deserialize().ok()?;
        (volume <= 150).then_some((muted, volume))
    }
}

struct Display {
    control: PathBuf,
    compositor: TrustedExecutable,
    pid: Pid,
    peer: Peer,
}

impl Display {
    async fn connect(control: PathBuf, compositor: TrustedExecutable) -> Option<Self> {
        let (pid, true) = readiness(&readiness_path(&control), &compositor).await? else {
            return None;
        };
        let peer = Peer::pin(pid, geteuid().as_raw(), None)?;
        Some(Self {
            control,
            compositor,
            pid,
            peer,
        })
    }

    fn owns_shell(&self, shell: &Peer) -> bool {
        // The trusted shell is a direct child of the compositor serving this socket.
        let Ok(status) = std::fs::read(shell.proc_exe.with_file_name("status")) else {
            return false;
        };
        let parent = status
            .split(|&c| c == b'\n')
            .find_map(|line| line.strip_prefix(b"PPid:"))
            .and_then(|field| std::str::from_utf8(field.trim_ascii()).ok())
            .and_then(|field| field.parse().ok())
            .and_then(Pid::from_raw);
        parent == Some(self.pid) && self.peer.current() && shell.current()
    }

    async fn present(self, until: Instant) -> Option<ActivityWatch> {
        // The protected prompt can still be closing when its decision reaches the broker.
        let path = readiness_path(&self.control);
        loop {
            let (pid, ready) = readiness(&path, &self.compositor).await?;
            if pid != self.pid || !self.peer.current() {
                return None;
            }
            if ready {
                break;
            }
            sleep(Duration::from_millis(20)).await;
        }
        let watch =
            ActivityWatch::open(&scene::path(&self.control), self.compositor, until).await?;
        (watch.compositor_pid()? == self.pid && self.peer.current()).then_some(watch)
    }
}

struct Approval<'a> {
    channel: &'a Channel<'a>,
    caller: Caller,
    ticket: NonZeroU64,
    until: Instant,
}

impl Approval<'_> {
    async fn inspect(
        self,
        display: Display,
        id: Value,
        stop_window: Duration,
    ) -> Option<io::Result<()>> {
        let caller = &self.caller;
        let access = Access {
            capability: Capability::AudioInspect,
            target: Target::DefaultAudio,
            generation: self.ticket.get(),
        };
        let mut grants = Grants::new(caller.clone(), self.until).ok()?;
        let pending = grants
            .request(caller, access.clone(), 1, self.until, Instant::now())
            .ok()?;
        let mut watch = display.present(self.until).await?;
        tokio::select! {
            biased;
            () = watch.revoked() => return None,
            () = sleep(stop_window) => {},
        }
        if !self.channel.trusted().await || !watch.current() {
            return None;
        }
        grants.resolve(caller, pending, true, Instant::now()).ok()?;
        let permit = grants.acquire(caller, &access, Instant::now()).ok()?;
        let (muted, volume) = tokio::select! {
            biased;
            () = watch.revoked() => return None,
            result = self.channel.read_audio(self.ticket) => result?,
        };
        let fields = [
            ("muted".into(), Value::Bool(muted)),
            ("volume_pct".into(), volume.into()),
        ];
        let reply = Reply::success(id, fields.into_iter().collect());
        let mut frame = Vec::new();
        write_frame(&mut frame, &reply, MAX_REPLY_BYTES).ok()?;
        if !self.channel.trusted().await || !watch.current() {
            return None;
        }
        grants
            .finish(caller, &access, permit, Instant::now())
            .ok()?;
        Some(write_once(self.channel.socket, &frame))
    }
}

#[cfg(test)]
mod tests;
