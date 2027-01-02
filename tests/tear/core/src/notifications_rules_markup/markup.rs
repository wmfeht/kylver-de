// SPDX-License-Identifier: MIT

use kylver_services::notifications::{
    MarkupSpan, ParsedBody, decode_entities_bounded, is_known_browser, parse_body, validate_url,
};

struct BodyCase<'a> {
    raw: &'a str,
    parsed: ParsedBody,
}

pub(super) fn check(
    raw_body: &str,
    app_name: &str,
    desktop_entry: Option<&str>,
) -> Result<(), (String, String)> {
    let body = BodyCase {
        raw: raw_body,
        parsed: parse_body(raw_body, app_name, desktop_entry),
    };
    check_plain_text(&body.parsed)?;
    body.check_spans()?;
    check_coalescing(&body.parsed.spans)?;
    if !is_known_browser(app_name, desktop_entry) && body.parsed.source_origin.is_some() {
        return Err((
            "non-browser-never-lifts-origin".to_owned(),
            format!(
                "non-browser app={app_name:?} lifted origin {:?}",
                body.parsed.source_origin
            ),
        ));
    }
    body.check_origin()
}

fn check_plain_text(parsed: &ParsedBody) -> Result<(), (String, String)> {
    if !collapsed(&parsed.body_plain) {
        return Err((
            "body-plain-collapsed".to_owned(),
            format!("body_plain not collapsed: {:?}", parsed.body_plain),
        ));
    }
    Ok(())
}

fn collapsed(text: &str) -> bool {
    text == text.trim()
        && !text.contains("  ")
        && !text.contains('\n')
        && !text.contains('\r')
        && !text.contains('\t')
}

fn check_coalescing(spans: &[MarkupSpan]) -> Result<(), (String, String)> {
    for pair in spans.windows(2) {
        let a = &pair[0];
        let b = &pair[1];
        if same_style(a, b) {
            return Err((
                "markup-adjacent-spans-coalesced".to_owned(),
                format!("adjacent identical-style spans not coalesced: {a:?}, {b:?}"),
            ));
        }
    }
    Ok(())
}

fn same_style(a: &MarkupSpan, b: &MarkupSpan) -> bool {
    a.bold == b.bold
        && a.italic == b.italic
        && a.underline == b.underline
        && a.strikethrough == b.strikethrough
        && a.link == b.link
}

impl BodyCase<'_> {
    fn check_spans(&self) -> Result<(), (String, String)> {
        for span in &self.parsed.spans {
            if span.text.is_empty() {
                return Err((
                    "markup-no-empty-spans".to_owned(),
                    format!("empty span emitted for body {:?}", self.raw),
                ));
            }
            self.check_link(span)?;
        }
        Ok(())
    }

    fn check_link(&self, span: &MarkupSpan) -> Result<(), (String, String)> {
        let Some(link) = span.link.as_deref() else {
            return Ok(());
        };
        if validate_url(link).as_deref() != Some(link) {
            return Err((
                "markup-link-always-valid".to_owned(),
                format!("span carried invalid link {link:?} from {:?}", self.raw),
            ));
        }
        if !AcceptedUrl::new(link).allowed_scheme() {
            return Err((
                "markup-link-scheme-allowlist".to_owned(),
                format!("disallowed link scheme {link:?}"),
            ));
        }
        Ok(())
    }

    fn check_origin(&self) -> Result<(), (String, String)> {
        let raw_body = self.raw;
        let Some(origin) = self.parsed.source_origin.as_deref() else {
            return Ok(());
        };
        if origin.is_empty() || origin != origin.to_ascii_lowercase() {
            return Err((
                "browser-origin-lowercase-nonempty".to_owned(),
                format!("lifted origin {origin:?} empty or uppercase from {raw_body:?}"),
            ));
        }
        if origin.starts_with("www.") {
            return Err((
                "browser-origin-normalized".to_owned(),
                format!("lifted origin {origin:?} kept www. prefix from {raw_body:?}"),
            ));
        }
        Ok(())
    }
}

struct AcceptedUrl<'a> {
    original: &'a str,
    lower: String,
}

pub(super) fn check_url(raw: &str) -> Result<(), (String, String)> {
    let Some(valid) = validate_url(raw) else {
        return Ok(());
    };
    if !valid.is_ascii() || valid.len() > 2048 {
        return Err((
            "url-ascii-bounded".to_owned(),
            format!("accepted non-ascii/oversized url {valid:?}"),
        ));
    }
    let url = AcceptedUrl::new(&valid);
    url.check_mailto()?;
    url.check_http()
}

impl<'a> AcceptedUrl<'a> {
    fn new(original: &'a str) -> Self {
        Self {
            original,
            lower: original.to_ascii_lowercase(),
        }
    }

    fn is_web_url(&self) -> bool {
        self.lower.starts_with("http://") || self.lower.starts_with("https://")
    }

    fn allowed_scheme(&self) -> bool {
        self.is_web_url() || self.lower.starts_with("mailto:")
    }

    fn check_http(&self) -> Result<(), (String, String)> {
        if !self.is_web_url() {
            return Ok(());
        }
        let after = self
            .lower
            .strip_prefix("https://")
            .or_else(|| self.lower.strip_prefix("http://"))
            .unwrap_or("");
        let auth = after.split(['/', '?', '#']).next().unwrap_or("");
        if auth.contains('@') {
            return Err((
                "http-no-userinfo".to_owned(),
                format!("validate_url accepted HTTP userinfo: {:?}", self.original),
            ));
        }
        Ok(())
    }

    fn check_mailto(&self) -> Result<(), (String, String)> {
        let Some(rest) = self.lower.strip_prefix("mailto:") else {
            return Ok(());
        };
        let addr = rest.split('?').next().unwrap_or(rest);
        if let Some((_, domain)) = addr.split_once('@')
            && domain.contains("..")
        {
            return Err((
                "mailto-no-double-dot-domain".to_owned(),
                format!(
                    "validate_url accepted mailto double-dot domain: {:?}",
                    self.original
                ),
            ));
        }
        Ok(())
    }
}

pub(super) fn check_entities(raw: &str) -> Result<(), (String, String)> {
    let decoded = decode_entities_bounded(raw);
    if decoded.contains('\0') {
        return Err((
            "entity-no-nul".to_owned(),
            format!("decode_entities_bounded({raw:?}) produced NUL byte"),
        ));
    }
    if raw == "&amp;amp;amp;amp;lt;" && decoded == "<" {
        return Err((
            "entity-bounded-3-passes".to_owned(),
            "decode_entities_bounded exceeded 3 passes".to_owned(),
        ));
    }
    Ok(())
}
