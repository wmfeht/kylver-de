// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};

use kylver_services::{
    AudioDevice, AudioStream, AudioStreamDirection, ObservedRoute, PipeWireSnapshot,
    RememberRouteRequest, RememberRouteUpdate, SavedAudioDeviceTarget, SavedAudioRoute,
    SavedAudioRouteKey,
};

use crate::state::{AppOrderKey, AudioStableOrder};

#[derive(Clone, Debug)]
pub(super) struct AppRoutingEntry<'a> {
    pub entry_id: String,
    pub app_name: String,
    pub purpose: String,
    pub record_stream: Option<&'a AudioStream>,
    pub playback_stream: Option<&'a AudioStream>,
}

impl<'a> AppRoutingEntry<'a> {
    pub(super) fn primary_stream(
        &self,
        selected_direction: Option<AudioStreamDirection>,
    ) -> (&'a AudioStream, &'static str) {
        match (selected_direction, self.playback_stream, self.record_stream) {
            (Some(AudioStreamDirection::Record), _, Some(rec)) => (rec, "Capture gain"),
            (Some(AudioStreamDirection::Playback), Some(play), _) => (play, "Playback volume"),
            (_, Some(play), None) => (play, "Playback volume"),
            (_, None, Some(rec)) => (rec, "Capture gain"),
            (_, Some(play), Some(_)) => (play, "Playback volume"),
            (_, None, None) => unreachable!("AppRoutingEntry always has at least one stream"),
        }
    }

    pub(super) fn streams(&self) -> Vec<&'a AudioStream> {
        let mut out = Vec::with_capacity(2);
        if let Some(rec) = self.record_stream {
            out.push(rec);
        }
        if let Some(play) = self.playback_stream {
            out.push(play);
        }
        out
    }

    pub(super) fn app_icon(&self) -> kylver_kit::IconName {
        match (self.record_stream.is_some(), self.playback_stream.is_some()) {
            (true, false) => kylver_kit::IconName::Mic,
            (true, true) => kylver_kit::IconName::Headphones,
            _ => kylver_kit::IconName::Volume,
        }
    }

    pub(super) fn matches_filter(&self, needle: &str) -> bool {
        let q = needle.trim().to_ascii_lowercase();
        if q.is_empty() {
            return true;
        }
        self.app_name.to_ascii_lowercase().contains(&q)
            || self.purpose.to_ascii_lowercase().contains(&q)
            || self.streams().iter().any(|s| {
                s.name.to_ascii_lowercase().contains(&q)
                    || s.description.to_ascii_lowercase().contains(&q)
            })
    }
}

#[derive(Clone, Debug)]
pub(super) struct RememberStatus {
    pub enabled: bool,
    pub available: bool,
    pub scope_label: String,
    pub unavailable_reason: Option<String>,
    pub toggle_request: Option<RememberRouteRequest>,
}

fn build_sorted_entries_with_keys(
    snapshot: &PipeWireSnapshot,
) -> Vec<(AppRoutingEntry<'_>, AppOrderKey)> {
    let by_app = group_streams_by_app(snapshot);
    let mut entries = Vec::new();
    let mut paired_playback_ids = BTreeSet::new();

    for stream in &snapshot.streams {
        if stream.direction != AudioStreamDirection::Record {
            continue;
        }
        let entry = match try_pair_record(snapshot, stream, &by_app, &mut paired_playback_ids) {
            Some(combined) => combined,
            None => single_entry(stream),
        };
        entries.push(entry);
    }
    for stream in &snapshot.streams {
        if stream.direction == AudioStreamDirection::Playback
            && !paired_playback_ids.contains(&stream.id)
        {
            entries.push(single_entry(stream));
        }
    }
    let mut keyed: Vec<(AppRoutingEntry<'_>, AppOrderKey)> = entries
        .into_iter()
        .map(|entry| {
            let key = entry_order_key(snapshot, &entry);
            (entry, key)
        })
        .collect();
    keyed.sort_by(|(_, a), (_, b)| {
        (
            a.app_name_lower.as_str(),
            a.app_key.as_str(),
            a.purpose_key.as_str(),
            a.primary_stream_id,
        )
            .cmp(&(
                b.app_name_lower.as_str(),
                b.app_key.as_str(),
                b.purpose_key.as_str(),
                b.primary_stream_id,
            ))
    });
    keyed
}

#[cfg(test)]
#[must_use]
pub(super) fn build_app_entries(snapshot: &PipeWireSnapshot) -> Vec<AppRoutingEntry<'_>> {
    build_sorted_entries_with_keys(snapshot)
        .into_iter()
        .map(|(entry, _)| entry)
        .collect()
}

#[must_use]
pub(super) fn build_ordered_app_entries<'a>(
    snapshot: &'a PipeWireSnapshot,
    order: &AudioStableOrder,
) -> Vec<AppRoutingEntry<'a>> {
    let keyed = build_sorted_entries_with_keys(snapshot);
    if order.is_empty_apps() {
        return keyed.into_iter().map(|(entry, _)| entry).collect();
    }
    let mut entries: Vec<Option<AppRoutingEntry<'a>>> = Vec::with_capacity(keyed.len());
    let mut keys: Vec<AppOrderKey> = Vec::with_capacity(keyed.len());
    for (entry, key) in keyed {
        entries.push(Some(entry));
        keys.push(key);
    }
    let indices = order.order_app_indices(&keys);
    indices
        .into_iter()
        .filter_map(|idx| entries[idx].take())
        .collect()
}

#[must_use]
pub(crate) fn app_order_keys(snapshot: &PipeWireSnapshot) -> Vec<AppOrderKey> {
    build_sorted_entries_with_keys(snapshot)
        .into_iter()
        .map(|(_, key)| key)
        .collect()
}

fn entry_order_key(snapshot: &PipeWireSnapshot, entry: &AppRoutingEntry<'_>) -> AppOrderKey {
    let (primary, _) = entry.primary_stream(None);
    let stream_ids = match (entry.playback_stream, entry.record_stream) {
        (Some(play), Some(rec)) => vec![play.id, rec.id],
        (Some(play), None) => vec![play.id],
        (None, Some(rec)) => vec![rec.id],
        (None, None) => unreachable!("AppRoutingEntry always has at least one stream"),
    };
    let media_role = snapshot
        .routing
        .stream_meta
        .get(&primary.id)
        .and_then(|m| m.media_role.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_ascii_lowercase);
    AppOrderKey {
        app_key: app_group_key(snapshot, primary),
        purpose_key: stream_purpose_key(snapshot, primary),
        media_role,
        app_name_lower: entry.app_name.to_ascii_lowercase(),
        primary_stream_id: primary.id,
        stream_ids,
    }
}

fn group_streams_by_app(snapshot: &PipeWireSnapshot) -> BTreeMap<String, Vec<&AudioStream>> {
    let mut by_app: BTreeMap<String, Vec<&AudioStream>> = BTreeMap::new();
    for stream in &snapshot.streams {
        by_app
            .entry(app_group_key(snapshot, stream))
            .or_default()
            .push(stream);
    }
    by_app
}

fn try_pair_record<'a>(
    snapshot: &PipeWireSnapshot,
    stream: &'a AudioStream,
    by_app: &BTreeMap<String, Vec<&'a AudioStream>>,
    paired_playback_ids: &mut BTreeSet<u32>,
) -> Option<AppRoutingEntry<'a>> {
    if stream.direction != AudioStreamDirection::Record {
        return None;
    }
    let group_key = app_group_key(snapshot, stream);
    let peers = by_app.get(&group_key).map(Vec::as_slice).unwrap_or(&[]);
    let play = find_unambiguous_playback_pair(snapshot, stream, peers, paired_playback_ids)?;
    paired_playback_ids.insert(play.id);
    Some(combined_entry(stream, play))
}

fn app_group_key(snapshot: &PipeWireSnapshot, stream: &AudioStream) -> String {
    if let Some(app_id) = snapshot
        .routing
        .stream_meta
        .get(&stream.id)
        .and_then(|m| m.app_id.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return app_id.to_ascii_lowercase();
    }
    stream
        .app_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&stream.name)
        .to_ascii_lowercase()
}

fn stream_purpose_key(snapshot: &PipeWireSnapshot, stream: &AudioStream) -> String {
    if let Some(disc) = snapshot
        .routing
        .stream_meta
        .get(&stream.id)
        .and_then(|m| m.stream_discriminator.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return disc.to_ascii_lowercase();
    }
    raw_stream_subtitle(stream).to_ascii_lowercase()
}

fn find_unambiguous_playback_pair<'a>(
    snapshot: &PipeWireSnapshot,
    rec: &'a AudioStream,
    peers: &[&'a AudioStream],
    already_paired: &BTreeSet<u32>,
) -> Option<&'a AudioStream> {
    if let Some(matched) = pair_by_purpose(snapshot, rec, peers, already_paired) {
        return Some(matched);
    }
    pair_single_bidirectional(rec, peers, already_paired)
}

fn pair_by_purpose<'a>(
    snapshot: &PipeWireSnapshot,
    rec: &'a AudioStream,
    peers: &[&'a AudioStream],
    already_paired: &BTreeSet<u32>,
) -> Option<&'a AudioStream> {
    let rec_key = stream_purpose_key(snapshot, rec);
    if rec_key.is_empty() {
        return None;
    }
    let rec_matches = peers
        .iter()
        .filter(|s| {
            s.direction == AudioStreamDirection::Record
                && stream_purpose_key(snapshot, s) == rec_key
        })
        .count();
    let play_matches: Vec<&'a AudioStream> = peers
        .iter()
        .copied()
        .filter(|s| {
            s.direction == AudioStreamDirection::Playback
                && !already_paired.contains(&s.id)
                && stream_purpose_key(snapshot, s) == rec_key
        })
        .collect();
    if rec_matches == 1 && play_matches.len() == 1 {
        Some(play_matches[0])
    } else {
        None
    }
}

fn pair_single_bidirectional<'a>(
    rec: &'a AudioStream,
    peers: &[&'a AudioStream],
    already_paired: &BTreeSet<u32>,
) -> Option<&'a AudioStream> {
    let total_rec = peers
        .iter()
        .filter(|s| s.direction == AudioStreamDirection::Record)
        .count();
    let total_play: Vec<&'a AudioStream> = peers
        .iter()
        .copied()
        .filter(|s| {
            s.direction == AudioStreamDirection::Playback && !already_paired.contains(&s.id)
        })
        .collect();
    if total_rec != 1 || total_play.len() != 1 {
        return None;
    }
    let rec_sub = raw_stream_subtitle(rec);
    let play_sub = raw_stream_subtitle(total_play[0]);
    rec_sub
        .eq_ignore_ascii_case(&play_sub)
        .then_some(total_play[0])
}

fn combined_entry<'a>(rec: &'a AudioStream, play: &'a AudioStream) -> AppRoutingEntry<'a> {
    let (title, sub) = format_stream_labels(play);
    let purpose = if sub.is_empty() {
        "Voice call".to_owned()
    } else {
        sub
    };
    AppRoutingEntry {
        entry_id: format!("call-{}-{}", rec.id, play.id),
        app_name: title,
        purpose,
        record_stream: Some(rec),
        playback_stream: Some(play),
    }
}

fn single_entry(stream: &AudioStream) -> AppRoutingEntry<'_> {
    let (title, sub) = format_stream_labels(stream);
    let purpose = if sub.is_empty() {
        match stream.direction {
            AudioStreamDirection::Playback => "Playback".to_owned(),
            AudioStreamDirection::Record => "Recording".to_owned(),
        }
    } else {
        sub
    };
    let (record_stream, playback_stream) = match stream.direction {
        AudioStreamDirection::Record => (Some(stream), None),
        AudioStreamDirection::Playback => (None, Some(stream)),
    };
    AppRoutingEntry {
        entry_id: format!("stream-{}", stream.id),
        app_name: title,
        purpose,
        record_stream,
        playback_stream,
    }
}

fn resolve_stream_title_and_desc(stream: &AudioStream) -> (String, Option<&str>) {
    let app = stream
        .app_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let desc = non_empty(&stream.description);
    let name = non_empty(&stream.name);
    let title = app
        .or(desc)
        .or(name)
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Stream {}", stream.id));
    let distinct_desc = desc
        .filter(|d| !d.eq_ignore_ascii_case(&title))
        .map(|d| strip_app_prefix(d, &title))
        .filter(|d| !d.is_empty());
    (title, distinct_desc)
}

fn raw_stream_subtitle(stream: &AudioStream) -> String {
    resolve_stream_title_and_desc(stream)
        .1
        .unwrap_or("")
        .to_owned()
}

#[must_use]
pub(super) fn format_stream_labels(stream: &AudioStream) -> (String, String) {
    let (title, distinct_desc) = resolve_stream_title_and_desc(stream);
    let subtitle = match (distinct_desc, stream.muted) {
        (Some(d), true) => format!("{d} \u{00B7} Muted"),
        (Some(d), false) => d.to_owned(),
        (None, true) => "Muted".to_owned(),
        (None, false) => String::new(),
    };
    (title, subtitle)
}

fn non_empty(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

fn strip_app_prefix<'a>(desc: &'a str, title: &str) -> &'a str {
    for sep in [" \u{2014} ", " - "] {
        if let Some(rest) = desc.strip_prefix(title).and_then(|s| s.strip_prefix(sep)) {
            return rest.trim();
        }
    }
    desc
}

#[must_use]
pub(super) fn device_display_label(device: &AudioDevice) -> String {
    non_empty(&device.description)
        .or_else(|| non_empty(&device.name))
        .map(str::to_owned)
        .unwrap_or_else(|| format!("Audio Device {}", device.id))
}

#[must_use]
pub(super) fn device_option_label(device: &AudioDevice, duplicate_desc: bool) -> String {
    let base = device_display_label(device);
    if !duplicate_desc {
        return base;
    }
    if let Some(port) = device
        .active_port
        .as_deref()
        .and_then(non_empty)
        .filter(|p| !p.eq_ignore_ascii_case(&base))
    {
        return format!("{base} ({port})");
    }
    if let Some(name) = non_empty(&device.name).filter(|n| !n.eq_ignore_ascii_case(&base)) {
        return format!("{base} ({name})");
    }
    format!("{base} (#{})", device.id)
}

#[must_use]
pub(super) fn format_device_subtitle(device: &AudioDevice, fallback: &str) -> String {
    let port = device.active_port.as_deref().and_then(non_empty);
    let profile = device.profile.as_deref().and_then(non_empty);
    match (port, profile) {
        (Some(p), Some(prof)) if !p.eq_ignore_ascii_case(prof) => format!("{p} \u{00B7} {prof}"),
        (Some(p), _) => p.to_owned(),
        (None, Some(prof)) => prof.to_owned(),
        (None, None) => fallback.to_owned(),
    }
}

#[must_use]
pub(super) fn mic_peak_source_id(snapshot: &PipeWireSnapshot) -> Option<u32> {
    if !snapshot.mic_peak.active {
        return None;
    }
    let node_id = snapshot.mic_peak.node_id?;
    if snapshot.sources.iter().any(|s| s.id == node_id) {
        return Some(node_id);
    }
    snapshot.stream_route(node_id).direct_device_id()
}

#[must_use]
pub(super) fn remember_status_for_entry(
    snapshot: &PipeWireSnapshot,
    entry: &AppRoutingEntry<'_>,
) -> RememberStatus {
    if !snapshot.routing.capabilities.remember_routes {
        return unavailable_remember_status(
            "Remembering routes is unavailable",
            "Saved audio routes are not supported by this backend",
        );
    }

    let keys_and_targets = collect_remember_candidates(snapshot, entry);
    if keys_and_targets.is_empty() {
        return unavailable_remember_status(
            "Unavailable for this stream",
            "Requires a confirmed route and stable application ID",
        );
    }

    let all_saved = keys_and_targets
        .iter()
        .all(|(k, _, _)| is_saved_route(&snapshot.routing.saved_routes, k));
    let endpoints: Vec<String> = keys_and_targets
        .iter()
        .map(|(_, _, lbl)| lbl.clone())
        .collect();
    let updates = keys_and_targets
        .into_iter()
        .map(|(key, target, _)| RememberRouteUpdate {
            key,
            target: (!all_saved).then_some(target),
        })
        .collect();

    RememberStatus {
        enabled: all_saved,
        available: true,
        scope_label: format_remember_scope(
            all_saved,
            &endpoints,
            snapshot.routing.capabilities.wireplumber_active,
        ),
        unavailable_reason: None,
        toggle_request: Some(RememberRouteRequest { updates }),
    }
}

fn unavailable_remember_status(scope: &str, reason: &str) -> RememberStatus {
    RememberStatus {
        enabled: false,
        available: false,
        scope_label: scope.to_owned(),
        unavailable_reason: Some(reason.to_owned()),
        toggle_request: None,
    }
}

fn format_remember_scope(
    all_saved: bool,
    endpoints: &[String],
    wireplumber_active: bool,
) -> String {
    if all_saved {
        format!("On \u{00B7} Saved for {}", endpoints.join(" & "))
    } else if wireplumber_active {
        "Off \u{00B7} Kylver won't save this route".to_owned()
    } else {
        "Off \u{00B7} This session only".to_owned()
    }
}

fn collect_remember_candidates(
    snapshot: &PipeWireSnapshot,
    entry: &AppRoutingEntry<'_>,
) -> Vec<(SavedAudioRouteKey, SavedAudioDeviceTarget, String)> {
    entry
        .streams()
        .into_iter()
        .filter_map(|stream| build_remember_candidate(snapshot, stream))
        .collect()
}

fn build_remember_candidate(
    snapshot: &PipeWireSnapshot,
    stream: &AudioStream,
) -> Option<(SavedAudioRouteKey, SavedAudioDeviceTarget, String)> {
    let meta = snapshot.routing.stream_meta.get(&stream.id)?;
    let key = meta.stable_route_key(stream.direction)?;
    let ObservedRoute::Direct { device_id, .. } = meta.observed_route else {
        return None;
    };
    let dev_meta = snapshot.routing.device_meta.get(&device_id)?;
    if dev_meta.device_key.trim().is_empty() {
        return None;
    }
    let label = crate::state::audio_routing::device_label(snapshot, device_id);
    let target = SavedAudioDeviceTarget {
        device_key: dev_meta.device_key.clone(),
        port: dev_meta.port_key.clone(),
        last_known_label: label.clone(),
    };
    Some((key, target, label))
}

#[must_use]
pub(super) fn disconnected_saved_devices(
    snapshot: &PipeWireSnapshot,
) -> Vec<(String, String, usize)> {
    let active_keys: BTreeSet<&str> = snapshot
        .sinks
        .iter()
        .chain(&snapshot.sources)
        .map(|dev| {
            snapshot
                .routing
                .device_meta
                .get(&dev.id)
                .map_or(dev.name.as_str(), |m| m.device_key.as_str())
        })
        .collect();
    let mut grouped: BTreeMap<String, (String, usize)> = BTreeMap::new();
    for route in &snapshot.routing.saved_routes {
        if active_keys.contains(route.target.device_key.as_str()) {
            continue;
        }
        let label = non_empty(&route.target.last_known_label)
            .unwrap_or(&route.target.device_key)
            .to_owned();
        let entry = grouped
            .entry(route.target.device_key.clone())
            .or_insert((label, 0));
        entry.1 += 1;
    }
    grouped
        .into_iter()
        .map(|(key, (label, count))| (key, label, count))
        .collect()
}

#[must_use]
pub(super) fn distinct_app_count(entries: &[AppRoutingEntry<'_>]) -> usize {
    entries
        .iter()
        .map(|e| e.app_name.to_ascii_lowercase())
        .collect::<BTreeSet<_>>()
        .len()
}

#[must_use]
pub(super) fn entry_route_summary(
    snapshot: &PipeWireSnapshot,
    entry: &AppRoutingEntry<'_>,
) -> String {
    let mut parts = Vec::new();
    if let Some(rec) = entry.record_stream {
        let label = crate::state::audio_routing::route_label(snapshot, rec.id);
        parts.push(format!("Input: {label}"));
    }
    if let Some(play) = entry.playback_stream {
        let label = crate::state::audio_routing::route_label(snapshot, play.id);
        parts.push(format!("Output: {label}"));
    }
    parts.join(" \u{00B7} ")
}

#[must_use]
pub(super) fn is_saved_route(saved: &[SavedAudioRoute], key: &SavedAudioRouteKey) -> bool {
    saved.iter().any(|r| r.key == *key)
}
