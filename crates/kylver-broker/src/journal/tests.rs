// SPDX-License-Identifier: MIT

use std::cell::Cell;
use std::collections::BTreeSet;
use std::fs::{self, Permissions};
use std::os::unix::fs::{PermissionsExt, symlink};

use kylver_protocol::automation::Error;
use serde_json::json;

use super::*;

fn temp_state() -> tempfile::TempDir {
    tempfile::Builder::new()
        .permissions(Permissions::from_mode(0o700))
        .tempdir()
        .expect("temp state")
}

fn obj(value: Value) -> serde_json::Map<String, Value> {
    value.as_object().expect("obj").clone()
}

fn read_entries(root: &Path) -> (String, Vec<Value>) {
    let raw = fs::read_to_string(root.join("kylver-broker").join(FILE)).expect("read journal");
    let entries = raw
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("json line"))
        .collect();
    (raw, entries)
}

fn assert_allowlist_keys(entries: &[Value]) {
    let allowed_keys: BTreeSet<&str> = [
        "at_ms",
        "call",
        "kind",
        "op",
        "outcome",
        "dry_run",
        "completed_steps",
        "reason",
    ]
    .into_iter()
    .collect();
    for entry in entries {
        let keys: BTreeSet<&str> = entry
            .as_object()
            .expect("object")
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, allowed_keys);
    }
}

#[test]
fn records_observations_actions_and_rehearsals_without_canary_secrets() {
    let root = temp_state();
    let observe = Reply::success(
        json!(1),
        json!({"title":"CANARY_TITLE","text":"CANARY_TEXT","path":"/secret/CANARY_PATH"})
            .as_object()
            .expect("obj")
            .clone(),
    );
    let action = Reply::success(
        json!(2),
        json!({"request_id":"CANARY_REQ","status":"applied","delivered":true,"ref":"CANARY_REF"})
            .as_object()
            .expect("obj")
            .clone(),
    );
    let rehearsed = Reply::success(
        json!(3),
        json!({
            "request_id":"CANARY_REHEARSE","status":"rehearsed","delivered":false,
            "would_act":"sequence","pending_dependent_checks":[1,2]
        })
        .as_object()
        .expect("obj")
        .clone(),
    );

    record_in(root.path(), Operation::UiInspect, false, &observe).expect("observe");
    record_in(root.path(), Operation::UiAct, false, &action).expect("action");
    record_in(root.path(), Operation::Sequence, true, &rehearsed).expect("rehearsed");

    let (raw, entries) = read_entries(root.path());
    assert!(!raw.contains("CANARY"));
    assert_allowlist_keys(&entries);
    assert_eq!(entries[0]["kind"], "observe");
    assert_eq!(entries[1]["outcome"], "applied");
    assert_eq!(entries[2]["outcome"], "rehearsed");
    assert_eq!(entries[2]["dry_run"], true);
    assert!(
        entries
            .windows(2)
            .all(|pair| pair[0]["call"].as_u64() < pair[1]["call"].as_u64())
    );
}

#[test]
fn records_partial_completions_unknown_outcomes_and_drops_forged_fields() {
    let root = temp_state();
    let partial = Reply {
        id: json!(4),
        ok: false,
        error: Some(Error {
            code: ErrorCode::Interrupted,
            message: "CANARY_MESSAGE".into(),
            details: obj(json!({"path":"CANARY_DETAILS"})),
        }),
        fields: obj(json!({
            "request_id":"CANARY_SEQ","status":"interrupted","completed":[0,1],
            "stopped_before":2,"reason":"CANARY_REASON"
        })),
    };
    let unknown = Reply::success(
        json!(5),
        obj(json!({"request_id":"CANARY_UNKNOWN","status":"unknown","reason":"timeout"})),
    );
    let forged = Reply::success(
        json!(6),
        obj(
            json!({"status":"CANARY_STATUS","completed":["CANARY_STEP"],"reason":"CANARY_FREEFORM"}),
        ),
    );
    record_in(root.path(), Operation::Sequence, false, &partial).expect("partial");
    record_in(root.path(), Operation::WindowManage, false, &unknown).expect("unknown");
    record_in(root.path(), Operation::Sequence, false, &forged).expect("forged");

    let (raw, entries) = read_entries(root.path());
    assert!(!raw.contains("CANARY"));
    assert_allowlist_keys(&entries);
    assert_eq!(
        (
            entries[0]["kind"].as_str(),
            entries[0]["outcome"].as_str(),
            entries[0]["completed_steps"].as_u64(),
            entries[0]["reason"].as_str()
        ),
        (
            Some("refuse"),
            Some("interrupted"),
            Some(2),
            Some("interrupted")
        )
    );
    assert_eq!(
        (
            entries[1]["outcome"].as_str(),
            entries[1]["reason"].as_str()
        ),
        (Some("unknown"), Some("timeout"))
    );
    assert_eq!(
        (
            &entries[2]["outcome"],
            &entries[2]["completed_steps"],
            &entries[2]["reason"]
        ),
        (&Value::Null, &Value::Null, &Value::Null)
    );
}

#[test]
fn non_contiguous_or_oversized_completed_steps_are_rejected() {
    let root = temp_state();
    for bad in [
        json!([1, 2]),
        json!([0, 2]),
        json!([-1]),
        json!([0, 0]),
        json!([0.0]),
        json!([u64::MAX]),
        json!((0..=Limits::default().max_sequence_steps).collect::<Vec<_>>()),
    ] {
        let reply = Reply::success(
            json!(1),
            json!({"status":"interrupted","completed":bad})
                .as_object()
                .expect("obj")
                .clone(),
        );
        record_in(root.path(), Operation::Sequence, false, &reply).expect("record");
    }
    let (_, entries) = read_entries(root.path());
    assert!(entries.iter().all(|e| e["completed_steps"].is_null()));
}

#[test]
fn private_permissions_are_enforced_and_symlinks_or_hardlinks_are_refused() {
    let root = temp_state();
    let reply = Reply::failure(json!(1), ErrorCode::Denied, "CANARY");
    record_in(root.path(), Operation::UiAct, false, &reply).expect("first");
    let dir = root.path().join("kylver-broker");
    let file = dir.join(FILE);
    assert_eq!(fs::metadata(&dir).expect("dir").mode() & 0o777, 0o700);
    assert_eq!(fs::metadata(&file).expect("file").mode() & 0o777, 0o600);

    fs::set_permissions(&file, Permissions::from_mode(0o644)).expect("loosen file");
    assert!(record_in(root.path(), Operation::UiAct, false, &reply).is_err());
    fs::set_permissions(&file, Permissions::from_mode(0o600)).expect("restore file");

    let hardlink = root.path().join("hardlink");
    fs::hard_link(&file, &hardlink).expect("hardlink");
    assert!(record_in(root.path(), Operation::UiAct, false, &reply).is_err());
    fs::remove_file(&hardlink).expect("unlink hardlink");

    clear_in(root.path()).expect("clear");
    assert!(!file.exists());
    clear_in(root.path()).expect("clear idempotent");

    let sentinel = root.path().join("sentinel");
    fs::write(&sentinel, "intact").expect("sentinel");
    symlink(&sentinel, &file).expect("symlink file");
    assert!(record_in(root.path(), Operation::UiAct, false, &reply).is_err());
    assert_eq!(fs::read_to_string(&sentinel).expect("sentinel"), "intact");

    fs::remove_file(&file).expect("remove symlink");
    fs::set_permissions(&dir, Permissions::from_mode(0o755)).expect("loosen dir");
    assert!(record_in(root.path(), Operation::UiAct, false, &reply).is_err());

    let sym_root = temp_state();
    let real_dir = sym_root.path().join("real");
    fs::create_dir(&real_dir).expect("real");
    fs::set_permissions(&real_dir, Permissions::from_mode(0o700)).expect("mode");
    symlink(&real_dir, sym_root.path().join("kylver-broker")).expect("symlink dir");
    assert!(record_in(sym_root.path(), Operation::UiAct, false, &reply).is_err());
}

#[test]
fn retention_cap_rejects_writes_past_limit_without_truncating() {
    let root = temp_state();
    let reply = Reply::failure(json!(1), ErrorCode::Denied, "no grant");
    let sample_len = format_entry(Operation::UiAct, false, &reply)
        .expect("format")
        .len() as u64;
    let dir = root.path().join("kylver-broker");
    fs::create_dir(&dir).expect("dir");
    fs::set_permissions(&dir, Permissions::from_mode(0o700)).expect("dir mode");
    let file = dir.join(FILE);
    let initial_len = LIMIT - sample_len - 1;
    let f = File::create(&file).expect("create");
    f.set_len(initial_len).expect("pad");
    fs::set_permissions(&file, Permissions::from_mode(0o600)).expect("file mode");

    record_in(root.path(), Operation::UiAct, false, &reply).expect("fits");
    let len_after_fit = fs::metadata(&file).expect("meta").len();
    assert!(len_after_fit <= LIMIT);
    assert!(record_in(root.path(), Operation::UiAct, false, &reply).is_err());
    assert_eq!(fs::metadata(&file).expect("meta").len(), len_after_fit);
}

#[test]
fn write_failure_sets_journal_error_without_failing_or_retrying_succeeded_action() {
    let root = temp_state();
    let dir = root.path().join("kylver-broker");
    fs::create_dir(&dir).expect("dir");
    fs::set_permissions(&dir, Permissions::from_mode(0o700)).expect("mode");
    let sentinel = root.path().join("sentinel");
    fs::write(&sentinel, "intact").expect("sentinel");
    symlink(&sentinel, dir.join(FILE)).expect("symlink");

    let executions = Cell::new(0);
    let execute = || {
        executions.set(executions.get() + 1);
        Reply::success(
            json!(1),
            json!({"request_id":"r1","status":"applied","delivered":true})
                .as_object()
                .expect("obj")
                .clone(),
        )
    };
    let mut reply = execute();
    record_or_flag_in(root.path(), Operation::UiAct, false, &mut reply);

    assert_eq!(executions.get(), 1);
    assert!(reply.ok && reply.error.is_none());
    assert_eq!(
        Value::Object(reply.fields),
        json!({"request_id":"r1","status":"applied","delivered":true,"journal_error":true})
    );
    assert_eq!(fs::read_to_string(sentinel).expect("sentinel"), "intact");
}
