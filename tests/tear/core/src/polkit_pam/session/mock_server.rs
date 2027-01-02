// SPDX-License-Identifier: MIT

use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::mpsc;
use tokio::task::AbortHandle;

pub enum ServerCmd {
    Write(Vec<u8>),
    ShutdownWrite,
}

pub enum ServerEvent {
    Connected {
        conn_id: u64,
        username: String,
        cookie: String,
        cmd_tx: mpsc::UnboundedSender<ServerCmd>,
    },
    Response {
        conn_id: u64,
        line: String,
    },
    Closed {
        conn_id: u64,
    },
    WriteFailed {
        conn_id: u64,
    },
}

pub struct MockServer {
    handles: Arc<Mutex<Vec<AbortHandle>>>,
}

impl MockServer {
    pub fn start(
        rt: &tokio::runtime::Handle,
        sock_path: &Path,
    ) -> std::io::Result<(Self, mpsc::UnboundedReceiver<ServerEvent>)> {
        let listener = {
            let _guard = rt.enter();
            UnixListener::bind(sock_path)?
        };
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let handles = Arc::new(Mutex::new(Vec::new()));
        let handles_bg = Arc::clone(&handles);
        let next_id = Arc::new(AtomicU64::new(1));

        let accept = rt.spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let conn_id = next_id.fetch_add(1, Ordering::Relaxed);
                let tx = event_tx.clone();
                let child_handles = Arc::clone(&handles_bg);
                let h = tokio::spawn(handle_conn(stream, conn_id, tx, child_handles));
                handles_bg
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(h.abort_handle());
            }
        });
        handles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(accept.abort_handle());

        Ok((Self { handles }, event_rx))
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        let handles: Vec<AbortHandle> = self
            .handles
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .drain(..)
            .collect();
        for h in handles {
            h.abort();
        }
    }
}

async fn handle_conn(
    stream: UnixStream,
    conn_id: u64,
    event_tx: mpsc::UnboundedSender<ServerEvent>,
    handles: Arc<Mutex<Vec<AbortHandle>>>,
) {
    let (read_half, mut write_half) = stream.into_split();
    let mut lines = BufReader::new(read_half).lines();
    let Ok(Ok(Some(username))) =
        tokio::time::timeout(Duration::from_millis(500), lines.next_line()).await
    else {
        let _ = event_tx.send(ServerEvent::Closed { conn_id });
        return;
    };
    let Ok(Ok(Some(cookie))) =
        tokio::time::timeout(Duration::from_millis(500), lines.next_line()).await
    else {
        let _ = event_tx.send(ServerEvent::Closed { conn_id });
        return;
    };

    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
    if event_tx
        .send(ServerEvent::Connected {
            conn_id,
            username,
            cookie,
            cmd_tx,
        })
        .is_err()
    {
        return;
    }

    let write_tx = event_tx.clone();
    let writer = tokio::spawn(async move {
        while let Some(cmd) = cmd_rx.recv().await {
            match cmd {
                ServerCmd::Write(bytes) => {
                    if write_half.write_all(&bytes).await.is_err()
                        || write_half.flush().await.is_err()
                    {
                        let _ = write_tx.send(ServerEvent::WriteFailed { conn_id });
                        break;
                    }
                }
                ServerCmd::ShutdownWrite => {
                    let _ = write_half.shutdown().await;
                    break;
                }
            }
        }
        drop(write_half);
    });
    handles
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .push(writer.abort_handle());

    while let Ok(Some(line)) = lines.next_line().await {
        if event_tx
            .send(ServerEvent::Response { conn_id, line })
            .is_err()
        {
            break;
        }
    }
    let _ = event_tx.send(ServerEvent::Closed { conn_id });
}
