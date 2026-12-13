//! Safe Freedesktop v1.2 Pango/HTML body-markup parser, bounded entity decoder, strict URL
//! validator/linkifier, and browser origin lifter.

use serde::{Deserialize, Serialize};

const MAX_ENTITY_PASSES: usize = 3;
const MAX_URL_LEN: usize = 2048;
const MAX_TAG_SCAN_LEN: usize = MAX_URL_LEN + 64;
const MAX_BR_SCAN_LEN: usize = 16;

const BROWSER_NAMES: &[&str] = &[
    "chromium",
    "google-chrome",
    "google chrome",
    "chrome",
    "brave",
    "brave-browser",
    "firefox",
    "mozilla firefox",
    "zen",
    "zen-browser",
    "zen browser",
    "vivaldi",
    "vivaldi-stable",
    "microsoft-edge",
    "edge",
    "opera",
    "librewolf",
    "waterfox",
    "floorp",
    "helium",
    "thorium",
    "ungoogled-chromium",
];

/// A single styled text span extracted from notification body markup.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MarkupSpan {
    /// Decoded UTF-8 text content of this span.
    pub text: String,
    /// Whether bold styling (`<b>`, `<strong>`) is active.
    #[serde(default)]
    pub bold: bool,
    /// Whether italic styling (`<i>`, `<em>`) is active.
    #[serde(default)]
    pub italic: bool,
    /// Whether underline styling (`<u>`) is active.
    #[serde(default)]
    pub underline: bool,
    /// Whether strikethrough styling (`<s>`) is active.
    #[serde(default)]
    pub strikethrough: bool,
    /// Validated hyperlink target (`http://`, `https://`, or `mailto:`), if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
}

/// Sanitized notification body representation containing rich spans, collapsed plain text, and an
/// optional browser-lifted web origin (e.g. `"github.com"`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedBody {
    /// Ordered styled text spans.
    pub spans: Vec<MarkupSpan>,
    /// Collapsed single-line plain text representation.
    pub body_plain: String,
    /// Optional origin host lifted from the leading line of browser notifications.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_origin: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct StyleState {
    bold: u16,
    italic: u16,
    underline: u16,
    strikethrough: u16,
    links: Vec<Option<String>>,
}

impl StyleState {
    fn current_link(&self) -> Option<&str> {
        self.links.iter().rev().find_map(|opt| opt.as_deref())
    }
}

/// Returns `true` if `app_name` or `desktop_entry` identifies a known web browser whose
/// notifications include a leading site-origin line.
#[must_use]
pub fn is_known_browser(app_name: &str, desktop_entry: Option<&str>) -> bool {
    let matches_browser = |raw: &str| {
        let lower = raw.trim().to_ascii_lowercase();
        if lower.is_empty() {
            return false;
        }
        let stem = lower.strip_suffix(".desktop").unwrap_or(&lower);
        BROWSER_NAMES
            .iter()
            .any(|&b| stem == b || stem.ends_with(&format!(".{b}")))
    };
    matches_browser(app_name) || desktop_entry.is_some_and(matches_browser)
}

/// Decodes common HTML/XML entities with at most 3 bounded passes so doubly-escaped payloads
/// render cleanly without unbounded expansion.
#[must_use]
pub fn decode_entities_bounded(input: &str) -> String {
    let mut current = input.to_owned();
    for _ in 0..MAX_ENTITY_PASSES {
        let next = decode_entities_once(&current);
        if next == current {
            break;
        }
        current = next;
    }
    current
}

fn decode_entities_once(input: &str) -> String {
    if !input.contains('&') {
        return input.to_owned();
    }
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'&' {
            let window_end = (i + 14).min(bytes.len());
            if let Some(semi_rel) = bytes[i + 1..window_end].iter().position(|&b| b == b';')
                && semi_rel > 0
                && semi_rel <= 12
            {
                let entity = &input[i + 1..i + 1 + semi_rel];
                if let Some(decoded) = decode_single_entity(entity) {
                    out.push_str(&decoded);
                    i += semi_rel + 2;
                    continue;
                }
            }
        }
        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn decode_single_entity(entity: &str) -> Option<String> {
    match entity {
        "amp" => Some("&".to_owned()),
        "lt" => Some("<".to_owned()),
        "gt" => Some(">".to_owned()),
        "quot" => Some("\"".to_owned()),
        "apos" => Some("'".to_owned()),
        "nbsp" => Some(" ".to_owned()),
        _ if entity.starts_with('#') => {
            let rest = &entity[1..];
            let code = if let Some(hex) = rest.strip_prefix('x').or_else(|| rest.strip_prefix('X'))
            {
                if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return None;
                }
                u32::from_str_radix(hex, 16).ok()?
            } else {
                if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                rest.parse::<u32>().ok()?
            };
            let ch = char::from_u32(code)?;
            if ch == '\0' || (ch.is_control() && ch != '\n' && ch != '\t') {
                return None;
            }
            Some(ch.to_string())
        }
        _ => None,
    }
}

/// Validates a notification hyperlink URL against a strict ASCII allowlist (`http`, `https`,
/// `mailto` only), rejecting userinfo `@` on HTTP(S), control characters, whitespace, backslashes,
/// encoded traversal segments, and obfuscated numeric IPv4 hosts.
#[must_use]
pub fn validate_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_URL_LEN || !trimmed.is_ascii() {
        return None;
    }
    if trimmed
        .bytes()
        .any(|b| b <= 0x20 || b == 0x7F || b == b'\\' || b == b'<' || b == b'>' || b == b'"')
    {
        return None;
    }

    let lower = trimmed.to_ascii_lowercase();
    if lower.contains("%2e%2e")
        || lower.contains("%2f..")
        || lower.contains("..%2f")
        || lower.contains("%5c")
        || lower.contains("%00")
        || lower.contains("%0a")
        || lower.contains("%0d")
    {
        return None;
    }

    if let Some(rest) = strip_ascii_prefix_ignore_case(trimmed, "mailto:") {
        let addr_part = rest.split('?').next().unwrap_or(rest);
        let (local, domain) = addr_part.split_once('@')?;
        if local.is_empty()
            || local.starts_with('.')
            || local.ends_with('.')
            || local.contains("..")
            || !local.bytes().all(is_valid_mailto_local_byte)
        {
            return None;
        }
        if domain.is_empty()
            || domain.contains('@')
            || !domain.contains('.')
            || domain.starts_with('.')
            || domain.ends_with('.')
            || domain.contains("..")
            || !domain
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
            || domain
                .split('.')
                .any(|label| label.is_empty() || label.starts_with('-') || label.ends_with('-'))
        {
            return None;
        }
        return Some(trimmed.to_owned());
    }

    let after_scheme = strip_ascii_prefix_ignore_case(trimmed, "https://")
        .or_else(|| strip_ascii_prefix_ignore_case(trimmed, "http://"))?;

    let authority_end = after_scheme
        .find(['/', '?', '#'])
        .unwrap_or(after_scheme.len());
    let authority = &after_scheme[..authority_end];
    if authority.is_empty() || authority.contains('@') {
        return None;
    }

    let host = if let Some(after_open) = authority.strip_prefix('[') {
        let close = after_open.find(']')?;
        let ipv6 = &after_open[..close];
        if ipv6.is_empty() || !ipv6.bytes().all(|b| b.is_ascii_hexdigit() || b == b':') {
            return None;
        }
        let remainder = &after_open[close + 1..];
        if !remainder.is_empty() {
            let port_str = remainder.strip_prefix(':')?;
            if port_str.is_empty() || port_str.parse::<u16>().is_err() {
                return None;
            }
        }
        ipv6
    } else {
        let (h, port_opt) = match authority.rsplit_once(':') {
            Some((h, p)) if !h.contains(':') => (h, Some(p)),
            _ => (authority, None),
        };
        if let Some(port_str) = port_opt
            && (port_str.is_empty() || port_str.parse::<u16>().is_err())
        {
            return None;
        }
        if h.is_empty()
            || h.starts_with('.')
            || h.ends_with('.')
            || h.contains("..")
            || !h
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
        {
            return None;
        }
        if is_obfuscated_numeric_ipv4_host(h) {
            return None;
        }
        h
    };

    if host.is_empty() {
        return None;
    }

    let path_and_more = &after_scheme[authority_end..];
    let path_only = path_and_more
        .split(['?', '#'])
        .next()
        .unwrap_or(path_and_more);
    if path_only.split('/').any(|seg| seg == "..") {
        return None;
    }

    Some(trimmed.to_owned())
}

fn strip_ascii_prefix_ignore_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.as_bytes()
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
    {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn is_valid_mailto_local_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'.' | b'!'
                | b'$'
                | b'%'
                | b'&'
                | b'\''
                | b'*'
                | b'+'
                | b'-'
                | b'/'
                | b'='
                | b'^'
                | b'_'
                | b'`'
                | b'{'
                | b'|'
                | b'}'
                | b'~'
        )
}

fn is_obfuscated_numeric_ipv4_host(host: &str) -> bool {
    let labels: Vec<&str> = host.split('.').collect();
    if labels.is_empty() {
        return true;
    }
    let is_numeric_label = |label: &str| {
        if label.is_empty() {
            return false;
        }
        if let Some(hex) = label
            .strip_prefix("0x")
            .or_else(|| label.strip_prefix("0X"))
        {
            return !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit());
        }
        label.bytes().all(|b| b.is_ascii_digit())
    };

    if labels.iter().all(|l| is_numeric_label(l)) {
        if labels.len() != 4 {
            return true;
        }
        for label in &labels {
            if label.starts_with("0x") || label.starts_with("0X") {
                return true;
            }
            if label.len() > 1 && label.starts_with('0') {
                return true;
            }
            if label.parse::<u8>().is_err() {
                return true;
            }
        }
    }
    false
}

fn extract_host_from_url(url: &str) -> Option<String> {
    let after = strip_ascii_prefix_ignore_case(url, "https://")
        .or_else(|| strip_ascii_prefix_ignore_case(url, "http://"))?;
    let authority = after.split(['/', '?', '#']).next()?;
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let host = if let Some(after_open) = authority.strip_prefix('[') {
        after_open.split(']').next()?
    } else {
        authority.split(':').next()?
    };
    let normalized = host.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return None;
    }
    let clean = match normalized.strip_prefix("www.") {
        Some("") => return None,
        Some(rest) if rest.contains('.') && !rest.starts_with('.') => rest,
        _ => normalized.as_str(),
    };
    Some(clean.to_owned())
}

fn lift_browser_origin(body: &str) -> (Option<String>, &str) {
    let trimmed = body.trim_start_matches([' ', '\t']);
    let line_break = find_first_line_break(trimmed);
    let (first_line, rest) = match line_break {
        Some((end, next_start)) => (trimmed[..end].trim(), &trimmed[next_start..]),
        None => return (None, body),
    };
    if first_line.is_empty() {
        return (None, body);
    }

    if first_line.len() >= 10
        && first_line
            .as_bytes()
            .get(..2)
            .is_some_and(|head| head.eq_ignore_ascii_case(b"<a"))
        && first_line
            .as_bytes()
            .get(2)
            .is_some_and(u8::is_ascii_whitespace)
        && let Some(open_end) = first_line.find('>')
        && first_line
            .as_bytes()
            .get(first_line.len().saturating_sub(4)..)
            .is_some_and(|tail| tail.eq_ignore_ascii_case(b"</a>"))
    {
        let tag_attrs = &first_line[2..open_end];
        if let Some(href) = extract_href_attr(tag_attrs) {
            let decoded_href = decode_entities_bounded(&href);
            if let Some(valid_url) = validate_url(&decoded_href)
                && let Some(host) = extract_host_from_url(&valid_url)
            {
                let remaining = trim_leading_blank_lines(rest);
                return (Some(host), remaining);
            }
        }
    }

    if let Some(valid_url) = validate_url(&decode_entities_bounded(first_line))
        && let Some(host) = extract_host_from_url(&valid_url)
    {
        let remaining = trim_leading_blank_lines(rest);
        return (Some(host), remaining);
    }

    (None, body)
}

fn find_bounded_tag_close(bytes: &[u8], open_idx: usize, max_len: usize) -> Option<usize> {
    let start = open_idx + 1;
    let end = (start + max_len).min(bytes.len());
    for (rel, &b) in bytes[start..end].iter().enumerate() {
        if b == b'>' {
            return Some(rel);
        }
        if b == b'<' {
            return None;
        }
    }
    None
}

fn find_first_line_break(s: &str) -> Option<(usize, usize)> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            return Some((i, i + 2));
        }
        if bytes[i] == b'\n' {
            return Some((i, i + 1));
        }
        if bytes[i] == b'<' {
            let start = i + 1;
            let end = (start + MAX_BR_SCAN_LEN).min(bytes.len());
            for (rel, &b) in bytes[start..end].iter().enumerate() {
                if b == b'<' || b == b'\n' || b == b'\r' {
                    break;
                }
                if b == b'>' {
                    let tag = s[start..start + rel].trim();
                    if is_br_tag(tag) {
                        return Some((i, start + rel + 1));
                    }
                    break;
                }
            }
        }
        i += 1;
    }
    None
}

fn trim_leading_blank_lines(mut s: &str) -> &str {
    loop {
        if let Some(rest) = s.strip_prefix("\r\n") {
            s = rest;
        } else if let Some(rest) = s.strip_prefix('\n') {
            s = rest;
        } else if s.starts_with('<')
            && let Some(close_rel) = find_bounded_tag_close(s.as_bytes(), 0, MAX_BR_SCAN_LEN)
            && is_br_tag(s[1..1 + close_rel].trim())
        {
            s = &s[2 + close_rel..];
        } else {
            break;
        }
    }
    s
}

fn is_br_tag(tag_inner: &str) -> bool {
    let clean = tag_inner.trim_end_matches('/').trim();
    clean.eq_ignore_ascii_case("br")
}

fn extract_href_attr(attrs: &str) -> Option<String> {
    let bytes = attrs.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        let name_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' {
            i += 1;
        }
        let name = &attrs[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let value = if bytes[i] == b'"' || bytes[i] == b'\'' {
            let quote = bytes[i];
            i += 1;
            let val_start = i;
            while i < bytes.len() && bytes[i] != quote {
                i += 1;
            }
            let val = &attrs[val_start..i];
            if i < bytes.len() {
                i += 1;
            }
            val
        } else {
            let val_start = i;
            while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            &attrs[val_start..i]
        };
        if name.eq_ignore_ascii_case("href") {
            return Some(value.to_owned());
        }
    }
    None
}

enum ParsedTag {
    OpenBold,
    CloseBold,
    OpenItalic,
    CloseItalic,
    OpenUnderline,
    CloseUnderline,
    OpenStrike,
    CloseStrike,
    LineBreak,
    OpenLink(Option<String>),
    CloseLink,
}

fn try_parse_allowed_tag(tag_inner: &str) -> Option<ParsedTag> {
    let trimmed = tag_inner.trim();
    if trimmed.is_empty() {
        return None;
    }
    if is_br_tag(trimmed) {
        return Some(ParsedTag::LineBreak);
    }

    if let Some(closing) = trimmed.strip_prefix('/') {
        let name = closing.trim();
        return match name.to_ascii_lowercase().as_str() {
            "b" | "strong" => Some(ParsedTag::CloseBold),
            "i" | "em" => Some(ParsedTag::CloseItalic),
            "u" => Some(ParsedTag::CloseUnderline),
            "s" => Some(ParsedTag::CloseStrike),
            "a" => Some(ParsedTag::CloseLink),
            _ => None,
        };
    }

    let (name, rest) = match trimmed.find(|c: char| c.is_ascii_whitespace()) {
        Some(idx) => (&trimmed[..idx], trimmed[idx..].trim()),
        None => (trimmed, ""),
    };

    match name.to_ascii_lowercase().as_str() {
        "b" | "strong" if rest.is_empty() => Some(ParsedTag::OpenBold),
        "i" | "em" if rest.is_empty() => Some(ParsedTag::OpenItalic),
        "u" if rest.is_empty() => Some(ParsedTag::OpenUnderline),
        "s" if rest.is_empty() => Some(ParsedTag::OpenStrike),
        "a" => {
            let valid = extract_href_attr(rest)
                .map(|raw| decode_entities_bounded(&raw))
                .and_then(|decoded| validate_url(&decoded));
            Some(ParsedTag::OpenLink(valid))
        }
        _ => None,
    }
}

fn push_span(
    spans: &mut Vec<MarkupSpan>,
    text: &str,
    style: &StyleState,
    link_override: Option<String>,
) {
    if text.is_empty() {
        return;
    }
    let bold = style.bold > 0;
    let italic = style.italic > 0;
    let underline = style.underline > 0;
    let strikethrough = style.strikethrough > 0;
    let link = link_override.or_else(|| style.current_link().map(str::to_owned));

    if let Some(last) = spans.last_mut()
        && last.bold == bold
        && last.italic == italic
        && last.underline == underline
        && last.strikethrough == strikethrough
        && last.link == link
    {
        last.text.push_str(text);
        return;
    }
    spans.push(MarkupSpan {
        text: text.to_owned(),
        bold,
        italic,
        underline,
        strikethrough,
        link,
    });
}

fn emit_text_with_linkification(spans: &mut Vec<MarkupSpan>, raw_text: &str, style: &StyleState) {
    if raw_text.is_empty() {
        return;
    }
    let decoded = decode_entities_bounded(raw_text);
    if style.current_link().is_some() {
        push_span(spans, &decoded, style, None);
        return;
    }

    let mut cursor = 0usize;
    while cursor < decoded.len() {
        let rest = &decoded[cursor..];
        let next_pos = find_bare_url_start(rest);
        let Some(rel_start) = next_pos else {
            push_span(spans, rest, style, None);
            break;
        };
        let abs_start = cursor + rel_start;
        if abs_start > cursor {
            push_span(spans, &decoded[cursor..abs_start], style, None);
        }
        let url_slice = &decoded[abs_start..];
        let raw_len = url_slice
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\''))
            .unwrap_or(url_slice.len());
        let candidate = trim_trailing_url_punctuation(&url_slice[..raw_len]);
        if !candidate.is_empty()
            && let Some(valid) = validate_url(candidate)
        {
            push_span(spans, candidate, style, Some(valid));
            cursor = abs_start + candidate.len();
        } else {
            let step = raw_len.max(1);
            push_span(spans, &decoded[abs_start..abs_start + step], style, None);
            cursor = abs_start + step;
        }
    }
}

fn find_bare_url_start(s: &str) -> Option<usize> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i + 7 <= bytes.len() {
        let at_boundary = i == 0
            || !bytes[i - 1].is_ascii_alphanumeric()
                && bytes[i - 1] != b'_'
                && bytes[i - 1] != b'-';
        if at_boundary
            && ((i + 8 <= bytes.len() && bytes[i..i + 8].eq_ignore_ascii_case(b"https://"))
                || bytes[i..i + 7].eq_ignore_ascii_case(b"http://"))
        {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn trim_trailing_url_punctuation(mut s: &str) -> &str {
    let mut open_parens = 0usize;
    let mut close_parens = 0usize;
    let mut open_brackets = 0usize;
    let mut close_brackets = 0usize;
    for &b in s.as_bytes() {
        match b {
            b'(' => open_parens += 1,
            b')' => close_parens += 1,
            b'[' => open_brackets += 1,
            b']' => close_brackets += 1,
            _ => {}
        }
    }

    while let Some(last) = s.chars().last() {
        let should_strip = match last {
            '.' | ',' | ';' | ':' | '!' | '?' => true,
            ')' if close_parens > open_parens => {
                close_parens -= 1;
                true
            }
            ']' if close_brackets > open_brackets => {
                close_brackets -= 1;
                true
            }
            _ => false,
        };
        if should_strip {
            s = &s[..s.len() - last.len_utf8()];
        } else {
            break;
        }
    }
    s
}

/// Parses a Freedesktop notification body string into a sanitized [`ParsedBody`] with styled
/// spans, collapsed single-line plain text, and optional browser-lifted origin.
#[must_use]
pub fn parse_body(raw_body: &str, app_name: &str, desktop_entry: Option<&str>) -> ParsedBody {
    let normalized = raw_body.replace("\r\n", "\n").replace('\r', "\n");
    let (source_origin, effective_body) = if is_known_browser(app_name, desktop_entry) {
        lift_browser_origin(&normalized)
    } else {
        (None, normalized.as_str())
    };

    let mut spans: Vec<MarkupSpan> = Vec::new();
    let mut style = StyleState::default();
    let mut text_start = 0usize;
    let bytes = effective_body.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        if bytes[i] == b'<'
            && let Some(close_rel) = find_bounded_tag_close(bytes, i, MAX_TAG_SCAN_LEN)
        {
            let tag_inner = &effective_body[i + 1..i + 1 + close_rel];
            if let Some(parsed) = try_parse_allowed_tag(tag_inner) {
                if i > text_start {
                    emit_text_with_linkification(
                        &mut spans,
                        &effective_body[text_start..i],
                        &style,
                    );
                }
                match parsed {
                    ParsedTag::OpenBold => style.bold = style.bold.saturating_add(1),
                    ParsedTag::CloseBold => style.bold = style.bold.saturating_sub(1),
                    ParsedTag::OpenItalic => style.italic = style.italic.saturating_add(1),
                    ParsedTag::CloseItalic => style.italic = style.italic.saturating_sub(1),
                    ParsedTag::OpenUnderline => style.underline = style.underline.saturating_add(1),
                    ParsedTag::CloseUnderline => {
                        style.underline = style.underline.saturating_sub(1);
                    }
                    ParsedTag::OpenStrike => {
                        style.strikethrough = style.strikethrough.saturating_add(1);
                    }
                    ParsedTag::CloseStrike => {
                        style.strikethrough = style.strikethrough.saturating_sub(1);
                    }
                    ParsedTag::LineBreak => push_span(&mut spans, "\n", &style, None),
                    ParsedTag::OpenLink(url) => style.links.push(url),
                    ParsedTag::CloseLink => {
                        let _ = style.links.pop();
                    }
                }
                i += close_rel + 2;
                text_start = i;
                continue;
            }
        }
        i += 1;
    }

    if text_start < effective_body.len() {
        emit_text_with_linkification(&mut spans, &effective_body[text_start..], &style);
    }

    let body_plain = collapse_plain_text(&spans);
    ParsedBody {
        spans,
        body_plain,
        source_origin,
    }
}

fn collapse_plain_text(spans: &[MarkupSpan]) -> String {
    let mut out = String::new();
    let mut prev_space = true;
    for span in spans {
        for ch in span.text.chars() {
            if ch.is_whitespace() {
                if !prev_space {
                    out.push(' ');
                    prev_space = true;
                }
            } else {
                out.push(ch);
                prev_space = false;
            }
        }
    }
    out.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_host_strips_www_case_insensitively_without_empty_or_bare_tld() {
        assert_eq!(
            extract_host_from_url("https://www.example.com/path").as_deref(),
            Some("example.com")
        );
        assert_eq!(
            extract_host_from_url("https://WWW.Example.COM/path").as_deref(),
            Some("example.com")
        );
        assert_eq!(
            extract_host_from_url("https://Www.Example.com/path").as_deref(),
            Some("example.com")
        );
        assert_eq!(
            extract_host_from_url("https://wWw.Sub.Example.COM:8443/path").as_deref(),
            Some("sub.example.com")
        );
        assert_eq!(
            extract_host_from_url("http://WWW.GITHUB.COM/kylver/kylver-de").as_deref(),
            Some("github.com")
        );
        // Bare "www." must never produce an empty host.
        assert_eq!(extract_host_from_url("https://www./"), None);
        assert_eq!(extract_host_from_url("https://WWW./"), None);
        // Domain "www.com" must not be collapsed to the bare TLD "com".
        assert_eq!(
            extract_host_from_url("https://www.com/news").as_deref(),
            Some("www.com")
        );
        assert_eq!(
            extract_host_from_url("https://WWW.COM/news").as_deref(),
            Some("www.com")
        );
        // Distinct host prefixes like "www2." must stay intact.
        assert_eq!(
            extract_host_from_url("https://WWW2.Example.COM/").as_deref(),
            Some("www2.example.com")
        );
    }

    #[test]
    fn parse_body_lifts_mixed_case_www_browser_origin() {
        let anchor_body = "<a href=\"https://WWW.Example.COM/post\">WWW.Example.COM</a>\nNew reply";
        let parsed_anchor = parse_body(anchor_body, "Firefox", Some("org.mozilla.firefox.desktop"));
        assert_eq!(parsed_anchor.source_origin.as_deref(), Some("example.com"));
        assert_eq!(parsed_anchor.body_plain, "New reply");

        let bare_body = "https://Www.Example.COM/post\nNew reply";
        let parsed_bare = parse_body(bare_body, "Chromium", Some("chromium.desktop"));
        assert_eq!(parsed_bare.source_origin.as_deref(), Some("example.com"));
        assert_eq!(parsed_bare.body_plain, "New reply");

        let www_com_body = "https://WWW.COM/post\nNew reply";
        let parsed_www_com = parse_body(www_com_body, "Firefox", None);
        assert_eq!(parsed_www_com.source_origin.as_deref(), Some("www.com"));
    }

    #[test]
    fn validate_url_rejects_malformed_mailto_addresses() {
        let invalid = [
            "mailto:",
            "mailto:@example.com",
            "mailto:foo@",
            "mailto:foo@localhost",
            "mailto:foo@bar@example.com",
            "mailto:foo..bar@example.com",
            "mailto:foo@bar..com",
            "mailto:foo..bar@example.com?subject=Hi",
            "mailto:foo@bar..com?subject=Hi",
            "mailto:.foo@example.com",
            "mailto:foo.@example.com",
            "mailto:foo@.example.com",
            "mailto:foo@example.com.",
            "mailto:foo@-example.com",
            "mailto:foo@example-.com",
            "mailto:foo bar@example.com",
            "mailto:foo\tbar@example.com",
            "mailto:foo\nbar@example.com",
            "mailto:foo#bar@example.com",
            "mailto:foo,bar@example.com",
        ];
        for url in invalid {
            assert!(
                validate_url(url).is_none(),
                "expected malformed mailto URL to be rejected: {url}"
            );
        }
    }

    #[test]
    fn validate_url_accepts_valid_mailto_addresses_and_query_params() {
        let valid = [
            "mailto:user@example.com",
            "mailto:user.name+tag@sub.example.com",
            "MAILTO:User.Name_1-2@Sub-Domain.Example.COM",
            "mailto:user.name+tag@sub.example.com?subject=Hello%20World&body=Wait...",
        ];
        for url in valid {
            assert_eq!(
                validate_url(url).as_deref(),
                Some(url),
                "expected valid mailto URL to be accepted: {url}"
            );
        }

        let parsed_bad = parse_body(
            "<a href=\"mailto:foo..bar@example.com\">Email</a>",
            "Mail",
            None,
        );
        assert!(parsed_bad.spans.iter().all(|s| s.link.is_none()));

        let parsed_good = parse_body(
            "<a href=\"mailto:user.name+tag@sub.example.com?subject=Hi\">Email</a>",
            "Mail",
            None,
        );
        assert!(parsed_good.spans.iter().any(|s| {
            s.link.as_deref() == Some("mailto:user.name+tag@sub.example.com?subject=Hi")
        }));
    }
}
