// SPDX-License-Identifier: MIT

use crate::host::{DecorationPackSummary, HostResult, InMemorySettingsHost};
pub(in crate::host) fn list_decorations(host: &InMemorySettingsHost) -> Vec<DecorationPackSummary> {
    host.lock().decorations.clone()
}

pub(in crate::host) fn set_decoration(host: &InMemorySettingsHost, id: &str) -> HostResult {
    let mut g = host.lock();
    g.theme_snapshot.tokens.decoration = id.to_owned();
    g.advance_theme_revision();
    Ok(())
}

pub(in crate::host) fn reload_decorations(host: &InMemorySettingsHost) -> HostResult {
    let mut g = host.lock();
    g.decoration_reloads = g.decoration_reloads.saturating_add(1);
    Ok(())
}

pub(in crate::host) fn set_layout(host: &InMemorySettingsHost, id: &str) -> HostResult {
    let mut g = host.lock();
    g.active_layout = id.to_owned();
    Ok(())
}
