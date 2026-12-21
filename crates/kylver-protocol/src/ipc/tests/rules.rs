// SPDX-License-Identifier: MIT

use kylver_tokens::{
    hdr::MatchPattern,
    rules::{TransparencyMode, TransparencyRuleSection, WindowRuleMatch},
};

use super::*;

#[test]
fn rule_commands_round_trip_over_json_ipc() {
    let cases = [
        ControlRequest::Rules {
            command: RuleCommand::List,
        },
        ControlRequest::Rules {
            command: RuleCommand::Reload,
        },
        ControlRequest::Rules {
            command: RuleCommand::Inspect {
                id: "foot-glass".to_owned(),
            },
        },
        ControlRequest::Rules {
            command: RuleCommand::TransparencyUpsert {
                id: "foot-glass".to_owned(),
                label: Some("Foot Terminal".to_owned()),
                priority: Some(10),
                enabled: Some(true),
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
        ControlRequest::Rules {
            command: RuleCommand::TransparencyClear {
                id: "foot-glass".to_owned(),
            },
        },
        ControlRequest::Rules {
            command: RuleCommand::Suppress {
                id: "portal-gtk".to_owned(),
            },
        },
    ];
    for req in &cases {
        assert_round_trip(req);
    }
}
