// SPDX-License-Identifier: MIT

use tear_host::Choice;

use super::PppAction;

pub(super) fn all() -> Vec<Choice<PppAction>> {
    let mut out = Vec::new();
    polkit_choices(&mut out);
    pam_choices(&mut out);
    picker_choices(&mut out);
    out
}

fn polkit_choices(out: &mut Vec<Choice<PppAction>>) {
    for (cookie, action, users) in [
        (
            "ck-1",
            "org.freedesktop.systemd1.manage-units",
            vec!["alice", "root"],
        ),
        ("ck-2", "org.kylver.update", vec!["root"]),
    ] {
        out.push(Choice::exact(PppAction::PolkitEnqueue {
            cookie: cookie.to_owned(),
            action_id: action.to_owned(),
            users: users.into_iter().map(str::to_owned).collect(),
        }));
    }
    for (device, label) in [
        ("/dev/nvme0n1p3", "Data Vault"),
        ("/dev/mapper/crypt+home", "Home"),
        ("/dev/../etc/shadow", "Escape"),
        ("-/dev/sda1", "Flag"),
        ("/etc/passwd", "Outside"),
    ] {
        out.push(Choice::exact(PppAction::PolkitUnlockDrive {
            device: device.to_owned(),
            label: label.to_owned(),
        }));
    }
    for (cookie, user) in [("ck-1", "root"), ("ck-1", "mallory"), ("missing", "root")] {
        out.push(Choice::exact(PppAction::PolkitSelectIdentity {
            cookie: cookie.to_owned(),
            username: user.to_owned(),
        }));
    }
    for cookie in ["ck-1", "ck-2", "drive-unlock:/dev/nvme0n1p3", "unknown"] {
        out.push(Choice::exact(PppAction::PolkitCancel(cookie.to_owned())));
    }
    out.push(Choice::exact(PppAction::PolkitCancelAll));
    for (cookie, user, device, line) in [
        ("ok-cookie", "alice", "/dev/sda2", "SUCCESS\r\n"),
        ("bad\ncookie", "-alice", "/dev/./sda2", "FAILURE\n"),
        (
            "bad\0cookie",
            "alice\0",
            "/dev//sda2",
            "PAM_PROMPT_ECHO_OFF Password: ",
        ),
        ("", "bob", "/dev/sda 2", "PAM_PROMPT_ECHO_ON Code: "),
        ("ok-2", "alice ", "/dev/sda;rm", "PAM_ERROR_MSG Bad auth"),
        ("ok-3", "alice", "/dev/dm-0", "PAM_TEXT_INFO Welcome"),
        ("ok-4", "alice", "/dev/nvme0n1", "UNKNOWN_LINE"),
    ] {
        out.push(Choice::exact(PppAction::PolkitCheckValidation {
            cookie: cookie.to_owned(),
            username: user.to_owned(),
            device: device.to_owned(),
            helper_line: line.to_owned(),
        }));
    }
    out.push(Choice::exact(PppAction::PolkitCheckIdentitiesAndPasswd));
    for case in [
        super::attribution::AttributionCase::ExpectSanitization,
        super::attribution::AttributionCase::ExpectLifecycle,
        super::attribution::AttributionCase::StrictArgsAndNonUtf8,
        super::attribution::AttributionCase::ExitedAndRecycledAndOrder,
        super::attribution::AttributionCase::TruncatedEnviron,
    ] {
        out.push(Choice::exact(PppAction::PolkitCheckAttribution(case)));
    }
}

fn pam_choices(out: &mut Vec<Choice<PppAction>>) {
    for (push_str, pop_count, take_and_clear) in [
        ("abc", 1, false),
        ("🔐日本語é", 2, false),
        (
            "a_very_long_passphrase_exceeding_initial_sixty_four_byte_capacity_0123456789",
            5,
            true,
        ),
        ("", 3, true),
    ] {
        out.push(Choice::exact(PppAction::PamSecretOp {
            push_str: push_str.to_owned(),
            pop_count,
            take_and_clear,
        }));
    }
    for (username, password, force_mode) in [
        ("alice", "correct-pw", 0),
        ("alice", "wrong-pw", 0),
        ("  ", "correct-pw", 0),
        ("alice", "wrong-pw", 1),
        ("alice", "correct-pw", 2),
        ("alice", "correct-pw", 3),
    ] {
        out.push(Choice::exact(PppAction::PamSubmit {
            username: username.to_owned(),
            password: password.to_owned(),
            force_mode,
        }));
    }
    for (status, err_msg, info_msg, override_name) in [
        (0, "", "", Some("custom-lock")),
        (7, "", "", None),
        (11, "Too many failed attempts", "", Some("../evil")),
        (7, "Account locked due to faillock", "Info", Some("missing")),
        (99, "", "Some info", Some("kylver-lock")),
    ] {
        out.push(Choice::exact(PppAction::PamCheckStatusAndService {
            status,
            err_msg: err_msg.to_owned(),
            info_msg: info_msg.to_owned(),
            override_name: override_name.map(str::to_owned),
        }));
    }
}

fn picker_choices(out: &mut Vec<Choice<PppAction>>) {
    for (req_id, opts, cands, oversized) in [
        ("req-valid", "", "", false),
        ("", "{}", "[]", false),
        ("bad\nid", "{}", "[]", false),
        ("req-bad-json", "{broken", "[]", false),
        (
            "req-empty-cand-id",
            "{}",
            r#"[{"id":"","kind":"monitor","title":"X"}]"#,
            false,
        ),
        ("req-too-many", "{}", "[]", true),
    ] {
        out.push(Choice::exact(PppAction::PickerCheckValidation {
            req_id: req_id.to_owned(),
            options_json: opts.to_owned(),
            candidates_json: cands.to_owned(),
            oversized_candidates: oversized,
        }));
    }
    for (req_id, mon, win, mult, persist) in [
        ("p-1", true, true, false, false),
        ("p-2", false, true, true, true),
        ("p-1", true, false, false, false),
    ] {
        out.push(Choice::exact(PppAction::PickerEnqueue {
            req_id: req_id.to_owned(),
            allow_monitors: mon,
            allow_windows: win,
            multiple: mult,
            allow_persist: persist,
        }));
    }
    for (req_id, selected, persist) in [
        ("p-1", vec!["mon-1", "win-1"], true),
        ("p-2", vec!["mon-1"], true),
        ("p-2", vec!["win-1", "win-1", "win-2"], true),
        ("p-1", vec!["nonexistent"], false),
    ] {
        out.push(Choice::exact(PppAction::PickerConfirm {
            req_id: req_id.to_owned(),
            selected: selected.into_iter().map(str::to_owned).collect(),
            persist,
        }));
    }
    for req_id in ["p-1", "p-2", "unknown"] {
        out.push(Choice::exact(PppAction::PickerCancel(req_id.to_owned())));
    }
    out.push(Choice::exact(PppAction::PickerStop));
}
