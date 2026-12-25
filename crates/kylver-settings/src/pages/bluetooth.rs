// SPDX-License-Identifier: MIT

//! Bluetooth page — BlueZ adapter power & discoverability, device discovery scan, paired devices
//! with battery pills, trust toggles & two-step removal, and nearby device pairing.

use std::cmp::Ordering;

use kylver_kit::{IconName, KylverLook};
use kylver_services::{BluetoothAdapter, BluetoothDevice};
use rune::{Cursor, El, col, el, row, text};

use crate::controls::{
    BadgeTone, RowSpec, action_button, badge_pill, battery_pill, card_surface, control_border,
    danger_action_button, group_card, icon_button, mono_font, option_row, panel_border,
    readable_accent_ink, row_desc_font, row_title_font, section_heading, small_medium_font,
    switch_row,
};
use crate::search::{SearchMeta, SearchQuery};
use crate::search_results::{HitSpec, ParentDependency, SearchResult, on_off};
use crate::state::{
    BluetoothAdapterPendingOp, BluetoothDevicePendingOp, SettingsPage, SettingsState,
};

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
    "No paired Bluetooth devices yet. Start a scan below to pair nearby peripherals.",
    "bluetooth bt paired devices trusted connected connect disconnect trust remove battery headset headphones audio speaker keyboard mouse",
);
const NEARBY_META: SearchMeta = SearchMeta::new(
    "bluetooth-nearby-empty",
    "Nearby Devices",
    "No nearby Bluetooth devices found. Click Start Scan above to discover devices in pairing mode.",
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

const ADAPTER_METAS: &[SearchMeta] = &[
    ADAPTER_SUMMARY_META,
    ADAPTER_POWER_META,
    DISCOVERABLE_META,
    DISCOVERY_META,
];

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
            || PAIRED_META.matches(query)
            || NEARBY_META.matches(query)
    } else {
        ADAPTER_METAS.iter().any(|meta| meta.matches(query)) || POWERED_OFF_META.matches(query)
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

fn device_key_suffix(dev: &BluetoothDevice) -> String {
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
        out.push(section_heading(look, "NEARBY DEVICES", out.is_empty()).key("bt-heading-nearby"));
        out.push(card.key("bt-card-nearby"));
    }

    out
}

fn append_powered_off(state: &SettingsState, query: &SearchQuery, out: &mut Vec<El>) {
    let look = &state.look;
    let device_hit = !query.is_empty()
        && state
            .bluetooth
            .devices
            .iter()
            .any(|dev| device_matches_query(dev, query));
    let show_devices = POWERED_OFF_META.matches(query) || device_hit || out.is_empty();
    if show_devices && let Some(card) = powered_off_card(look) {
        out.push(section_heading(look, "DEVICES", out.is_empty()).key("bt-heading-powered-off"));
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
            bt_hit(
                DISCOVERY_META,
                val.to_owned(),
                "bluetooth-discovery-toggle".to_owned(),
            )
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
    let need_power = DISCOVERABLE_META.matches(query) || DISCOVERY_META.matches(query);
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
        "bluetooth-adapter-discoverable" => discoverable_row(state, adapter, look),
        _ => discovery_row(state, adapter, look),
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

fn discovery_row(state: &SettingsState, adapter: &BluetoothAdapter, look: &KylverLook) -> El {
    let discovering = adapter.powered && adapter.discovering;
    let pending = state.bluetooth_adapter_pending(BluetoothAdapterPendingOp::Discovery);
    let (scan_desc, btn_label, btn_icon) = if discovering {
        (
            "Scanning for nearby devices\u{2026}",
            "Stop Scan",
            IconName::Square,
        )
    } else {
        (
            "Scan to discover nearby Bluetooth devices",
            "Start Scan",
            IconName::Search,
        )
    };
    let scan_btn = action_button(
        look,
        "bluetooth-discovery-toggle".to_owned(),
        btn_label,
        Some(btn_icon),
        discovering,
        !adapter.powered || pending,
        |s, _| {
            let Some(live) = s.bluetooth.default_adapter() else {
                return;
            };
            if live.powered {
                s.bluetooth_set_discovery(!live.discovering);
            }
        },
    );
    option_row(
        look,
        RowSpec::new(DISCOVERY_META.id, DISCOVERY_META.label, scan_desc)
            .indented()
            .disabled(!adapter.powered || pending),
        scan_btn,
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

fn powered_off_card(look: &KylverLook) -> Option<El> {
    let c = &look.kit.c;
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
        .min_w(0.0)
        .gap(3.0)
        .child(
            text("Turn on Bluetooth to manage devices")
                .key("bluetooth-powered-off-title")
                .font(row_title_font(look))
                .color(c.text_muted),
        )
        .child(
            text("Enable the Bluetooth radio above to connect paired peripherals or scan for nearby devices.")
                .key("bluetooth-powered-off-desc")
                .font(row_desc_font(look))
                .color(c.text_muted)
                .wrap(),
        );

    let card_row = row()
        .key("bluetooth-powered-off-row")
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(16.0)
        .gap(14.0)
        .items_center()
        .child(icon_tile)
        .child(copy);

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
        return group_card(
            look,
            vec![Some(empty_row(
                look,
                "bluetooth-paired-empty",
                "No paired Bluetooth devices yet. Start a scan below to pair nearby peripherals.",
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

fn nearby_section(
    state: &SettingsState,
    adapter: &BluetoothAdapter,
    query: &SearchQuery,
) -> Option<El> {
    let look = &state.look;
    let static_match = NEARBY_META.matches(query);
    let nearby = nearby_devices(&state.bluetooth.devices);
    let visible: Vec<&BluetoothDevice> = nearby
        .iter()
        .copied()
        .filter(|dev| static_match || device_matches_query(dev, query))
        .collect();

    if !static_match && visible.is_empty() {
        return None;
    }

    if nearby.is_empty() {
        let msg = if adapter.discovering {
            "Scanning for nearby Bluetooth devices\u{2026} Make sure your device is in pairing mode."
        } else {
            "No nearby Bluetooth devices found. Click Start Scan above to discover devices in pairing mode."
        };
        return group_card(
            look,
            vec![Some(empty_row(look, "bluetooth-nearby-empty", msg))],
        );
    }

    let rows: Vec<Option<El>> = visible
        .into_iter()
        .map(|dev| Some(nearby_device_row(state, dev, look)))
        .collect();
    group_card(look, rows)
}

fn nearby_device_row(state: &SettingsState, dev: &BluetoothDevice, look: &KylverLook) -> El {
    let c = &look.kit.c;
    let key_suffix = device_key_suffix(dev);
    let icon_name = device_icon(dev.icon.as_deref());

    let icon_tile = el()
        .key(format!("bt-nearby-icon-{key_suffix}"))
        .size(34.0, 34.0)
        .center()
        .radius(look.round(8.0))
        .fill(look.fill.muted)
        .border(1.0, panel_border(look))
        .child(look.icon_el(icon_name, 17.0, c.icon_muted));

    let copy = col()
        .key(format!("bt-nearby-copy-{key_suffix}"))
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .gap(3.0)
        .child(
            text(dev.display_name().to_owned())
                .key(format!("bt-nearby-name-{key_suffix}"))
                .font(row_title_font(look))
                .color(c.text_base)
                .truncate(),
        )
        .child(
            text(dev.address.clone())
                .key(format!("bt-nearby-mac-{key_suffix}"))
                .font(mono_font(look))
                .color(c.text_muted)
                .truncate(),
        );

    let controls = nearby_device_actions(state, dev, look, &key_suffix);

    row()
        .key(format!("bt-nearby-row-{key_suffix}"))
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

fn nearby_device_actions(
    state: &SettingsState,
    dev: &BluetoothDevice,
    look: &KylverLook,
    key_suffix: &str,
) -> El {
    let mut controls = row()
        .key(format!("bt-nearby-actions-{key_suffix}"))
        .gap(8.0)
        .items_center();

    if let Some(rssi) = dev.rssi {
        controls =
            controls.child(rssi_badge(look, rssi).key(format!("bt-nearby-rssi-{key_suffix}")));
    }
    if let Some(op) = state.bluetooth_pending_op(&dev.address) {
        return controls.child(pending_device_controls(
            look,
            ("nearby", key_suffix),
            &dev.address,
            op,
        ));
    }
    let addr_pair = dev.address.clone();
    controls.child(action_button(
        look,
        format!("bt-pair-{key_suffix}"),
        "Pair",
        Some(IconName::Bluetooth),
        true,
        false,
        move |s, _| s.bluetooth_pair(&addr_pair),
    ))
}

fn rssi_badge(look: &KylverLook, rssi_dbm: i16) -> El {
    let kit = &look.kit;
    let c = &kit.c;
    let (fill, border, preferred_ink) = if rssi_dbm >= -60 {
        (c.success.bg, c.success.border, c.success.fg)
    } else if rssi_dbm >= -75 {
        (
            kit.alpha(c.bg_accent, 0.16),
            kit.alpha(c.bg_accent, 0.45),
            c.text_accent,
        )
    } else {
        (look.fill.muted, panel_border(look), c.text_muted)
    };
    let ink = readable_accent_ink(look, card_surface(look), fill, preferred_ink);

    row()
        .px(8.0)
        .py(2.0)
        .items_center()
        .radius(look.round(999.0).min(10.0))
        .fill(fill)
        .border(1.0, border)
        .child(
            text(format!("{rssi_dbm} dBm"))
                .font(mono_font(look))
                .color(ink),
        )
}

fn empty_row(look: &KylverLook, key: &'static str, message: &str) -> El {
    row().key(key).w_full().min_w(0.0).px(18.0).py(15.0).child(
        text(message.to_owned())
            .font(row_desc_font(look))
            .color(look.kit.c.text_muted)
            .wrap(),
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kylver_protocol::shm_ring::PanelGlassSpec;
    use kylver_services::BluetoothSnapshot;
    use kylver_shell_core::CpuPanelRuntime;
    use rune::FontSmoothing;

    use super::*;
    use crate::host::{InMemorySettingsHost, KylverSettingsHost};
    use crate::state::SettingsPage;
    use crate::view::view;
    use crate::{SETTINGS_HEIGHT, SETTINGS_WIDTH};

    fn base_device(address: &str, alias: &str) -> BluetoothDevice {
        BluetoothDevice {
            path: format!("/org/bluez/hci0/dev_{}", address.replace(':', "_")),
            address: address.to_owned(),
            name: alias.to_owned(),
            alias: alias.to_owned(),
            ..BluetoothDevice::default()
        }
    }

    #[test]
    fn device_icon_maps_freedesktop_hints_and_falls_back_to_bluetooth() {
        assert_eq!(device_icon(Some("audio-headphones")), IconName::Headphones);
        assert_eq!(device_icon(Some("audio-headset")), IconName::Headphones);
        assert_eq!(
            device_icon(Some("  AUDIO-HEADPHONES  ")),
            IconName::Headphones
        );
        assert_eq!(device_icon(Some("input-keyboard")), IconName::Keyboard);
        assert_eq!(device_icon(Some("input-mouse")), IconName::Mouse);
        assert_eq!(device_icon(Some("phone")), IconName::Bluetooth);
        assert_eq!(device_icon(Some("")), IconName::Bluetooth);
        assert_eq!(device_icon(None), IconName::Bluetooth);
    }

    fn mixed_devices() -> Vec<BluetoothDevice> {
        vec![
            BluetoothDevice {
                icon: Some("input-mouse".to_owned()),
                paired: true,
                trusted: true,
                rssi: Some(-52),
                battery_pct: Some(60),
                ..base_device("AA:BB:CC:DD:EE:01", "Zebra Mouse")
            },
            BluetoothDevice {
                icon: Some("audio-headphones".to_owned()),
                paired: true,
                trusted: true,
                connected: true,
                rssi: Some(-45),
                battery_pct: Some(90),
                ..base_device("AA:BB:CC:DD:EE:02", "Alpha Headphones")
            },
            BluetoothDevice {
                trusted: true,
                ..base_device("AA:BB:CC:DD:EE:03", "Beta Trusted Only")
            },
            BluetoothDevice {
                icon: Some("audio-card".to_owned()),
                rssi: Some(-82),
                ..base_device("AA:BB:CC:DD:EE:04", "Weak Speaker")
            },
            BluetoothDevice {
                icon: Some("input-keyboard".to_owned()),
                rssi: Some(-46),
                ..base_device("AA:BB:CC:DD:EE:05", "Strong Keyboard")
            },
            BluetoothDevice {
                icon: Some("input-gaming".to_owned()),
                ..base_device("AA:BB:CC:DD:EE:06", "No RSSI Gamepad")
            },
            BluetoothDevice {
                blocked: true,
                rssi: Some(-30),
                ..base_device("AA:BB:CC:DD:EE:07", "Blocked Beacon")
            },
            BluetoothDevice {
                icon: Some("audio-headset".to_owned()),
                rssi: Some(-58),
                ..base_device("AA:BB:CC:DD:EE:08", "Medium Earbuds")
            },
        ]
    }

    #[test]
    fn paired_and_nearby_filtering_sorting_and_blocked_exclusion() {
        let devices = mixed_devices();

        let paired: Vec<&str> = paired_devices(&devices)
            .into_iter()
            .map(BluetoothDevice::display_name)
            .collect();
        assert_eq!(
            paired,
            vec!["Alpha Headphones", "Beta Trusted Only", "Zebra Mouse"]
        );

        let nearby: Vec<&str> = nearby_devices(&devices)
            .into_iter()
            .map(BluetoothDevice::display_name)
            .collect();
        assert_eq!(
            nearby,
            vec![
                "Strong Keyboard",
                "Medium Earbuds",
                "Weak Speaker",
                "No RSSI Gamepad",
            ]
        );
    }

    #[test]
    fn search_keywords_and_dynamic_device_matching() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::Bluetooth);

        for kw in [
            "bluetooth",
            "bt",
            "pair",
            "headphones",
            "audio",
            "keyboard",
            "mouse",
            "discoverable",
            "scan",
            "adapter",
            "trust",
        ] {
            assert!(
                matches_search(&state, kw),
                "expected keyword `{kw}` to match Bluetooth page"
            );
        }

        // Dynamic device display names, addresses, and adapter alias match.
        assert!(matches_search(&state, "sony wh-1000xm5"));
        assert!(matches_search(&state, "keychron"));
        assert!(matches_search(&state, "11:22:33:44:55:02"));
        assert!(matches_search(&state, "kylver-laptop"));
        assert!(!matches_search(&state, "nonexistent-xyz-token"));

        // Every token in SEARCH_KEYWORDS must render non-empty sections while powered on AND off.
        let mut menu_layer = Vec::new();
        for kw in SEARCH_KEYWORDS.split_whitespace() {
            assert!(
                matches_search(&state, kw),
                "expected SEARCH_KEYWORDS token `{kw}` to match"
            );
            state.search_query.replace_text(kw.to_owned());
            assert!(
                !build(&state, &mut menu_layer).is_empty(),
                "powered-on build must be non-empty for SEARCH_KEYWORDS token `{kw}`"
            );
        }

        state.bluetooth_set_powered(false);
        for kw in SEARCH_KEYWORDS.split_whitespace() {
            assert!(
                matches_search(&state, kw),
                "expected SEARCH_KEYWORDS token `{kw}` to match while powered off"
            );
            state.search_query.replace_text(kw.to_owned());
            assert!(
                !build(&state, &mut menu_layer).is_empty(),
                "powered-off build must be non-empty for SEARCH_KEYWORDS token `{kw}`"
            );
        }
        state.bluetooth_set_powered(true);

        // Building with a specific device search returns matching sections; non-match returns empty.
        state.search_query.replace_text("keychron".to_owned());
        assert!(!build(&state, &mut menu_layer).is_empty());

        state
            .search_query
            .replace_text("nonexistent-xyz-token".to_owned());
        assert!(build(&state, &mut menu_layer).is_empty());

        // Multi-adapter devices sharing a MAC address produce distinct path-based key suffixes.
        let hci0 = BluetoothDevice {
            path: "/org/bluez/hci0/dev_11_22_33_44_55_01".to_owned(),
            address: "11:22:33:44:55:01".to_owned(),
            ..BluetoothDevice::default()
        };
        let hci1 = BluetoothDevice {
            path: "/org/bluez/hci1/dev_11_22_33_44_55_01".to_owned(),
            address: "11:22:33:44:55:01".to_owned(),
            ..BluetoothDevice::default()
        };
        assert_ne!(device_key_suffix(&hci0), device_key_suffix(&hci1));
    }

    #[test]
    fn search_parity_for_powered_state_and_unavailable_variants() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::Bluetooth);
        let mut menu_layer = Vec::new();

        for q in ["Bluetooth is turned off", "turned"] {
            let matched = matches_search(&state, q);
            state.search_query.replace_text(q);
            let rendered = build(&state, &mut menu_layer);
            assert!(!matched, "powered-on Bluetooth must not match `{q}`");
            assert_eq!(matched, !rendered.is_empty(), "parity mismatch for `{q}`");
        }

        state.bluetooth_set_powered(false);
        for q in ["Bluetooth is turned off", "turned"] {
            let matched = matches_search(&state, q);
            state.search_query.replace_text(q);
            let rendered = build(&state, &mut menu_layer);
            assert!(matched, "powered-off Bluetooth must match `{q}`");
            assert_eq!(matched, !rendered.is_empty(), "parity mismatch for `{q}`");
        }

        state.bluetooth = BluetoothSnapshot::default();
        for (q, expected) in [
            ("BlueZ daemon unavailable", true),
            ("org.bluez", true),
            ("No Bluetooth adapter detected", false),
            ("dongles", false),
        ] {
            let matched = matches_search(&state, q);
            state.search_query.replace_text(q);
            let rendered = build(&state, &mut menu_layer);
            assert_eq!(matched, expected, "unavailable matches_search(`{q}`)");
            assert_eq!(
                matched,
                !rendered.is_empty(),
                "unavailable parity mismatch for `{q}`"
            );
        }

        state.bluetooth = BluetoothSnapshot {
            available: true,
            adapters: Vec::new(),
            devices: Vec::new(),
        };
        for (q, expected) in [
            ("No Bluetooth adapter detected", true),
            ("dongles", true),
            ("BlueZ daemon unavailable", false),
            ("org.bluez", false),
        ] {
            let matched = matches_search(&state, q);
            state.search_query.replace_text(q);
            let rendered = build(&state, &mut menu_layer);
            assert_eq!(matched, expected, "no-adapter matches_search(`{q}`)");
            assert_eq!(
                matched,
                !rendered.is_empty(),
                "no-adapter parity mismatch for `{q}`"
            );
        }
    }

    #[test]
    fn search_parity_ignores_non_default_adapter_alias_and_path() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::Bluetooth);
        let default_alias = state
            .bluetooth
            .default_adapter()
            .expect("default adapter present")
            .alias
            .clone();
        state.bluetooth.adapters.push(BluetoothAdapter {
            path: "/org/bluez/hci1".to_owned(),
            alias: "USB-Dongle-Secondary".to_owned(),
            powered: false,
            discoverable: false,
            discovering: false,
        });
        let mut menu_layer = Vec::new();

        for q in ["USB-Dongle-Secondary", "/org/bluez/hci1"] {
            let matched = matches_search(&state, q);
            state.search_query.replace_text(q);
            let rendered = build(&state, &mut menu_layer);
            assert!(!matched, "non-default adapter query `{q}` must not match");
            assert_eq!(
                matched,
                !rendered.is_empty(),
                "multi-adapter parity mismatch for `{q}`"
            );
        }

        let matched_default = matches_search(&state, &default_alias);
        state.search_query.replace_text(&default_alias);
        let rendered_default = build(&state, &mut menu_layer);
        assert!(matched_default);
        assert_eq!(matched_default, !rendered_default.is_empty());
    }

    #[test]
    fn bluetooth_state_mutations_via_in_memory_host() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::Bluetooth);

        check_discovery(&mut state);
        let sony_addr = "11:22:33:44:55:01";
        check_connection_and_trust(&mut state, sony_addr);
        check_pairing(&mut state);
        check_removal(&mut state, sony_addr);
        // Power off disables discoverable, discovery, and connected devices; power on restores.
        state.bluetooth_set_powered(false);
        let adapter_off = state
            .bluetooth
            .default_adapter()
            .expect("adapter powered off");
        assert!(!adapter_off.powered);
        assert!(!adapter_off.discoverable);
        assert!(!adapter_off.discovering);
        assert!(state.bluetooth.devices.iter().all(|d| !d.connected));

        state.bluetooth_set_powered(true);
        assert!(
            state
                .bluetooth
                .default_adapter()
                .expect("adapter powered on")
                .powered
        );
    }

    fn check_discovery(state: &mut SettingsState) {
        assert!(state.bluetooth.available);
        let adapter = state
            .bluetooth
            .default_adapter()
            .expect("default fixture adapter");
        assert!(adapter.powered);
        assert!(!adapter.discoverable);
        assert!(!adapter.discovering);

        // Toggle discoverable and discovery scan.
        state.bluetooth_set_discoverable(true);
        state.bluetooth_set_discovery(true);
        let adapter = state
            .bluetooth
            .default_adapter()
            .expect("adapter after scan toggle");
        assert!(adapter.discoverable);
        assert!(adapter.discovering);
        assert!(state.save_error.is_none());

        state.bluetooth_set_discovery(false);
        assert!(
            !state
                .bluetooth
                .default_adapter()
                .expect("adapter after stop scan")
                .discovering
        );
    }

    fn check_connection_and_trust(state: &mut SettingsState, sony_addr: &str) {
        fn sony<'a>(state: &'a SettingsState, address: &str) -> &'a BluetoothDevice {
            state
                .bluetooth
                .devices
                .iter()
                .find(|d| d.address == address)
                .expect("sony present")
        }
        state.bluetooth_disconnect(sony_addr);
        assert!(!sony(state, sony_addr).connected);
        state.bluetooth_connect(sony_addr);
        assert!(sony(state, sony_addr).connected);
        state.bluetooth_set_trusted(sony_addr, false);
        assert!(!sony(state, sony_addr).trusted);
        state.bluetooth_set_trusted(sony_addr, true);
        assert!(sony(state, sony_addr).trusted);
    }

    fn check_pairing(state: &mut SettingsState) {
        // Nearby device pairing moves Keychron from nearby to paired.
        let keychron_addr = "11:22:33:44:55:03";
        assert!(
            nearby_devices(&state.bluetooth.devices)
                .iter()
                .any(|d| d.address == keychron_addr)
        );
        state.bluetooth_pair(keychron_addr);
        assert!(
            paired_devices(&state.bluetooth.devices)
                .iter()
                .any(|d| d.address == keychron_addr)
        );
        assert!(
            !nearby_devices(&state.bluetooth.devices)
                .iter()
                .any(|d| d.address == keychron_addr)
        );
    }

    fn check_removal(state: &mut SettingsState, sony_addr: &str) {
        // Two-step remove flow: arm -> cancel preserves device; arm -> remove deletes it.
        state.arm_bluetooth_remove(sony_addr);
        assert_eq!(
            state.bluetooth_remove_confirm_addr.as_deref(),
            Some(sony_addr)
        );
        state.cancel_bluetooth_remove();
        assert!(state.bluetooth_remove_confirm_addr.is_none());
        assert!(
            state
                .bluetooth
                .devices
                .iter()
                .any(|d| d.address == sony_addr),
            "canceling two-step remove must preserve device"
        );

        state.arm_bluetooth_remove(sony_addr);
        state.bluetooth_remove(sony_addr);
        assert!(state.bluetooth_remove_confirm_addr.is_none());
        assert!(
            !state
                .bluetooth
                .devices
                .iter()
                .any(|d| d.address == sony_addr),
            "confirming remove must delete device"
        );
    }

    #[test]
    fn headless_cpu_runtime_renders_all_bluetooth_states() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let state = SettingsState::new(host, SettingsPage::Bluetooth);
        let mut rt = CpuPanelRuntime::new(
            "org.kylver.Settings.bt-test",
            state,
            view,
            (SETTINGS_WIDTH, SETTINGS_HEIGHT),
            1.0,
        )
        .expect("create GPU-free CpuPanelRuntime");
        assert_eq!(rt.font_smoothing(), FontSmoothing::Off);

        let step_and_assert = |rt: &mut CpuPanelRuntime<SettingsState>, label: &str| {
            let commit = rt
                .step_frame(0.016, PanelGlassSpec::default())
                .expect("step_frame must succeed")
                .expect("dirty bluetooth frame must emit commit");
            assert!(
                commit.instance_count > 10,
                "{label}: expected > 10 rendered instances, got {}",
                commit.instance_count
            );
            rt.on_frame_done(commit.slot_idx, commit.frame_seq);
        };

        // 1. Rich powered state (connected headphones w/ battery, paired mouse, nearby keyboard).
        step_and_assert(&mut rt, "rich powered state");
        step_pending_pairing_state(&mut rt, &step_and_assert);

        // 2. Active discovery scanning + remove-confirm armed state.
        let _ = rt.update_state(|s, _| {
            s.bluetooth_set_discovery(true);
            s.arm_bluetooth_remove("11:22:33:44:55:01");
            true
        });
        step_and_assert(&mut rt, "remove-confirm armed & scanning state");

        // 3. Empty paired & nearby state (both scanning and idle).
        let _ = rt.update_state(|s, _| {
            s.cancel_bluetooth_remove();
            s.bluetooth.devices.clear();
            true
        });
        step_and_assert(&mut rt, "empty devices scanning state");

        let _ = rt.update_state(|s, _| {
            s.bluetooth_set_discovery(false);
            s.bluetooth.devices.clear();
            true
        });
        step_and_assert(&mut rt, "empty devices idle state");

        // 4. Powered-off state.
        let _ = rt.update_state(|s, _| {
            s.bluetooth_set_powered(false);
            true
        });
        step_and_assert(&mut rt, "powered-off state");

        // 5. No-adapter state (BlueZ available, zero adapters).
        let _ = rt.update_state(|s, _| {
            s.bluetooth = BluetoothSnapshot {
                available: true,
                adapters: Vec::new(),
                devices: Vec::new(),
            };
            true
        });
        step_and_assert(&mut rt, "no-adapter state");

        // 6. BlueZ-unavailable state.
        let _ = rt.update_state(|s, _| {
            s.bluetooth = BluetoothSnapshot::default();
            true
        });
        step_and_assert(&mut rt, "bluez-unavailable state");
    }

    fn step_pending_pairing_state(
        rt: &mut CpuPanelRuntime<SettingsState>,
        step_and_assert: &impl Fn(&mut CpuPanelRuntime<SettingsState>, &str),
    ) {
        let _ = rt.update_state(|s, _| {
            s.set_force_bluetooth_async(true);
            s.hardware_ops
                .bluetooth
                .mark_pending_for_test("11:22:33:44:55:03", BluetoothDevicePendingOp::Pairing);
            true
        });
        step_and_assert(rt, "pending pairing state");
        let _ = rt.update_state(|s, _| {
            s.hardware_ops
                .bluetooth
                .clear_pending_for_test("11:22:33:44:55:03");
            s.set_force_bluetooth_async(false);
            true
        });
    }
}
