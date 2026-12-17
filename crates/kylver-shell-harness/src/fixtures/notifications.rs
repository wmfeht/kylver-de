// SPDX-License-Identifier: MIT

use super::FixtureProfile;
use kylver_services::ServiceHub;
use kylver_services::notifications::{IncomingNotification, NotificationUrgency};

pub(super) fn apply_notifications_fixture(hub: &ServiceHub, profile: FixtureProfile) {
    let svc = hub.notifications();
    let _ = svc.dismiss_all();
    svc.clear_history();
    let _ = svc.set_dnd(false);

    match profile {
        FixtureProfile::Minimal => {}
        FixtureProfile::Rich | FixtureProfile::Recording => {
            let entries = [signal_message(), build_finished(), battery_reminder()];
            for item in entries {
                let _ = svc.ingest(item);
            }
        }
        FixtureProfile::Stress => {
            for idx in 1..=10 {
                let _ = svc.ingest(stress_notification(idx));
            }
            let _ = svc.set_dnd(true);
        }
    }
}

fn signal_message() -> IncomingNotification {
    IncomingNotification {
        app_name: "Signal".to_owned(),
        replaces_id: 0,
        app_icon: "signal".to_owned(),
        summary: "Alex Rivera".to_owned(),
        body: "Pushed the updated shader pipeline — ready for review.".to_owned(),
        actions: vec![
            "default".to_owned(),
            "Open".to_owned(),
            "reply".to_owned(),
            "Mark Read".to_owned(),
        ],
        expire_timeout: 0,
        urgency: NotificationUrgency::Normal,
        value: None,
        sync_tag: None,
        transient: false,
        resident: false,
        desktop_entry: Some("signal".to_owned()),
        category: Some("im.received".to_owned()),
        action_icons: false,
        image_data: None,
        image_path: None,
        sender_pid: None,
        sound_file: None,
        sound_name: None,
        suppress_sound: true,
    }
}

fn build_finished() -> IncomingNotification {
    IncomingNotification {
        app_name: "Cargo".to_owned(),
        replaces_id: 0,
        app_icon: "utilities-terminal".to_owned(),
        summary: "Workspace build finished".to_owned(),
        body: "<b>kylver-de</b> compiled cleanly in 4.2s.".to_owned(),
        actions: vec!["default".to_owned(), "Inspect".to_owned()],
        expire_timeout: 0,
        urgency: NotificationUrgency::Low,
        value: Some(100),
        sync_tag: None,
        transient: false,
        resident: false,
        desktop_entry: Some("foot".to_owned()),
        category: Some("transfer.complete".to_owned()),
        action_icons: false,
        image_data: None,
        image_path: None,
        sender_pid: None,
        sound_file: None,
        sound_name: None,
        suppress_sound: true,
    }
}

fn battery_reminder() -> IncomingNotification {
    IncomingNotification {
        app_name: "UPower".to_owned(),
        replaces_id: 0,
        app_icon: "battery-caution".to_owned(),
        summary: "Battery calibration reminder".to_owned(),
        body: "Charge limit currently set to 80% for longevity.".to_owned(),
        actions: Vec::new(),
        expire_timeout: 0,
        urgency: NotificationUrgency::Critical,
        value: None,
        sync_tag: None,
        transient: false,
        resident: false,
        desktop_entry: None,
        category: Some("device".to_owned()),
        action_icons: false,
        image_data: None,
        image_path: None,
        sender_pid: None,
        sound_file: None,
        sound_name: None,
        suppress_sound: true,
    }
}

fn stress_notification(idx: i32) -> IncomingNotification {
    let urgency = if idx % 4 == 0 {
        NotificationUrgency::Critical
    } else if idx % 3 == 0 {
        NotificationUrgency::Low
    } else {
        NotificationUrgency::Normal
    };
    IncomingNotification {
        app_name: if idx % 2 == 0 {
            "Element".to_owned()
        } else {
            "GitHub".to_owned()
        },
        replaces_id: 0,
        app_icon: String::new(),
        summary: format!("Stress notification #{idx} with extended headline"),
        body: format!(
            "Detailed body line for notification #{idx} checking wrapping and scroll behavior."
        ),
        actions: vec!["default".to_owned(), "Open".to_owned()],
        expire_timeout: 0,
        urgency,
        value: (idx == 2).then_some(64),
        sync_tag: None,
        transient: false,
        resident: false,
        desktop_entry: None,
        category: None,
        action_icons: false,
        image_data: None,
        image_path: None,
        sender_pid: None,
        sound_file: None,
        sound_name: None,
        suppress_sound: true,
    }
}
