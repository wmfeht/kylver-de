// SPDX-License-Identifier: MIT

//! MIME priority, validation, and payload scrubbing.
use super::*;
use std::collections::HashSet;
/// Prioritized text and image MIME types aligned with `kylver-services::clipboard_history` and
/// RuneShell.
const PRIORITIZED_MIMES: &[&str] = &[
    "text/plain;charset=utf-8",
    "text/plain",
    "UTF8_STRING",
    "STRING",
    "text/html",
    "text/uri-list",
    "image/png",
    "image/jpeg",
    "image/webp",
    "image/gif",
    "image/bmp",
    "image/tiff",
];

/// X11/internal meta-targets that carry no pasteable payload and should not consume MIME budget.
const IGNORED_META_MIMES: &[&str] = &[
    "TARGETS",
    "MULTIPLE",
    "TIMESTAMP",
    "SAVE_TARGETS",
    "DELETE",
    "ATOM",
    "INSERT_SELECTION",
    "INSERT_PROPERTY",
];

/// Returns `true` when any offered MIME type matches [`PASSWORD_MANAGER_HINT_MIME`]
/// (`x-kde-passwordManagerHint`), matched case-insensitively after trimming whitespace and
/// stripping any optional MIME parameters (e.g. `;charset=...`).
#[must_use]
pub fn offers_sensitive_mime<S: AsRef<str>>(mime_types: &[S]) -> bool {
    mime_types.iter().any(|mime| {
        let trimmed = mime.as_ref().trim();
        let base = trimmed.split(';').next().map_or(trimmed, str::trim);
        trimmed.eq_ignore_ascii_case(PASSWORD_MANAGER_HINT_MIME)
            || base.eq_ignore_ascii_case(PASSWORD_MANAGER_HINT_MIME)
    })
}

/// Selects and orders up to [`MAX_PERSISTED_MIMES`] non-internal MIME types from `offered`,
/// preferring text and image MIME types aligned with `kylver-services::clipboard_history`.
#[must_use]
pub fn prioritize_clipboard_mimes<S: AsRef<str>>(offered: &[S]) -> Vec<String> {
    if offers_sensitive_mime(offered) {
        return Vec::new();
    }

    let mut chosen = Vec::with_capacity(MAX_PERSISTED_MIMES);
    let mut seen: HashSet<&str> = HashSet::new();

    if collect_preferred(offered, &mut chosen, &mut seen) {
        return chosen;
    }
    for mime in offered.iter().map(AsRef::as_ref) {
        if chosen.len() >= MAX_PERSISTED_MIMES {
            break;
        }
        let trimmed = mime.trim();
        if is_meta_or_empty(trimmed) || !seen.insert(mime) {
            continue;
        }
        chosen.push(mime.to_owned());
    }

    chosen
}

fn is_meta_or_empty(trimmed: &str) -> bool {
    trimmed.is_empty() || IGNORED_META_MIMES.contains(&trimmed)
}

// Return immediately if the preferred scan hit its cap before exhausting the list.
fn collect_preferred<'a, S: AsRef<str>>(
    offered: &'a [S],
    chosen: &mut Vec<String>,
    seen: &mut HashSet<&'a str>,
) -> bool {
    for &preferred in PRIORITIZED_MIMES {
        if chosen.len() >= MAX_PERSISTED_MIMES {
            return true;
        }
        if let Some(found) = offered.iter().map(AsRef::as_ref).find(|m| *m == preferred)
            && seen.insert(found)
        {
            chosen.push(found.to_owned());
        }
    }
    false
}

/// Overwrites `buf` with zeroes and issues a compiler memory fence so dead-store elimination cannot
/// elide secret scrubbing.
pub(crate) fn zero_bytes(buf: &mut [u8]) {
    buf.fill(0);
    compiler_fence(Ordering::SeqCst);
}

/// Shared byte buffer that zeroes its underlying memory in place upon drop, enabling O(1)
/// zero-copy `Arc` handoff to background paste writers without copying megabyte payloads on the
/// compositor thread.
#[derive(Debug)]
pub struct ZeroingBytes {
    bytes: Vec<u8>,
    #[cfg(test)]
    zeroed_counter: Option<Arc<AtomicUsize>>,
}

impl ZeroingBytes {
    pub(super) fn new(
        bytes: Vec<u8>,
        #[cfg(test)] zeroed_counter: Option<Arc<AtomicUsize>>,
    ) -> Self {
        Self {
            bytes,
            #[cfg(test)]
            zeroed_counter,
        }
    }
}

impl Deref for ZeroingBytes {
    type Target = [u8];

    fn deref(&self) -> &Self::Target {
        &self.bytes
    }
}

impl Drop for ZeroingBytes {
    fn drop(&mut self) {
        #[cfg(test)]
        if let Some(ref counter) = self.zeroed_counter {
            counter.fetch_add(self.bytes.len(), Ordering::AcqRel);
        }
        zero_bytes(&mut self.bytes);
        self.bytes.clear();
    }
}

pub(super) fn zero_payload_vec(payloads: &mut Vec<(String, Vec<u8>)>) {
    for (_, buf) in payloads.iter_mut() {
        zero_bytes(buf);
        buf.clear();
    }
    payloads.clear();
}

/// Filters and enforces per-MIME, MIME-count, and total-byte caps on a snapshot payload list,
/// zeroing every dropped buffer.
pub(super) fn enforce_snapshot_bounds(
    payloads: Vec<(String, Vec<u8>)>,
    max_mimes: usize,
    max_mime_bytes: usize,
    max_total_bytes: usize,
) -> Vec<(String, Vec<u8>)> {
    let mut kept = Vec::with_capacity(payloads.len().min(max_mimes));
    let mut seen = HashSet::with_capacity(max_mimes);
    let mut total_bytes = 0usize;

    for (mime, mut bytes) in payloads {
        let can_keep = kept.len() < max_mimes
            && !mime.trim().is_empty()
            && !bytes.is_empty()
            && bytes.len() <= max_mime_bytes
            && total_bytes
                .checked_add(bytes.len())
                .is_some_and(|sum| sum <= max_total_bytes)
            && seen.insert(mime.clone());

        if can_keep {
            total_bytes = total_bytes.saturating_add(bytes.len());
            kept.push((mime, bytes));
        } else {
            zero_bytes(&mut bytes);
            bytes.clear();
        }
    }

    kept
}

fn valid_entry(mime: &str, bytes: &[u8]) -> bool {
    !mime.trim().is_empty() && !bytes.is_empty() && bytes.len() <= MAX_PERSISTED_MIME_BYTES
}

pub(super) fn publication_size(payloads: &[(String, Vec<u8>)]) -> Option<usize> {
    if payloads.is_empty() || payloads.len() > MAX_PERSISTED_MIMES {
        return None;
    }
    let offered_names: Vec<&str> = payloads.iter().map(|(m, _)| m.as_str()).collect();
    if offers_sensitive_mime(&offered_names) {
        return None;
    }
    let mut total_bytes = 0usize;
    let mut seen = HashSet::with_capacity(payloads.len());
    for (mime, bytes) in payloads {
        if !valid_entry(mime, bytes) || !seen.insert(mime.as_str()) {
            return None;
        }
        total_bytes = total_bytes
            .checked_add(bytes.len())
            .filter(|&sum| sum <= MAX_PERSISTED_CLIPBOARD_BYTES)?;
    }
    (total_bytes != 0).then_some(total_bytes)
}
