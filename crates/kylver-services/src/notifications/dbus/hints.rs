//! Decode notification hints, including legacy aliases and image data.

use std::collections::HashMap;

use zbus::zvariant::{OwnedValue, Value};

use super::super::NotificationUrgency;
use super::super::images::{RawImageData, validate_image_data_header};

/// Parsed Freedesktop v1.2 hint values extracted from a `Notify` `a{sv}` dictionary.
#[derive(Clone, Debug, Default)]
pub struct ParsedDbusHints {
    /// Notification urgency (`0 = Low`, `1 = Normal`, `2 = Critical`).
    pub urgency: NotificationUrgency,
    /// Optional numeric progress/OSD value hint (`0..=100`).
    pub value: Option<i32>,
    /// Optional replacement stack/sync tag (`x-canonical-private-synchronous`).
    pub sync_tag: Option<String>,
    /// Whether the notification should bypass persistent history.
    pub transient: bool,
    /// Whether invoking an action leaves the toast open.
    pub resident: bool,
    /// Optional `.desktop` entry identifier for the sending app.
    pub desktop_entry: Option<String>,
    /// Optional Freedesktop notification category (e.g. `"im.received"`).
    pub category: Option<String>,
    /// Whether action keys should also be interpreted as icon names.
    pub action_icons: bool,
    /// Optional inline raw `(iiibiiay)` pixel image data.
    pub image_data: Option<RawImageData>,
    /// Optional local `image-path` / `file://` URI or icon name.
    pub image_path: Option<String>,
    /// Optional sender UNIX PID.
    pub sender_pid: Option<u32>,
    /// Optional Freedesktop sound theme event name.
    pub sound_name: Option<String>,
    /// Optional local sound file path.
    pub sound_file: Option<String>,
    /// Whether sound playback is explicitly suppressed for this notification.
    pub suppress_sound: bool,
}

fn unwrap_value<'a>(mut val: &'a Value<'a>) -> &'a Value<'a> {
    while let Value::Value(inner) = val {
        val = inner;
    }
    val
}

fn hint_str(hints: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    let val = hints.get(key)?;
    if let Value::Str(s) = unwrap_value(val) {
        return Some(s.as_str().to_owned());
    }
    None
}

// Boolean and urgency hints accept the same three integer wire types.
fn small_integer(value: &Value<'_>) -> Option<i64> {
    match value {
        Value::U8(v) => Some(i64::from(*v)),
        Value::I32(v) => Some(i64::from(*v)),
        Value::U32(v) => Some(i64::from(*v)),
        _ => None,
    }
}

fn hint_bool(hints: &HashMap<String, OwnedValue>, key: &str) -> Option<bool> {
    match unwrap_value(hints.get(key)?) {
        Value::Bool(b) => Some(*b),
        value => small_integer(value).map(|v| v != 0),
    }
}

fn hint_u8(hints: &HashMap<String, OwnedValue>, key: &str) -> Option<u8> {
    u8::try_from(small_integer(unwrap_value(hints.get(key)?))?).ok()
}

fn hint_i32(hints: &HashMap<String, OwnedValue>, key: &str) -> Option<i32> {
    let val = hints.get(key)?;
    match unwrap_value(val) {
        Value::I32(v) => Some(*v),
        Value::U32(v) => i32::try_from(*v).ok(),
        Value::U8(v) => Some(i32::from(*v)),
        Value::I16(v) => Some(i32::from(*v)),
        Value::U16(v) => Some(i32::from(*v)),
        Value::I64(v) => i32::try_from(*v).ok(),
        Value::U64(v) => i32::try_from(*v).ok(),
        Value::F64(v) if v.is_finite() => {
            let rounded = v.round();
            if (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&rounded) {
                Some(rounded as i32)
            } else {
                None
            }
        }
        _ => None,
    }
}

fn hint_u32(hints: &HashMap<String, OwnedValue>, key: &str) -> Option<u32> {
    let val = hints.get(key)?;
    match unwrap_value(val) {
        Value::U32(v) => Some(*v),
        Value::I32(v) => u32::try_from(*v).ok(),
        Value::I64(v) => u32::try_from(*v).ok(),
        Value::U64(v) => u32::try_from(*v).ok(),
        _ => None,
    }
}

/// Parses a Freedesktop `(iiibiiay)` image-data variant, validating dimensions, bit depth,
/// channels, rowstride, and byte length **before** allocating or iterating the byte array.
#[must_use]
pub fn parse_image_data_value(val: &OwnedValue) -> Option<RawImageData> {
    let inner = unwrap_value(val);
    let Value::Structure(s) = inner else {
        return None;
    };
    let fields = s.fields();
    if fields.len() != 7 {
        return None;
    }
    let width = i32::try_from(&fields[0]).ok()?;
    let height = i32::try_from(&fields[1]).ok()?;
    let rowstride = i32::try_from(&fields[2]).ok()?;
    let has_alpha = bool::try_from(&fields[3]).ok()?;
    let bits_per_sample = i32::try_from(&fields[4]).ok()?;
    let channels = i32::try_from(&fields[5]).ok()?;

    let Value::Array(arr) = unwrap_value(&fields[6]) else {
        return None;
    };
    let _hdr = validate_image_data_header(
        width,
        height,
        rowstride,
        has_alpha,
        bits_per_sample,
        channels,
        arr.len(),
    )?;
    let mut data = Vec::with_capacity(arr.len());
    for elem in arr.iter() {
        let byte = u8::try_from(elem).ok()?;
        data.push(byte);
    }

    Some(RawImageData {
        width,
        height,
        rowstride,
        has_alpha,
        bits_per_sample,
        channels,
        data,
    })
}

/// Extracts all standard Freedesktop v1.2 hints from a `Notify` `hints` map.
#[must_use]
pub fn parse_dbus_hints(hints: &HashMap<String, OwnedValue>) -> ParsedDbusHints {
    let urgency = hint_u8(hints, "urgency")
        .map(NotificationUrgency::from_dbus_byte)
        .unwrap_or(NotificationUrgency::Normal);
    let value = hint_i32(hints, "value");
    let sync_tag = hint_str(hints, "x-canonical-private-synchronous")
        .or_else(|| hint_str(hints, "synchronous"))
        .or_else(|| hint_str(hints, "x-dunst-stack-tag"));
    let transient = hint_bool(hints, "transient").unwrap_or(false);
    let resident = hint_bool(hints, "resident").unwrap_or(false);
    let desktop_entry = hint_str(hints, "desktop-entry");
    let category = hint_str(hints, "category");
    let action_icons = hint_bool(hints, "action-icons").unwrap_or(false);

    let image_data = ["image-data", "image_data", "icon_data"]
        .into_iter()
        .find_map(|key| hints.get(key).and_then(parse_image_data_value));
    let image_path = hint_str(hints, "image-path").or_else(|| hint_str(hints, "image_path"));
    let sender_pid = hint_u32(hints, "sender-pid");
    let sound_name = hint_str(hints, "sound-name");
    let sound_file = hint_str(hints, "sound-file");
    let suppress_sound = hint_bool(hints, "suppress-sound").unwrap_or(false);

    ParsedDbusHints {
        urgency,
        value,
        sync_tag,
        transient,
        resident,
        desktop_entry,
        category,
        action_icons,
        image_data,
        image_path,
        sender_pid,
        sound_name,
        sound_file,
        suppress_sound,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn owned<T>(val: T) -> OwnedValue
    where
        Value<'static>: From<T>,
    {
        OwnedValue::try_from(Value::from(val)).expect("owned value")
    }

    fn valid_image_value(pixel: [u8; 4]) -> OwnedValue {
        owned((1_i32, 1_i32, 4_i32, true, 8_i32, 4_i32, pixel.to_vec()))
    }

    fn invalid_header_image_value() -> OwnedValue {
        // Oversized dimensions with empty payload fails header validation.
        owned((
            4096_i32,
            4096_i32,
            4096_i32 * 4,
            true,
            8_i32,
            4_i32,
            Vec::<u8>::new(),
        ))
    }

    #[test]
    fn image_data_falls_back_when_higher_priority_hint_is_malformed() {
        // Wrong D-Bus variant type in `image-data` falls back to valid `image_data`.
        let mut hints = HashMap::new();
        hints.insert("image-data".to_owned(), owned("not-an-image"));
        hints.insert(
            "image_data".to_owned(),
            valid_image_value([10, 20, 30, 255]),
        );
        hints.insert("icon_data".to_owned(), valid_image_value([99, 99, 99, 255]));
        let parsed = parse_dbus_hints(&hints);
        let img = parsed.image_data.expect("fallback to image_data");
        assert_eq!(img.data, vec![10, 20, 30, 255]);

        // Structurally shaped but invalid `image-data` header also falls back to `image_data`.
        let mut hints = HashMap::new();
        hints.insert("image-data".to_owned(), invalid_header_image_value());
        hints.insert(
            "image_data".to_owned(),
            valid_image_value([11, 22, 33, 255]),
        );
        let parsed = parse_dbus_hints(&hints);
        let img = parsed.image_data.expect("fallback past invalid header");
        assert_eq!(img.data, vec![11, 22, 33, 255]);

        // Malformed `image-data` with no `image_data` falls back to valid `icon_data`.
        let mut hints = HashMap::new();
        hints.insert("image-data".to_owned(), owned(123_i32));
        hints.insert("icon_data".to_owned(), valid_image_value([40, 50, 60, 255]));
        let parsed = parse_dbus_hints(&hints);
        let img = parsed.image_data.expect("fallback to icon_data");
        assert_eq!(img.data, vec![40, 50, 60, 255]);

        // Both `image-data` and `image_data` malformed falls back to valid `icon_data`.
        let mut hints = HashMap::new();
        hints.insert("image-data".to_owned(), owned("bad"));
        hints.insert("image_data".to_owned(), invalid_header_image_value());
        hints.insert("icon_data".to_owned(), valid_image_value([70, 80, 90, 255]));
        let parsed = parse_dbus_hints(&hints);
        let img = parsed.image_data.expect("fallback past two bad hints");
        assert_eq!(img.data, vec![70, 80, 90, 255]);

        // All three malformed yields None.
        let mut hints = HashMap::new();
        hints.insert("image-data".to_owned(), owned("bad"));
        hints.insert("image_data".to_owned(), owned(0_u8));
        hints.insert("icon_data".to_owned(), invalid_header_image_value());
        assert!(parse_dbus_hints(&hints).image_data.is_none());
    }

    #[test]
    fn image_data_respects_spec_priority_when_valid() {
        let mut hints = HashMap::new();
        hints.insert("image-data".to_owned(), valid_image_value([1, 2, 3, 255]));
        hints.insert("image_data".to_owned(), valid_image_value([4, 5, 6, 255]));
        hints.insert("icon_data".to_owned(), valid_image_value([7, 8, 9, 255]));
        let parsed = parse_dbus_hints(&hints);
        let img = parsed.image_data.expect("image-data wins");
        assert_eq!(img.data, vec![1, 2, 3, 255]);

        hints.remove("image-data");
        let parsed = parse_dbus_hints(&hints);
        let img = parsed.image_data.expect("image_data wins over icon_data");
        assert_eq!(img.data, vec![4, 5, 6, 255]);
    }

    #[test]
    fn string_hint_fallbacks_skip_wrong_variant_types() {
        let mut hints = HashMap::new();
        hints.insert("image-path".to_owned(), owned(42_i32));
        hints.insert("image_path".to_owned(), owned("/tmp/fallback.png"));
        hints.insert("x-canonical-private-synchronous".to_owned(), owned(1_u32));
        hints.insert("synchronous".to_owned(), owned(false));
        hints.insert("x-dunst-stack-tag".to_owned(), owned("volume"));

        let parsed = parse_dbus_hints(&hints);
        assert_eq!(parsed.image_path.as_deref(), Some("/tmp/fallback.png"));
        assert_eq!(parsed.sync_tag.as_deref(), Some("volume"));
    }

    #[test]
    fn hint_i32_rejects_non_finite_and_out_of_range_values() {
        let rejected_f64s = [
            1e20_f64,
            -1e20_f64,
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::from(i32::MAX) + 1.0,
            f64::from(i32::MIN) - 1.0,
            f64::from(i32::MAX) + 0.5,
            f64::from(i32::MIN) - 0.5,
        ];
        for v in rejected_f64s {
            let mut hints = HashMap::new();
            hints.insert("value".to_owned(), owned(v));
            assert_eq!(
                parse_dbus_hints(&hints).value,
                None,
                "expected f64 {v:?} to be rejected"
            );
        }

        let rejected_ints: Vec<OwnedValue> = vec![
            owned(i64::MAX),
            owned(i64::MIN),
            owned(i64::from(i32::MAX) + 1),
            owned(i64::from(i32::MIN) - 1),
            owned(u64::MAX),
            owned(u32::MAX),
            owned(u32::try_from(i32::MAX).expect("i32::MAX fits in u32") + 1),
        ];
        for val in rejected_ints {
            let mut hints = HashMap::new();
            hints.insert("value".to_owned(), val);
            assert_eq!(parse_dbus_hints(&hints).value, None);
        }
    }

    #[test]
    fn hint_i32_accepts_valid_in_range_floats_and_integers() {
        let valid_f64s = [
            (0.0_f64, 0_i32),
            (-0.0_f64, 0_i32),
            (42.0_f64, 42_i32),
            (-7.0_f64, -7_i32),
            (42.6_f64, 43_i32),
            (-7.4_f64, -7_i32),
            (f64::from(i32::MIN), i32::MIN),
            (f64::from(i32::MAX), i32::MAX),
        ];
        for (input, expected) in valid_f64s {
            let mut hints = HashMap::new();
            hints.insert("value".to_owned(), owned(input));
            assert_eq!(
                parse_dbus_hints(&hints).value,
                Some(expected),
                "expected f64 {input:?} to parse as {expected}"
            );
        }

        let valid_ints: Vec<(OwnedValue, i32)> = vec![
            (owned(i32::MIN), i32::MIN),
            (owned(i32::MAX), i32::MAX),
            (owned(0_u8), 0),
            (owned(255_u8), 255),
            (owned(-12_i16), -12),
            (owned(512_u16), 512),
            (owned(100_u32), 100),
            (owned(i64::from(i32::MIN)), i32::MIN),
            (owned(i64::from(i32::MAX)), i32::MAX),
            (
                owned(u64::try_from(i32::MAX).expect("i32::MAX fits in u64")),
                i32::MAX,
            ),
        ];
        for (val, expected) in valid_ints {
            let mut hints = HashMap::new();
            hints.insert("value".to_owned(), val);
            assert_eq!(parse_dbus_hints(&hints).value, Some(expected));
        }
    }
}
