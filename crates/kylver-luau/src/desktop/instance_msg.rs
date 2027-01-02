// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use super::instance_types::{DesktopClock, QueuedEvent};
use super::subscription::DesktopSubscription;
use super::value::DesktopValue;

pub(super) struct MsgTag<'a>(pub(super) &'a str);

pub(super) struct ServicePayload<'a> {
    pub(super) source: &'a str,
    pub(super) value: &'a DesktopValue,
    pub(super) available: bool,
    pub(super) sample_ms: u64,
}

pub(super) struct EffectResultPayload<'a> {
    pub(super) ok: bool,
    pub(super) value: Option<&'a DesktopValue>,
    pub(super) error: Option<&'a str>,
}

pub(super) struct PointerPayload {
    pub(super) kind: &'static str,
    pub(super) x: f32,
    pub(super) y: f32,
}

pub(super) struct ContextChangePayload<'a> {
    pub(super) fields: &'a [String],
    pub(super) revision: &'a str,
}

pub(super) struct ChangePayload<'a> {
    pub(super) include: Option<&'a str>,
    pub(super) value: &'a DesktopValue,
}

impl MsgTag<'_> {
    fn map(self) -> BTreeMap<String, DesktopValue> {
        let mut map = BTreeMap::new();
        map.insert("tag".to_owned(), DesktopValue::String(self.0.to_owned()));
        map
    }

    pub(super) fn activate(self) -> DesktopValue {
        DesktopValue::Record(self.map())
    }

    pub(super) fn wall_clock(self, clock: &DesktopClock) -> DesktopValue {
        let mut map = self.map();
        map.insert("clock".to_owned(), clock.to_value());
        DesktopValue::Record(map)
    }

    pub(super) fn timing(self, fields: &[(&str, u64)]) -> DesktopValue {
        let mut map = self.map();
        for (k, v) in fields {
            map.insert((*k).to_owned(), DesktopValue::Number(*v as f64));
        }
        DesktopValue::Record(map)
    }

    pub(super) fn service(self, payload: ServicePayload<'_>) -> DesktopValue {
        let mut map = self.map();
        map.insert(
            "source".to_owned(),
            DesktopValue::String(payload.source.to_owned()),
        );
        map.insert("value".to_owned(), payload.value.clone());
        map.insert(
            "available".to_owned(),
            DesktopValue::Bool(payload.available),
        );
        map.insert(
            "sample_ms".to_owned(),
            DesktopValue::Number(payload.sample_ms as f64),
        );
        DesktopValue::Record(map)
    }

    pub(super) fn pointer(self, payload: PointerPayload) -> DesktopValue {
        let mut map = self.map();
        map.insert(
            "event".to_owned(),
            DesktopValue::String(payload.kind.to_owned()),
        );
        map.insert("x".to_owned(), DesktopValue::Number(f64::from(payload.x)));
        map.insert("y".to_owned(), DesktopValue::Number(f64::from(payload.y)));
        DesktopValue::Record(map)
    }

    pub(super) fn change(self, payload: ChangePayload<'_>) -> DesktopValue {
        let mut map = self.map();
        let field = payload.include.unwrap_or("value");
        if field != "tag" {
            map.insert(field.to_owned(), payload.value.clone());
        }
        DesktopValue::Record(map)
    }

    pub(super) fn ipc_receive(self, args: &[DesktopValue]) -> DesktopValue {
        let mut map = self.map();
        map.insert("args".to_owned(), DesktopValue::Array(args.to_vec()));
        DesktopValue::Record(map)
    }

    pub(super) fn context_changed(self, payload: ContextChangePayload<'_>) -> DesktopValue {
        let mut map = self.map();
        map.insert(
            "fields".to_owned(),
            DesktopValue::Array(
                payload
                    .fields
                    .iter()
                    .map(|f| DesktopValue::String(f.clone()))
                    .collect(),
            ),
        );
        map.insert(
            "revision".to_owned(),
            DesktopValue::String(payload.revision.to_owned()),
        );
        DesktopValue::Record(map)
    }

    pub(super) fn effect_result(self, payload: EffectResultPayload<'_>) -> DesktopValue {
        let mut map = self.map();
        map.insert("ok".to_owned(), DesktopValue::Bool(payload.ok));
        if let Some(value) = payload.value {
            merge_result_value(&mut map, value);
        }
        if let Some(err) = payload.error {
            map.insert("error".to_owned(), DesktopValue::String(err.to_owned()));
        }
        DesktopValue::Record(map)
    }
}

fn merge_result_value(map: &mut BTreeMap<String, DesktopValue>, value: &DesktopValue) {
    let DesktopValue::Record(rec) = value else {
        map.insert("value".to_owned(), value.clone());
        return;
    };
    for (k, val) in rec {
        if k != "tag" && k != "ok" {
            map.insert(k.clone(), val.clone());
        }
    }
}

pub(super) fn matching_sub_tag<'a>(
    sub: &'a DesktopSubscription,
    event: &QueuedEvent,
) -> Option<&'a str> {
    match (sub, event) {
        (DesktopSubscription::WallClock { tag, .. }, QueuedEvent::WallClockTick { .. })
        | (DesktopSubscription::Every { tag, .. }, QueuedEvent::EveryTick { .. })
        | (DesktopSubscription::Frames { tag, .. }, QueuedEvent::FrameSample { .. })
        | (DesktopSubscription::Service { tag, .. }, QueuedEvent::ServiceSample { .. })
        | (DesktopSubscription::Pointer { tag, .. }, QueuedEvent::PointerMove { .. })
        | (DesktopSubscription::Pointer { tag, .. }, QueuedEvent::PointerDiscrete { .. }) => {
            Some(tag.as_str())
        }
        (
            DesktopSubscription::IpcReceive { tag, rule: r1, .. },
            QueuedEvent::IpcReceive { rule: r2, .. },
        ) if r1 == r2 => Some(tag.as_str()),
        _ => None,
    }
}
