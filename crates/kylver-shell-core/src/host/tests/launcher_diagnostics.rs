// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn report_launcher_diagnostics_notifies_immediately_and_deduplicates_when_hidden() {
    let (mut runtime, _records) = new_test_host(DisplayCutouts::empty());
    let pred = kylver_luau::NormalizedPredicate::prefix("@").expect("prefix");
    let conflict = kylver_services::ProviderConflictDiagnostic::new(
        &pred,
        vec!["user.a".to_owned(), "user.b".to_owned()],
        kylver_services::ConflictFallback::BuiltIn {
            provider_id: "kylver.windows".to_owned(),
        },
    );
    let diag = kylver_services::LauncherProviderDiagnostics {
        conflicts: vec![conflict],
        errors: Vec::new(),
    };

    runtime.handle_action(ShellAction::ReportLauncherDiagnostics(diag.clone()));
    let snapshot = runtime.hub.notifications().snapshot();
    assert_eq!(snapshot.active_toasts.len(), 1);
    assert_eq!(
        snapshot.active_toasts[0].summary(),
        "Launcher provider conflict"
    );

    let first_id = snapshot.active_toasts[0].id();
    runtime.hub.notifications().dismiss(first_id);
    runtime.handle_action(ShellAction::ReportLauncherDiagnostics(diag.clone()));
    assert!(
        runtime
            .hub
            .notifications()
            .snapshot()
            .active_toasts
            .is_empty(),
        "repeated identical diagnostics must stay deduplicated"
    );

    runtime.handle_action(ShellAction::ReportLauncherDiagnostics(
        kylver_services::LauncherProviderDiagnostics::default(),
    ));
    assert!(runtime.notified_launcher_conflict_keys.is_empty());

    runtime.handle_action(ShellAction::ReportLauncherDiagnostics(diag));
    assert_eq!(
        runtime.hub.notifications().snapshot().active_toasts.len(),
        1,
        "reappearing conflict after clear must notify again"
    );
}
