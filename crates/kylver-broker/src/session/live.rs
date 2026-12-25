// SPDX-License-Identifier: MIT

use std::time::Instant;

use kylver_broker::images::{self, ImageStore};
use kylver_broker::live_session::{LiveEndpoints, LiveError, LiveOpenRequest, LiveSession};
use kylver_broker::mutations::{self, Lookup, MutationKey};
use kylver_protocol::automation::command::{After, Command, TypedRequest};
use kylver_protocol::automation::{
    ErrorCode, HelloRequest, ObservationPhase, Reply, Status, TargetRef,
};
use serde_json::{Map, Value, json};

use super::{Session, denied, revoked, success};
use crate::readiness;

impl Session {
    pub(super) fn try_open_live(
        &mut self,
        hello: &HelloRequest,
        session_id: &str,
    ) -> (Vec<String>, Vec<kylver_protocol::automation::Delivery>) {
        if hello.request.is_empty() {
            return (Vec::new(), Vec::new());
        }
        #[cfg(debug_assertions)]
        if self.is_demo_active() {
            return (Vec::new(), Vec::new());
        }
        let Some(client) = self.client.as_ref() else {
            return (Vec::new(), Vec::new());
        };
        let endpoints = self
            .live_endpoints
            .clone()
            .or_else(LiveEndpoints::from_environment);
        let Some(endpoints) = endpoints else {
            return (Vec::new(), Vec::new());
        };
        let isolation = match self.isolation() {
            kylver_protocol::automation::Isolation::Sandboxed => "sandboxed",
            kylver_protocol::automation::Isolation::LocalUnconfined => "local-unconfined",
            kylver_protocol::automation::Isolation::Offline
            | kylver_protocol::automation::Isolation::Isolated => {
                return (Vec::new(), Vec::new());
            }
        };
        let open_req = LiveOpenRequest {
            client,
            session_id,
            isolation,
            capabilities: &hello.request,
            deadline: self.deadline,
        };
        let Some(live) = LiveSession::open(&endpoints, open_req) else {
            return (Vec::new(), Vec::new());
        };
        let granted = live.granted().to_vec();
        let delivery_modes = live.delivery_modes();
        self.deadline = self.deadline.min(live.deadline());
        if let Some(export_dir) = live.export_dir_path() {
            self.images = ImageStore::with_export_dir(export_dir.to_path_buf());
        }
        self.live = Some(live);
        (granted, delivery_modes)
    }

    pub(super) fn check_live_alive(&mut self) -> bool {
        let Some(live) = self.live.as_mut() else {
            return true;
        };
        if live.check_alive().is_err() {
            self.revoke_live(ErrorCode::Revoked);
            return false;
        }
        true
    }

    pub(super) fn revoke_live(&mut self, reason: ErrorCode) {
        if let Some(mut live) = self.live.take() {
            live.revoke();
        }
        self.history.mark_all_in_flight_unknown(reason);
        self.images.purge();
    }

    pub(super) fn dispatch_live(&mut self, typed: TypedRequest) -> Reply {
        if !self.check_live_alive() {
            return revoked(typed.id);
        }
        let reply = match typed.command {
            Command::DoctorAutomation(_) => self.doctor_live(typed.id),
            Command::DesktopSnapshot(ref query) => {
                let res = self.live_mut().desktop_snapshot(query);
                self.finish_read(typed.id, res)
            }
            Command::UiInspect(ref inspect) => {
                let res = self.live_mut().ui_inspect(inspect);
                self.finish_read(typed.id, res)
            }
            Command::UiFind(ref find) => {
                let res = self.live_mut().ui_find(find);
                self.finish_read(typed.id, res)
            }
            Command::UiScreenshot(ref req) => {
                let res = self
                    .live
                    .as_mut()
                    .expect("live")
                    .ui_screenshot(req, &mut self.images);
                self.finish_read(typed.id, res)
            }
            Command::UiZoom(ref req) => {
                let res = self
                    .live
                    .as_mut()
                    .expect("live")
                    .ui_zoom(req, &mut self.images);
                self.finish_read(typed.id, res)
            }
            Command::ImageRead(ref read) => self.image_read_live(typed.id, read),
            Command::UiWait(ref wait) if wait.until.is_none() => {
                self.wait_request_live(typed.id, wait.request_id.as_deref())
            }
            Command::UiWait(ref wait) => {
                let res = self.live_mut().ui_wait(wait);
                self.finish_read(typed.id, res)
            }
            Command::WindowManage(_)
            | Command::DesktopManage(_)
            | Command::InputPerform(_)
            | Command::UiAct(_)
            | Command::Sequence(_) => self.dispatch_live_mutation(typed),
            _ => super::unsupported(typed.id),
        };
        if self.session_revoked_after(&reply) {
            return revoked(reply.id);
        }
        reply
    }

    fn session_revoked_after(&mut self, reply: &Reply) -> bool {
        !is_revoked_reply(reply) && (self.live.is_none() || !self.check_live_alive())
    }

    fn doctor_live(&mut self, id: Value) -> Reply {
        let expires_in_s = self.remaining();
        let isolation = self.isolation();
        let live = self.live_mut();
        let flags = readiness::LiveReadinessFlags {
            granted: live.granted().to_vec(),
            delivery_modes: live.delivery_modes(),
            private_exports: live.has_capability("capture"),
            foreground_input: live.has_capability("foreground_input"),
            physical_abort: true,
        };
        let (windows, atspi) = live.doctor_windows();
        let report = readiness::report_live(
            readiness::SessionReadiness {
                compositor_ready: true,
                expires_in_s,
                isolation,
            },
            flags,
            &windows,
            &atspi,
        );
        success(id, report)
    }

    fn image_read_live(
        &mut self,
        id: Value,
        read: &kylver_protocol::automation::command::ImageRead,
    ) -> Reply {
        let has_capture = self
            .live
            .as_ref()
            .is_some_and(|live| live.has_capability("capture"));
        let context = images::ReadContext {
            now: Instant::now(),
            alive: !self.expired() && self.live.is_some(),
        };
        match self.images.read(read, context, || {
            if has_capture {
                Ok(())
            } else {
                Err(ErrorCode::Denied)
            }
        }) {
            Ok(value) => success(id, value),
            Err(ErrorCode::Revoked) => {
                self.revoke_live(ErrorCode::Revoked);
                revoked(id)
            }
            Err(ErrorCode::Denied) => denied(id, false),
            Err(code) => Reply::failure(id, code, "image read refused"),
        }
    }

    fn wait_request_live(&mut self, id: Value, request_id: Option<&str>) -> Reply {
        let Some(request_id) = request_id else {
            return denied(id, false);
        };
        match self.history.query(request_id, !self.expired(), || Ok(())) {
            Ok(reply) => mutations::with_id(reply, id),
            Err(ErrorCode::Revoked) => {
                self.revoke_live(ErrorCode::Revoked);
                revoked(id)
            }
            Err(ErrorCode::Denied) => denied(id, false),
            Err(code) => Reply::failure(id, code, "wait query refused"),
        }
    }

    fn dispatch_live_mutation(&mut self, typed: TypedRequest) -> Reply {
        let id = typed.id.clone();
        let (op, request_id, req_dry_run) = match mutations::mutation_info(&typed.command) {
            Some(info) => (info.0, info.1.to_owned(), info.2),
            None => return denied(id, false),
        };
        let digest = match mutations::canonical_digest(&typed) {
            Ok(digest) => digest,
            Err(code) => return Reply::failure(id, code, "invalid mutation identity"),
        };
        let key = MutationKey {
            request_id: &request_id,
            op,
            digest,
        };
        let lookup = self.history.check(&key, !self.expired(), || Ok(()));
        match lookup {
            Ok(Lookup::Replay(cached)) => return mutations::with_id(cached, id),
            Ok(Lookup::InFlight) => return mutations::in_flight_reply(id, key.request_id),
            Ok(Lookup::Unknown(reason)) => {
                return mutations::unknown_reply(id, key.request_id, reason);
            }
            Ok(Lookup::New) => {}
            Err(ErrorCode::Revoked) => {
                self.revoke_live(ErrorCode::Revoked);
                return revoked(id);
            }
            Err(ErrorCode::Unavailable) => {
                return Reply::failure(id, ErrorCode::Unavailable, "mutation history full");
            }
            Err(ErrorCode::RequestConflict) => {
                return Reply::failure(id, ErrorCode::RequestConflict, "mutation request conflict");
            }
            Err(code) => return Reply::failure(id, code, "mutation refused"),
        }
        let dry_run = mutations::effective_dry_run(self.dry_run, req_dry_run);
        let ctx = MutationCtx {
            id,
            key,
            command: &typed.command,
            dry_run,
        };
        self.execute_new_mutation(ctx)
    }

    fn execute_new_mutation(&mut self, ctx: MutationCtx<'_>) -> Reply {
        if let Some(reply) = self.preflight_mutation_authority(&ctx) {
            return reply;
        }
        if let Err(code) = self.history.reserve(&ctx.key) {
            return Reply::failure(ctx.id, code, "mutation reservation failed");
        }
        let observe = (
            mutation_observe_after(ctx.command),
            mutation_observes_audio(ctx.command),
        );
        let request_id = ctx.key.request_id.to_owned();
        let reply = if ctx.dry_run {
            self.rehearse_mutation(&ctx, observe)
        } else {
            self.run_live_command(&ctx, observe)
        };
        if is_revoked_reply(&reply) || self.live.is_none() {
            return revoked(reply.id);
        }
        let _ = self.history.finish(&request_id, reply.clone());
        reply
    }

    fn preflight_mutation_authority(&mut self, ctx: &MutationCtx<'_>) -> Option<Reply> {
        if let Some(cap) = required_mutation_cap(ctx.command)
            && !self
                .live
                .as_ref()
                .is_some_and(|live| live.has_capability(cap))
        {
            let reply = denied(ctx.id.clone(), true);
            let _ = self.history.record_refusal(&ctx.key, reply.clone());
            return Some(reply);
        }
        if let Command::Sequence(cmd) = ctx.command
            && let Err(err) = self.live_mut().preflight_sequence(&cmd.operation)
        {
            let reply = self.handle_live_mutation_error(ctx.id.clone(), ctx.key.request_id, err);
            if !is_revoked_reply(&reply) {
                let _ = self.history.record_refusal(&ctx.key, reply.clone());
            }
            return Some(reply);
        }
        None
    }

    fn rehearse_mutation(&mut self, ctx: &MutationCtx<'_>, observe: (After, bool)) -> Reply {
        let mut fields = base_mutation_fields(ctx.key.request_id, Status::Rehearsed, false);
        fields.insert("would_act".into(), json!(ctx.key.op));
        let mut reply = Reply::success(ctx.id.clone(), fields);
        if !self.attach_live_observation(&mut reply, observe, ObservationPhase::Current) {
            return revoked(reply.id);
        }
        reply
    }

    fn run_live_command(&mut self, ctx: &MutationCtx<'_>, observe: (After, bool)) -> Reply {
        let id = ctx.id.clone();
        let req_id = ctx.key.request_id;
        let mut reply = match ctx.command {
            Command::WindowManage(cmd) => {
                let res = self.live_mut().window_manage(&cmd.operation);
                mutation_reply(id, req_id, res)
            }
            Command::DesktopManage(cmd) => {
                let res = self.live_mut().desktop_manage(&cmd.operation);
                mutation_reply(id, req_id, res)
            }
            Command::InputPerform(cmd) => {
                let res = self.live_mut().input_perform(&cmd.operation);
                mutation_reply(id, req_id, res)
            }
            Command::UiAct(cmd) => self.run_ui_act_live(id, req_id, &cmd.operation),
            Command::Sequence(cmd) => self.run_sequence_live(id, req_id, &cmd.operation),
            _ => Reply::failure(id, ErrorCode::Unsupported, "unsupported live mutation"),
        };
        if is_revoked_reply(&reply) {
            self.revoke_live(ErrorCode::Revoked);
            return reply;
        }
        if reply.ok && !self.attach_live_observation(&mut reply, observe, ObservationPhase::After) {
            return revoked(reply.id);
        }
        reply
    }

    fn run_ui_act_live(
        &mut self,
        id: Value,
        request_id: &str,
        act: &kylver_protocol::automation::command::Act,
    ) -> Reply {
        let target_ref = match &act.target {
            TargetRef::Bound { target } => Some(target.clone()),
            TargetRef::Mark { .. } => None,
        };
        match self.live_mut().act_set_muted(act) {
            Ok(outcome) => mute_success_reply(id, request_id, target_ref, outcome),
            Err(err) => self.handle_live_mutation_error(id, request_id, err),
        }
    }

    fn run_sequence_live(
        &mut self,
        id: Value,
        request_id: &str,
        sequence: &kylver_protocol::automation::command::Sequence,
    ) -> Reply {
        let total = sequence.steps.len();
        match self.live_mut().run_sequence(sequence) {
            Ok(value) => {
                let mut fields = base_mutation_fields(request_id, Status::Accepted, true);
                merge_json_fields(&mut fields, value);
                Reply::success(id, fields)
            }
            Err((err, completed)) => {
                let mut reply = self.handle_live_mutation_error(id, request_id, err);
                let is_revoked = is_revoked_reply(&reply);
                populate_sequence_progress(&mut reply.fields, is_revoked, (completed, total));
                reply
            }
        }
    }

    fn handle_live_mutation_error(&mut self, id: Value, request_id: &str, err: LiveError) -> Reply {
        let is_revoked = err == LiveError::Revoked;
        let code = live_error_code(err);
        let mut reply = if is_revoked {
            self.revoke_live(ErrorCode::Revoked);
            revoked(id)
        } else {
            Reply::failure(id, code, "live mutation failed")
        };
        reply.fields.insert("request_id".into(), json!(request_id));
        reply.fields.insert("delivered".into(), json!(false));
        if !is_revoked {
            reply
                .fields
                .insert("status".into(), json!(Status::Rejected));
        }
        reply
    }

    fn attach_live_observation(
        &mut self,
        reply: &mut Reply,
        (after, observe_audio): (After, bool),
        phase: ObservationPhase,
    ) -> bool {
        if after == After::None {
            return true;
        }
        let obs = self
            .live
            .as_mut()
            .expect("live")
            .observe(after, observe_audio, &mut self.images)
            .map_err(|err| match err {
                LiveError::Revoked => ErrorCode::Revoked,
                LiveError::Code(c) | LiveError::Image(c, _) => c,
            });
        if obs == Err(ErrorCode::Revoked) {
            self.revoke_live(ErrorCode::Revoked);
            return false;
        }
        mutations::attach_observation(reply, phase, obs);
        true
    }

    fn finish_read(&mut self, id: Value, result: Result<Value, LiveError>) -> Reply {
        match result {
            Ok(value) => success(id, value),
            Err(LiveError::Revoked) => {
                self.revoke_live(ErrorCode::Revoked);
                revoked(id)
            }
            Err(LiveError::Code(code)) => Reply::failure(id, code, "live operation failed"),
            Err(LiveError::Image(code, Some((bytes, limit)))) => {
                let mut reply = Reply::failure(id, code, "image too large");
                if let Some(error) = &mut reply.error {
                    error.details.insert("bytes".into(), bytes.into());
                    error.details.insert("limit".into(), limit.into());
                }
                reply
            }
            Err(LiveError::Image(code, None)) => Reply::failure(id, code, "image delivery failed"),
        }
    }

    fn live_mut(&mut self) -> &mut LiveSession {
        self.live.as_mut().expect("active live session")
    }
}

fn required_mutation_cap(command: &Command) -> Option<&'static str> {
    match command {
        Command::WindowManage(_) => Some("window_manage"),
        Command::DesktopManage(_) => Some("desktop_manage"),
        Command::InputPerform(_) => Some("foreground_input"),
        Command::UiAct(cmd)
            if cmd.operation.action == kylver_protocol::automation::command::Action::SetMuted =>
        {
            Some("audio.set_muted")
        }
        Command::UiAct(_) => Some("semantic_act"),
        Command::Sequence(_) => None,
        _ => None,
    }
}

fn mutation_observe_after(command: &Command) -> After {
    match command {
        Command::WindowManage(cmd) => cmd.observe_after,
        Command::DesktopManage(cmd) => cmd.observe_after,
        Command::InputPerform(cmd) => cmd.observe_after,
        Command::UiAct(cmd) => cmd.observe_after,
        Command::Sequence(cmd) => cmd.observe_after,
        _ => After::None,
    }
}

fn mutation_observes_audio(command: &Command) -> bool {
    use kylver_protocol::automation::command::{Action, Step};
    match command {
        Command::UiAct(cmd) => cmd.operation.action == Action::SetMuted,
        Command::Sequence(cmd) => matches!(
            cmd.operation.steps.last(),
            Some(Step::UiAct(act)) if act.action == Action::SetMuted
        ),
        _ => false,
    }
}

fn base_mutation_fields(request_id: &str, status: Status, delivered: bool) -> Map<String, Value> {
    let mut fields = Map::new();
    fields.insert("request_id".into(), json!(request_id));
    fields.insert("status".into(), json!(status));
    fields.insert("delivered".into(), json!(delivered));
    fields
}

fn merge_json_fields(dst: &mut Map<String, Value>, value: Value) {
    if let Value::Object(map) = value {
        for (k, v) in map {
            dst.insert(k, v);
        }
    }
}

struct MutationCtx<'a> {
    id: Value,
    key: MutationKey<'a>,
    command: &'a Command,
    dry_run: bool,
}

fn is_revoked_reply(reply: &Reply) -> bool {
    reply
        .error
        .as_ref()
        .is_some_and(|error| error.code == ErrorCode::Revoked)
}

fn live_error_code(err: LiveError) -> ErrorCode {
    match err {
        LiveError::Revoked => ErrorCode::Revoked,
        LiveError::Code(c) | LiveError::Image(c, _) => c,
    }
}

fn mute_success_reply(
    id: Value,
    request_id: &str,
    target_ref: Option<String>,
    outcome: kylver_broker::live_session::LiveMuteResult,
) -> Reply {
    let status = if outcome.changed {
        Status::Accepted
    } else {
        Status::Unchanged
    };
    let mut fields = base_mutation_fields(request_id, status, outcome.changed);
    fields.insert("changed".into(), json!(outcome.changed));
    fields.insert("unchanged".into(), json!(!outcome.changed));
    fields.insert("muted".into(), json!(outcome.muted));
    fields.insert("volume_pct".into(), json!(outcome.volume_pct));
    if let Some(target) = target_ref {
        fields.insert("ref".into(), json!(target));
    }
    Reply::success(id, fields)
}

fn populate_sequence_progress(
    fields: &mut Map<String, Value>,
    is_revoked: bool,
    (completed, total): (usize, usize),
) {
    fields.insert("completed_steps".into(), json!(completed));
    fields.insert("total_steps".into(), json!(total));
    fields.insert("delivered".into(), json!(completed > 0));
    let status = if is_revoked {
        json!("interrupted")
    } else {
        json!(Status::Rejected)
    };
    fields.insert("status".into(), status);
}

fn mutation_reply(id: Value, request_id: &str, result: Result<Value, LiveError>) -> Reply {
    match result {
        Ok(value) => {
            let mut fields = base_mutation_fields(request_id, Status::Accepted, true);
            merge_json_fields(&mut fields, value);
            Reply::success(id, fields)
        }
        Err(LiveError::Revoked) => {
            let mut reply = revoked(id);
            reply.fields.insert("request_id".into(), json!(request_id));
            reply.fields.insert("delivered".into(), json!(false));
            reply
        }
        Err(LiveError::Code(code) | LiveError::Image(code, _)) => {
            let mut reply = Reply::failure(id, code, "live mutation failed");
            reply.fields = base_mutation_fields(request_id, Status::Rejected, false);
            reply
        }
    }
}
