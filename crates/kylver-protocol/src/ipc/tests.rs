// SPDX-License-Identifier: MIT

use serde::de::DeserializeOwned;

use super::*;

mod diagnostics;
mod gpu;
mod hdr;
mod requests;
mod rules;
mod snapshots;
mod sync;
mod transport;

#[track_caller]
fn assert_round_trip<T>(value: &T)
where
    T: Serialize + DeserializeOwned + fmt::Debug + PartialEq,
{
    let encoded = serde_json::to_string(value).expect("serialize IPC value");
    let decoded: T = serde_json::from_str(&encoded).expect("deserialize IPC value");
    assert_eq!(&decoded, value);
}

#[track_caller]
fn assert_wire_string<T>(value: T, expected: &str)
where
    T: Serialize + DeserializeOwned + fmt::Debug + PartialEq,
{
    let encoded = serde_json::to_string(&value).expect("serialize wire string");
    assert_eq!(encoded, format!(r#""{expected}""#));
    let decoded: T = serde_json::from_str(&encoded).expect("deserialize wire string");
    assert_eq!(decoded, value);
}
