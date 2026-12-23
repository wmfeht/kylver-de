// SPDX-License-Identifier: MIT

use std::hash::{BuildHasher, RandomState};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use kylver_protocol::automation::{
    Capability, Environment, ErrorCode, InputTarget, MAX_REPLY_BYTES, Modal, OutcomeStrength,
    Output, Reply, Request,
    command::{Command, Cursor, Scope},
    write_frame,
};
use kylver_protocol::ipc::broker::{
    TrustedExecutable,
    scene::{Event, FRAME_BYTES, InspectWindow, VERSION, WindowScene},
};
use serde_json::{Value, json};

use crate::grants::{Access, Caller, Cancellation, Target};
use crate::references::{Delivery, Identity, Item, References, Snapshot};
use crate::scene::Channel;

#[cfg(test)]
mod tests;

pub struct WindowInspection {
    watch: Channel,
    scene: WindowScene,
    surface: String,
    cursor: Option<Cursor>,
    grant: Option<Arc<()>>,
}

impl WindowInspection {
    pub async fn open(
        socket: &Path,
        compositor: TrustedExecutable,
        scope: InspectWindow,
        deadline: Instant,
    ) -> Option<Self> {
        if scope.version != VERSION {
            return None;
        }
        let (watch, Event::Window(scene)) =
            Channel::open(socket, compositor, &scope, deadline, FRAME_BYTES).await?
        else {
            return None;
        };
        if scene.scope != scope {
            return None;
        }
        Self::new(watch, scene)
    }

    pub(crate) fn current(&self) -> bool {
        self.watch.current()
    }

    pub(crate) fn new(watch: Channel, scene: WindowScene) -> Option<Self> {
        let [_, _, width, height] = scene.bounds_logical;
        if scene.structural_revision == 0 || scene.scale_120 == 0 || width <= 0 || height <= 0 {
            return None;
        }
        Some(Self {
            watch,
            scene,
            surface: format!("s{:016x}", RandomState::new().hash_one(0u8)),
            cursor: None,
            grant: None,
        })
    }

    pub fn surface(&self) -> &str {
        &self.surface
    }

    pub fn access(&self) -> Access {
        Access {
            capability: Capability::Inspect,
            target: Target::Surface(self.surface.clone()),
            generation: self.scene.scope.grant.get(),
        }
    }

    fn check_watch(
        &self,
        refs: &mut References,
        cancellation: &Cancellation,
    ) -> Result<(), ErrorCode> {
        if self.watch.current() && !cancellation.cancelled(Instant::now()) {
            return Ok(());
        }
        refs.invalidate(&self.access().target);
        Err(ErrorCode::Revoked)
    }

    pub async fn query(
        &mut self,
        refs: &mut References,
        caller: &Caller,
        request: Request,
    ) -> Result<Reply, ErrorCode> {
        let request = request.decode(Environment::Live, OutcomeStrength::Accepted)?;
        let access = self.access();
        let permit = refs.acquire(caller, &access, Instant::now())?;
        let grant = self
            .grant
            .get_or_insert_with(|| Arc::clone(permit.identity()));
        if !Arc::ptr_eq(grant, permit.identity()) {
            refs.invalidate(&access.target);
            return Err(ErrorCode::Denied);
        }
        let cancellation = permit.cancellation().clone();
        self.check_watch(refs, &cancellation)?;
        let delivery = Delivery {
            caller,
            access: &access,
            permit,
            now: Instant::now(),
        };
        let result = self.reply(refs, delivery, request.id, request.command);
        self.check_watch(refs, &cancellation)?;
        let (reply, cursor) = result?;
        self.cursor = Some(cursor);
        Ok(reply)
    }

    fn reply(
        &self,
        refs: &mut References,
        delivery: Delivery<'_>,
        id: Value,
        command: Command,
    ) -> Result<(Reply, Cursor), ErrorCode> {
        let Command::DesktopSnapshot(query) = command else {
            return Err(ErrorCode::Unsupported);
        };
        if !matches!(query.scope, Some(Scope::Surface(surface)) if surface == self.surface) {
            return Err(ErrorCode::Denied);
        }
        let mut fields = if let Some(cursor) = query.changes_since {
            if self.cursor != Some(cursor) {
                return Err(ErrorCode::CursorExpired);
            }
            refs.bind_batch(delivery, Vec::new())?;
            json!({"unchanged": true})
        } else {
            let window = refs.bind(delivery, self.snapshot())?;
            self.routing(&window)
        };
        let cursor = self
            .cursor
            .unwrap_or_else(|| Cursor(RandomState::new().hash_one(0u8) >> 12));
        fields["cursor"] = json!(cursor);
        fields["surface"] = json!(self.surface);
        fields["structural_revision"] = json!(self.scene.structural_revision);
        let Value::Object(fields) = fields else {
            return Err(ErrorCode::Internal);
        };
        let reply = Reply::success(id, fields);
        write_frame(&mut std::io::sink(), &reply, MAX_REPLY_BYTES)
            .map_err(|_| ErrorCode::FrameTooLarge)?;
        Ok((reply, cursor))
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            identity: Identity::Visual {
                surface: self.surface.clone(),
                output: Output {
                    target: self.scene.output_id.to_string(),
                    output_epoch: self.scene.output_epoch,
                },
                item: Item::Window(self.scene.scope.window),
            },
            owner_generation: self.scene.scope.grant.get(),
            revision: self.scene.structural_revision,
            structural_revision: self.scene.structural_revision,
            protected: false,
        }
    }

    fn routing(&self, window: &str) -> Value {
        let input = || InputTarget {
            kind: Some("window".into()),
            target: window.to_owned(),
            surface: self.surface.clone(),
        };
        let modal = self.scene.blocking_modal.then(|| Modal {
            target: Some(window.to_owned()),
            protected: false,
        });
        json!({
            "bounds_logical": self.scene.bounds_logical,
            "scale_120": self.scene.scale_120,
            "window": window,
            "focused_window": self.scene.focused.then_some(window),
            "keyboard_owner": self.scene.keyboard_owner.then(input),
            "pointer_target": self.scene.pointer_target.then(input),
            "blocking_modal": modal,
            "selected_item": null,
        })
    }
}
