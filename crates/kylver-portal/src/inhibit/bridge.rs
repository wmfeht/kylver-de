// SPDX-License-Identifier: MIT

use std::sync::Arc;

use tokio::sync::mpsc;
use tracing::debug;

use crate::portal_wayland::{PortalSessionMonitorEvent, PortalWaylandClient};

pub trait InhibitBridge: Send + Sync {
    fn add_inhibit(&self, id: u64, app_id: &str, reason: &str, flags: u32);

    fn remove_inhibit(&self, id: u64);

    fn add_monitor(&self, id: u64) -> Option<mpsc::UnboundedReceiver<PortalSessionMonitorEvent>>;

    fn query_end_response(&self, id: u64);

    fn remove_monitor(&self, id: u64);
}

#[derive(Debug, Clone)]
pub struct WaylandInhibitBridge {
    wayland: Arc<PortalWaylandClient>,
}

impl WaylandInhibitBridge {
    #[must_use]
    pub fn new(wayland: Arc<PortalWaylandClient>) -> Self {
        Self { wayland }
    }
}

impl InhibitBridge for WaylandInhibitBridge {
    fn add_inhibit(&self, id: u64, app_id: &str, reason: &str, flags: u32) {
        if let Err(err) = self
            .wayland
            .add_inhibit(id, app_id.to_owned(), reason.to_owned(), flags)
        {
            debug!(id, error = %err, "portal Wayland bridge unavailable for add_inhibit");
        }
    }

    fn remove_inhibit(&self, id: u64) {
        if let Err(err) = self.wayland.remove_inhibit(id) {
            debug!(id, error = %err, "portal Wayland bridge unavailable for remove_inhibit");
        }
    }

    fn add_monitor(&self, id: u64) -> Option<mpsc::UnboundedReceiver<PortalSessionMonitorEvent>> {
        match self.wayland.add_monitor(id) {
            Ok(rx) => Some(rx),
            Err(err) => {
                debug!(id, error = %err, "portal Wayland bridge unavailable for add_monitor");
                None
            }
        }
    }

    fn query_end_response(&self, id: u64) {
        if let Err(err) = self.wayland.query_end_response(id) {
            debug!(id, error = %err, "portal Wayland bridge unavailable for query_end_response");
        }
    }

    fn remove_monitor(&self, id: u64) {
        if let Err(err) = self.wayland.remove_monitor(id) {
            debug!(id, error = %err, "portal Wayland bridge unavailable for remove_monitor");
        }
    }
}
