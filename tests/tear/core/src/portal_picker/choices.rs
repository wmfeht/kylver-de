// SPDX-License-Identifier: MIT

use tear_host::Choice;

use super::PickerAction;

pub(super) fn all() -> Vec<Choice<PickerAction>> {
    let mut out = Vec::new();
    picker_choices(&mut out);
    out
}

fn picker_choices(out: &mut Vec<Choice<PickerAction>>) {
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
        out.push(Choice::exact(PickerAction::PickerCheckValidation {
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
        out.push(Choice::exact(PickerAction::PickerEnqueue {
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
        out.push(Choice::exact(PickerAction::PickerConfirm {
            req_id: req_id.to_owned(),
            selected: selected.into_iter().map(str::to_owned).collect(),
            persist,
        }));
    }
    for req_id in ["p-1", "p-2", "unknown"] {
        out.push(Choice::exact(PickerAction::PickerCancel(req_id.to_owned())));
    }
    out.push(Choice::exact(PickerAction::PickerStop));
}
