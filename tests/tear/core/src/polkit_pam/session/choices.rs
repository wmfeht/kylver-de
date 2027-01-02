// SPDX-License-Identifier: MIT

use kylver_tear_support::composite::Choice;

use super::{FallbackMode, HelperMsg, LineProbeMode, PpsAction, ServerTarget};

pub(super) fn all() -> Vec<Choice<PpsAction>> {
    let mut out = Vec::new();
    enqueue_choices(&mut out);
    server_choices(&mut out);
    session_choices(&mut out);
    probe_choices(&mut out);
    out
}

fn enqueue_choices(out: &mut Vec<Choice<PpsAction>>) {
    for (cookie, users) in [
        ("q-1", vec!["alice", "root"]),
        ("q-2", vec!["alice", "root"]),
        ("q-3", vec!["root"]),
    ] {
        out.push(Choice::exact(PpsAction::EnqueuePolkit {
            cookie: cookie.to_owned(),
            users: users.into_iter().map(str::to_owned).collect(),
        }));
    }
    out.push(Choice::exact(PpsAction::EnqueueDriveUnlock {
        device: "/dev/nvme0n1p3".to_owned(),
        label: "Vault".to_owned(),
    }));
}

fn server_choices(out: &mut Vec<Choice<PpsAction>>) {
    let msgs = [
        HelperMsg::Info("Place finger on reader".to_owned()),
        HelperMsg::Info("Touch security key".to_owned()),
        HelperMsg::Error("Invalid code".to_owned()),
        HelperMsg::EmptyInfo,
        HelperMsg::EmptyError,
        HelperMsg::PromptOff("Password: ".to_owned()),
        HelperMsg::PromptOn("OTP code: ".to_owned()),
        HelperMsg::Unknown("DEBUG_NOISE".to_owned()),
        HelperMsg::Success,
        HelperMsg::Failure,
        HelperMsg::CloseEof,
    ];
    for msg in msgs {
        out.push(Choice::exact(PpsAction::ServerSend {
            target: ServerTarget::Front,
            msg,
        }));
    }
    for msg in [
        HelperMsg::Info("Stale info".to_owned()),
        HelperMsg::Error("Stale error".to_owned()),
        HelperMsg::PromptOff("Stale prompt: ".to_owned()),
        HelperMsg::Success,
        HelperMsg::Failure,
    ] {
        out.push(Choice::exact(PpsAction::ServerSend {
            target: ServerTarget::LastStale,
            msg,
        }));
    }
    for msg in [
        HelperMsg::PromptOff("Queued prompt: ".to_owned()),
        HelperMsg::Success,
        HelperMsg::Failure,
    ] {
        out.push(Choice::exact(PpsAction::ServerSend {
            target: ServerTarget::Cookie("q-2".to_owned()),
            msg,
        }));
    }
    for batch in [
        vec![
            HelperMsg::Info("Enter password then OTP".to_owned()),
            HelperMsg::PromptOff("Password: ".to_owned()),
        ],
        vec![
            HelperMsg::Error("Wrong OTP".to_owned()),
            HelperMsg::PromptOn("OTP code: ".to_owned()),
        ],
        vec![HelperMsg::Info("Verified".to_owned()), HelperMsg::Success],
        vec![HelperMsg::Error("Denied".to_owned()), HelperMsg::Failure],
        vec![
            HelperMsg::Info("Enter password then OTP".to_owned()),
            HelperMsg::PromptOff("Password: ".to_owned()),
            HelperMsg::Failure,
        ],
        vec![
            HelperMsg::Info("Place finger on reader".to_owned()),
            HelperMsg::Failure,
        ],
    ] {
        out.push(Choice::exact(PpsAction::ServerSendBatch { msgs: batch }));
    }
}

fn session_choices(out: &mut Vec<Choice<PpsAction>>) {
    for (cookie, username, secret) in [
        ("q-1", "alice", "pw-1"),
        ("q-1", "alice", "pw-2"),
        ("q-1", "root", "root-pw"),
        ("q-2", "alice", "q2-pw"),
        ("q-2", "root", "q2-root"),
    ] {
        out.push(Choice::exact(PpsAction::SubmitStart {
            cookie: cookie.to_owned(),
            username: username.to_owned(),
            secret: secret.to_owned(),
        }));
    }
    for (cookie, username) in [
        ("q-1", "root"),
        ("q-1", "alice"),
        ("q-1", "mallory"),
        ("q-2", "root"),
        ("missing", "root"),
    ] {
        out.push(Choice::exact(PpsAction::SelectIdentity {
            cookie: cookie.to_owned(),
            username: username.to_owned(),
        }));
    }
    for cookie in ["q-1", "q-2", "drive-unlock:/dev/nvme0n1p3", "missing"] {
        out.push(Choice::exact(PpsAction::RestartSession {
            cookie: cookie.to_owned(),
        }));
        out.push(Choice::exact(PpsAction::Cancel {
            cookie: cookie.to_owned(),
        }));
    }
    out.push(Choice::exact(PpsAction::CancelAll));
    out.push(Choice::exact(PpsAction::DrainSubmits));
}

fn probe_choices(out: &mut Vec<Choice<PpsAction>>) {
    for (cookie, username) in [
        ("", "alice"),
        ("q-1\ninjected", "alice"),
        ("q-1", "mallory"),
        ("q-1", "-alice"),
        ("missing", "alice"),
    ] {
        out.push(Choice::exact(PpsAction::InvalidSubmitProbe {
            cookie: cookie.to_owned(),
            username: username.to_owned(),
        }));
    }
    for mode in [
        FallbackMode::Exit0WithoutSuccess,
        FallbackMode::SuccessWithExit1,
        FallbackMode::MultiStepSuccess,
    ] {
        out.push(Choice::exact(PpsAction::FallbackProcessProbe { mode }));
    }
    for line in [
        "PAM_PROMPT_ECHO_OFF Password: \n",
        "PAM_PROMPT_ECHO_ON OTP:\r\n",
        "PAM_PROMPT_ECHO_OFF_BOGUS foo",
        "PAM_PROMPT_ECHO_ON_BOGUS foo",
        "PAM_ERROR_MSG_BOGUS bar",
        "PAM_TEXT_INFO_BOGUS baz",
        "PAM_TEXT_INFO \n",
        "PAM_ERROR_MSG \n",
        "SUCCESS\n",
        "SUCCESS_EXTRA\n",
        "FAILURE\n",
        "FAILURE_EXTRA\n",
    ] {
        out.push(Choice::exact(PpsAction::HelperLineProbe {
            line: line.to_owned(),
        }));
    }
    for terminal in [HelperMsg::Success, HelperMsg::Failure, HelperMsg::CloseEof] {
        out.push(Choice::exact(PpsAction::StartingRaceProbe { terminal }));
    }
    out.push(Choice::exact(PpsAction::RestartAndSelectRaceProbe));
    out.push(Choice::exact(PpsAction::QueuedSecretEchoOnProbe));
    out.push(Choice::exact(PpsAction::ClosedWaiterEchoOffProbe));
    out.push(Choice::exact(PpsAction::IdentitySwitchStaleSuccessProbe));
    for from_awaiting_prompt in [false, true] {
        out.push(Choice::exact(PpsAction::DropSubmitCancelProbe {
            from_awaiting_prompt,
        }));
    }
    for (queued_secret, send_prompt) in [(false, true), (true, true), (false, false)] {
        out.push(Choice::exact(PpsAction::PromptedInfoClearProbe {
            queued_secret,
            send_prompt,
        }));
    }
    out.push(Choice::exact(PpsAction::EmptyIdentitiesProbe));
    for mode in [
        LineProbeMode::OverLimitNoNewline,
        LineProbeMode::OverLimitWithNewline,
        LineProbeMode::OverLimitAfterPrompt,
        LineProbeMode::ExactLimit,
        LineProbeMode::InvalidUtf8,
    ] {
        out.push(Choice::exact(PpsAction::OversizedLineProbe { mode }));
    }
}
