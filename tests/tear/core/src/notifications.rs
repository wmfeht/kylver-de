// SPDX-License-Identifier: MIT

mod rules;
mod store;

use kylver_tear_support::composite::Composite;

pub fn test() -> Composite {
    Composite::new("notifications", "NotificationStore invariants (dedup, replace, timers, unread, persistence), delivery rules, glob/mute matching, markup sanitization, image bounds, and D-Bus hint parsing")
        .part(store::StorePart)
        .part(rules::RulesPart)
}
