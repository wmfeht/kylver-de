// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use kylver_services::{AudioDevice, AudioDeviceIdentity};

const MAX_RETAINED_APP_SLOTS: usize = 256;
const MAX_RETAINED_DEVICE_SLOTS: usize = 128;

#[derive(Clone, Debug, PartialEq, Eq)]
struct DeviceOrderSlot {
    id: u32,
    device_key: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppOrderKey {
    pub app_key: String,
    pub purpose_key: String,
    pub media_role: Option<String>,
    pub app_name_lower: String,
    pub primary_stream_id: u32,
    pub stream_ids: Vec<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct AppOrderSlot {
    app_key: String,
    purpose_key: String,
    media_role: Option<String>,
    primary_stream_id: u32,
    stream_ids: Vec<u32>,
}

impl AppOrderSlot {
    fn from_key(key: &AppOrderKey) -> Self {
        Self {
            app_key: key.app_key.clone(),
            purpose_key: key.purpose_key.clone(),
            media_role: key.media_role.clone(),
            primary_stream_id: key.primary_stream_id,
            stream_ids: key.stream_ids.clone(),
        }
    }

    fn update_from(&mut self, key: &AppOrderKey) {
        self.purpose_key.clone_from(&key.purpose_key);
        self.media_role.clone_from(&key.media_role);
        self.primary_stream_id = key.primary_stream_id;
        self.stream_ids.clone_from(&key.stream_ids);
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AudioStableOrder {
    sinks: Vec<DeviceOrderSlot>,
    sources: Vec<DeviceOrderSlot>,
    apps: Vec<AppOrderSlot>,
}

impl AudioStableOrder {
    pub fn clear(&mut self) {
        self.sinks.clear();
        self.sources.clear();
        self.apps.clear();
    }

    #[must_use]
    pub fn is_empty_apps(&self) -> bool {
        self.apps.is_empty()
    }

    #[must_use]
    pub fn is_unseeded_for(&self, sinks: &[AudioDevice], sources: &[AudioDevice]) -> bool {
        (!sinks.is_empty() && self.sinks.is_empty())
            || (!sources.is_empty() && self.sources.is_empty())
    }

    #[must_use]
    pub fn devices_need_reconcile(
        &self,
        sinks: &[AudioDevice],
        sources: &[AudioDevice],
        device_meta: &BTreeMap<u32, AudioDeviceIdentity>,
    ) -> bool {
        !devices_match_slots(&self.sinks, sinks, device_meta)
            || !devices_match_slots(&self.sources, sources, device_meta)
    }

    pub fn reconcile_devices(
        &mut self,
        sinks: &mut Vec<AudioDevice>,
        sources: &mut Vec<AudioDevice>,
        device_meta: &BTreeMap<u32, AudioDeviceIdentity>,
    ) {
        reconcile_device_slots(&mut self.sinks, sinks, device_meta);
        reconcile_device_slots(&mut self.sources, sources, device_meta);
    }

    pub fn reconcile_apps(&mut self, candidates: &[AppOrderKey]) {
        let (assignments, mut slot_taken) = match_app_slots(&self.apps, candidates);
        for (cand, slot_opt) in candidates.iter().zip(assignments) {
            match slot_opt {
                Some(slot_idx) => self.apps[slot_idx].update_from(cand),
                None => {
                    self.apps.push(AppOrderSlot::from_key(cand));
                    slot_taken.push(true);
                }
            }
        }
        prune_unoccupied(&mut self.apps, &slot_taken, MAX_RETAINED_APP_SLOTS);
    }

    #[must_use]
    pub fn order_app_indices(&self, candidates: &[AppOrderKey]) -> Vec<usize> {
        let (assignments, _) = match_app_slots(&self.apps, candidates);
        let fallback_base = self.apps.len();
        let mut ordered: Vec<(usize, usize)> = assignments
            .into_iter()
            .enumerate()
            .map(|(cand_idx, slot_opt)| (slot_opt.unwrap_or(fallback_base + cand_idx), cand_idx))
            .collect();
        ordered.sort_by_key(|&(rank, _)| rank);
        ordered.into_iter().map(|(_, cand_idx)| cand_idx).collect()
    }
}

fn devices_match_slots(
    slots: &[DeviceOrderSlot],
    devices: &[AudioDevice],
    device_meta: &BTreeMap<u32, AudioDeviceIdentity>,
) -> bool {
    if slots.len() > MAX_RETAINED_DEVICE_SLOTS {
        return false;
    }
    let mut slot_pos = 0;
    for dev in devices {
        let key = resolve_device_key(dev, device_meta);
        let Some(rel) = slots[slot_pos..]
            .iter()
            .position(|slot| slot.id == dev.id && slot.device_key == key)
        else {
            return false;
        };
        slot_pos += rel + 1;
    }
    true
}

fn resolve_device_key(
    device: &AudioDevice,
    device_meta: &BTreeMap<u32, AudioDeviceIdentity>,
) -> String {
    device_meta
        .get(&device.id)
        .map(|m| m.device_key.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| device.name.trim())
        .to_owned()
}

fn reconcile_device_slots(
    slots: &mut Vec<DeviceOrderSlot>,
    devices: &mut Vec<AudioDevice>,
    device_meta: &BTreeMap<u32, AudioDeviceIdentity>,
) {
    let keys: Vec<String> = devices
        .iter()
        .map(|d| resolve_device_key(d, device_meta))
        .collect();
    let mut slot_taken = vec![false; slots.len()];
    let mut assigned: Vec<Option<usize>> = vec![None; devices.len()];

    claim_exact_device_ids(slots, devices, &keys, &mut slot_taken, &mut assigned);
    claim_replugged_devices(slots, devices, &keys, &mut slot_taken, &mut assigned);

    let mut new_indices: Vec<usize> = assigned
        .iter()
        .enumerate()
        .filter_map(|(idx, slot)| slot.is_none().then_some(idx))
        .collect();
    new_indices.sort_by_key(|&idx| devices[idx].id);
    for idx in new_indices {
        let slot_idx = slots.len();
        slots.push(DeviceOrderSlot {
            id: devices[idx].id,
            device_key: keys[idx].clone(),
        });
        slot_taken.push(true);
        assigned[idx] = Some(slot_idx);
    }

    let mut indexed: Vec<(usize, AudioDevice)> = assigned
        .into_iter()
        .zip(devices.drain(..))
        .map(|(slot_opt, dev)| (slot_opt.unwrap_or(usize::MAX), dev))
        .collect();
    indexed.sort_by_key(|(slot_idx, _)| *slot_idx);
    devices.extend(indexed.into_iter().map(|(_, dev)| dev));

    prune_unoccupied(slots, &slot_taken, MAX_RETAINED_DEVICE_SLOTS);
}

fn claim_exact_device_ids(
    slots: &mut [DeviceOrderSlot],
    devices: &[AudioDevice],
    keys: &[String],
    slot_taken: &mut [bool],
    assigned: &mut [Option<usize>],
) {
    for (dev_idx, dev) in devices.iter().enumerate() {
        let dev_key = keys[dev_idx].as_str();
        let found = slots.iter().enumerate().find(|(s_idx, slot)| {
            !slot_taken[*s_idx] && slot.id == dev.id && slot.device_key == dev_key
        });
        if let Some((s_idx, _)) = found {
            slot_taken[s_idx] = true;
            assigned[dev_idx] = Some(s_idx);
        }
    }
}

fn claim_replugged_devices(
    slots: &mut [DeviceOrderSlot],
    devices: &[AudioDevice],
    keys: &[String],
    slot_taken: &mut [bool],
    assigned: &mut [Option<usize>],
) {
    let mut unmatched: Vec<usize> = assigned
        .iter()
        .enumerate()
        .filter_map(|(idx, slot)| (slot.is_none() && !keys[idx].is_empty()).then_some(idx))
        .collect();
    unmatched.sort_by_key(|&idx| devices[idx].id);
    for dev_idx in unmatched {
        let dev_key = keys[dev_idx].as_str();
        let found = slots
            .iter()
            .enumerate()
            .find(|(s_idx, slot)| !slot_taken[*s_idx] && slot.device_key == dev_key);
        if let Some((s_idx, _)) = found {
            slots[s_idx].id = devices[dev_idx].id;
            slot_taken[s_idx] = true;
            assigned[dev_idx] = Some(s_idx);
        }
    }
}

fn match_app_slots(
    slots: &[AppOrderSlot],
    candidates: &[AppOrderKey],
) -> (Vec<Option<usize>>, Vec<bool>) {
    let mut slot_taken = vec![false; slots.len()];
    let mut assigned = vec![None; candidates.len()];

    claim_app_pass(
        slots,
        candidates,
        &mut slot_taken,
        &mut assigned,
        |slot, cand| {
            slot.app_key == cand.app_key && slot.primary_stream_id == cand.primary_stream_id
        },
    );
    claim_app_pass(
        slots,
        candidates,
        &mut slot_taken,
        &mut assigned,
        |slot, cand| {
            slot.app_key == cand.app_key
                && slot
                    .stream_ids
                    .iter()
                    .any(|id| cand.stream_ids.contains(id))
        },
    );
    claim_app_pass(
        slots,
        candidates,
        &mut slot_taken,
        &mut assigned,
        |slot, cand| {
            !cand.purpose_key.is_empty()
                && slot.app_key == cand.app_key
                && slot.purpose_key == cand.purpose_key
        },
    );
    claim_app_pass(
        slots,
        candidates,
        &mut slot_taken,
        &mut assigned,
        |slot, cand| {
            slot.app_key == cand.app_key
                && roles_compatible(slot.media_role.as_deref(), cand.media_role.as_deref())
        },
    );

    (assigned, slot_taken)
}

fn claim_app_pass(
    slots: &[AppOrderSlot],
    candidates: &[AppOrderKey],
    slot_taken: &mut [bool],
    assigned: &mut [Option<usize>],
    matches: impl Fn(&AppOrderSlot, &AppOrderKey) -> bool,
) {
    for (cand_idx, cand) in candidates.iter().enumerate() {
        if assigned[cand_idx].is_some() {
            continue;
        }
        let found = slots
            .iter()
            .enumerate()
            .find(|(s_idx, slot)| !slot_taken[*s_idx] && matches(slot, cand));
        if let Some((s_idx, _)) = found {
            slot_taken[s_idx] = true;
            assigned[cand_idx] = Some(s_idx);
        }
    }
}

fn roles_compatible(slot_role: Option<&str>, cand_role: Option<&str>) -> bool {
    match (slot_role, cand_role) {
        (Some(a), Some(b)) => a == b,
        (None, None) => true,
        _ => false,
    }
}

fn prune_unoccupied<T>(slots: &mut Vec<T>, taken: &[bool], limit: usize) {
    if slots.len() <= limit {
        return;
    }
    let mut keep = taken.iter().copied();
    slots.retain(|_| keep.next().unwrap_or(true));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev(id: u32, name: &str, is_default: bool) -> AudioDevice {
        AudioDevice {
            id,
            name: name.to_owned(),
            description: name.to_owned(),
            volume: 1.0,
            volume_pct: 100,
            muted: false,
            is_default,
            active_port: None,
            profile: None,
            state: "running".to_owned(),
        }
    }

    fn meta(entries: &[(u32, &str)]) -> BTreeMap<u32, AudioDeviceIdentity> {
        entries
            .iter()
            .map(|&(id, key)| {
                (
                    id,
                    AudioDeviceIdentity {
                        object_serial: Some(u64::from(id) * 10),
                        device_key: key.to_owned(),
                        port_key: None,
                        can_test_sound: true,
                    },
                )
            })
            .collect()
    }

    fn app_key(
        app: &str,
        purpose: &str,
        role: Option<&str>,
        primary: u32,
        ids: &[u32],
    ) -> AppOrderKey {
        AppOrderKey {
            app_key: app.to_owned(),
            purpose_key: purpose.to_owned(),
            media_role: role.map(str::to_owned),
            app_name_lower: app.to_owned(),
            primary_stream_id: primary,
            stream_ids: ids.to_vec(),
        }
    }

    fn ids_of(devs: &[AudioDevice]) -> Vec<u32> {
        devs.iter().map(|d| d.id).collect()
    }

    #[test]
    fn device_order_ignores_reordered_snapshots_appends_lower_ids_and_rebinds_replugs() {
        let mut order = AudioStableOrder::default();
        let mut sinks = vec![dev(42, "sink.desk", false), dev(41, "sink.hd", true)];
        let mut sources = Vec::new();
        let dm = meta(&[(41, "sink.hd"), (42, "sink.desk"), (30, "sink.usb")]);

        order.reconcile_devices(&mut sinks, &mut sources, &dm);
        assert_eq!(ids_of(&sinks), vec![41, 42]);

        let mut flipped = vec![dev(42, "sink.desk", true), dev(41, "sink.hd", false)];
        order.reconcile_devices(&mut flipped, &mut sources, &dm);
        assert_eq!(ids_of(&flipped), vec![41, 42]);

        let mut with_lower = vec![
            dev(30, "sink.usb", false),
            dev(42, "sink.desk", true),
            dev(41, "sink.hd", false),
        ];
        order.reconcile_devices(&mut with_lower, &mut sources, &dm);
        assert_eq!(ids_of(&with_lower), vec![41, 42, 30]);

        let mut replug_meta = dm;
        replug_meta.insert(
            99,
            AudioDeviceIdentity {
                object_serial: Some(990),
                device_key: "sink.hd".to_owned(),
                port_key: None,
                can_test_sound: true,
            },
        );
        let mut replugged = vec![
            dev(30, "sink.usb", false),
            dev(42, "sink.desk", true),
            dev(99, "sink.hd", false),
        ];
        order.reconcile_devices(&mut replugged, &mut sources, &replug_meta);
        assert_eq!(ids_of(&replugged), vec![99, 42, 30]);
    }

    #[test]
    fn device_order_does_not_let_recycled_node_id_steal_unrelated_slot() {
        let mut order = AudioStableOrder::default();
        let mut sinks = vec![dev(41, "sink.a", true), dev(42, "sink.b", false)];
        let mut sources = Vec::new();
        order.reconcile_devices(
            &mut sinks,
            &mut sources,
            &meta(&[(41, "sink.a"), (42, "sink.b")]),
        );

        let mut recycled = vec![dev(42, "sink.b", false), dev(41, "sink.c", false)];
        order.reconcile_devices(
            &mut recycled,
            &mut sources,
            &meta(&[(41, "sink.c"), (42, "sink.b")]),
        );
        assert_eq!(ids_of(&recycled), vec![42, 41]);
    }

    #[test]
    fn app_order_keeps_slots_across_recreation_pairing_and_new_entries() {
        let mut order = AudioStableOrder::default();
        let initial = vec![
            app_key("discord", "discord-capture", None, 72, &[72]),
            app_key("firefox", "video", Some("video"), 63, &[63]),
            app_key("spotify", "music", Some("music"), 62, &[62]),
        ];
        order.reconcile_apps(&initial);

        let paired = vec![
            app_key("discord", "discord-playback", None, 61, &[61, 72]),
            app_key("firefox", "video", Some("video"), 63, &[63]),
            app_key("spotify", "music", Some("music"), 62, &[62]),
        ];
        order.reconcile_apps(&paired);
        assert_eq!(order.order_app_indices(&paired), vec![0, 1, 2]);

        let gap = vec![
            app_key("firefox", "video", Some("video"), 63, &[63]),
            app_key("spotify", "music", Some("music"), 62, &[62]),
        ];
        order.reconcile_apps(&gap);

        let recreated_and_new = vec![
            app_key("audacity", "record", Some("record"), 10, &[10]),
            app_key("discord", "discord-playback-2", None, 99, &[99]),
            app_key("firefox", "meet", Some("meet"), 101, &[101]),
            app_key("spotify", "music", Some("music"), 95, &[95]),
        ];
        order.reconcile_apps(&recreated_and_new);
        let ordered: Vec<&str> = order
            .order_app_indices(&recreated_and_new)
            .into_iter()
            .map(|i| recreated_and_new[i].app_key.as_str())
            .collect();
        assert_eq!(ordered, vec!["discord", "spotify", "audacity", "firefox"]);
    }

    #[test]
    fn app_order_unpairing_keeps_primary_playback_in_original_slot() {
        let mut order = AudioStableOrder::default();
        let initial = vec![
            app_key("discord", "call", Some("communication"), 61, &[61, 72]),
            app_key("spotify", "music", Some("music"), 62, &[62]),
        ];
        order.reconcile_apps(&initial);

        let unpaired = vec![
            app_key("discord", "call", Some("communication"), 61, &[61]),
            app_key("discord", "call", Some("communication"), 72, &[72]),
            app_key("spotify", "music", Some("music"), 62, &[62]),
        ];
        order.reconcile_apps(&unpaired);
        let ordered: Vec<u32> = order
            .order_app_indices(&unpaired)
            .into_iter()
            .map(|i| unpaired[i].primary_stream_id)
            .collect();
        assert_eq!(ordered, vec![61, 62, 72]);
    }

    #[test]
    fn empty_device_key_never_steals_named_device_slot_on_recycled_id() {
        let mut order = AudioStableOrder::default();
        let mut sinks = vec![dev(41, "sink.named", true), dev(42, "sink.other", false)];
        let mut sources = Vec::new();
        order.reconcile_devices(
            &mut sinks,
            &mut sources,
            &meta(&[(41, "sink.named"), (42, "sink.other")]),
        );

        let mut unnamed_recycled = vec![dev(42, "sink.other", false), dev(41, "", false)];
        order.reconcile_devices(
            &mut unnamed_recycled,
            &mut sources,
            &meta(&[(42, "sink.other")]),
        );
        assert_eq!(ids_of(&unnamed_recycled), vec![42, 41]);
    }

    #[test]
    fn devices_need_reconcile_skips_volume_only_updates_and_flags_structural_changes() {
        let mut order = AudioStableOrder::default();
        let mut sinks = vec![dev(41, "sink.a", true), dev(42, "sink.b", false)];
        let mut sources = vec![dev(51, "src.a", true)];
        let dm = meta(&[
            (41, "sink.a"),
            (42, "sink.b"),
            (51, "src.a"),
            (30, "sink.c"),
        ]);
        assert!(order.devices_need_reconcile(&sinks, &sources, &dm));

        order.reconcile_devices(&mut sinks, &mut sources, &dm);
        assert!(!order.devices_need_reconcile(&sinks, &sources, &dm));

        let mut vol_changed = sinks.clone();
        vol_changed[0].volume = 0.42;
        vol_changed[0].volume_pct = 42;
        vol_changed[0].muted = true;
        assert!(!order.devices_need_reconcile(&vol_changed, &sources, &dm));

        let flipped = vec![sinks[1].clone(), sinks[0].clone()];
        assert!(order.devices_need_reconcile(&flipped, &sources, &dm));

        let mut with_new = sinks.clone();
        with_new.push(dev(30, "sink.c", false));
        assert!(order.devices_need_reconcile(&with_new, &sources, &dm));

        let renamed_dm = meta(&[(41, "sink.replaced"), (42, "sink.b"), (51, "src.a")]);
        assert!(order.devices_need_reconcile(&sinks, &sources, &renamed_dm));
    }
}
