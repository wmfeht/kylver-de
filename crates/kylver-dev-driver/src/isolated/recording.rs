// SPDX-License-Identifier: MIT

use std::io::BufRead;
use std::num::NonZeroU64;
use std::process::Child;
use std::time::{Duration, Instant};

use anyhow::{Result, ensure};
use kylver_protocol::automation::read_frame;
use serde::Deserialize;
use serde_json::json;

use super::{Isolated, app::Application, input};

const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "lowercase", deny_unknown_fields)]
enum Reply {
    Recording {},
    Recorded { frames: NonZeroU64 },
    Blocked {},
}

fn receive(reader: &mut dyn BufRead) -> Option<Reply> {
    read_frame(reader, 128).ok().flatten()
}

impl Isolated {
    pub(super) fn start_recording(&mut self) -> Result<()> {
        let windows: Vec<_> = self.apps.iter().map(Application::window_id).collect();
        let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
        start(&mut self.child, &windows).inspect_err(|_| drain(&mut self.child, deadline))?;
        self.recording = true;
        Ok(())
    }

    pub(crate) fn finish_recording(&mut self) -> Result<()> {
        if std::mem::take(&mut self.recording) {
            let deadline = Instant::now() + SHUTDOWN_TIMEOUT;
            stop(&mut self.child).inspect_err(|_| drain(&mut self.child, deadline))?;
        }
        Ok(())
    }
}

fn drain(child: &mut Child, deadline: Instant) {
    // Closing the command pipe lets the host reap its encoder if the reply was lost.
    child.stdin.take();
    while Instant::now() < deadline && matches!(child.try_wait(), Ok(None)) {
        std::thread::sleep(Duration::from_millis(10));
    }
}

fn start(child: &mut Child, windows: &[u64]) -> Result<()> {
    let reply = input::exchange(child, &json!({"record_windows": windows}), receive);
    ensure!(
        matches!(reply, Ok(Some(Reply::Recording {}))),
        "could not start recording"
    );
    Ok(())
}

fn stop(child: &mut Child) -> Result<()> {
    let reply = input::exchange_for(
        child,
        &json!({"stop_recording": true}),
        input::ExchangeWindow {
            submit_by: Instant::now() + Duration::from_millis(250),
            reply_timeout: SHUTDOWN_TIMEOUT,
        },
        receive,
    );
    let Ok(Some(Reply::Recorded { frames })) = reply else {
        anyhow::bail!("could not finish recording")
    };
    eprintln!("Recorded {frames} frames");
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::process::{Command, Stdio};

    use super::*;

    fn host(script: &str) -> Child {
        Command::new("/usr/bin/sh")
            .args(["-ec", script])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("test host")
    }

    #[test]
    fn recording_sends_only_bound_windows_and_waits_for_finalization() {
        let mut child = host(
            r#"
            read -r request
            test "$request" = '{"record_windows":[5,3,9]}'
            echo '{"status":"recording"}'
            read -r request
            test "$request" = '{"stop_recording":true}'
            echo '{"status":"recorded","frames":10}'
        "#,
        );
        start(&mut child, &[5, 3, 9]).expect("started");
        stop(&mut child).expect("finalized");
        assert!(child.wait().expect("exit").success());
    }

    #[test]
    fn recording_refuses_failed_start_and_empty_or_unconfirmed_output() {
        let mut child = host(r#"read -r request; echo '{"status":"blocked"}'"#);
        assert!(start(&mut child, &[1]).is_err());
        child.wait().expect("exit");
        for reply in [
            r#"echo '{"status":"blocked"}'"#,
            r#"echo '{"status":"recorded","frames":0}'"#,
            "exit 1",
        ] {
            let mut child = host(&format!("read -r request; {reply}"));
            assert!(stop(&mut child).is_err());
            child.wait().expect("exit");
        }
    }
}
