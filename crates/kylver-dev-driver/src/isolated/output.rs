// SPDX-License-Identifier: MIT

use kylver_protocol::automation::{Timing, read_frame};
use kylver_protocol::ipc::OutputSummary;
use serde::Deserialize;
use serde_json::json;

use super::{Code, Isolated, input};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Topology {
    transitions: u8,
}

impl Topology {
    fn connected(self) -> bool {
        self.transitions % 2 == 1
    }

    pub(crate) fn change(self, connected: bool) -> Option<Self> {
        (self.transitions < 32 && self.connected() != connected).then(|| Self {
            transitions: self.transitions + 1,
        })
    }

    pub(crate) fn generation(self, index: usize) -> Option<u8> {
        match index {
            0 => Some(0),
            1 if self.connected() => Some(self.transitions),
            _ => None,
        }
    }

    pub(super) fn reference(self, session: &str, index: usize) -> Result<String, Code> {
        let generation = self.generation(index).ok_or(Code::StaleTarget)?;
        Ok(format!("o{session}-{generation}"))
    }

    pub(super) fn resolve(
        self,
        session: &str,
        target: &str,
        outputs: &[OutputSummary],
    ) -> Result<String, Code> {
        for (index, output) in outputs.iter().enumerate() {
            if self.reference(session, index)? == target {
                return Ok(output.name.clone());
            }
        }
        Err(Code::StaleTarget)
    }
}

pub(super) fn bounds(output: &OutputSummary) -> [i32; 4] {
    let scale = f64::from(output.scale_120.max(30)) / 120.;
    let logical = |pixels: u32| (f64::from(pixels) / scale).round().max(1.) as i32;
    let (width, height) = (logical(output.width), logical(output.height));
    if output.transform % 2 == 1 {
        [output.x, output.y, height, width]
    } else {
        [output.x, output.y, width, height]
    }
}

#[derive(Deserialize)]
#[serde(tag = "status", rename_all = "lowercase", deny_unknown_fields)]
enum Reply {
    Output { connected: bool },
}

impl Isolated {
    pub(crate) fn hotplug_output(&mut self, connected: bool) -> Result<(), Code> {
        self.require("desktop_manage")?;
        if self.timing != Timing::Virtual || !self.apps.is_empty() || self.dry_run {
            return Err(Code::Unsupported);
        }
        let next = self
            .topology
            .change(connected)
            .ok_or(Code::InvalidArgument)?;
        let reply = input::exchange(
            &mut self.child,
            &json!({"hotplug_output":connected}),
            |reader| read_frame::<Reply>(reader, 128).ok().flatten(),
        )?;
        let Some(Reply::Output { connected: actual }) = reply else {
            return Err(Code::Unavailable);
        };
        if actual != connected {
            return Err(Code::Unavailable);
        }
        self.topology = next;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isolated_hotplug_rotates_only_secondary_references() {
        let initial = Topology::default();
        let first = initial.change(true).expect("connect");
        let removed = first.change(false).expect("disconnect");
        let second = removed.change(true).expect("reconnect");
        let primary = initial.reference("s", 0).expect("primary");
        for state in [first, removed, second] {
            assert_eq!(state.reference("s", 0), Ok(primary.clone()));
        }
        assert_eq!(removed.reference("s", 1), Err(Code::StaleTarget));
        let old = first.reference("s", 1).expect("secondary");
        let new = second.reference("s", 1).expect("reconnected");
        let outputs = [
            OutputSummary::default(),
            OutputSummary {
                name: "kylver-1".into(),
                ..Default::default()
            },
        ];
        assert_eq!(first.resolve("s", &old, &outputs), Ok("kylver-1".into()));
        assert_eq!(second.resolve("s", &old, &outputs), Err(Code::StaleTarget));
        assert_eq!(second.resolve("s", &new, &outputs), Ok("kylver-1".into()));
    }

    #[test]
    fn isolated_hotplug_bounds_use_logical_pixels() {
        let mut output = OutputSummary {
            x: 1440,
            width: 1920,
            height: 1080,
            scale_120: 180,
            ..Default::default()
        };
        assert_eq!(bounds(&output), [1440, 0, 1280, 720]);
        output.transform = 1;
        assert_eq!(bounds(&output), [1440, 0, 720, 1280]);
    }
}
