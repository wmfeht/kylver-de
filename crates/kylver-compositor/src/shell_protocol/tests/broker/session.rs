// SPDX-License-Identifier: MIT

use std::{
    num::NonZeroU32,
    time::{Duration, Instant},
};

use kylver_broker::{
    grants::{Caller, Grants},
    panel::PanelInspection,
    references::References,
};
use kylver_protocol::automation::{ErrorCode, Isolation, Request};
use serde_json::{Value, json};

pub(super) struct Session {
    caller: Caller,
    refs: References,
    panel: PanelInspection,
}

impl Session {
    pub(super) fn new(panel: PanelInspection, ttl: Duration) -> Self {
        let caller = Caller {
            uid: 1000,
            pid: NonZeroU32::MIN,
            process_generation: 1,
            session: "offline-bar".into(),
            isolation: Isolation::Sandboxed,
        };
        let now = Instant::now();
        let deadline = now + ttl;
        let mut refs = References::new(Grants::new(caller.clone(), deadline).expect("grants"));
        let consent = refs
            .request(&caller, panel.access(), 8, deadline, now)
            .expect("scoped request");
        refs.decide(&caller, consent, true, now)
            .expect("test grant");
        Self {
            caller,
            refs,
            panel,
        }
    }

    pub(super) async fn query(&mut self, json: Value) -> Result<Value, ErrorCode> {
        let request: Request = serde_json::from_value(json).expect("request");
        let reply = self
            .panel
            .query(&mut self.refs, &self.caller, request)
            .await?;
        assert!(reply.ok);
        let fields = Value::Object(reply.fields);
        assert_eq!(fields["surface"], self.panel.surface());
        assert_public(&fields);
        Ok(fields)
    }
}

fn assert_public(value: &Value) {
    let fields = value.as_object().expect("reply or control");
    for key in [
        "test_key",
        "author_id",
        "value",
        "node",
        "wl_surface_id",
        "grant",
        "panel",
        "output_id",
        "frame_seq",
        "shell_generation",
    ] {
        assert!(!fields.contains_key(key), "private field {key}");
    }
    if fields.contains_key("role") {
        assert_eq!(fields["actions"], json!([]));
    }
    if let Some(controls) = value["controls"].as_array() {
        controls.iter().for_each(assert_public);
    }
}
