// SPDX-License-Identifier: MIT

use kylver_kit::IconName;

use crate::state::SettingsState;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FeedbackTone {
    Warning,
    Success,
    Accent,
    Muted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct TestFeedback {
    pub icon: IconName,
    pub tone: FeedbackTone,
    pub title: String,
    pub detail: String,
}

struct FeedbackRule {
    prefix: &'static str,
    icon: IconName,
    tone: FeedbackTone,
    title: &'static str,
    tail: &'static str,
}

const RULES: &[FeedbackRule] = &[
    FeedbackRule {
        prefix: "Test notification silenced by Do Not Disturb",
        icon: IconName::BellOff,
        tone: FeedbackTone::Warning,
        title: "Test silenced by Do Not Disturb",
        tail: "saved to history. No toast was shown.",
    },
    FeedbackRule {
        prefix: "Test notification silenced by fullscreen quiet mode",
        icon: IconName::BellOff,
        tone: FeedbackTone::Warning,
        title: "Test silenced by fullscreen quiet mode",
        tail: "saved to history. No toast was shown.",
    },
    FeedbackRule {
        prefix: "Test notification muted because Kylver is in muted apps",
        icon: IconName::BellOff,
        tone: FeedbackTone::Warning,
        title: "Test muted by muted apps",
        tail: "Kylver is in muted apps. No toast was shown.",
    },
    FeedbackRule {
        prefix: "Test notification muted by a notification rule",
        icon: IconName::BellOff,
        tone: FeedbackTone::Warning,
        title: "Test muted by a notification rule",
        tail: "No toast was shown.",
    },
    FeedbackRule {
        prefix: "Test notification ignored by a notification rule",
        icon: IconName::BellOff,
        tone: FeedbackTone::Warning,
        title: "Test ignored by a notification rule",
        tail: "No toast was shown.",
    },
    FeedbackRule {
        prefix: "Test notification suppressed",
        icon: IconName::BellOff,
        tone: FeedbackTone::Warning,
        title: "Test notification suppressed",
        tail: "No toast was shown.",
    },
    FeedbackRule {
        prefix: "Test notification queued for toast display",
        icon: IconName::Success,
        tone: FeedbackTone::Success,
        title: "Test notification queued",
        tail: "queued for toast display. Visibility is not confirmed.",
    },
    FeedbackRule {
        prefix: "Test notification request submitted",
        icon: IconName::Info,
        tone: FeedbackTone::Accent,
        title: "Test notification submitted",
        tail: "submitted. Toast visibility is unknown.",
    },
];

pub(super) fn parse_test_feedback(msg: &str) -> Option<TestFeedback> {
    let rule = RULES.iter().find(|r| msg.starts_with(r.prefix))?;
    let id_prefix = extract_test_id(msg).map_or_else(
        || "Normal urgency \u{00B7} ".to_owned(),
        |n| format!("Normal urgency \u{00B7} ID {n} "),
    );
    Some(TestFeedback {
        icon: rule.icon,
        tone: rule.tone,
        title: rule.title.to_owned(),
        detail: format!("{id_prefix}{}", rule.tail),
    })
}

pub(super) fn current_feedback(state: &SettingsState) -> TestFeedback {
    if let Some(feedback) = state.visible_status_banner().and_then(parse_test_feedback) {
        return feedback;
    }
    if state.diagnostics.notifications_status.dnd {
        return TestFeedback {
            icon: IconName::BellOff,
            tone: FeedbackTone::Warning,
            title: "Do Not Disturb is active".to_owned(),
            detail: "Normal urgency tests save to history without showing a toast.".to_owned(),
        };
    }
    TestFeedback {
        icon: IconName::Bell,
        tone: FeedbackTone::Muted,
        title: "Test notification delivery".to_owned(),
        detail: "Send a normal-urgency notification through the active daemon.".to_owned(),
    }
}

fn extract_test_id(msg: &str) -> Option<u32> {
    let start = msg.find("(ID ")? + 4;
    let rest = &msg[start..];
    let end = rest.find(')')?;
    rest[..end].parse::<u32>().ok().filter(|&v| v > 0)
}
