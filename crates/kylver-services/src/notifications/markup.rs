// SPDX-License-Identifier: MIT

//! Safe Freedesktop v1.2 Pango/HTML body-markup parser, bounded entity decoder, strict URL
//! validator/linkifier, and browser origin lifter.

use serde::{Deserialize, Serialize};

mod browser;
mod entities;
mod url;

pub use browser::is_known_browser;
use browser::lift_browser_origin;
pub use entities::decode_entities_bounded;
pub use url::validate_url;

const MAX_URL_LEN: usize = 2048;
const MAX_TAG_SCAN_LEN: usize = MAX_URL_LEN + 64;
const MAX_BR_SCAN_LEN: usize = 16;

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

    fn matches_span(&self, span: &MarkupSpan, link: &Option<String>) -> bool {
        span.bold == (self.bold > 0)
            && span.italic == (self.italic > 0)
            && span.underline == (self.underline > 0)
            && span.strikethrough == (self.strikethrough > 0)
            && &span.link == link
    }

    fn apply(&mut self, tag: ParsedTag, spans: &mut Vec<MarkupSpan>) {
        match tag {
            ParsedTag::OpenBold => self.bold = self.bold.saturating_add(1),
            ParsedTag::CloseBold => self.bold = self.bold.saturating_sub(1),
            ParsedTag::OpenItalic => self.italic = self.italic.saturating_add(1),
            ParsedTag::CloseItalic => self.italic = self.italic.saturating_sub(1),
            ParsedTag::OpenUnderline => self.underline = self.underline.saturating_add(1),
            ParsedTag::CloseUnderline => self.underline = self.underline.saturating_sub(1),
            ParsedTag::OpenStrike => self.strikethrough = self.strikethrough.saturating_add(1),
            ParsedTag::CloseStrike => self.strikethrough = self.strikethrough.saturating_sub(1),
            ParsedTag::LineBreak => push_span(spans, "\n", self, None),
            ParsedTag::OpenLink(url) => self.links.push(url),
            ParsedTag::CloseLink => {
                let _ = self.links.pop();
            }
        }
    }
}

#[derive(Clone, Copy)]
enum TagScan {
    Body,
    FirstLine,
    BlankLine,
}

impl TagScan {
    fn limit(self) -> usize {
        match self {
            Self::Body => MAX_TAG_SCAN_LEN,
            Self::FirstLine | Self::BlankLine => MAX_BR_SCAN_LEN,
        }
    }

    fn interrupted(self, byte: u8) -> bool {
        byte == b'<' || (matches!(self, Self::FirstLine) && matches!(byte, b'\n' | b'\r'))
    }

    fn close(self, bytes: &[u8], open_idx: usize) -> Option<usize> {
        let start = open_idx + 1;
        let end = (start + self.limit()).min(bytes.len());
        for (rel, &b) in bytes[start..end].iter().enumerate() {
            if b == b'>' {
                return Some(rel);
            }
            if self.interrupted(b) {
                return None;
            }
        }
        None
    }
}

fn is_br_tag(tag_inner: &str) -> bool {
    let clean = tag_inner.trim_end_matches('/').trim();
    clean.eq_ignore_ascii_case("br")
}

struct Attributes<'a>(&'a str);

impl<'a> Attributes<'a> {
    fn href(mut self) -> Option<&'a str> {
        while !self.0.is_empty() {
            let attrs = self.0.trim_ascii_start();
            let end = attrs
                .find(|c: char| c.is_ascii_whitespace() || c == '=')
                .unwrap_or(attrs.len());
            let name = &attrs[..end];
            self.0 = attrs[end..].trim_ascii_start();
            let Some(after_eq) = self.0.strip_prefix('=') else {
                continue;
            };
            self.0 = after_eq.trim_ascii_start();
            let value = self.take_value()?;
            if name.eq_ignore_ascii_case("href") {
                return Some(value);
            }
        }
        None
    }

    fn take_value(&mut self) -> Option<&'a str> {
        let input = self.0;
        let first = input.chars().next()?;
        if matches!(first, '"' | '\'') {
            let quoted = &input[1..];
            let (value, tail) = quoted.split_once(first).unwrap_or((quoted, ""));
            self.0 = tail;
            return Some(value);
        }
        let end = input
            .find(|c: char| c.is_ascii_whitespace())
            .unwrap_or(input.len());
        self.0 = &input[end..];
        Some(&input[..end])
    }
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
        return closing_tag(closing.trim());
    }
    opening_tag(trimmed)
}

fn closing_tag(name: &str) -> Option<ParsedTag> {
    match name.to_ascii_lowercase().as_str() {
        "b" | "strong" => Some(ParsedTag::CloseBold),
        "i" | "em" => Some(ParsedTag::CloseItalic),
        "u" => Some(ParsedTag::CloseUnderline),
        "s" => Some(ParsedTag::CloseStrike),
        "a" => Some(ParsedTag::CloseLink),
        _ => None,
    }
}

fn opening_tag(trimmed: &str) -> Option<ParsedTag> {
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
            let valid = Attributes(rest)
                .href()
                .map(decode_entities_bounded)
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
    let link = link_override.or_else(|| style.current_link().map(str::to_owned));

    if let Some(last) = spans.last_mut()
        && style.matches_span(last, &link)
    {
        last.text.push_str(text);
        return;
    }
    spans.push(MarkupSpan {
        text: text.to_owned(),
        bold: style.bold > 0,
        italic: style.italic > 0,
        underline: style.underline > 0,
        strikethrough: style.strikethrough > 0,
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

    let mut rest = decoded.as_str();
    while !rest.is_empty() {
        let Some(start) = find_bare_url_start(rest.as_bytes()) else {
            push_span(spans, rest, style, None);
            break;
        };
        if start > 0 {
            push_span(spans, &rest[..start], style, None);
        }
        let url_slice = &rest[start..];
        let raw_len = url_slice.find(is_url_delimiter).unwrap_or(url_slice.len());
        let candidate = trim_trailing_url_punctuation(&url_slice[..raw_len]);
        if !candidate.is_empty()
            && let Some(valid) = validate_url(candidate)
        {
            push_span(spans, candidate, style, Some(valid));
            rest = &url_slice[candidate.len()..];
        } else {
            let step = raw_len.max(1);
            push_span(spans, &url_slice[..step], style, None);
            rest = &url_slice[step..];
        }
    }
}

fn is_url_delimiter(c: char) -> bool {
    c.is_whitespace() || matches!(c, '<' | '>' | '"' | '\'')
}

fn find_bare_url_start(bytes: &[u8]) -> Option<usize> {
    (0..bytes.len().saturating_sub(6)).find(|&i| {
        let boundary = i == 0 || !is_word_byte(bytes[i - 1]);
        boundary && starts_http(&bytes[i..])
    })
}

fn is_word_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')
}

fn starts_http(bytes: &[u8]) -> bool {
    bytes
        .get(..8)
        .is_some_and(|head| head.eq_ignore_ascii_case(b"https://"))
        || bytes
            .get(..7)
            .is_some_and(|head| head.eq_ignore_ascii_case(b"http://"))
}

#[derive(Default)]
struct UrlPunctuation {
    parens: isize,
    brackets: isize,
}

impl UrlPunctuation {
    fn count(bytes: &[u8]) -> Self {
        let mut balance = Self::default();
        for &b in bytes {
            match b {
                b'(' => balance.parens += 1,
                b')' => balance.parens -= 1,
                b'[' => balance.brackets += 1,
                b']' => balance.brackets -= 1,
                _ => {}
            }
        }
        balance
    }

    fn strip(&mut self, last: char) -> bool {
        match last {
            '.' | ',' | ';' | ':' | '!' | '?' => true,
            ')' if self.parens < 0 => {
                self.parens += 1;
                true
            }
            ']' if self.brackets < 0 => {
                self.brackets += 1;
                true
            }
            _ => false,
        }
    }
}

fn trim_trailing_url_punctuation(s: &str) -> &str {
    let mut balance = UrlPunctuation::count(s.as_bytes());
    s.trim_end_matches(|last| balance.strip(last))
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
    for (i, _) in effective_body.match_indices('<') {
        let Some(close_rel) = TagScan::Body.close(effective_body.as_bytes(), i) else {
            continue;
        };
        let tag_inner = &effective_body[i + 1..i + 1 + close_rel];
        let Some(parsed) = try_parse_allowed_tag(tag_inner) else {
            continue;
        };
        if i > text_start {
            emit_text_with_linkification(&mut spans, &effective_body[text_start..i], &style);
        }
        style.apply(parsed, &mut spans);
        text_start = i + close_rel + 2;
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
    for ch in spans.iter().flat_map(|span| span.text.chars()) {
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
    out.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::url::extract_host_from_url;
    use super::*;

    #[test]
    fn malformed_entities_stay_literal_and_decoding_stops_after_three_passes() {
        let raw = "é&&lt; &#xA;&#9; &#0; &#13; &#xD800; &#x+41; &amp;amp;amp;lt;";
        assert_eq!(
            decode_entities_bounded(raw),
            "é&< \n\t &#0; &#13; &#xD800; &#x+41; &lt;"
        );
    }

    #[test]
    fn nested_invalid_anchor_keeps_outer_link_and_merges_identical_styles() {
        let raw = "<a disabled HREF = 'https://one.test' href=https://two.test>\
                   A<a href='bad'>B</a>C</a> (https://one.test/a(b)).";
        let parsed = parse_body(raw, "Mail", None);
        assert_eq!(parsed.spans.len(), 4);
        assert_eq!(parsed.spans[0].text, "ABC");
        assert_eq!(parsed.spans[0].link.as_deref(), Some("https://one.test"));
        assert_eq!(parsed.spans[1].text, " (");
        assert_eq!(
            parsed.spans[2].link.as_deref(),
            Some("https://one.test/a(b)")
        );
        assert_eq!(parsed.spans[3].text, ").");
    }

    #[test]
    fn browser_break_scan_distinguishes_first_line_from_blank_lines() {
        let parsed = parse_body("https://one.test<br/><br\n/>Hi", "Firefox", None);
        assert_eq!(parsed.source_origin.as_deref(), Some("one.test"));
        assert_eq!(parsed.spans[0].text, "Hi");
        let split_tag = parse_body("https://one.test<br\n/>Hi", "Firefox", None);
        assert_eq!(split_tag.source_origin, None);
        assert_eq!(split_tag.body_plain, "https://one.test Hi");
    }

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
