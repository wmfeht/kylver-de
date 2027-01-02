// SPDX-License-Identifier: MIT

use tear_host::Choice;

use super::BrokerAction;

pub(super) fn all() -> Vec<Choice<BrokerAction>> {
    let mut out = Vec::new();
    grant_and_ref_choices(&mut out);
    binding_and_cfg_choices(&mut out);
    mutation_seq_capture_choices(&mut out);
    out
}

fn grant_and_ref_choices(out: &mut Vec<Choice<BrokerAction>>) {
    for (cap, target, uses, approve, ttl, wrong_caller) in [
        (0, 0, 2, true, 30, false),
        (1, 2, 1, true, 30, false),
        (2, 0, 1, true, 30, false),
        (4, 3, 1, true, 30, false),
        (4, 3, 2, true, 30, false),
        (5, 0, 1, true, 30, false),
        (0, 0, 0, true, 30, false),
        (0, 0, 1, false, 30, false),
        (0, 0, 1, true, 30, true),
    ] {
        out.push(Choice::exact(BrokerAction::GrantRequestResolve {
            cap_idx: cap,
            target_idx: target,
            uses,
            approve,
            ttl_secs: ttl,
            wrong_caller,
        }));
    }
    for (cap, target, revoke) in [(0, 0, false), (0, 0, true), (2, 0, false)] {
        out.push(Choice::exact(BrokerAction::GrantAcquireFinish {
            cap_idx: cap,
            target_idx: target,
            revoke_midflight: revoke,
        }));
    }
    out.push(Choice::exact(BrokerAction::GrantInvalidateTarget(0)));
    out.push(Choice::exact(BrokerAction::GrantAdvanceTime(15)));
    out.push(Choice::exact(BrokerAction::GrantResetSession {
        sandboxed: true,
    }));
    out.push(Choice::exact(BrokerAction::GrantResetSession {
        sandboxed: false,
    }));

    for (surface, node, rev, prot, wrong_gen) in [
        (0, 10, 1, false, false),
        (0, 10, 2, false, false),
        (0, 10, 2, true, false),
        (1, 11, 1, false, true),
    ] {
        out.push(Choice::exact(BrokerAction::RefBind {
            surface_idx: surface,
            node,
            revision: rev,
            protected: prot,
            wrong_gen,
        }));
    }
    for (exp, live, prot, supersede) in [
        (Some(1), Some(1), false, false),
        (Some(99), Some(1), false, false),
        (None, Some(2), false, false),
        (None, None, false, false),
        (None, Some(1), true, false),
        (None, Some(1), false, true),
    ] {
        out.push(Choice::exact(BrokerAction::RefResolve {
            expected_rev: exp,
            live_rev: live,
            live_protected: prot,
            supersede_output: supersede,
        }));
    }
}

fn binding_and_cfg_choices(out: &mut Vec<Choice<BrokerAction>>) {
    for scenario in 0..7 {
        out.push(Choice::exact(BrokerAction::BindingClassify { scenario }));
    }
    for variant in 0..6 {
        out.push(Choice::exact(BrokerAction::DecisionsConfigCheck {
            variant,
        }));
    }
}

fn mutation_seq_capture_choices(out: &mut Vec<Choice<BrokerAction>>) {
    for (req_id, tag, dry, mode) in [
        ("m-1", 1, false, 0),
        ("m-1", 2, false, 0),
        ("m-2", 3, true, 0),
        ("m-3", 4, false, 1),
        ("m-4", 5, false, 2),
    ] {
        out.push(Choice::exact(BrokerAction::MutationHistoryOp {
            req_id: req_id.to_owned(),
            payload_tag: tag,
            dry_run: dry,
            deliver_mode: mode,
        }));
    }
    for (req_id, dry, int_kind, hold) in [
        ("s-1", false, 0, true),
        ("s-2", true, 0, true),
        ("s-3", false, 1, true),
        ("s-4", false, 2, true),
        ("s-5", false, 3, true),
    ] {
        out.push(Choice::exact(BrokerAction::SequenceExecute {
            req_id: req_id.to_owned(),
            dry_run: dry,
            interrupt_kind: int_kind,
            hold_key_and_button: hold,
        }));
    }
    for (transform, prot, mode, adv) in [
        (0, false, 0, 0),
        (1, false, 1, 5),
        (2, false, 2, 10),
        (3, true, 0, 0),
        (0, false, 2, 35),
    ] {
        out.push(Choice::exact(BrokerAction::CaptureAndImageOp {
            transform,
            protected: prot,
            delivery_mode: mode,
            advance_secs: adv,
        }));
    }
}
