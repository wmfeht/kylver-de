use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use kylver_services::notifications::{
    MAX_IMAGE_DATA_DIM, MAX_THUMBNAIL_DIM, NotificationRule, NotificationUrgency,
    NotificationsConfig, RawImageData, RuleMatchContext, decode_entities_bounded, evaluate_rules,
    fit_dimensions, glob_matches_ci, is_app_muted, is_known_browser, is_safe_local_file_path,
    parse_body, parse_dbus_hints, validate_and_downsample_image_data, validate_url,
};
use serde::{Deserialize, Serialize};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};
use zbus::zvariant::{OwnedValue, StructureBuilder, Value};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum NotifAction {
    ToggleDnd,
    ToggleFullscreen,
    ToggleQuietOnFullscreen,
    ToggleCriticalBypass,
    AddConfigMute(String),
    ClearConfigMute,
    AddRuntimeMute(String),
    ClearRuntimeMute,
    PushRule(RuleSpec),
    ClearRules,
    EvaluateCheck {
        app_name: String,
        desktop_entry: Option<String>,
        category: Option<String>,
        urgency: u8,
        summary: String,
    },
    MarkupCheck {
        raw_body: String,
        app_name: String,
        desktop_entry: Option<String>,
    },
    UrlCheck(String),
    EntityCheck(String),
    ImageDataCheck {
        width: i32,
        height: i32,
        rowstride: i32,
        has_alpha: bool,
        bits_per_sample: i32,
        channels: i32,
        data_len: usize,
    },
    PathSafetyCheck(String),
    DbusHintsCheck(DbusHintCase),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RuleSpec {
    pub app_name: Option<String>,
    pub desktop_entry: Option<String>,
    pub category: Option<String>,
    pub urgency: Option<u8>,
    pub summary_contains: Option<String>,
    pub ignore: bool,
    pub mute: bool,
    pub bypass_dnd: bool,
    pub urgency_override: Option<u8>,
    pub timeout_ms: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum DbusHintCase {
    ValidFull,
    FallbackImageDataWhenPrimaryInvalid,
    FallbackImagePathWhenPrimaryNonString,
    HugeFloatValue,
    NonFiniteFloatValue,
    SyncTagPrecedence,
    NestedVariantUrgency,
}

fn urgency_from_u8(v: u8) -> NotificationUrgency {
    match v {
        0 => NotificationUrgency::Low,
        2 => NotificationUrgency::Critical,
        _ => NotificationUrgency::Normal,
    }
}

pub struct NotifApp {
    pub config: NotificationsConfig,
    pub dnd: bool,
    pub fullscreen_active: bool,
    pub runtime_muted: BTreeSet<String>,
    pub err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct NotifSnap {
    pub dnd: bool,
    pub fullscreen_active: bool,
    pub rule_count: usize,
    pub config_muted_count: usize,
    pub runtime_muted_count: usize,
}

pub struct NotifHost;

impl Host for NotifHost {
    type App = NotifApp;
    type Action = NotifAction;
    type Reply = ();
    type Snap = NotifSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<NotifApp, Failure> {
        Ok(NotifApp {
            config: NotificationsConfig::default(),
            dnd: false,
            fullscreen_active: false,
            runtime_muted: BTreeSet::new(),
            err: None,
        })
    }

    fn act(&self, app: &mut NotifApp, action: NotifAction, _ctx: &HostCtx) -> Result<(), Failure> {
        app.err = None;
        match action {
            NotifAction::ToggleDnd => app.dnd = !app.dnd,
            NotifAction::ToggleFullscreen => app.fullscreen_active = !app.fullscreen_active,
            NotifAction::ToggleQuietOnFullscreen => {
                app.config.quiet_on_fullscreen = !app.config.quiet_on_fullscreen;
            }
            NotifAction::ToggleCriticalBypass => {
                app.config.critical_bypasses_dnd = !app.config.critical_bypasses_dnd;
            }
            NotifAction::AddConfigMute(name) => {
                if app.config.muted_apps.len() < 8 {
                    app.config.muted_apps.push(name);
                }
            }
            NotifAction::ClearConfigMute => app.config.muted_apps.clear(),
            NotifAction::AddRuntimeMute(name) => {
                app.runtime_muted.insert(name);
            }
            NotifAction::ClearRuntimeMute => app.runtime_muted.clear(),
            NotifAction::PushRule(spec) => {
                if app.config.rules.len() < 6 {
                    app.config.rules.push(NotificationRule {
                        app_name: spec.app_name,
                        desktop_entry: spec.desktop_entry,
                        category: spec.category,
                        urgency: spec.urgency.map(urgency_from_u8),
                        summary_contains: spec.summary_contains,
                        ignore: spec.ignore,
                        mute: spec.mute,
                        bypass_dnd: spec.bypass_dnd,
                        urgency_override: spec.urgency_override.map(urgency_from_u8),
                        timeout_ms: spec.timeout_ms,
                    });
                }
            }
            NotifAction::ClearRules => app.config.rules.clear(),
            NotifAction::EvaluateCheck {
                app_name,
                desktop_entry,
                category,
                urgency,
                summary,
            } => {
                let ctx = RuleMatchContext {
                    app_name: &app_name,
                    desktop_entry: desktop_entry.as_deref(),
                    category: category.as_deref(),
                    urgency: urgency_from_u8(urgency),
                    summary: &summary,
                };
                let dec = evaluate_rules(
                    &app.config,
                    app.dnd,
                    app.fullscreen_active,
                    &app.runtime_muted,
                    &ctx,
                );

                // Basic decision consistency invariants.
                if dec.ignore && (dec.show_toast || !dec.silenced || !dec.suppress_sound) {
                    app.err = Some((
                        "ignore-implies-silent-no-toast".to_owned(),
                        format!("inconsistent ignored decision: {dec:?}"),
                    ));
                    return Ok(());
                }
                if dec.show_toast && (dec.ignore || dec.silenced || dec.suppress_sound) {
                    app.err = Some((
                        "show-toast-implies-not-silenced".to_owned(),
                        format!("inconsistent show_toast decision: {dec:?}"),
                    ));
                    return Ok(());
                }

                // glob_matches_ci algebraic invariants.
                if !glob_matches_ci("*", &app_name) {
                    app.err = Some((
                        "glob-star-matches-all".to_owned(),
                        format!("glob_matches_ci(\"*\", {app_name:?}) was false"),
                    ));
                    return Ok(());
                }
                if !glob_matches_ci(&app_name.to_uppercase(), &app_name.to_lowercase()) {
                    app.err = Some((
                        "glob-self-case-insensitive".to_owned(),
                        format!("glob_matches_ci failed self-match on {app_name:?}"),
                    ));
                    return Ok(());
                }

                // Check desktop_entry .desktop suffix symmetry in is_app_muted:
                // If muted_apps has "<stem>.desktop" and incoming has desktop_entry="<stem>",
                // is_app_muted should recognize the same desktop entry!
                if let Some(ref de) = desktop_entry {
                    let de_stem = de.trim().to_ascii_lowercase();
                    let de_stem = de_stem.strip_suffix(".desktop").unwrap_or(&de_stem);
                    if !de_stem.is_empty() {
                        let has_matching_desktop_mute = app
                            .config
                            .muted_apps
                            .iter()
                            .chain(app.runtime_muted.iter())
                            .any(|m| {
                                let ml = m.trim().to_ascii_lowercase();
                                let m_stem = ml.strip_suffix(".desktop").unwrap_or(&ml);
                                !m_stem.is_empty() && m_stem == de_stem
                            });
                        if has_matching_desktop_mute
                            && !is_app_muted(&app.config, &app.runtime_muted, &app_name, Some(de))
                        {
                            app.err = Some((
                                "muted-desktop-entry-suffix-symmetry".to_owned(),
                                format!(
                                    "expected app={app_name:?} desktop_entry={de:?} to be muted"
                                ),
                            ));
                            return Ok(());
                        }
                    }
                }
            }
            NotifAction::MarkupCheck {
                raw_body,
                app_name,
                desktop_entry,
            } => {
                let parsed = parse_body(&raw_body, &app_name, desktop_entry.as_deref());

                // 1. body_plain must have no leading/trailing whitespace, no control whitespace,
                //    and no consecutive spaces.
                if parsed.body_plain != parsed.body_plain.trim()
                    || parsed.body_plain.contains("  ")
                    || parsed.body_plain.contains('\n')
                    || parsed.body_plain.contains('\r')
                    || parsed.body_plain.contains('\t')
                {
                    app.err = Some((
                        "body-plain-collapsed".to_owned(),
                        format!("body_plain not collapsed: {:?}", parsed.body_plain),
                    ));
                    return Ok(());
                }

                // 2. Non-empty spans and adjacent style coalescing.
                for span in &parsed.spans {
                    if span.text.is_empty() {
                        app.err = Some((
                            "markup-no-empty-spans".to_owned(),
                            format!("empty span emitted for body {raw_body:?}"),
                        ));
                        return Ok(());
                    }
                    if let Some(ref link) = span.link {
                        if validate_url(link).as_deref() != Some(link.as_str()) {
                            app.err = Some((
                                "markup-link-always-valid".to_owned(),
                                format!("span carried invalid link {link:?} from {raw_body:?}"),
                            ));
                            return Ok(());
                        }
                        let lower = link.to_ascii_lowercase();
                        if !lower.starts_with("http://")
                            && !lower.starts_with("https://")
                            && !lower.starts_with("mailto:")
                        {
                            app.err = Some((
                                "markup-link-scheme-allowlist".to_owned(),
                                format!("disallowed link scheme {link:?}"),
                            ));
                            return Ok(());
                        }
                    }
                }
                for pair in parsed.spans.windows(2) {
                    let a = &pair[0];
                    let b = &pair[1];
                    if a.bold == b.bold
                        && a.italic == b.italic
                        && a.underline == b.underline
                        && a.strikethrough == b.strikethrough
                        && a.link == b.link
                    {
                        app.err = Some((
                            "markup-adjacent-spans-coalesced".to_owned(),
                            format!("adjacent identical-style spans not coalesced: {a:?}, {b:?}"),
                        ));
                        return Ok(());
                    }
                }

                // 3. Browser origin lifting invariants.
                if !is_known_browser(&app_name, desktop_entry.as_deref())
                    && parsed.source_origin.is_some()
                {
                    app.err = Some((
                        "non-browser-never-lifts-origin".to_owned(),
                        format!(
                            "non-browser app={app_name:?} lifted origin {:?}",
                            parsed.source_origin
                        ),
                    ));
                    return Ok(());
                }
                if let Some(ref origin) = parsed.source_origin {
                    if origin.is_empty() || origin != &origin.to_ascii_lowercase() {
                        app.err = Some((
                            "browser-origin-lowercase-nonempty".to_owned(),
                            format!(
                                "lifted origin {origin:?} empty or uppercase from {raw_body:?}"
                            ),
                        ));
                        return Ok(());
                    }
                    if origin.starts_with("www.") {
                        app.err = Some((
                            "browser-origin-normalized".to_owned(),
                            format!("lifted origin {origin:?} kept www. prefix from {raw_body:?}"),
                        ));
                        return Ok(());
                    }
                }
            }
            NotifAction::UrlCheck(raw) => {
                if let Some(valid) = validate_url(&raw) {
                    if !valid.is_ascii() || valid.len() > 2048 {
                        app.err = Some((
                            "url-ascii-bounded".to_owned(),
                            format!("accepted non-ascii/oversized url {valid:?}"),
                        ));
                        return Ok(());
                    }
                    let lower = valid.to_ascii_lowercase();
                    if let Some(rest) = lower.strip_prefix("mailto:") {
                        let addr = rest.split('?').next().unwrap_or(rest);
                        if let Some((_, domain)) = addr.split_once('@')
                            && domain.contains("..")
                        {
                            app.err = Some((
                                "mailto-no-double-dot-domain".to_owned(),
                                format!(
                                    "validate_url accepted mailto double-dot domain: {valid:?}"
                                ),
                            ));
                            return Ok(());
                        }
                    }
                    if lower.starts_with("http://") || lower.starts_with("https://") {
                        let after = lower
                            .strip_prefix("https://")
                            .or_else(|| lower.strip_prefix("http://"))
                            .unwrap_or("");
                        let auth = after.split(['/', '?', '#']).next().unwrap_or("");
                        if auth.contains('@') {
                            app.err = Some((
                                "http-no-userinfo".to_owned(),
                                format!("validate_url accepted HTTP userinfo: {valid:?}"),
                            ));
                            return Ok(());
                        }
                    }
                }
            }
            NotifAction::EntityCheck(raw) => {
                let decoded = decode_entities_bounded(&raw);
                // Control characters (other than \n and \t) must never be newly introduced by
                // numeric entity decoding.
                for ch in decoded.chars() {
                    if ch == '\0' {
                        app.err = Some((
                            "entity-no-nul".to_owned(),
                            format!("decode_entities_bounded({raw:?}) produced NUL byte"),
                        ));
                        return Ok(());
                    }
                }
                if raw == "&amp;amp;amp;amp;lt;" && decoded == "<" {
                    app.err = Some((
                        "entity-bounded-3-passes".to_owned(),
                        "decode_entities_bounded exceeded 3 passes".to_owned(),
                    ));
                }
            }
            NotifAction::ImageDataCheck {
                width,
                height,
                rowstride,
                has_alpha,
                bits_per_sample,
                channels,
                data_len,
            } => {
                let raw = RawImageData {
                    width,
                    height,
                    rowstride,
                    has_alpha,
                    bits_per_sample,
                    channels,
                    data: vec![0x80; data_len],
                };
                let res = validate_and_downsample_image_data(&raw);
                let header_invalid = width <= 0
                    || height <= 0
                    || width as u32 > MAX_IMAGE_DATA_DIM
                    || height as u32 > MAX_IMAGE_DATA_DIM
                    || bits_per_sample != 8
                    || (channels != 3 && channels != 4)
                    || (has_alpha && channels != 4);
                if header_invalid && res.is_some() {
                    app.err = Some((
                        "image-invalid-header-rejected".to_owned(),
                        format!(
                            "accepted invalid raw image header: w={width} h={height} stride={rowstride} alpha={has_alpha} bps={bits_per_sample} ch={channels}"
                        ),
                    ));
                    return Ok(());
                }
                if let Some(img) = res {
                    let (exp_w, exp_h) =
                        fit_dimensions(width as u32, height as u32, MAX_THUMBNAIL_DIM);
                    if img.width != exp_w || img.height != exp_h {
                        app.err = Some((
                            "image-fit-dims-match".to_owned(),
                            format!(
                                "downsampled dims ({}, {}) != fit_dimensions ({exp_w}, {exp_h})",
                                img.width, img.height
                            ),
                        ));
                        return Ok(());
                    }
                    if img.width == 0
                        || img.height == 0
                        || img.width > MAX_THUMBNAIL_DIM
                        || img.height > MAX_THUMBNAIL_DIM
                    {
                        app.err = Some((
                            "image-dims-bounded".to_owned(),
                            format!("dims out of bounds: {}x{}", img.width, img.height),
                        ));
                        return Ok(());
                    }
                    if img.rgba.len() != (img.width as usize) * (img.height as usize) * 4 {
                        app.err = Some((
                            "image-rgba-len".to_owned(),
                            format!(
                                "rgba len {} != {}*{}*4",
                                img.rgba.len(),
                                img.width,
                                img.height
                            ),
                        ));
                        return Ok(());
                    }
                    if !has_alpha && img.rgba.chunks_exact(4).any(|px| px[3] != 255) {
                        app.err = Some((
                            "image-opaque-alpha-255".to_owned(),
                            "has_alpha=false produced non-255 alpha byte".to_owned(),
                        ));
                        return Ok(());
                    }
                }
                // Also verify fit_dimensions bounds for zero/edge values.
                for (w, h, max_d) in [
                    (0, 0, 128),
                    (10, 0, 128),
                    (10, 10, 0),
                    (2048, 1, 128),
                    (1, 2048, 128),
                ] {
                    let (dw, dh) = fit_dimensions(w, h, max_d);
                    if dw == 0 || dh == 0 || (max_d > 0 && (dw > max_d || dh > max_d)) {
                        app.err = Some((
                            "fit-dimensions-bounds".to_owned(),
                            format!("fit_dimensions({w}, {h}, {max_d}) = ({dw}, {dh})"),
                        ));
                        return Ok(());
                    }
                }
            }
            NotifAction::PathSafetyCheck(raw_path) => {
                let safe = is_safe_local_file_path(Path::new(&raw_path));
                let must_reject = !raw_path.starts_with('/')
                    || raw_path.contains('\0')
                    || raw_path.chars().any(char::is_control)
                    || raw_path.split('/').any(|c| c == "..")
                    || ["/proc", "/sys", "/dev", "/etc", "/boot", "/root"]
                        .iter()
                        .any(|p| raw_path == *p || raw_path.starts_with(&format!("{p}/")));
                if must_reject && safe {
                    app.err = Some((
                        "path-safety-rejects-forbidden".to_owned(),
                        format!("is_safe_local_file_path({raw_path:?}) returned true"),
                    ));
                }
            }
            NotifAction::DbusHintsCheck(case) => {
                let mut hints: HashMap<String, OwnedValue> = HashMap::new();
                match case {
                    DbusHintCase::ValidFull => {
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
                        if parsed.urgency != NotificationUrgency::Critical
                            || parsed.value != Some(42)
                            || !parsed.transient
                            || !parsed.resident
                            || parsed.sender_pid != Some(1234)
                            || parsed.desktop_entry.as_deref() != Some("firefox")
                        {
                            app.err = Some((
                                "dbus-hints-valid-full".to_owned(),
                                format!("unexpected ValidFull parse: {parsed:?}"),
                            ));
                        }
                    }
                    DbusHintCase::FallbackImageDataWhenPrimaryInvalid => {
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
                            app.err = Some((
                                "dbus-image-data-fallback".to_owned(),
                                "malformed image-data blocked fallback to valid image_data"
                                    .to_owned(),
                            ));
                        }
                    }
                    DbusHintCase::FallbackImagePathWhenPrimaryNonString => {
                        hints.insert("image-path".to_owned(), OwnedValue::from(123i32));
                        hints.insert(
                            "image_path".to_owned(),
                            OwnedValue::try_from(Value::from("/tmp/icon.png")).expect("str"),
                        );
                        let parsed = parse_dbus_hints(&hints);
                        if parsed.image_path.as_deref() != Some("/tmp/icon.png") {
                            app.err = Some((
                                "dbus-image-path-fallback".to_owned(),
                                format!(
                                    "expected fallback image_path, got {:?}",
                                    parsed.image_path
                                ),
                            ));
                        }
                    }
                    DbusHintCase::HugeFloatValue => {
                        hints.insert("value".to_owned(), OwnedValue::from(1e20_f64));
                        let parsed = parse_dbus_hints(&hints);
                        if parsed.value.is_some() {
                            app.err = Some((
                                "dbus-huge-f64-not-saturated".to_owned(),
                                format!(
                                    "out-of-range f64 hint 1e20 accepted as {:?}",
                                    parsed.value
                                ),
                            ));
                        }
                    }
                    DbusHintCase::NonFiniteFloatValue => {
                        hints.insert("value".to_owned(), OwnedValue::from(f64::NAN));
                        let parsed = parse_dbus_hints(&hints);
                        if parsed.value.is_some() {
                            app.err = Some((
                                "dbus-nan-rejected".to_owned(),
                                format!("NaN value hint was accepted as {:?}", parsed.value),
                            ));
                        }
                    }
                    DbusHintCase::SyncTagPrecedence => {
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
                            app.err = Some((
                                "dbus-sync-tag-precedence".to_owned(),
                                format!("expected 'canon', got {:?}", parsed.sync_tag),
                            ));
                        }
                    }
                    DbusHintCase::NestedVariantUrgency => {
                        let inner = Value::from(0u8);
                        let nested = Value::Value(Box::new(inner));
                        hints.insert(
                            "urgency".to_owned(),
                            OwnedValue::try_from(nested).expect("nested"),
                        );
                        let parsed = parse_dbus_hints(&hints);
                        if parsed.urgency != NotificationUrgency::Low {
                            app.err = Some((
                                "dbus-nested-variant".to_owned(),
                                format!(
                                    "expected Low from nested variant, got {:?}",
                                    parsed.urgency
                                ),
                            ));
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn observe(&self, app: &NotifApp, _ctx: &HostCtx) -> Option<NotifSnap> {
        Some(NotifSnap {
            dnd: app.dnd,
            fullscreen_active: app.fullscreen_active,
            rule_count: app.config.rules.len(),
            config_muted_count: app.config.muted_apps.len(),
            runtime_muted_count: app.runtime_muted.len(),
        })
    }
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

pub struct NotificationsRulesMarkupTest;

impl Test for NotificationsRulesMarkupTest {
    type State = ();
    type Action = NotifAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "notifications-rules-markup".to_owned(),
            description: Some(
                "Notification delivery rules, glob/mute matching, HTML/Pango markup sanitization, image bounds, and D-Bus hint parsing".to_owned(),
            ),
            max_steps: Some(25),
            bug: None,
            services: None,
            hosts: vec!["notif".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("notif", NotifHost)
    }

    fn state(&self) -> () {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<NotifAction>> {
        let mut out = vec![
            Choice::exact(NotifAction::ToggleDnd),
            Choice::exact(NotifAction::ToggleFullscreen),
            Choice::exact(NotifAction::ToggleQuietOnFullscreen),
            Choice::exact(NotifAction::ToggleCriticalBypass),
            Choice::exact(NotifAction::AddConfigMute("Slack".to_owned())),
            Choice::exact(NotifAction::AddConfigMute(
                "org.mozilla.firefox.desktop".to_owned(),
            )),
            Choice::exact(NotifAction::AddConfigMute("disc*".to_owned())),
            Choice::exact(NotifAction::ClearConfigMute),
            Choice::exact(NotifAction::AddRuntimeMute("firefox".to_owned())),
            Choice::exact(NotifAction::AddRuntimeMute(
                "com.slack.Slack.desktop".to_owned(),
            )),
            Choice::exact(NotifAction::ClearRuntimeMute),
            Choice::exact(NotifAction::PushRule(RuleSpec {
                app_name: Some("fire*".to_owned()),
                desktop_entry: None,
                category: None,
                urgency: None,
                summary_contains: Some("urgent".to_owned()),
                ignore: false,
                mute: false,
                bypass_dnd: true,
                urgency_override: Some(2),
                timeout_ms: Some(0),
            })),
            Choice::exact(NotifAction::PushRule(RuleSpec {
                app_name: None,
                desktop_entry: Some("org.mozilla.firefox.desktop".to_owned()),
                category: Some("im.*".to_owned()),
                urgency: Some(1),
                summary_contains: None,
                ignore: true,
                mute: false,
                bypass_dnd: false,
                urgency_override: None,
                timeout_ms: None,
            })),
            Choice::exact(NotifAction::PushRule(RuleSpec {
                app_name: Some("?lack".to_owned()),
                desktop_entry: None,
                category: None,
                urgency: None,
                summary_contains: None,
                ignore: false,
                mute: true,
                bypass_dnd: false,
                urgency_override: Some(0),
                timeout_ms: Some(2000),
            })),
            Choice::exact(NotifAction::ClearRules),
        ];

        for (app_name, desktop_entry, category, urgency, summary) in [
            (
                "Firefox",
                Some("org.mozilla.firefox"),
                Some("im.received"),
                1,
                "New message",
            ),
            (
                "Firefox",
                Some("org.mozilla.firefox.desktop"),
                None,
                2,
                "Urgent alert",
            ),
            (
                "Slack",
                Some("com.slack.Slack"),
                Some("im.received"),
                1,
                "Ping",
            ),
            ("Discord", None, None, 0, "Hello"),
            ("System", None, Some("device.error"), 2, "Battery critical"),
        ] {
            out.push(Choice::exact(NotifAction::EvaluateCheck {
                app_name: app_name.to_owned(),
                desktop_entry: desktop_entry.map(str::to_owned),
                category: category.map(str::to_owned),
                urgency,
                summary: summary.to_owned(),
            }));
        }

        for (raw_body, app_name, desktop_entry) in [
            (
                "<b>Hello</b> <i>world</i> <a href=\"https://example.com\">click</a>",
                "App",
                None,
            ),
            (
                "<b>nested <b>bold</b></b> <u>under</u> <s>strike</s><br/>line2",
                "App",
                None,
            ),
            (
                "<a href=\"javascript:alert(1)\">click</a> <script>x</script>",
                "App",
                None,
            ),
            (
                "<a href=\"https://good.com\">outer <a href=\"javascript:bad()\">inner</a></a>",
                "App",
                None,
            ),
            (
                "Visit https://example.com/a(b). And http://127.0.0.1:8080/ok!",
                "App",
                None,
            ),
            (
                "https://github.com\n\nPR merged successfully",
                "Firefox",
                Some("org.mozilla.firefox.desktop"),
            ),
            (
                "https://WWW.github.com\nNew issue comment",
                "Chromium",
                None,
            ),
            (
                "<a href=\"https://www.example.org\">example.org</a><br>Body text",
                "Brave",
                None,
            ),
            (
                "&lt;b&gt;not bold&lt;/b&gt; &amp;amp;lt; &#39;ok&#x27;",
                "App",
                None,
            ),
            ("<b>unclosed <i>tags</b></b></b>", "App", None),
            (
                "🎉https://example.com/path🎉 and http://bad..host/",
                "App",
                None,
            ),
        ] {
            out.push(Choice::exact(NotifAction::MarkupCheck {
                raw_body: raw_body.to_owned(),
                app_name: app_name.to_owned(),
                desktop_entry: desktop_entry.map(str::to_owned),
            }));
        }

        for url in [
            "https://example.com/path?a=1&b=2#frag",
            "http://[::1]:8080/test",
            "mailto:alice@example.com?subject=hi",
            "mailto:alice@foo..bar",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "https://user:pass@example.com/",
            "https://example.com/a/../b",
            "https://example.com/%2e%2e/secret",
            "http://2130706433/",
            "http://0x7f.0.0.1/",
            "http://0177.0.0.1/",
            "http://127.1/",
            "https://example.com\\evil",
            "https://example.com/\nfoo",
        ] {
            out.push(Choice::exact(NotifAction::UrlCheck(url.to_owned())));
        }

        for ent in [
            "&amp;lt;",
            "&amp;amp;amp;amp;lt;",
            "&#0;&#x00;&#7;&#10;&#9;",
            "café&amp;naïve&unknown;&;",
            "&#999999999;&#x110000;",
        ] {
            out.push(Choice::exact(NotifAction::EntityCheck(ent.to_owned())));
        }

        for (w, h, stride, alpha, bps, ch, len) in [
            (4, 4, 16, true, 8, 4, 64),
            (256, 128, 256 * 3, false, 8, 3, 256 * 128 * 3),
            (200, 100, 200 * 4 + 16, true, 8, 4, 100 * (200 * 4 + 16)),
            (0, 10, 40, true, 8, 4, 400),
            (-1, 10, 40, true, 8, 4, 400),
            (3000, 10, 12000, true, 8, 4, 120000),
            (4, 4, 12, true, 8, 3, 64),
            (4, 4, 16, false, 8, 4, 64),
            (4, 4, 16, true, 16, 4, 64),
            (4, 4, 16, true, 8, 4, 10),
        ] {
            out.push(Choice::exact(NotifAction::ImageDataCheck {
                width: w,
                height: h,
                rowstride: stride,
                has_alpha: alpha,
                bits_per_sample: bps,
                channels: ch,
                data_len: len,
            }));
        }

        for p in [
            "/home/alice/pic.png",
            "/tmp/snap.png",
            "relative/pic.png",
            "/home/alice/../etc/passwd",
            "/proc/self/environ",
            "/sys/class/net",
            "/etc/shadow",
            "/dev/null",
            "/boot/vmlinuz",
            "/root/secret.png",
            "/home/alice/bad\0.png",
            "/home/alice/bad\n.png",
        ] {
            out.push(Choice::exact(NotifAction::PathSafetyCheck(p.to_owned())));
        }

        for case in [
            DbusHintCase::ValidFull,
            DbusHintCase::FallbackImageDataWhenPrimaryInvalid,
            DbusHintCase::FallbackImagePathWhenPrimaryNonString,
            DbusHintCase::HugeFloatValue,
            DbusHintCase::NonFiniteFloatValue,
            DbusHintCase::SyncTagPrecedence,
            DbusHintCase::NestedVariantUrgency,
        ] {
            out.push(Choice::exact(NotifAction::DbusHintsCheck(case)));
        }

        out
    }

    fn act(&self, w: &mut World<'_, ()>, action: NotifAction) -> Result<(), Failure> {
        w.send("notif", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<NotifApp>("notif");
        if let Some((ref name, ref msg)) = app.err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }
        Ok(())
    }
}
