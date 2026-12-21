// SPDX-License-Identifier: MIT

use std::collections::HashMap;
use std::path::PathBuf;
use std::time::Duration;

use futures_util::StreamExt;
use zbus::zvariant::{ObjectPath, OwnedValue, Value};
use zbus::{Connection, MatchRule, MessageStream, Proxy};

const PORTAL_BUS: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const FILE_CHOOSER_IFACE: &str = "org.freedesktop.portal.FileChooser";
const REQUEST_IFACE: &str = "org.freedesktop.portal.Request";
const PROBE_TIMEOUT: Duration = Duration::from_millis(250);

#[must_use]
pub fn decode_file_uri(uri: &str) -> Option<PathBuf> {
    let rest = uri
        .strip_prefix("file://localhost/")
        .or_else(|| uri.strip_prefix("file:///"))?;
    let mut bytes = Vec::with_capacity(rest.len() + 1);
    bytes.push(b'/');
    percent_decode_into(rest.as_bytes(), &mut bytes)?;
    if bytes.contains(&0) {
        return None;
    }
    bytes_to_path(bytes).filter(|p| p.is_absolute())
}

fn percent_decode_into(input: &[u8], out: &mut Vec<u8>) -> Option<()> {
    let mut i = 0;
    while i < input.len() {
        if input[i] == b'%' {
            if i + 2 >= input.len() {
                return None;
            }
            let hi = hex_digit(input[i + 1])?;
            let lo = hex_digit(input[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(input[i]);
            i += 1;
        }
    }
    Some(())
}

const fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

#[cfg(unix)]
fn bytes_to_path(bytes: Vec<u8>) -> Option<PathBuf> {
    use std::ffi::OsString;
    use std::os::unix::ffi::OsStringExt;
    Some(PathBuf::from(OsString::from_vec(bytes)))
}

#[cfg(not(unix))]
fn bytes_to_path(bytes: Vec<u8>) -> Option<PathBuf> {
    String::from_utf8(bytes).ok().map(PathBuf::from)
}

#[must_use]
pub fn has_session_bus_env() -> bool {
    std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some_and(|v| !v.is_empty())
}

pub async fn file_chooser_available() -> bool {
    if !has_session_bus_env() {
        return false;
    }
    tokio::time::timeout(PROBE_TIMEOUT, probe_file_chooser())
        .await
        .unwrap_or(false)
}

async fn probe_file_chooser() -> bool {
    let Ok(conn) = Connection::session().await else {
        return false;
    };
    let Ok(props) = Proxy::new(
        &conn,
        PORTAL_BUS,
        PORTAL_PATH,
        "org.freedesktop.DBus.Properties",
    )
    .await
    else {
        return false;
    };
    let reply = props
        .call_method("Get", &(FILE_CHOOSER_IFACE, "version"))
        .await;
    matches!(reply, Ok(msg) if msg.body().deserialize::<OwnedValue>().is_ok())
}

pub async fn choose_wallpaper_image_via_portal(
    handle_token: &str,
) -> Result<Option<PathBuf>, String> {
    if !has_session_bus_env() {
        return Err("D-Bus session bus unavailable".to_owned());
    }
    let conn = Connection::session()
        .await
        .map_err(|err| format!("failed to connect to session bus: {err}"))?;
    let sender = conn
        .unique_name()
        .ok_or_else(|| "D-Bus connection has no unique name".to_owned())?;
    let sanitized = sender.as_str().trim_start_matches(':').replace('.', "_");
    let request_path_str =
        format!("/org/freedesktop/portal/desktop/request/{sanitized}/{handle_token}");
    let request_path = ObjectPath::try_from(request_path_str.as_str())
        .map_err(|err| format!("invalid portal request path: {err}"))?;

    let rule = MatchRule::builder()
        .msg_type(zbus::message::Type::Signal)
        .interface(REQUEST_IFACE)
        .and_then(|b| b.member("Response"))
        .and_then(|b| b.path(request_path.clone()))
        .map_err(|err| format!("invalid portal match rule: {err}"))?
        .build();
    let mut stream = MessageStream::for_match_rule(rule, &conn, Some(4))
        .await
        .map_err(|err| format!("failed to subscribe to portal response: {err}"))?;

    let proxy = Proxy::new(&conn, PORTAL_BUS, PORTAL_PATH, FILE_CHOOSER_IFACE)
        .await
        .map_err(|err| format!("failed to open FileChooser portal proxy: {err}"))?;
    let filters: Vec<(&str, Vec<(u32, &str)>)> = vec![(
        "Images",
        vec![
            (1, "image/png"),
            (1, "image/jpeg"),
            (1, "image/webp"),
            (1, "image/bmp"),
            (1, "image/gif"),
        ],
    )];
    let filters_val = Value::from(filters);
    let mut options: HashMap<&str, Value<'_>> = HashMap::new();
    options.insert("handle_token", Value::from(handle_token));
    options.insert("accept_label", Value::from("Choose"));
    options.insert("multiple", Value::from(false));
    options.insert("filters", filters_val);

    let _request_handle = proxy
        .call_method("OpenFile", &("", "Choose Wallpaper Image", options))
        .await
        .map_err(|err| format!("FileChooser.OpenFile failed: {err}"))?;

    let Some(msg_res) = stream.next().await else {
        return Err("portal response stream closed before reply".to_owned());
    };
    let msg = msg_res.map_err(|err| format!("failed to read portal response: {err}"))?;
    let (code, results): (u32, HashMap<String, OwnedValue>) = msg
        .body()
        .deserialize()
        .map_err(|err| format!("invalid portal response payload: {err}"))?;

    parse_file_chooser_response(code, results)
}

fn parse_file_chooser_response(
    code: u32,
    results: HashMap<String, OwnedValue>,
) -> Result<Option<PathBuf>, String> {
    if code == 1 || code == 2 {
        return Ok(None);
    }
    if code != 0 {
        return Err(format!("FileChooser returned status {code}"));
    }
    let Some(uris_val) = results.get("uris") else {
        return Ok(None);
    };
    let uris = Vec::<String>::try_from(uris_val.clone())
        .map_err(|err| format!("invalid FileChooser uris payload: {err}"))?;
    let Some(first) = uris.first() else {
        return Ok(None);
    };
    decode_file_uri(first)
        .map(Some)
        .ok_or_else(|| format!("unsupported file URI returned by portal: {first}"))
}
