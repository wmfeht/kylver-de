// SPDX-License-Identifier: MIT

use kylver_luau::HostBridge;

use super::*;

#[test]
fn luau_notification_stash_resume_retry_action_dispatches_retry_resume_window() {
    let hub = ServiceHub::offline();
    let (tx, rx) = std::sync::mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let bridge = crate::luau_host::RealHostBridge::new(
        hub.clone(),
        dispatcher,
        Arc::new(std::sync::Mutex::new(
            crate::overlay_host::PopupCoordinator::new(),
        )),
    );

    let key = kylver_services::stash_resume_retry_action_key(77);
    let outcome = hub
        .notifications()
        .ingest(kylver_services::IncomingNotification {
            app_name: "Kylver".to_owned(),
            summary: "Couldn’t resume firefox".to_owned(),
            actions: vec![key.clone(), "Retry".to_owned()],
            ..kylver_services::IncomingNotification::default()
        });
    let ok = bridge
        .notifications_invoke_action("kylver.notifications", outcome.id, &key)
        .expect("invoke retry action");
    assert!(ok);
    assert_eq!(
        rx.try_recv().expect("dispatched action"),
        ShellAction::RetryResumeWindow(77)
    );
}
