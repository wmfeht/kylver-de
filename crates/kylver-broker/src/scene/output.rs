// SPDX-License-Identifier: MIT

use std::path::Path;
use std::time::Instant;

use kylver_protocol::ipc::{
    broker::{
        TrustedExecutable,
        scene::{Event, FRAME_BYTES, InspectOutput, OutputScene, VERSION, path},
    },
    default_socket_path,
};

use super::Channel;

#[cfg(test)]
mod tests;

const MAX_WAYLAND_TRANSFORM: u8 = 7;

fn has_valid_output_ids(scene: &OutputScene) -> bool {
    ![
        scene.structural_revision,
        scene.output_id,
        scene.output_epoch,
    ]
    .contains(&0)
        && scene.output_id == scene.scope.output.get()
}

fn has_valid_scale_and_zones(scene: &OutputScene) -> bool {
    scene.scale_120 != 0
        && scene.transform <= MAX_WAYLAND_TRANSFORM
        && scene.exclusive_zones.into_iter().all(|zone| zone >= 0)
}

fn has_positive_rect([_, _, width, height]: [i32; 4]) -> bool {
    width > 0 && height > 0
}

fn rect_within(outer: [i32; 4], inner: [i32; 4]) -> bool {
    let [bx, by, bw, bh] = outer;
    let [ux, uy, uw, uh] = inner;
    let outer_end = (i64::from(bx) + i64::from(bw), i64::from(by) + i64::from(bh));
    let inner_end = (i64::from(ux) + i64::from(uw), i64::from(uy) + i64::from(uh));
    ux >= bx && uy >= by && inner_end.0 <= outer_end.0 && inner_end.1 <= outer_end.1
}

pub fn valid_output_scene(scene: &OutputScene) -> bool {
    has_valid_output_ids(scene)
        && has_valid_scale_and_zones(scene)
        && has_positive_rect(scene.bounds_logical)
        && has_positive_rect(scene.usable_bounds_logical)
        && rect_within(scene.bounds_logical, scene.usable_bounds_logical)
}

pub struct OutputWatch {
    scene: OutputScene,
    channel: Channel,
}

impl OutputWatch {
    pub async fn inspect(scope: InspectOutput, deadline: Instant) -> Option<Self> {
        let compositor = TrustedExecutable::sibling("kylver", None)?;
        Self::open(&path(&default_socket_path()), compositor, scope, deadline).await
    }

    pub async fn open(
        socket: &Path,
        compositor: TrustedExecutable,
        scope: InspectOutput,
        deadline: Instant,
    ) -> Option<Self> {
        if scope.version != VERSION {
            return None;
        }
        let (channel, Event::Output(scene)) =
            Channel::open(socket, compositor, &scope, deadline, FRAME_BYTES).await?
        else {
            return None;
        };
        (scene.scope == scope
            && scene.output_id == scope.output.get()
            && valid_output_scene(&scene))
        .then_some(Self { scene, channel })
    }

    pub fn current(&self) -> Option<&OutputScene> {
        self.channel.current().then_some(&self.scene)
    }

    pub fn matches_epoch(&self, output_id: u64, output_epoch: u64) -> bool {
        self.current()
            .is_some_and(|s| s.output_id == output_id && s.output_epoch == output_epoch)
    }

    pub async fn revoked(mut self) {
        self.channel.revoked().await;
    }
}
