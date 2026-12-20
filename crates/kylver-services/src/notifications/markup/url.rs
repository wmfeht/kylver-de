// SPDX-License-Identifier: MIT

//! Notification hyperlink validation.

use super::MAX_URL_LEN;

fn strip_ascii_prefix_ignore_case<'a>(s: &'a str, prefix: &[u8]) -> Option<&'a str> {
    let head = s.as_bytes().get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &s[prefix.len()..])
}

/// Validates a notification hyperlink URL against a strict ASCII allowlist (`http`, `https`,
/// `mailto` only), rejecting userinfo `@` on HTTP(S), control characters, whitespace, backslashes,
/// encoded traversal segments, and obfuscated numeric IPv4 hosts.
#[must_use]
pub fn validate_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if !(1..=MAX_URL_LEN).contains(&trimmed.len()) || !trimmed.is_ascii() {
        return None;
    }
    if trimmed.bytes().any(forbidden_url_byte) {
        return None;
    }

    let lower = trimmed.to_ascii_lowercase();
    let blocked = ["%2e%2e", "%2f..", "..%2f", "%5c", "%00", "%0a", "%0d"];
    if blocked.iter().any(|pattern| lower.contains(pattern)) {
        return None;
    }

    if let Some(rest) = strip_ascii_prefix_ignore_case(trimmed, b"mailto:") {
        validate_mailto(rest)?;
    } else {
        HttpUrl::parse(trimmed)?.validate()?;
    }
    Some(trimmed.to_owned())
}

fn forbidden_url_byte(b: u8) -> bool {
    matches!(b, 0..=0x20 | 0x7F | b'\\' | b'<' | b'>' | b'"')
}

fn validate_mailto(rest: &str) -> Option<()> {
    let addr_part = rest.split('?').next().unwrap_or(rest);
    let (local, domain) = addr_part.split_once('@')?;
    if !has_nonempty_parts(local.as_bytes()) || !local.bytes().all(is_valid_mailto_local_byte) {
        return None;
    }
    if domain.is_empty() || domain.contains('@') {
        return None;
    }
    if !domain.contains('.') || !valid_host_name(domain.as_bytes()) {
        return None;
    }
    domain
        .as_bytes()
        .split(|&b| b == b'.')
        .all(valid_mail_label)
        .then_some(())
}

fn valid_mail_label(label: &[u8]) -> bool {
    !label.is_empty() && !label.starts_with(b"-") && !label.ends_with(b"-")
}

fn has_nonempty_parts(value: &[u8]) -> bool {
    !value.is_empty()
        && !value.starts_with(b".")
        && !value.ends_with(b".")
        && !value.windows(2).any(|w| w == b"..")
}

fn valid_host_name(host: &[u8]) -> bool {
    has_nonempty_parts(host) && host.iter().copied().all(is_host_byte)
}

fn is_host_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')
}

pub(super) fn extract_host_from_url(url: &str) -> Option<String> {
    let host = HttpUrl::parse(url)?.origin_host()?;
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

struct HttpUrl<'a> {
    authority: &'a str,
    path_and_more: &'a str,
}

impl<'a> HttpUrl<'a> {
    fn parse(trimmed: &'a str) -> Option<Self> {
        let after_scheme = strip_ascii_prefix_ignore_case(trimmed, b"https://")
            .or_else(|| strip_ascii_prefix_ignore_case(trimmed, b"http://"))?;

        let authority_end = after_scheme
            .find(['/', '?', '#'])
            .unwrap_or(after_scheme.len());
        let authority = &after_scheme[..authority_end];
        if authority.is_empty() || authority.contains('@') {
            return None;
        }

        Some(Self {
            authority,
            path_and_more: &after_scheme[authority_end..],
        })
    }

    fn origin_host(&self) -> Option<&'a str> {
        if let Some(after_open) = self.authority.strip_prefix('[') {
            after_open.split(']').next()
        } else {
            self.authority.split(':').next()
        }
    }

    fn validate(&self) -> Option<()> {
        let host = if let Some(after_open) = self.authority.strip_prefix('[') {
            bracketed_host(after_open)?
        } else {
            self.unbracketed_host()?
        };

        if host.is_empty() {
            return None;
        }

        let path_and_more = self.path_and_more;
        let path_only = path_and_more
            .split(['?', '#'])
            .next()
            .unwrap_or(path_and_more);
        if path_only.split('/').any(|seg| seg == "..") {
            return None;
        }

        Some(())
    }

    fn unbracketed_host(&self) -> Option<&str> {
        let host = match self.authority.rsplit_once(':') {
            Some((host, port)) if !host.contains(':') => {
                validate_port(port)?;
                host
            }
            _ => self.authority,
        };
        if !valid_host_name(host.as_bytes()) || is_obfuscated_numeric_ipv4_host(host) {
            return None;
        }
        Some(host)
    }
}

fn bracketed_host(after_open: &str) -> Option<&str> {
    let (ipv6, remainder) = after_open.split_once(']')?;
    if ipv6.is_empty() || !ipv6.bytes().all(is_ipv6_byte) {
        return None;
    }
    if !remainder.is_empty() {
        validate_port(remainder.strip_prefix(':')?)?;
    }
    Some(ipv6)
}

fn is_ipv6_byte(b: u8) -> bool {
    b.is_ascii_hexdigit() || b == b':'
}

fn validate_port(port: &str) -> Option<()> {
    if port.is_empty() || port.parse::<u16>().is_err() {
        return None;
    }
    Some(())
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
    if !labels.iter().all(|l| is_numeric_label(l.as_bytes())) {
        return false;
    }
    labels.len() != 4 || labels.into_iter().any(invalid_octet)
}

fn is_numeric_label(label: &[u8]) -> bool {
    if label.is_empty() {
        return false;
    }
    if let Some(hex) = label
        .strip_prefix(b"0x")
        .or_else(|| label.strip_prefix(b"0X"))
    {
        return !hex.is_empty() && hex.iter().all(u8::is_ascii_hexdigit);
    }
    label.iter().all(u8::is_ascii_digit)
}

fn invalid_octet(label: &str) -> bool {
    label.starts_with("0x")
        || label.starts_with("0X")
        || (label.len() > 1 && label.starts_with('0'))
        || label.parse::<u8>().is_err()
}
