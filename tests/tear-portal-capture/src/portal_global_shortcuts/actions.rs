// SPDX-License-Identifier: MIT

use serde::{Deserialize, Serialize};
use tear_host::Choice;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum GlobalShortcutsAction {
    CheckSecurityContextGating,
    DenyUnsafeTriggers,
    BindXxKeyAndTrigger,
    EnforceExclusivityAndCompositorWins,
    LoneModifierTapAndTaint,
    ButtonHotkeyRespectsLock,
    PortalSessionMultiplexingAndDisconnect,
    PortalDbusV2Lifecycle,
}

pub fn build_choices() -> Vec<Choice<GlobalShortcutsAction>> {
    vec![
        Choice::exact(GlobalShortcutsAction::CheckSecurityContextGating),
        Choice::exact(GlobalShortcutsAction::DenyUnsafeTriggers),
        Choice::exact(GlobalShortcutsAction::BindXxKeyAndTrigger),
        Choice::exact(GlobalShortcutsAction::EnforceExclusivityAndCompositorWins),
        Choice::exact(GlobalShortcutsAction::LoneModifierTapAndTaint),
        Choice::exact(GlobalShortcutsAction::ButtonHotkeyRespectsLock),
        Choice::exact(GlobalShortcutsAction::PortalSessionMultiplexingAndDisconnect),
        Choice::exact(GlobalShortcutsAction::PortalDbusV2Lifecycle),
    ]
}
