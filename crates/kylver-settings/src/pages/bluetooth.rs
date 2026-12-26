// SPDX-License-Identifier: MIT

//! Bluetooth page — BlueZ adapter power & discoverability, device discovery scan, paired devices
//! with battery pills, trust toggles & two-step removal, and nearby device pairing.

use std::cmp::Ordering;

use kylver_kit::{IconName, KylverLook};
use kylver_services::{BluetoothAdapter, BluetoothDevice};
use rune::{Cursor, El, col, el, row, text};

use crate::controls::{
    BadgeTone, action_button, badge_pill, battery_pill, card_surface, control_border,
    danger_action_button, group_card, icon_button, mono_font, panel_border, readable_accent_ink,
    row_desc_font, row_title_font, section_heading, small_medium_font, switch_row,
};
use crate::search::{SearchMeta, SearchQuery};
use crate::search_results::{HitSpec, ParentDependency, SearchResult, on_off};
use crate::state::{
    BluetoothAdapterPendingOp, BluetoothDevicePendingOp, SettingsPage, SettingsState,
};

mod nearby;
use nearby::{discovery_toggle_button, empty_row_with_action, nearby_heading, nearby_section};

/// Searchable keywords for global settings search across the Bluetooth page.
pub const SEARCH_KEYWORDS: &str = "bluetooth bt bluez adapter powered discoverable scan discovery paired nearby devices connect disconnect pair trust trusted remove headset headphones audio speaker keyboard mouse battery rssi signal";

const ADAPTER_SUMMARY_META: SearchMeta = SearchMeta::new(
    "bluetooth-adapter-summary",
    "Bluetooth Adapter",
    "Local Bluetooth controller status and refresh.",
    "bluetooth bt bluez adapter controller hci status refresh",
);
const ADAPTER_POWER_META: SearchMeta = SearchMeta::new(
    "bluetooth-adapter-powered",
    "Bluetooth",
    "Enable or disable the local Bluetooth radio adapter.",
    "bluetooth bt adapter power powered radio enable disable on off",
);
const DISCOVERABLE_META: SearchMeta = SearchMeta::new(
    "bluetooth-adapter-discoverable",
    "Discoverable",
    "Allow nearby Bluetooth devices to find this computer.",
    "bluetooth bt adapter discoverable visible broadcast nearby",
);
const DISCOVERY_META: SearchMeta = SearchMeta::new(
    "bluetooth-adapter-discovery",
    "Device discovery",
    "Scan to discover nearby Bluetooth devices. Start Scan. Stop Scan.",
    "bluetooth bt adapter scan discovery scanning search nearby devices find",
);
const PAIRED_META: SearchMeta = SearchMeta::new(
    "bluetooth-paired-empty",
    "Paired Devices",
    "No paired Bluetooth devices yet. Scan to pair nearby peripherals.",
    "bluetooth bt paired devices trusted connected connect disconnect trust remove battery headset headphones audio speaker keyboard mouse",
);
const NEARBY_META: SearchMeta = SearchMeta::new(
    "bluetooth-nearby-empty",
    "Nearby Devices",
    "No nearby Bluetooth devices found. Start Scan to discover devices in pairing mode.",
    "bluetooth bt nearby devices available scan discovery pair pairing rssi signal headset headphones audio speaker keyboard mouse",
);
const POWERED_OFF_META: SearchMeta = SearchMeta::new(
    "bluetooth-powered-off",
    "Bluetooth is turned off",
    "Turn on Bluetooth to see paired and nearby devices.",
    SEARCH_KEYWORDS,
);
const UNAVAILABLE_META: SearchMeta = SearchMeta::new(
    "bluetooth-unavailable",
    "BlueZ daemon unavailable",
    "Could not reach org.bluez on the system D-Bus. Start the bluetooth service and retry.",
    SEARCH_KEYWORDS,
);
const NO_ADAPTER_META: SearchMeta = SearchMeta::new(
    "bluetooth-no-adapter",
    "No Bluetooth adapter detected",
    "BlueZ is running, but no local Bluetooth controller was found. Check hardware switches or USB dongles.",
    SEARCH_KEYWORDS,
);

const ADAPTER_METAS: &[SearchMeta] = &[ADAPTER_SUMMARY_META, ADAPTER_POWER_META, DISCOVERABLE_META];

#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    matches_query(state, &SearchQuery::parse(needle))
}

#[must_use]
pub fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    if query.is_empty() {
        return true;
    }
    if !state.bluetooth.available {
        return UNAVAILABLE_META.matches(query);
    }
    let Some(adapter) = state.bluetooth.default_adapter() else {
        return NO_ADAPTER_META.matches(query);
    };
    let static_match = if adapter.powered {
        ADAPTER_METAS.iter().any(|meta| meta.matches(query))
            || DISCOVERY_META.matches(query)
            || PAIRED_META.matches(query)
            || NEARBY_META.matches(query)
    } else {
        ADAPTER_METAS.iter().any(|meta| meta.matches(query))
            || DISCOVERY_META.matches(query)
            || POWERED_OFF_META.matches(query)
    };
    static_match || adapter_or_device_matches(state, adapter, query)
}

fn adapter_matches(adapter: &BluetoothAdapter, query: &SearchQuery) -> bool {
    !query.is_empty() && query.matches_fields(&[&adapter.alias, &adapter.path])
}

fn adapter_or_device_matches(
    state: &SettingsState,
    adapter: &BluetoothAdapter,
    query: &SearchQuery,
) -> bool {
    adapter_matches(adapter, query)
        || state
            .bluetooth
            .devices
            .iter()
            .any(|dev| device_matches_query(dev, query))
}

/// Resolves a BlueZ freedesktop device icon hint (e.g. `"audio-headphones"`, `"input-keyboard"`,
/// `"input-mouse"`) to a Lucide [`IconName`].
#[must_use]
pub fn device_icon(icon: Option<&str>) -> IconName {
    match icon.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
        Some("audio-headphones" | "audio-headset") => IconName::Headphones,
        Some("input-keyboard") => IconName::Keyboard,
        Some("input-mouse") => IconName::Mouse,
        _ => IconName::Bluetooth,
    }
}

/// Filters paired or trusted Bluetooth devices sorted connected-first, then alphabetically by
/// display name.
#[must_use]
pub fn paired_devices(devices: &[BluetoothDevice]) -> Vec<&BluetoothDevice> {
    let mut paired: Vec<&BluetoothDevice> =
        devices.iter().filter(|d| d.paired || d.trusted).collect();
    paired.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| compare_device_names(a, b))
    });
    paired
}

/// Filters nearby discoverable Bluetooth devices (excluding paired, trusted, and blocked devices)
/// sorted by RSSI descending (strongest signal first), then alphabetically by display name.
#[must_use]
pub fn nearby_devices(devices: &[BluetoothDevice]) -> Vec<&BluetoothDevice> {
    let mut nearby: Vec<&BluetoothDevice> = devices
        .iter()
        .filter(|d| !d.paired && !d.trusted && !d.blocked)
        .collect();
    nearby.sort_by(|a, b| b.rssi.cmp(&a.rssi).then_with(|| compare_device_names(a, b)));
    nearby
}

fn compare_device_names(a: &BluetoothDevice, b: &BluetoothDevice) -> Ordering {
    a.display_name()
        .to_ascii_lowercase()
        .cmp(&b.display_name().to_ascii_lowercase())
        .then_with(|| a.address.cmp(&b.address))
        .then_with(|| a.path.cmp(&b.path))
}

fn device_matches_query(dev: &BluetoothDevice, query: &SearchQuery) -> bool {
    query.matches_fields(&[
        dev.display_name(),
        &dev.name,
        &dev.alias,
        &dev.address,
        dev.icon.as_deref().unwrap_or(""),
    ])
}

fn sanitize_key(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push('-');
        }
    }
    if out.is_empty() {
        "unknown".to_owned()
    } else {
        out
    }
}

pub(crate) fn device_key_suffix(dev: &BluetoothDevice) -> String {
    let raw = if !dev.path.trim().is_empty() {
        dev.path.trim()
    } else {
        dev.address.trim()
    };
    sanitize_key(raw)
}

#[must_use]
pub fn build(state: &SettingsState, _menu_layer: &mut Vec<El>) -> Vec<El> {
    let look = &state.look;
    let query = SearchQuery::parse(&state.search_query.text);
    if !matches_query(state, &query) {
        return Vec::new();
    }

    let Some(adapter) = state
        .bluetooth
        .available
        .then(|| state.bluetooth.default_adapter())
        .flatten()
    else {
        return unavailable_view(state.bluetooth.available, look);
    };

    let mut out = Vec::new();
    if let Some(card) = adapter_section(state, adapter, &query) {
        out.push(section_heading(look, "ADAPTER", true).key("bt-heading-adapter"));
        out.push(card.key("bt-card-adapter"));
    }

    if !adapter.powered {
        append_powered_off(state, &query, &mut out);
        return out;
    }
    if let Some(card) = paired_section(state, look, &query) {
        out.push(section_heading(look, "PAIRED DEVICES", out.is_empty()).key("bt-heading-paired"));
        out.push(card.key("bt-card-paired"));
    }

    if let Some(card) = nearby_section(state, adapter, &query) {
        out.push(nearby_heading(state, adapter, look, out.is_empty()));
        out.push(card.key("bt-card-nearby"));
    }

    out
}

fn should_show_powered_off(state: &SettingsState, query: &SearchQuery) -> bool {
    let device_hit = !query.is_empty()
        && state
            .bluetooth
            .devices
            .iter()
            .any(|dev| device_matches_query(dev, query));
    POWERED_OFF_META.matches(query) || device_hit
}

fn append_powered_off(state: &SettingsState, query: &SearchQuery, out: &mut Vec<El>) {
    let show_devices = should_show_powered_off(state, query) || out.is_empty();
    if show_devices && let Some(card) = powered_off_card(state) {
        out.push(
            section_heading(&state.look, "DEVICES", out.is_empty()).key("bt-heading-powered-off"),
        );
        out.push(card.key("bt-card-powered-off"));
    }
}

fn unavailable_view(service_available: bool, look: &KylverLook) -> Vec<El> {
    let c = &look.kit.c;
    let meta = if !service_available {
        UNAVAILABLE_META
    } else {
        NO_ADAPTER_META
    };
    let (title, subtitle) = (meta.label, meta.description);

    let icon_tile = el()
        .key("bluetooth-unavailable-icon")
        .size(40.0, 40.0)
        .center()
        .radius(look.round(10.0))
        .fill(look.fill.muted)
        .border(1.0, panel_border(look))
        .child(look.icon_el(IconName::BluetoothOff, 20.0, c.icon_muted));

    let body = col()
        .key("bluetooth-unavailable-body")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(4.0)
        .child(
            text(title)
                .key("bluetooth-unavailable-title")
                .font(row_title_font(look))
                .color(c.text_base),
        )
        .child(
            text(subtitle)
                .key("bluetooth-unavailable-subtitle")
                .font(row_desc_font(look))
                .color(c.text_muted)
                .wrap(),
        );

    let retry_btn = action_button(
        look,
        "bluetooth-unavailable-retry".to_owned(),
        "Retry",
        Some(IconName::Refresh),
        false,
        false,
        |s, _| s.refresh_bluetooth(),
    );

    let card_row = row()
        .key("bluetooth-unavailable-row")
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(18.0)
        .gap(14.0)
        .items_center()
        .child(icon_tile)
        .child(body)
        .child(retry_btn);

    let mut out = Vec::new();
    if let Some(card) = group_card(look, vec![Some(card_row)]) {
        out.push(section_heading(look, "BLUETOOTH", true).key("bt-heading-unavailable"));
        out.push(card.key("bt-card-unavailable"));
    }
    out
}

fn bt_hit(meta: SearchMeta, value: String, focus: String) -> SearchResult {
    SearchResult::from_spec(HitSpec {
        id: meta.id.to_owned(),
        page: SettingsPage::Bluetooth,
        destination: "Bluetooth".into(),
        title: meta.label.to_owned(),
        current_value: value,
        scroll_key: format!("settings-row-{}", meta.id),
        focus_key: focus,
    })
}

fn bt_unavailable_hits(state: &SettingsState, query: &SearchQuery) -> Vec<SearchResult> {
    let meta = if !state.bluetooth.available {
        UNAVAILABLE_META
    } else {
        NO_ADAPTER_META
    };
    if !meta.matches(query) {
        return Vec::new();
    }
    vec![
        SearchResult::from_spec(HitSpec {
            id: meta.id.to_owned(),
            page: SettingsPage::Bluetooth,
            destination: "Bluetooth".into(),
            title: meta.label.to_owned(),
            current_value: "Unavailable".to_owned(),
            scroll_key: "bluetooth-unavailable-row".to_owned(),
            focus_key: "bluetooth-unavailable-retry".to_owned(),
        })
        .with_unavailable(meta.description),
    ]
}

fn bt_adapter_hits(adapter: &BluetoothAdapter, query: &SearchQuery) -> Vec<SearchResult> {
    let mut hits = Vec::new();
    let power_dep = |reason: &'static str| ParentDependency {
        label: ADAPTER_POWER_META.label,
        satisfied: adapter.powered,
        state_label: on_off(adapter.powered).into(),
        reason: reason.into(),
        scroll_key: format!("settings-row-{}", ADAPTER_POWER_META.id),
        focus_key: format!("settings-switch-{}", ADAPTER_POWER_META.id),
    };
    if ADAPTER_POWER_META.matches(query) {
        hits.push(bt_hit(
            ADAPTER_POWER_META,
            on_off(adapter.powered).to_owned(),
            format!("settings-switch-{}", ADAPTER_POWER_META.id),
        ));
    }
    if DISCOVERABLE_META.matches(query) {
        let val = on_off(adapter.powered && adapter.discoverable).to_owned();
        hits.push(
            bt_hit(
                DISCOVERABLE_META,
                val,
                format!("settings-switch-{}", DISCOVERABLE_META.id),
            )
            .with_parent(power_dep(
                "Turn on Bluetooth to make this device discoverable.",
            )),
        );
    }
    if DISCOVERY_META.matches(query) {
        let val = if adapter.powered && adapter.discovering {
            "Scanning"
        } else {
            "Idle"
        };
        hits.push(
            SearchResult::from_spec(HitSpec {
                id: DISCOVERY_META.id.to_owned(),
                page: SettingsPage::Bluetooth,
                destination: "Bluetooth".into(),
                title: DISCOVERY_META.label.to_owned(),
                current_value: val.to_owned(),
                scroll_key: "bt-heading-nearby".to_owned(),
                focus_key: "bluetooth-discovery-toggle".to_owned(),
            })
            .with_parent(power_dep("Turn on Bluetooth to scan for nearby devices.")),
        );
    }
    hits
}

#[must_use]
pub fn search_hits(state: &SettingsState, query: &SearchQuery) -> Vec<SearchResult> {
    if query.is_empty() {
        return Vec::new();
    }
    if !state.bluetooth.available {
        return bt_unavailable_hits(state, query);
    }
    match state.bluetooth.default_adapter() {
        Some(adapter) => bt_adapter_hits(adapter, query),
        None => bt_unavailable_hits(state, query),
    }
}

fn adapter_section(
    state: &SettingsState,
    adapter: &BluetoothAdapter,
    query: &SearchQuery,
) -> Option<El> {
    let look = &state.look;
    let matches_adapter = adapter_matches(adapter, query);
    let show_powered_off = !adapter.powered && should_show_powered_off(state, query);
    let need_power =
        DISCOVERABLE_META.matches(query) || DISCOVERY_META.matches(query) || show_powered_off;
    let rows = ADAPTER_METAS
        .iter()
        .filter(|meta| {
            matches_adapter
                || meta.matches(query)
                || (need_power && meta.id == ADAPTER_POWER_META.id)
        })
        .map(|meta| Some(build_adapter_row(state, adapter, look, meta.id)))
        .collect();
    group_card(look, rows)
}

fn build_adapter_row(
    state: &SettingsState,
    adapter: &BluetoothAdapter,
    look: &KylverLook,
    id: &str,
) -> El {
    match id {
        "bluetooth-adapter-summary" => adapter_summary_row(adapter, look),
        "bluetooth-adapter-powered" => adapter_power_row(state, adapter, look),
        _ => discoverable_row(state, adapter, look),
    }
}

fn adapter_power_row(state: &SettingsState, adapter: &BluetoothAdapter, look: &KylverLook) -> El {
    switch_row(
        look,
        ADAPTER_POWER_META
            .row_spec()
            .disabled(state.bluetooth_adapter_pending(BluetoothAdapterPendingOp::Power)),
        adapter.powered,
        |s, _, _| {
            let Some(live) = s.bluetooth.default_adapter() else {
                return;
            };
            let next_powered = !live.powered;
            if !next_powered {
                s.cancel_bluetooth_remove();
            }
            s.bluetooth_set_powered(next_powered);
        },
    )
}

fn discoverable_row(state: &SettingsState, adapter: &BluetoothAdapter, look: &KylverLook) -> El {
    let pending = state.bluetooth_adapter_pending(BluetoothAdapterPendingOp::Discoverable);
    switch_row(
        look,
        DISCOVERABLE_META
            .row_spec()
            .indented()
            .disabled(!adapter.powered || pending),
        adapter.powered && adapter.discoverable,
        |s, _, _| {
            let Some(live) = s.bluetooth.default_adapter() else {
                return;
            };
            if !live.powered {
                return;
            }
            s.bluetooth_set_discoverable(!live.discoverable);
        },
    )
}

fn adapter_summary_row(adapter: &BluetoothAdapter, look: &KylverLook) -> El {
    let icon_tile = adapter_icon(adapter, look);
    let copy = adapter_copy(adapter, look);

    let refresh_btn = icon_button(
        look,
        "bluetooth-adapter-refresh".to_owned(),
        "Refresh Bluetooth state",
        IconName::Refresh,
        false,
        |s, _| s.refresh_bluetooth(),
    );

    row()
        .key("bluetooth-adapter-summary")
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(15.0)
        .gap(14.0)
        .items_center()
        .child(icon_tile)
        .child(copy)
        .child(refresh_btn)
}

fn adapter_copy(adapter: &BluetoothAdapter, look: &KylverLook) -> El {
    let c = &look.kit.c;
    let display_alias = if adapter.alias.trim().is_empty() {
        "Bluetooth Adapter"
    } else {
        adapter.alias.trim()
    };
    let controller_id = if adapter.path.trim().is_empty() {
        "hci0"
    } else {
        adapter.path.trim()
    };

    let (status_label, status_tone) = if !adapter.powered {
        ("Off", BadgeTone::Muted)
    } else if adapter.discovering {
        ("Scanning", BadgeTone::Accent)
    } else {
        ("On", BadgeTone::Accent)
    };

    let title_line = row()
        .key("bt-adapter-title-line")
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .items_center()
        .child(
            text(display_alias.to_owned())
                .key("bluetooth-adapter-alias")
                .font(row_title_font(look))
                .color(c.text_base)
                .shrink()
                .min_w(0.0)
                .truncate(),
        )
        .child(badge_pill(look, status_label, status_tone).key("bt-adapter-status"));

    col()
        .key("bt-adapter-copy")
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(3.0)
        .child(title_line)
        .child(
            text(controller_id.to_owned())
                .key("bluetooth-adapter-path")
                .font(mono_font(look))
                .color(c.text_muted)
                .truncate(),
        )
}

fn adapter_icon(adapter: &BluetoothAdapter, look: &KylverLook) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let (tile_fill, tile_border, icon_name, icon_color) = if adapter.powered {
        (
            kit.alpha(c.bg_accent, 0.16),
            kit.alpha(c.bg_accent, 0.45),
            IconName::Bluetooth,
            c.icon_accent,
        )
    } else {
        (
            look.fill.muted,
            panel_border(look),
            IconName::BluetoothOff,
            c.icon_muted,
        )
    };

    el().key("bluetooth-adapter-icon")
        .size(36.0, 36.0)
        .center()
        .radius(look.round(9.0))
        .fill(tile_fill)
        .border(1.0, tile_border)
        .child(look.icon_el(icon_name, 18.0, icon_color))
}

fn powered_off_card(state: &SettingsState) -> Option<El> {
    let look = &state.look;
    let c = &look.kit.c;
    let pending = state.bluetooth_adapter_pending(BluetoothAdapterPendingOp::Power);
    let icon_tile = el()
        .key("bluetooth-powered-off-icon")
        .size(36.0, 36.0)
        .center()
        .radius(look.round(9.0))
        .fill(look.fill.muted)
        .border(1.0, panel_border(look))
        .child(look.icon_el(IconName::BluetoothOff, 18.0, c.icon_muted));

    let copy = col()
        .key("bluetooth-powered-off-copy")
        .grow(1.0)
        .shrink()
        .min_w(200.0)
        .gap(3.0)
        .child(
            text("Turn on Bluetooth to manage devices")
                .key("bluetooth-powered-off-title")
                .font(row_title_font(look))
                .color(c.text_muted),
        )
        .child(
            text("Turn on Bluetooth to connect paired peripherals or scan for nearby devices.")
                .key("bluetooth-powered-off-desc")
                .font(row_desc_font(look))
                .color(c.text_muted)
                .wrap(),
        );

    let enable_btn = action_button(
        look,
        "bluetooth-powered-off-enable".to_owned(),
        "Turn On Bluetooth",
        Some(IconName::Bluetooth),
        true,
        pending,
        |s, _| s.bluetooth_set_powered(true),
    );

    let card_row = row()
        .key("bluetooth-powered-off-row")
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(16.0)
        .flex_wrap()
        .gaps(10.0, 14.0)
        .items_center()
        .child(icon_tile)
        .child(copy)
        .child(enable_btn);

    group_card(look, vec![Some(card_row)])
}

fn paired_section(state: &SettingsState, look: &KylverLook, query: &SearchQuery) -> Option<El> {
    let static_match = PAIRED_META.matches(query);
    let paired = paired_devices(&state.bluetooth.devices);
    let visible: Vec<&BluetoothDevice> = paired
        .iter()
        .copied()
        .filter(|dev| static_match || device_matches_query(dev, query))
        .collect();

    if !static_match && visible.is_empty() {
        return None;
    }

    if paired.is_empty() {
        let discovering = state
            .bluetooth
            .default_adapter()
            .is_some_and(|adapter| adapter.powered && adapter.discovering);
        let pending = state.bluetooth_adapter_pending(BluetoothAdapterPendingOp::Discovery);
        let msg = if discovering {
            "No paired Bluetooth devices yet. Scanning for nearby devices to pair\u{2026}"
        } else {
            "No paired Bluetooth devices yet. Scan to pair nearby peripherals."
        };
        let action = discovery_toggle_button(
            look,
            "bluetooth-paired-empty-scan".to_owned(),
            discovering,
            pending,
        );
        return group_card(
            look,
            vec![Some(empty_row_with_action(
                look,
                "bluetooth-paired-empty",
                msg,
                action,
            ))],
        );
    }

    let rows: Vec<Option<El>> = visible
        .into_iter()
        .map(|dev| Some(paired_device_row(state, dev, look)))
        .collect();
    group_card(look, rows)
}

fn paired_device_row(state: &SettingsState, dev: &BluetoothDevice, look: &KylverLook) -> El {
    let key_suffix = device_key_suffix(dev);
    let icon_tile = paired_icon(dev, look, &key_suffix);
    let copy = paired_copy(dev, look, &key_suffix);
    let confirming_remove = !dev.address.trim().is_empty()
        && state
            .bluetooth_remove_confirm_addr
            .as_deref()
            .is_some_and(|addr| addr.eq_ignore_ascii_case(&dev.address));

    let pending = state.bluetooth_pending_op(&dev.address);
    let controls = if let Some(op) = pending {
        pending_device_controls(look, ("paired", &key_suffix), &dev.address, op)
    } else if confirming_remove {
        remove_confirmation(dev, look, &key_suffix)
    } else {
        paired_actions(dev, look, &key_suffix)
    };

    row()
        .key(format!("bt-paired-row-{key_suffix}"))
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(14.0)
        .gap(14.0)
        .items_center()
        .child(icon_tile)
        .child(copy)
        .child(controls)
}

fn paired_icon(dev: &BluetoothDevice, look: &KylverLook, key_suffix: &str) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let icon_name = device_icon(dev.icon.as_deref());

    let (tile_fill, tile_border, icon_color) = if dev.connected {
        (
            kit.alpha(c.bg_accent, 0.16),
            kit.alpha(c.bg_accent, 0.45),
            c.icon_accent,
        )
    } else {
        (look.fill.muted, panel_border(look), c.icon_muted)
    };

    el().key(format!("bt-paired-icon-{key_suffix}"))
        .size(34.0, 34.0)
        .center()
        .radius(look.round(8.0))
        .fill(tile_fill)
        .border(1.0, tile_border)
        .child(look.icon_el(icon_name, 17.0, icon_color))
}

fn paired_copy(dev: &BluetoothDevice, look: &KylverLook, key_suffix: &str) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let mut title_line = row()
        .key(format!("bt-paired-title-line-{key_suffix}"))
        .w_full()
        .min_w(0.0)
        .gap(8.0)
        .items_center()
        .flex_wrap()
        .child(
            text(dev.display_name().to_owned())
                .key(format!("bt-paired-name-{key_suffix}"))
                .font(row_title_font(look))
                .color(c.text_base)
                .shrink()
                .min_w(0.0)
                .truncate(),
        );

    if dev.connected {
        title_line = title_line.child(
            badge_pill(look, "Connected", BadgeTone::Accent)
                .key(format!("bt-paired-connected-{key_suffix}")),
        );
    }
    if let Some(pct) = dev.battery_pct {
        title_line = title_line
            .child(battery_pill(look, pct, false).key(format!("bt-paired-battery-{key_suffix}")));
    }

    col()
        .key(format!("bt-paired-copy-{key_suffix}"))
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(3.0)
        .child(title_line)
        .child(
            text(dev.address.clone())
                .key(format!("bt-paired-mac-{key_suffix}"))
                .font(mono_font(look))
                .color(c.text_muted)
                .truncate(),
        )
}

fn pending_device_controls(
    look: &KylverLook,
    (section, key_suffix): (&str, &str),
    address: &str,
    op: BluetoothDevicePendingOp,
) -> El {
    let mut controls = row()
        .key(format!("bt-{section}-pending-bar-{key_suffix}"))
        .gap(8.0)
        .items_center()
        .child(
            badge_pill(look, op.label(), BadgeTone::Accent)
                .key(format!("bt-{section}-pending-{key_suffix}")),
        );
    if matches!(
        op,
        BluetoothDevicePendingOp::Pairing | BluetoothDevicePendingOp::CancellingPairing
    ) {
        let addr_cancel = address.to_owned();
        controls = controls.child(action_button(
            look,
            format!("bt-pair-cancel-{key_suffix}"),
            "Cancel",
            None,
            false,
            op == BluetoothDevicePendingOp::CancellingPairing,
            move |s, _| s.bluetooth_cancel_pairing(&addr_cancel),
        ));
    }
    controls
}

fn remove_confirmation(dev: &BluetoothDevice, look: &KylverLook, key_suffix: &str) -> El {
    let addr_remove = dev.address.clone();
    row()
        .key(format!("bt-remove-confirm-bar-{key_suffix}"))
        .gap(8.0)
        .items_center()
        .child(action_button(
            look,
            format!("bt-remove-cancel-{key_suffix}"),
            "Cancel",
            None,
            false,
            false,
            |s, _| s.cancel_bluetooth_remove(),
        ))
        .child(danger_action_button(
            look,
            format!("bt-remove-confirm-{key_suffix}"),
            "Remove",
            Some(IconName::Trash),
            false,
            move |s, _| s.bluetooth_remove(&addr_remove),
        ))
}

fn paired_actions(dev: &BluetoothDevice, look: &KylverLook, key_suffix: &str) -> El {
    let addr_conn = dev.address.clone();
    let addr_arm = dev.address.clone();
    let connected = dev.connected;

    let trust_pill = trust_toggle_pill(look, key_suffix, dev);

    let conn_btn = if connected {
        action_button(
            look,
            format!("bt-disconnect-{key_suffix}"),
            "Disconnect",
            None,
            false,
            false,
            move |s, _| s.bluetooth_disconnect(&addr_conn),
        )
    } else {
        action_button(
            look,
            format!("bt-connect-{key_suffix}"),
            "Connect",
            None,
            true,
            false,
            move |s, _| s.bluetooth_connect(&addr_conn),
        )
    };

    let remove_btn = icon_button(
        look,
        format!("bt-remove-arm-{key_suffix}"),
        format!("Remove {}", dev.display_name()),
        IconName::Trash,
        false,
        move |s, _| s.arm_bluetooth_remove(&addr_arm),
    );

    row()
        .key(format!("bt-paired-actions-{key_suffix}"))
        .gap(8.0)
        .items_center()
        .child(trust_pill)
        .child(conn_btn)
        .child(remove_btn)
}

fn trust_toggle_pill(look: &KylverLook, key_suffix: &str, dev: &BluetoothDevice) -> El {
    let device_name = dev.display_name();
    let trusted = dev.trusted;
    let kit = &look.kit;
    let c = &kit.c;
    let (fill, border, hover, preferred_ink, icon, text_label) = if trusted {
        (
            kit.alpha(c.bg_accent, 0.16),
            kit.alpha(c.bg_accent, 0.48),
            kit.alpha(c.bg_accent, 0.24),
            c.text_accent,
            IconName::Check,
            "Trusted",
        )
    } else {
        (
            look.fill.muted,
            control_border(look),
            c.hover,
            c.text_muted,
            IconName::Shield,
            "Trust",
        )
    };
    let ink = readable_accent_ink(look, card_surface(look), fill, preferred_ink);
    let addr = dev.address.clone();

    row()
        .key(format!("bt-trust-{key_suffix}"))
        .role("switch")
        .label(format!("Trust {device_name}"))
        .checked(trusted)
        .min_h(30.0)
        .px(10.0)
        .py(4.0)
        .gap(5.0)
        .items_center()
        .radius(look.round(999.0).min(15.0))
        .fill(fill)
        .border(1.0, border)
        .hover(hover)
        .press(c.pressed)
        .cursor(Cursor::Pointer)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .press_on_return()
        .on_press(move |s: &mut SettingsState| {
            let Some(next_trusted) = s
                .bluetooth
                .devices
                .iter()
                .find(|d| d.address.eq_ignore_ascii_case(&addr))
                .map(|d| !d.trusted)
            else {
                return;
            };
            s.bluetooth_set_trusted(&addr, next_trusted);
        })
        .child(look.icon_el(icon, 13.0, ink))
        .child(
            text(text_label)
                .font(small_medium_font(look))
                .color(ink)
                .a11y_hidden(),
        )
}

#[cfg(test)]
mod tests;
