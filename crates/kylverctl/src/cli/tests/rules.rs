// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::RuleCommand;
use kylver_tokens::{
    hdr::MatchPattern,
    rules::{TransparencyMode, TransparencyRuleSection, WindowRuleMatch},
};

use super::*;

#[test]
fn parses_rules_cli_subcommands_into_ipc_requests() {
    assert_request(
        &["rules", "list"],
        ControlRequest::Rules {
            command: RuleCommand::List,
        },
    );
    assert_request(
        &["rules", "reload"],
        ControlRequest::Rules {
            command: RuleCommand::Reload,
        },
    );
    assert_request(
        &["rules", "inspect", "foot-glass"],
        ControlRequest::Rules {
            command: RuleCommand::Inspect {
                id: "foot-glass".to_owned(),
            },
        },
    );
    assert_request(
        &[
            "rules",
            "transparency",
            "set",
            "foot-glass",
            "--label",
            "Foot",
            "--app-id",
            "foot",
            "--mode",
            "native",
            "--opacity",
            "0.88",
            "--unfocused-multiplier",
            "0.92",
            "--blur",
            "true",
            "--priority",
            "5",
        ],
        ControlRequest::Rules {
            command: RuleCommand::TransparencyUpsert {
                id: "foot-glass".to_owned(),
                label: Some("Foot".to_owned()),
                priority: Some(5),
                enabled: None,
                matcher: Some(Box::new(WindowRuleMatch {
                    app_id: Some(MatchPattern::Exact("foot".to_owned())),
                    ..WindowRuleMatch::default()
                })),
                transparency: TransparencyRuleSection {
                    mode: Some(TransparencyMode::Native),
                    opacity: Some(0.88),
                    unfocused_multiplier: Some(0.92),
                    blur: Some(true),
                    fullscreen_exempt: true,
                },
            },
        },
    );
    assert_request(
        &["rules", "transparency", "clear", "foot-glass"],
        ControlRequest::Rules {
            command: RuleCommand::TransparencyClear {
                id: "foot-glass".to_owned(),
            },
        },
    );
    assert_request(
        &[
            "rules",
            "transparency",
            "set",
            "foot-glass",
            "--fullscreen-exempt",
            "false",
        ],
        ControlRequest::Rules {
            command: RuleCommand::TransparencyUpsert {
                id: "foot-glass".to_owned(),
                label: None,
                priority: None,
                enabled: None,
                matcher: None,
                transparency: TransparencyRuleSection {
                    mode: None,
                    opacity: None,
                    unfocused_multiplier: None,
                    blur: None,
                    fullscreen_exempt: false,
                },
            },
        },
    );
    assert_request(
        &["rules", "suppress", "portal-gtk"],
        ControlRequest::Rules {
            command: RuleCommand::Suppress {
                id: "portal-gtk".to_owned(),
            },
        },
    );
}
