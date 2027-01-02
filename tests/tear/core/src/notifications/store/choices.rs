// SPDX-License-Identifier: MIT

use super::{Choice, NotifAction, NotificationSnapshot};

pub(super) fn for_snapshot(s: &NotificationSnapshot) -> Vec<Choice<NotifAction>> {
    let mut out = ingest_choices();
    out.extend(store_choices());
    add_known_id_choices(&mut out, s);
    out
}

fn ingest_choices() -> Vec<Choice<NotifAction>> {
    vec![
        Choice::exact(NotifAction::Ingest {
            app: "mail".to_owned(),
            summary: "New message".to_owned(),
            replaces_id: 0,
            sync_tag: None,
            transient: false,
            resident: false,
            urgency: 1,
            expire_timeout: -1,
            has_default_action: true,
            has_reply_action: true,
        })
        .weight(3),
        Choice::exact(NotifAction::Ingest {
            app: "chat".to_owned(),
            summary: "Ping".to_owned(),
            replaces_id: 0,
            sync_tag: Some("vol".to_owned()),
            transient: true,
            resident: false,
            urgency: 0,
            expire_timeout: 2000,
            has_default_action: false,
            has_reply_action: false,
        })
        .weight(2),
        Choice::exact(NotifAction::Ingest {
            app: "alert".to_owned(),
            summary: "Battery low".to_owned(),
            replaces_id: 0,
            sync_tag: None,
            transient: false,
            resident: true,
            urgency: 2,
            expire_timeout: 0,
            has_default_action: true,
            has_reply_action: false,
        })
        .weight(2),
    ]
}

fn store_choices() -> Vec<Choice<NotifAction>> {
    vec![
        Choice::exact(NotifAction::AdvanceMs(3000)).weight(2),
        Choice::exact(NotifAction::AdvanceMs(20_000)).weight(3),
        Choice::exact(NotifAction::ExpireDue).weight(2),
        Choice::exact(NotifAction::PauseTimers).weight(2),
        Choice::exact(NotifAction::ResumeTimers),
        Choice::exact(NotifAction::ToggleDnd),
        Choice::exact(NotifAction::SetFullscreen(true)),
        Choice::exact(NotifAction::SetFullscreen(false)),
        Choice::exact(NotifAction::MuteApp {
            app: "mail".to_owned(),
            muted: true,
        }),
        Choice::exact(NotifAction::MuteApp {
            app: "mail".to_owned(),
            muted: false,
        }),
        Choice::exact(NotifAction::DismissNewest),
        Choice::exact(NotifAction::DismissAll),
        Choice::exact(NotifAction::DismissBySummary("ping".to_owned())),
        Choice::exact(NotifAction::Invoke(None)),
        Choice::exact(NotifAction::MarkAllRead),
        Choice::exact(NotifAction::ClearHistory),
        Choice::exact(NotifAction::UpdateConfig {
            history_limit: 20,
            pause_on_hover: false,
            quiet_on_fullscreen: true,
            critical_bypasses_dnd: true,
            persist_history: true,
        }),
        Choice::exact(NotifAction::UpdateConfig {
            history_limit: 25,
            pause_on_hover: true,
            quiet_on_fullscreen: false,
            critical_bypasses_dnd: false,
            persist_history: true,
        }),
        Choice::exact(NotifAction::UpdateConfig {
            history_limit: 20,
            pause_on_hover: true,
            quiet_on_fullscreen: true,
            critical_bypasses_dnd: true,
            persist_history: false,
        }),
        Choice::exact(NotifAction::BurstIngest(22)),
        Choice::exact(NotifAction::FlushAndReloadCheck).weight(2),
    ]
}

fn add_known_id_choices(out: &mut Vec<Choice<NotifAction>>, s: &NotificationSnapshot) {
    // Actions referencing existing active or history IDs (replaces_id, remove, invoke).
    let mut known_ids: Vec<u32> = s
        .active_toasts
        .iter()
        .map(|t| t.id())
        .chain(s.history.iter().map(|h| h.id))
        .take(4)
        .collect();
    known_ids.sort_unstable();
    known_ids.dedup();

    for id in known_ids {
        out.push(Choice::exact(NotifAction::Ingest {
            app: "mail".to_owned(),
            summary: format!("Updated #{id}"),
            replaces_id: id,
            sync_tag: None,
            transient: false,
            resident: false,
            urgency: 1,
            expire_timeout: 5000,
            has_default_action: true,
            has_reply_action: false,
        }));
        out.push(Choice::exact(NotifAction::Ingest {
            app: "mail".to_owned(),
            summary: format!("Transient replace #{id}"),
            replaces_id: id,
            sync_tag: None,
            transient: true,
            resident: false,
            urgency: 1,
            expire_timeout: 5000,
            has_default_action: false,
            has_reply_action: false,
        }));
        out.push(Choice::exact(NotifAction::RemoveActive(id)));
        out.push(Choice::exact(NotifAction::RemoveHistory(id)));
        out.push(Choice::exact(NotifAction::Invoke(Some(id))));
        out.push(Choice::exact(NotifAction::InvokeAction {
            id,
            key: "0".to_owned(),
        }));
    }
}
