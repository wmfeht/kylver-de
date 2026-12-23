// SPDX-License-Identifier: MIT

use anyhow::{Context, Result};
use kylver_compositor::{HeadlessHandle, monitors::logical_output_size};
use kylver_core::OutputId;
use kylver_protocol::ipc::OutputSummary;
use serde_json::{Value, json};

const NAME: &str = "kylver-1";

#[derive(Default)]
pub(super) struct Auxiliary {
    id: Option<OutputId>,
}

impl Auxiliary {
    pub(super) fn update(&mut self, host: &HeadlessHandle, connected: bool) -> Result<Value> {
        let blocked = json!({"status":"blocked"});
        match (connected, self.id) {
            (true, None) => {
                // A zero step reads the virtual clock without advancing animations.
                if host.advance_animations(0)?.is_none() {
                    return Ok(blocked);
                }
                let snapshot = host.compositor_snapshot()?;
                let [primary] = snapshot.outputs.as_slice() else {
                    return Ok(blocked);
                };
                if primary.name == NAME {
                    return Ok(blocked);
                }
                self.id = Some(host.add_virtual_output(secondary(primary)?)?);
            }
            (false, Some(id)) if host.remove_virtual_output(id)? => self.id = None,
            _ => return Ok(blocked),
        }
        Ok(json!({"status":"output","connected":connected}))
    }
}

fn secondary(primary: &OutputSummary) -> Result<OutputSummary> {
    let size = logical_output_size(
        primary.width,
        primary.height,
        primary.scale_120,
        primary.transform,
    );
    Ok(OutputSummary {
        name: NAME.to_owned(),
        x: primary
            .x
            .checked_add(size.width)
            .context("output position overflow")?,
        y: primary.y,
        width: 1920,
        height: 1080,
        refresh_mhz: 60_000,
        scale_120: 180,
        transform: 1,
        ..OutputSummary::default()
    })
}

#[cfg(test)]
mod tests;
