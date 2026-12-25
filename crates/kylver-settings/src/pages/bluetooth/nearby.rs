// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use kylver_services::{BluetoothAdapter, BluetoothDevice};
use rune::{El, col, el, row, text};

use super::{
    DISCOVERY_META, NEARBY_META, device_icon, device_key_suffix, device_matches_query,
    nearby_devices, pending_device_controls,
};
use crate::controls::{
    BadgeTone, action_button, badge_pill, card_surface, mono_font, panel_border,
    readable_accent_ink, row_desc_font, row_title_font, section_heading_font,
};
use crate::search::SearchQuery;
use crate::state::{BluetoothAdapterPendingOp, BluetoothDiscoveryFailure, SettingsState};

fn toggle_adapter_discovery(s: &mut SettingsState) -> bool {
    let Some(live) = s.bluetooth.default_adapter() else {
        return false;
    };
    if !live.powered {
        return false;
    }
    s.bluetooth_set_discovery(!live.discovering);
    true
}

pub(super) fn discovery_toggle_button(
    look: &KylverLook,
    key: String,
    discovering: bool,
    disabled: bool,
) -> El {
    let (label, icon) = if discovering {
        ("Stop Scan", IconName::Square)
    } else {
        ("Start Scan", IconName::Search)
    };
    action_button(
        look,
        key,
        label,
        Some(icon),
        discovering,
        disabled,
        |s, _| {
            toggle_adapter_discovery(s);
        },
    )
}

fn nearby_empty_scan_button(look: &KylverLook, disabled: bool) -> El {
    action_button(
        look,
        "bluetooth-nearby-empty-scan".to_owned(),
        "Start Scan",
        Some(IconName::Search),
        false,
        disabled,
        |s, _| {
            if toggle_adapter_discovery(s) && !s.has_focused_text_input() {
                s.set_bluetooth_pending_focus("bluetooth-discovery-toggle");
            }
        },
    )
}

const fn discovery_progress_label(
    pending_target: Option<bool>,
    discovering: bool,
) -> Option<&'static str> {
    match (pending_target, discovering) {
        (Some(true), _) => Some("Starting\u{2026}"),
        (Some(false), _) => Some("Stopping\u{2026}"),
        (None, true) => Some("Scanning\u{2026}"),
        (None, false) => None,
    }
}

pub(super) fn nearby_heading(
    state: &SettingsState,
    adapter: &BluetoothAdapter,
    look: &KylverLook,
    first: bool,
) -> El {
    let discovering = adapter.powered && adapter.discovering;
    let pending = state.bluetooth_adapter_pending(BluetoothAdapterPendingOp::Discovery);
    let pending_target = state.bluetooth_discovery_pending_target();
    let has_failure = state.bluetooth_discovery_failure().is_some();

    let mut controls = row()
        .key("bt-nearby-heading-controls")
        .gap(8.0)
        .items_center()
        .flex_wrap();
    if let Some(progress_label) = discovery_progress_label(pending_target, discovering) {
        controls = controls.child(
            badge_pill(look, progress_label, BadgeTone::Accent).key("bt-nearby-discovery-progress"),
        );
    }
    if has_failure {
        controls = controls.child(action_button(
            look,
            "bluetooth-discovery-retry".to_owned(),
            "Retry",
            Some(IconName::Refresh),
            false,
            pending,
            |s, _| s.bluetooth_retry_discovery_and_focus(),
        ));
    }
    controls = controls.child(discovery_toggle_button(
        look,
        "bluetooth-discovery-toggle".to_owned(),
        discovering,
        !adapter.powered || pending,
    ));

    row()
        .key("bt-heading-nearby")
        .w_full()
        .min_w(0.0)
        .px(4.0)
        .pt(if first { 0.0 } else { 24.0 })
        .pb(10.0)
        .gap(8.0)
        .flex_wrap()
        .items_center()
        .justify_between()
        .child(
            text("NEARBY DEVICES")
                .font(section_heading_font(look))
                .color(look.kit.c.text_muted),
        )
        .child(controls)
}

pub(super) fn nearby_section(
    state: &SettingsState,
    adapter: &BluetoothAdapter,
    query: &SearchQuery,
) -> Option<El> {
    let look = &state.look;
    let static_match = NEARBY_META.matches(query) || DISCOVERY_META.matches(query);
    let nearby = nearby_devices(&state.bluetooth.devices);
    let visible: Vec<&BluetoothDevice> = nearby
        .iter()
        .copied()
        .filter(|dev| static_match || device_matches_query(dev, query))
        .collect();

    if !static_match && visible.is_empty() {
        return None;
    }

    let failure = state.bluetooth_discovery_failure();
    if nearby.is_empty() {
        return crate::controls::group_card(
            look,
            vec![Some(nearby_empty_row(state, adapter, look, failure))],
        );
    }

    let mut rows: Vec<Option<El>> =
        Vec::with_capacity(visible.len() + usize::from(failure.is_some()));
    if let Some(failure) = failure {
        rows.push(Some(discovery_error_row(
            look,
            "bt-nearby-discovery-error",
            failure,
        )));
    }
    rows.extend(
        visible
            .into_iter()
            .map(|dev| Some(nearby_device_row(state, dev, look))),
    );
    crate::controls::group_card(look, rows)
}

fn nearby_empty_row(
    state: &SettingsState,
    adapter: &BluetoothAdapter,
    look: &KylverLook,
    failure: Option<&BluetoothDiscoveryFailure>,
) -> El {
    if let Some(failure) = failure {
        return discovery_error_row(look, "bluetooth-nearby-empty", failure);
    }
    if adapter.discovering {
        return empty_row(
            look,
            "bluetooth-nearby-empty",
            "Scanning for nearby Bluetooth devices\u{2026} Make sure your device is in pairing mode.",
        );
    }
    let pending = state.bluetooth_adapter_pending(BluetoothAdapterPendingOp::Discovery);
    let action = nearby_empty_scan_button(look, !adapter.powered || pending);
    empty_row_with_action(
        look,
        "bluetooth-nearby-empty",
        "No nearby Bluetooth devices found. Make sure your device is in pairing mode.",
        action,
    )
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

pub(super) fn empty_row_with_action(
    look: &KylverLook,
    key: &'static str,
    message: &str,
    action: El,
) -> El {
    row()
        .key(key)
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(15.0)
        .flex_wrap()
        .gaps(10.0, 14.0)
        .items_center()
        .child(
            text(message.to_owned())
                .font(row_desc_font(look))
                .color(look.kit.c.text_muted)
                .grow(1.0)
                .shrink()
                .min_w(200.0)
                .wrap(),
        )
        .child(action)
}

fn discovery_error_row(
    look: &KylverLook,
    key: &'static str,
    failure: &BluetoothDiscoveryFailure,
) -> El {
    let prefix = if failure.discovering {
        "Scan failed"
    } else {
        "Couldn\u{2019}t stop scan"
    };
    let fg = look.kit.c.danger.fg;
    row()
        .key(key)
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(12.0)
        .gap(10.0)
        .items_center()
        .child(look.icon_el(IconName::Warning, 15.0, fg))
        .child(
            text(format!("{prefix}: {}", failure.message))
                .font(row_desc_font(look))
                .color(fg)
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .wrap(),
        )
}
