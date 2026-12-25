// SPDX-License-Identifier: MIT

use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;

use super::super::ConsentPrompt;
use super::super::peer::Peer;
use super::super::tests::fixture;
use super::*;

const OWNER: &str = ":1.42";

fn approve(prompt: ConsentPrompt) -> bool {
    prompt.answer(true);
    true
}

fn pending_session(label: &str) -> (PendingSession, UnixStream) {
    let (socket, other) = UnixStream::pair().expect("socket");
    let broker = Peer::client(&socket).expect("broker");
    let client = Peer::client(&socket).expect("client");
    (
        PendingSession {
            broker_owner: OWNER.into(),
            label: label.into(),
            caller: Caller {
                broker,
                client,
                socket,
            },
        },
        other,
    )
}

struct FakeSink<'a> {
    node_id: u32,
    name: &'a str,
    muted: bool,
    vol: f64,
}

fn write_fake_sink(dir: &tempfile::TempDir, sink: FakeSink<'_>) {
    let state = dir.path().join("state");
    std::fs::write(
        &state,
        format!(
            "{}\n{}\n{}\n{}\n",
            sink.node_id, sink.name, sink.muted, sink.vol
        ),
    )
    .expect("state");
}

fn fake_pipewire(dir: &tempfile::TempDir, sink: FakeSink<'_>) -> PipeWireService {
    write_fake_sink(dir, sink);
    let state = dir.path().join("state");

    let dump_script = dir.path().join("pw-dump");
    let dump_body = format!(
        r#"#!/bin/sh
# SPDX-License-Identifier: MIT
{{
  read NODE
  read SINK
  read MUTED
  read VOL
}} < "{state}"
cat <<EOF_DUMP
[
  {{"type":"PipeWire:Interface:Metadata","props":{{"metadata.name":"default"}},
   "metadata":[{{"subject":0,"key":"default.audio.sink","value":{{"name":"$SINK"}}}}]}},
  {{"id":$NODE,"type":"PipeWire:Interface:Node","info":{{
   "props":{{"node.name":"$SINK","media.class":"Audio/Sink"}},
   "params":{{"Props":[{{"mute":$MUTED,"channelVolumes":[$VOL,$VOL]}}]}}}}}}
]
EOF_DUMP"#,
        state = state.display()
    );
    std::fs::write(&dump_script, dump_body).expect("dump");
    std::fs::set_permissions(&dump_script, std::fs::Permissions::from_mode(0o700)).expect("chmod");

    let wpctl_script = dir.path().join("wpctl");
    let wpctl_body = format!(
        r#"#!/bin/sh
# SPDX-License-Identifier: MIT
if [ "$1" = "set-mute" ]; then
  {{
    read NODE
    read SINK
    read _OLD
    read VOL
  }} < "{state}"
  if [ "$2" = "$NODE" ]; then
    if [ "$3" = "1" ]; then NEXT=true; else NEXT=false; fi
    printf '%s\n%s\n%s\n%s\n' "$NODE" "$SINK" "$NEXT" "$VOL" > "{state}"
    exit 0
  fi
fi
exit 1"#,
        state = state.display()
    );
    std::fs::write(&wpctl_script, wpctl_body).expect("wpctl");
    std::fs::set_permissions(&wpctl_script, std::fs::Permissions::from_mode(0o700)).expect("chmod");

    PipeWireService::offline_with_programs(
        dump_script.to_string_lossy(),
        wpctl_script.to_string_lossy(),
    )
}

fn check<'a>(token: &'a str, broker_owner: &'a str, capability: &'a str) -> TicketCheck<'a> {
    TicketCheck {
        token,
        broker_owner,
        capability,
    }
}

fn ticket_with_deadline(service: &AgentConsentService, deadline: Instant) -> (String, UnixStream) {
    let (pending, peer) = pending_session("test");
    let epoch = service.revocations.load(Ordering::Acquire);
    let ticket = LiveTicket {
        prompt_id: 1,
        broker_owner: pending.broker_owner,
        caller_pid: pending.caller.client.raw_pid(),
        capabilities: [CAP_AUDIO_INSPECT.to_owned()].into_iter().collect(),
        deadline,
        revoked: false,
        revocation_epoch: epoch,
        caller: pending.caller,
    };
    let token = service
        .live_tickets
        .issue(ticket, &service.revocations)
        .expect("issue")
        .expect("current");
    (token, peer)
}

async fn issue_token(service: &AgentConsentService, caps: &[&str]) -> (String, UnixStream) {
    let (pending, peer) = pending_session("test");
    let req = ValidatedLiveRequest::parse(
        "sandboxed",
        caps.iter().map(|c| (*c).to_owned()).collect(),
        60,
    )
    .expect("valid");
    let (ok, token) = service
        .request_live_session_with_caller(pending, req)
        .await
        .expect("issue");
    assert!(ok);
    (token, peer)
}

#[test]
fn validates_live_request_inputs() {
    assert!(ValidatedLiveRequest::parse("sandboxed", vec!["inspect".into()], 120).is_ok());
    assert!(
        ValidatedLiveRequest::parse("local-unconfined", vec!["audio.inspect".into()], 1).is_ok()
    );
    assert!(ValidatedLiveRequest::parse("invalid", vec!["inspect".into()], 60).is_err());
    assert!(ValidatedLiveRequest::parse("sandboxed", vec![], 60).is_err());
    assert!(ValidatedLiveRequest::parse("sandboxed", vec!["nope".into()], 60).is_err());
    assert!(ValidatedLiveRequest::parse("sandboxed", vec!["inspect".into()], 0).is_err());
    assert!(ValidatedLiveRequest::parse("sandboxed", vec!["inspect".into()], 3601).is_err());
}

#[test]
fn issues_high_entropy_tickets_and_enforces_owner_capability_and_revoke() {
    let (hub, service) = fixture(approve);
    hub.runtime_handle().block_on(async {
        let (token, _peer) = issue_token(&service, &[CAP_AUDIO_INSPECT]).await;
        assert_eq!(token.len(), 64);
        assert!(token.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(
            service.check_live_ticket(&check(&token, OWNER, CAP_AUDIO_INSPECT)),
            Ok(())
        );
        assert_eq!(
            service.check_live_ticket(&check(&token, OWNER, CAP_AUDIO_SET_MUTED)),
            Err(ERR_DENIED)
        );
        assert_eq!(
            service.check_live_ticket(&check(&token, ":1.99", CAP_AUDIO_INSPECT)),
            Err(ERR_REVOKED)
        );
        service.revoke_live_session_inner(":1.99", &token);
        assert_eq!(
            service.check_live_ticket(&check(&token, OWNER, CAP_AUDIO_INSPECT)),
            Ok(())
        );
        service.revoke_live_session_inner(OWNER, &token);
        assert_eq!(
            service.check_live_ticket(&check(&token, OWNER, CAP_AUDIO_INSPECT)),
            Err(ERR_REVOKED)
        );
    });
}

#[test]
fn enforces_ticket_expiry_and_lock_revocation() {
    let (hub, service) = fixture(approve);
    let (expired_pending, _p0) = pending_session("expired");
    let expired_ticket = LiveTicket {
        prompt_id: 1,
        broker_owner: expired_pending.broker_owner,
        caller_pid: expired_pending.caller.client.raw_pid(),
        capabilities: [CAP_AUDIO_INSPECT.to_owned()].into_iter().collect(),
        deadline: Instant::now() - Duration::from_secs(1),
        revoked: false,
        revocation_epoch: service.revocations.load(Ordering::Acquire),
        caller: expired_pending.caller,
    };
    assert_eq!(
        service
            .live_tickets
            .issue(expired_ticket, &service.revocations)
            .expect("issue"),
        None
    );

    let (active, _p2) = ticket_with_deadline(&service, Instant::now() + Duration::from_secs(60));
    assert_eq!(
        service.check_live_ticket(&check(&active, OWNER, CAP_AUDIO_INSPECT)),
        Ok(())
    );
    let mut snap = hub.snapshot().compositor.raw().clone();
    snap.locked = true;
    hub.update_compositor_snapshot(snap);
    service.revocations.fetch_add(1, Ordering::Release);
    service.live_tickets.revoke_all();
    assert_eq!(
        service.check_live_ticket(&check(&active, OWNER, CAP_AUDIO_INSPECT)),
        Err(ERR_REVOKED)
    );
}

#[test]
fn rejects_ticket_issued_after_revocation_epoch_advances() {
    let (_hub, service) = fixture(approve);
    let (pending, _peer) = pending_session("race");
    let stale_epoch = service.revocations.load(Ordering::Acquire);
    service.revocations.fetch_add(1, Ordering::Release);
    let ticket = LiveTicket {
        prompt_id: 9,
        broker_owner: pending.broker_owner,
        caller_pid: pending.caller.client.raw_pid(),
        capabilities: [CAP_AUDIO_INSPECT.to_owned()].into_iter().collect(),
        deadline: Instant::now() + Duration::from_secs(60),
        revoked: false,
        revocation_epoch: stale_epoch,
        caller: pending.caller,
    };
    assert_eq!(
        service
            .live_tickets
            .issue(ticket, &service.revocations)
            .expect("issue"),
        None
    );
}

#[test]
fn audio_set_muted_preserves_volume_is_idempotent_and_rejects_stale_device() {
    let dir = tempfile::tempdir().expect("tempdir");
    // cubic volume 0.125 -> linear 0.5 -> 50%
    let pw = fake_pipewire(
        &dir,
        FakeSink {
            node_id: 7,
            name: "alsa_speaker",
            muted: false,
            vol: 0.125,
        },
    );
    let (hub, service) = fixture(approve);
    hub.runtime_handle().block_on(async {
        let (token, _p1) = issue_token(&service, &[CAP_AUDIO_INSPECT, CAP_AUDIO_SET_MUTED]).await;
        let observed = service
            .inspect_default_audio_inner(OWNER, &token, &pw)
            .await;
        assert_eq!(
            observed,
            (true, false, 50, "7:alsa_speaker".into(), String::new())
        );

        let args = MuteAudioArgs {
            ticket: token.clone(),
            device_id: "7:alsa_speaker".into(),
            muted: true,
            still_default: true,
        };
        assert_eq!(
            service
                .set_default_audio_muted_inner(OWNER, &args, &pw)
                .await,
            (true, true, 50, String::new())
        );
        assert_eq!(
            service
                .set_default_audio_muted_inner(OWNER, &args, &pw)
                .await,
            (true, false, 50, String::new())
        );

        let not_default = MuteAudioArgs {
            ticket: token.clone(),
            device_id: "7:alsa_speaker".into(),
            muted: false,
            still_default: false,
        };
        assert_eq!(
            service
                .set_default_audio_muted_inner(OWNER, &not_default, &pw)
                .await,
            (false, false, 0, ERR_STALE.into())
        );

        write_fake_sink(
            &dir,
            FakeSink {
                node_id: 9,
                name: "usb_headset",
                muted: false,
                vol: 0.216,
            },
        );
        assert_eq!(
            service
                .set_default_audio_muted_inner(OWNER, &args, &pw)
                .await,
            (false, false, 0, ERR_STALE.into())
        );
    });
}

#[test]
fn audio_endpoints_deny_wrong_capability_and_revoked_ticket() {
    let dir = tempfile::tempdir().expect("tempdir");
    let pw = fake_pipewire(
        &dir,
        FakeSink {
            node_id: 9,
            name: "usb_headset",
            muted: false,
            vol: 0.216,
        },
    );
    let (hub, service) = fixture(approve);
    hub.runtime_handle().block_on(async {
        let (ro_token, _p1) = issue_token(&service, &[CAP_AUDIO_INSPECT]).await;
        let args = MuteAudioArgs {
            ticket: ro_token.clone(),
            device_id: "9:usb_headset".into(),
            muted: true,
            still_default: true,
        };
        assert_eq!(
            service
                .set_default_audio_muted_inner(OWNER, &args, &pw)
                .await,
            (false, false, 0, ERR_DENIED.into())
        );
        service.revoke_live_session_inner(OWNER, &ro_token);
        assert_eq!(
            service
                .inspect_default_audio_inner(OWNER, &ro_token, &pw)
                .await,
            (false, false, 0, String::new(), ERR_REVOKED.into())
        );
    });
}
