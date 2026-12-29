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

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileChooserFilterRule {
    Glob(String),
    Mime(String),
}

impl FileChooserFilterRule {
    #[must_use]
    pub fn glob(pattern: impl Into<String>) -> Self {
        Self::Glob(pattern.into())
    }

    #[must_use]
    pub fn mime(media_type: impl Into<String>) -> Self {
        Self::Mime(media_type.into())
    }

    #[must_use]
    pub fn as_portal_tuple(&self) -> (u32, &str) {
        match self {
            Self::Glob(p) => (0, p.as_str()),
            Self::Mime(m) => (1, m.as_str()),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileChooserFilter {
    pub label: String,
    pub rules: Vec<FileChooserFilterRule>,
}

impl FileChooserFilter {
    #[must_use]
    pub fn new(label: impl Into<String>, rules: Vec<FileChooserFilterRule>) -> Self {
        Self {
            label: label.into(),
            rules,
        }
    }

    #[must_use]
    pub fn as_portal_tuple(&self) -> (&str, Vec<(u32, &str)>) {
        (
            self.label.as_str(),
            self.rules
                .iter()
                .map(FileChooserFilterRule::as_portal_tuple)
                .collect(),
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileChooserDialog {
    pub handle_token: String,
    pub title: String,
    pub accept_label: String,
    pub filters: Vec<FileChooserFilter>,
}

impl FileChooserDialog {
    #[must_use]
    pub fn new(
        handle_token: impl Into<String>,
        title: impl Into<String>,
        accept_label: impl Into<String>,
        filters: Vec<FileChooserFilter>,
    ) -> Self {
        Self {
            handle_token: handle_token.into(),
            title: title.into(),
            accept_label: accept_label.into(),
            filters,
        }
    }

    fn base_options<'a>(&'a self) -> HashMap<&'static str, Value<'a>> {
        let mut options: HashMap<&'static str, Value<'a>> = HashMap::new();
        options.insert("handle_token", Value::from(self.handle_token.as_str()));
        options.insert("accept_label", Value::from(self.accept_label.as_str()));
        if !self.filters.is_empty() {
            let filters: Vec<(&str, Vec<(u32, &str)>)> = self
                .filters
                .iter()
                .map(FileChooserFilter::as_portal_tuple)
                .collect();
            options.insert("filters", Value::from(filters));
        }
        options
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenFileRequest {
    pub dialog: FileChooserDialog,
    pub multiple: bool,
}

impl OpenFileRequest {
    #[must_use]
    pub fn single(dialog: FileChooserDialog) -> Self {
        Self {
            dialog,
            multiple: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveFileRequest {
    pub dialog: FileChooserDialog,
    pub current_name: String,
}

impl SaveFileRequest {
    #[must_use]
    pub fn new(dialog: FileChooserDialog, current_name: impl Into<String>) -> Self {
        Self {
            dialog,
            current_name: current_name.into(),
        }
    }
}

#[must_use]
pub fn build_open_file_options<'a>(req: &'a OpenFileRequest) -> HashMap<&'static str, Value<'a>> {
    let mut options = req.dialog.base_options();
    options.insert("multiple", Value::from(req.multiple));
    options
}

#[must_use]
pub fn build_save_file_options<'a>(req: &'a SaveFileRequest) -> HashMap<&'static str, Value<'a>> {
    let mut options = req.dialog.base_options();
    if !req.current_name.trim().is_empty() {
        options.insert("current_name", Value::from(req.current_name.as_str()));
    }
    options
}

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

pub async fn open_file_via_portal(req: &OpenFileRequest) -> Result<Option<PathBuf>, String> {
    let options = build_open_file_options(req);
    call_file_chooser(
        "OpenFile",
        &req.dialog.handle_token,
        &req.dialog.title,
        options,
    )
    .await
}

pub async fn save_file_via_portal(req: &SaveFileRequest) -> Result<Option<PathBuf>, String> {
    let options = build_save_file_options(req);
    call_file_chooser(
        "SaveFile",
        &req.dialog.handle_token,
        &req.dialog.title,
        options,
    )
    .await
}

async fn call_file_chooser(
    method: &str,
    handle_token: &str,
    title: &str,
    options: HashMap<&'static str, Value<'_>>,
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
    let _request_handle = proxy
        .call_method(method, &("", title, options))
        .await
        .map_err(|err| format!("FileChooser.{method} failed: {err}"))?;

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

pub fn parse_file_chooser_response(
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shapes_open_and_save_file_options() {
        let open = OpenFileRequest::single(FileChooserDialog::new(
            "tok_open",
            "Select Color Profile",
            "Open",
            vec![FileChooserFilter::new(
                "Color Profiles",
                vec![
                    FileChooserFilterRule::glob("*.icc"),
                    FileChooserFilterRule::glob("*.icm"),
                    FileChooserFilterRule::glob("*.cube"),
                ],
            )],
        ));
        let open_opts = build_open_file_options(&open);
        assert!(open_opts.contains_key("handle_token"));
        assert!(open_opts.contains_key("accept_label"));
        assert!(open_opts.contains_key("multiple"));
        assert!(open_opts.contains_key("filters"));
        assert!(!open_opts.contains_key("current_name"));

        let save = SaveFileRequest::new(
            FileChooserDialog::new(
                "tok_save",
                "Export Color Profile",
                "Save",
                vec![FileChooserFilter::new(
                    "ICC Profile",
                    vec![FileChooserFilterRule::glob("*.icc")],
                )],
            ),
            "DP-1-sdr.icc",
        );
        let save_opts = build_save_file_options(&save);
        assert!(save_opts.contains_key("handle_token"));
        assert!(save_opts.contains_key("accept_label"));
        assert!(save_opts.contains_key("current_name"));
        assert!(save_opts.contains_key("filters"));
        assert!(!save_opts.contains_key("multiple"));
    }

    #[test]
    fn decodes_file_uris_and_parses_responses() {
        assert_eq!(
            decode_file_uri("file:///home/user/My%20Profile.icc"),
            Some(PathBuf::from("/home/user/My Profile.icc"))
        );
        assert_eq!(
            decode_file_uri("file://localhost/tmp/test.cube"),
            Some(PathBuf::from("/tmp/test.cube"))
        );
        assert_eq!(decode_file_uri("https://example.com/a.icc"), None);
        assert_eq!(decode_file_uri("file:///tmp/bad%00.icc"), None);

        assert_eq!(parse_file_chooser_response(1, HashMap::new()), Ok(None));
        assert_eq!(parse_file_chooser_response(2, HashMap::new()), Ok(None));
        assert!(parse_file_chooser_response(3, HashMap::new()).is_err());

        let mut ok_map = HashMap::new();
        let uris = OwnedValue::try_from(Value::from(vec!["file:///tmp/out.icc".to_owned()]))
            .expect("owned value");
        ok_map.insert("uris".to_owned(), uris);
        assert_eq!(
            parse_file_chooser_response(0, ok_map),
            Ok(Some(PathBuf::from("/tmp/out.icc")))
        );
    }
}
