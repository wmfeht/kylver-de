// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use kylver_services::{BluetoothAdapter, BluetoothDevice};
use rune::{El, col, el, row, text};

use super::{
    DISCOVERY_META, NEARBY_META, device_icon, device_key_suffix, device_matches_query,
    nearby_devices, pending_device_controls,
};
use crate::controls::{
    BadgeTone, action_button, badge_pill, card_surface, mono_font, readable_body_ink,
    row_desc_font, row_title_font, section_heading_font,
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
        ("Start scan", IconName::Search)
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
        "Start scan",
        Some(IconName::Search),
        false,
        disabled,
        |s, _| {
            s.bluetooth_set_discovery_and_focus(true);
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
    compact: bool,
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
            .map(|dev| Some(nearby_device_row(state, dev, look, compact))),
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

fn nearby_device_row(
    state: &SettingsState,
    dev: &BluetoothDevice,
    look: &KylverLook,
    compact: bool,
) -> El {
    let c = &look.kit.c;
    let key_suffix = device_key_suffix(dev);
    let icon_name = device_icon(dev.icon.as_deref());

    let icon_slot = el()
        .key(format!("bt-nearby-icon-{key_suffix}"))
        .size(24.0, 24.0)
        .center()
        .shrink()
        .child(look.icon_el(icon_name, 18.0, c.icon_muted));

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
                .color(c.text_muted),
        );

    let controls = nearby_device_actions(state, dev, look, &key_suffix);
    let identity = row()
        .grow(1.0)
        .shrink()
        .min_w(if compact { 0.0 } else { 180.0 })
        .gap(14.0)
        .items_center()
        .child(icon_slot)
        .child(copy);

    if compact {
        col()
            .key(format!("bt-nearby-row-{key_suffix}"))
            .w_full()
            .min_w(0.0)
            .px(18.0)
            .py(14.0)
            .gap(10.0)
            .child(identity)
            .child(row().w_full().justify_end().child(controls))
    } else {
        row()
            .key(format!("bt-nearby-row-{key_suffix}"))
            .w_full()
            .min_w(0.0)
            .px(18.0)
            .py(14.0)
            .flex_wrap()
            .gaps(10.0, 14.0)
            .items_center()
            .child(identity)
            .child(controls)
    }
}

fn nearby_device_actions(
    state: &SettingsState,
    dev: &BluetoothDevice,
    look: &KylverLook,
    key_suffix: &str,
) -> El {
    let mut controls = row()
        .key(format!("bt-nearby-actions-{key_suffix}"))
        .gap(10.0)
        .flex_wrap()
        .items_center();

    if let Some(rssi) = dev.rssi {
        controls =
            controls.child(rssi_label(look, rssi).key(format!("bt-nearby-rssi-{key_suffix}")));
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
    controls.child(
        action_button(
            look,
            format!("bt-pair-{key_suffix}"),
            "Pair",
            Some(IconName::Bluetooth),
            false,
            false,
            move |s, _| s.bluetooth_pair(&addr_pair),
        )
        .label(format!("Pair {} ({})", dev.display_name(), dev.address)),
    )
}

fn rssi_label(look: &KylverLook, rssi_dbm: i16) -> El {
    let c = &look.kit.c;
    let ink = readable_body_ink(
        look,
        card_surface(look),
        rune::Color::TRANSPARENT,
        c.text_muted,
    );
    text(format!("{rssi_dbm} dBm"))
        .font(mono_font(look))
        .color(ink)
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
