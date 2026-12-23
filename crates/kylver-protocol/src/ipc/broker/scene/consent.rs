// SPDX-License-Identifier: MIT

use std::io::{self, ErrorKind, IoSlice, IoSliceMut};
use std::mem::MaybeUninit;
use std::num::NonZeroU64;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, SocketAddrUnix, SocketType, getpeername, getsockname, recvmsg,
    sendmsg, sockopt,
};
use serde::{Deserialize, Serialize};

use super::{FRAME_BYTES, VERSION};
use crate::automation::write_frame;

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConsentBar {
    pub version: u32,
    pub status_bar: NonZeroU64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConsentLauncher {
    pub version: u32,
    pub launcher: NonZeroU64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConsentWindow {
    pub version: u32,
    pub focused_window: NonZeroU64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConsentWindowUpdates {
    pub version: u32,
    pub focused_window_updates: NonZeroU64,
}

fn named_client(fd: BorrowedFd<'_>) -> bool {
    sockopt::socket_type(fd) == Ok(SocketType::STREAM)
        && getsockname(fd)
            .and_then(SocketAddrUnix::try_from)
            .is_ok_and(|addr| addr.path_bytes().is_some())
        && getpeername(fd).is_ok_and(|peer| peer.is_some())
}

pub fn send_consent(
    peer: impl AsFd,
    request: ConsentBar,
    client: BorrowedFd<'_>,
) -> io::Result<()> {
    send_request(peer, request.version, request, client)
}

pub fn send_launcher_consent(
    peer: impl AsFd,
    request: ConsentLauncher,
    client: BorrowedFd<'_>,
) -> io::Result<()> {
    send_request(peer, request.version, request, client)
}

pub fn send_window_consent(
    peer: impl AsFd,
    request: ConsentWindow,
    client: BorrowedFd<'_>,
) -> io::Result<()> {
    send_request(peer, request.version, request, client)
}

pub fn send_window_updates_consent(
    peer: impl AsFd,
    request: ConsentWindowUpdates,
    client: BorrowedFd<'_>,
) -> io::Result<()> {
    send_request(peer, request.version, request, client)
}

fn send_request(
    peer: impl AsFd,
    version: u32,
    request: impl Serialize,
    client: BorrowedFd<'_>,
) -> io::Result<()> {
    if version != VERSION || !named_client(client) {
        return Err(ErrorKind::InvalidInput.into());
    }
    let mut frame = Vec::new();
    write_frame(&mut frame, &request, FRAME_BYTES).map_err(io::Error::other)?;
    let descriptors = [client];
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    if !control.push(SendAncillaryMessage::ScmRights(&descriptors)) {
        return Err(ErrorKind::InvalidInput.into());
    }
    let sent = sendmsg(
        peer,
        &[IoSlice::new(&frame)],
        &mut control,
        SendFlags::DONTWAIT | SendFlags::NOSIGNAL,
    )?;
    if sent != frame.len() {
        return Err(ErrorKind::WriteZero.into());
    }
    Ok(())
}

pub fn receive_request(peer: impl AsFd, bytes: &mut [u8]) -> io::Result<(usize, Option<OwnedFd>)> {
    if bytes.is_empty() {
        return Err(ErrorKind::InvalidInput.into());
    }
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(1))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let msg = recvmsg(
        peer,
        &mut [IoSliceMut::new(bytes)],
        &mut control,
        RecvFlags::DONTWAIT | RecvFlags::CMSG_CLOEXEC,
    )?;
    if msg
        .flags
        .intersects(ReturnFlags::CTRUNC | ReturnFlags::TRUNC)
    {
        return Err(ErrorKind::InvalidData.into());
    }
    let mut messages = control.drain();
    let Some(message) = messages.next() else {
        return Ok((msg.bytes, None));
    };
    let RecvAncillaryMessage::ScmRights(mut rights) = message else {
        return Err(ErrorKind::InvalidData.into());
    };
    let client = rights.next().ok_or(ErrorKind::InvalidData)?;
    if rights.next().is_some() || messages.next().is_some() || !named_client(client.as_fd()) {
        return Err(ErrorKind::InvalidData.into());
    }
    Ok((msg.bytes, Some(client)))
}
