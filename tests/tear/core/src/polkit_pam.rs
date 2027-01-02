// SPDX-License-Identifier: MIT

mod agent;
mod session;

use kylver_tear_support::composite::Composite;

pub fn test() -> Composite {
    Composite::new("polkit-pam", "PolkitAgent queue/validation/helpers, PamAuthWorker/SecretBuffer/status mapping, and the persistent PAM helper session protocol")
        .part(agent::AgentPart)
        .part(session::SessionPart)
}
