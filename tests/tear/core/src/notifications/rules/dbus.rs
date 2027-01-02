// SPDX-License-Identifier: MIT

use super::DbusHintCase;
use kylver_services::notifications::{NotificationUrgency, ParsedDbusHints, parse_dbus_hints};
use std::collections::HashMap;
use zbus::zvariant::{OwnedValue, StructureBuilder, Value};

pub(super) fn check(case: DbusHintCase) -> Result<(), (String, String)> {
    match case {
        DbusHintCase::ValidFull => check_full(),
        DbusHintCase::FallbackImageDataWhenPrimaryInvalid => check_image_data(),
        DbusHintCase::FallbackImagePathWhenPrimaryNonString => check_image_path(),
        DbusHintCase::HugeFloatValue => check_rejected_value(
            1e20,
            "dbus-huge-f64-not-saturated",
            "out-of-range f64 hint 1e20 accepted as",
        ),
        DbusHintCase::NonFiniteFloatValue => check_rejected_value(
            f64::NAN,
            "dbus-nan-rejected",
            "NaN value hint was accepted as",
        ),
        DbusHintCase::SyncTagPrecedence => check_sync_tag(),
        DbusHintCase::NestedVariantUrgency => check_nested_urgency(),
    }
}

fn matches_full_fixture(parsed: &ParsedDbusHints) -> bool {
    parsed.urgency == NotificationUrgency::Critical
        && parsed.value == Some(42)
        && parsed.transient
        && parsed.resident
        && parsed.sender_pid == Some(1234)
        && parsed.desktop_entry.as_deref() == Some("firefox")
}

fn check_full() -> Result<(), (String, String)> {
    let mut hints: HashMap<String, OwnedValue> = HashMap::new();
    hints.insert("urgency".to_owned(), OwnedValue::from(2u8));
    hints.insert("value".to_owned(), OwnedValue::from(42i32));
    hints.insert("transient".to_owned(), OwnedValue::from(true));
    hints.insert("resident".to_owned(), OwnedValue::from(1u8));
    hints.insert("sender-pid".to_owned(), OwnedValue::from(1234u32));
    hints.insert(
        "desktop-entry".to_owned(),
        OwnedValue::try_from(Value::from("firefox")).expect("str"),
    );
    let parsed = parse_dbus_hints(&hints);
    if !matches_full_fixture(&parsed) {
        return Err((
            "dbus-hints-valid-full".to_owned(),
            format!("unexpected ValidFull parse: {parsed:?}"),
        ));
    }
    Ok(())
}

fn check_image_data() -> Result<(), (String, String)> {
    let mut hints: HashMap<String, OwnedValue> = HashMap::new();
    // Primary "image-data" is malformed (a string), fallback "image_data" is
    // a valid 2x2 RGBA struct.
    hints.insert(
        "image-data".to_owned(),
        OwnedValue::try_from(Value::from("not-a-struct")).expect("str"),
    );
    let valid_img = make_dbus_image_struct(2, 2);
    hints.insert("image_data".to_owned(), valid_img);
    let parsed = parse_dbus_hints(&hints);
    if parsed.image_data.is_none() {
        return Err((
            "dbus-image-data-fallback".to_owned(),
            "malformed image-data blocked fallback to valid image_data".to_owned(),
        ));
    }
    Ok(())
}

fn check_image_path() -> Result<(), (String, String)> {
    let mut hints: HashMap<String, OwnedValue> = HashMap::new();
    hints.insert("image-path".to_owned(), OwnedValue::from(123i32));
    hints.insert(
        "image_path".to_owned(),
        OwnedValue::try_from(Value::from("/tmp/icon.png")).expect("str"),
    );
    let parsed = parse_dbus_hints(&hints);
    if parsed.image_path.as_deref() != Some("/tmp/icon.png") {
        return Err((
            "dbus-image-path-fallback".to_owned(),
            format!("expected fallback image_path, got {:?}", parsed.image_path),
        ));
    }
    Ok(())
}

fn check_rejected_value(value: f64, name: &str, message: &str) -> Result<(), (String, String)> {
    let mut hints: HashMap<String, OwnedValue> = HashMap::new();
    hints.insert("value".to_owned(), OwnedValue::from(value));
    let parsed = parse_dbus_hints(&hints);
    if parsed.value.is_some() {
        return Err((name.to_owned(), format!("{message} {:?}", parsed.value)));
    }
    Ok(())
}

fn check_sync_tag() -> Result<(), (String, String)> {
    let mut hints: HashMap<String, OwnedValue> = HashMap::new();
    hints.insert(
        "x-dunst-stack-tag".to_owned(),
        OwnedValue::try_from(Value::from("dunst")).expect("str"),
    );
    hints.insert(
        "synchronous".to_owned(),
        OwnedValue::try_from(Value::from("sync")).expect("str"),
    );
    hints.insert(
        "x-canonical-private-synchronous".to_owned(),
        OwnedValue::try_from(Value::from("canon")).expect("str"),
    );
    let parsed = parse_dbus_hints(&hints);
    if parsed.sync_tag.as_deref() != Some("canon") {
        return Err((
            "dbus-sync-tag-precedence".to_owned(),
            format!("expected 'canon', got {:?}", parsed.sync_tag),
        ));
    }
    Ok(())
}

fn check_nested_urgency() -> Result<(), (String, String)> {
    let mut hints: HashMap<String, OwnedValue> = HashMap::new();
    let inner = Value::from(0u8);
    let nested = Value::Value(Box::new(inner));
    hints.insert(
        "urgency".to_owned(),
        OwnedValue::try_from(nested).expect("nested"),
    );
    let parsed = parse_dbus_hints(&hints);
    if parsed.urgency != NotificationUrgency::Low {
        return Err((
            "dbus-nested-variant".to_owned(),
            format!("expected Low from nested variant, got {:?}", parsed.urgency),
        ));
    }
    Ok(())
}

fn make_dbus_image_struct(w: i32, h: i32) -> OwnedValue {
    let rowstride = w * 4;
    let pixels: Vec<u8> = vec![255u8; (rowstride * h) as usize];
    let s = StructureBuilder::new()
        .add_field(w)
        .add_field(h)
        .add_field(rowstride)
        .add_field(true)
        .add_field(8i32)
        .add_field(4i32)
        .add_field(pixels)
        .build()
        .expect("build image struct");
    OwnedValue::try_from(Value::Structure(s)).expect("owned struct")
}
