// SPDX-License-Identifier: MIT

//! Bounded decoding of notification text and link targets.

const MAX_ENTITY_PASSES: usize = 3;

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
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some((prefix, after_amp)) = rest.split_once('&') {
        out.push_str(prefix);
        if let Some((decoded, tail)) = entity_prefix(after_amp) {
            out.push(decoded);
            rest = tail;
        } else {
            out.push('&');
            rest = after_amp;
        }
    }
    out.push_str(rest);
    out
}

fn entity_prefix(after_amp: &str) -> Option<(char, &str)> {
    let end = after_amp.bytes().take(13).position(|b| b == b';')?;
    if !(1..=12).contains(&end) {
        return None;
    }
    let decoded = decode_single_entity(&after_amp[..end])?;
    Some((decoded, &after_amp[end + 1..]))
}

fn decode_single_entity(entity: &str) -> Option<char> {
    match entity {
        "amp" => Some('&'),
        "lt" => Some('<'),
        "gt" => Some('>'),
        "quot" => Some('"'),
        "apos" => Some('\''),
        "nbsp" => Some(' '),
        _ => char::from_u32(entity_code(entity.strip_prefix('#')?)?).filter(allowed_entity_char),
    }
}

fn entity_code(rest: &str) -> Option<u32> {
    if let Some(hex) = rest.strip_prefix(['x', 'X']) {
        if hex.is_empty() || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        return u32::from_str_radix(hex, 16).ok();
    }
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse().ok()
}

fn allowed_entity_char(&ch: &char) -> bool {
    ch != '\0' && (!ch.is_control() || matches!(ch, '\n' | '\t'))
}
