// SPDX-License-Identifier: MIT

mod decisions;
pub(crate) mod images;
mod mutation;
mod observe;
mod transport;
mod wait;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use kylver_protocol::automation::{
    Environment, ErrorCode as Code, Hello, HelloRequest, Isolation, Limits, Operation as Op,
    OutcomeStrength, Reply, Request, Timing, VERSION, command::Command,
};
use kylver_shell_harness::fixtures::FixtureProfile;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::desktop::Desktop;
use crate::scenario::{Edge, LauncherPins, Variant, View};

pub use transport::{record_stdio, socket, stdio};

#[derive(Clone, Debug, Default)]
pub struct OfflineOptions {
    pub decisions_socket: Option<PathBuf>,
    pub view: View,
    pub theme: Option<String>,
    pub launcher_pins: Option<LauncherPins>,
}

impl OfflineOptions {
    pub fn validate(&self) -> Result<(), anyhow::Error> {
        if let Some(theme) = &self.theme {
            crate::scenario::validate_theme(theme)?;
        }
        crate::scenario::validate_view(&self.view, self.launcher_pins)
    }

    fn variant(&self) -> Variant {
        let pins = self.launcher_pins.or_else(|| self.view.launcher_pins());
        Variant {
            id: "wide".into(),
            size: [1440, 900],
            scale: 1.,
            edge: Edge::Top,
            theme: self.theme.clone(),
            launcher_pins: pins,
            view: (!self.view.is_bar()).then(|| self.view.clone()),
            transform: kylver_protocol::automation::geometry::Transform::Normal,
        }
    }
}

type Response = Result<Value, Code>;

struct History {
    op: Op,
    args: Value,
    result: Reply,
}

pub(crate) struct Session {
    id: String,
    pub(crate) desktop: Desktop,
    dry_run: bool,
    grants: Vec<String>,
    pub(crate) revision: u64,
    audio_revision: u64,
    outputs: HashMap<String, u32>,
    controls: Vec<observe::Binding>,
    scroll_parents: Vec<String>,
    history: HashMap<String, History>,
    pub(crate) images: images::Store,
    decisions: decisions::Client,
}

pub(crate) fn decode(environment: Environment, op: Op, args: &Value) -> Result<Command, Code> {
    let ceiling = match (environment, op) {
        (Environment::Offline, _) => OutcomeStrength::RenderedOffline,
        (Environment::Isolated, Op::InputPerform) => OutcomeStrength::Accepted,
        (Environment::Isolated, _) => OutcomeStrength::Committed,
        (Environment::Live, _) => return Err(Code::Unsupported),
    };
    let request = Request {
        id: 0.into(),
        op,
        args: args.as_object().ok_or(Code::InvalidArgument)?.clone(),
    };
    Ok(request.decode(environment, ceiling)?.command)
}

fn fields<T: Serialize>(value: T) -> Response {
    serde_json::to_value(value).map_err(|_| Code::Internal)
}

fn reply(id: Value, result: Response) -> Reply {
    match result {
        Ok(Value::Object(map)) => Reply::success(id, map),
        Ok(_) => Reply::failure(id, Code::Internal, "invalid response"),
        Err(code) => Reply::failure(id, code, "offline request refused"),
    }
}

fn allowed_grants(requested: Vec<String>, socket: Option<&Path>) -> Vec<String> {
    if requested.is_empty() {
        return vec!["inspect".into()];
    }
    requested
        .into_iter()
        .filter(|s| {
            (socket.is_some() && s == "remote_decisions_api")
                || matches!(
                    s.as_str(),
                    "inspect"
                        | "capture"
                        | "semantic_act"
                        | "foreground_input"
                        | "harness.replay"
                        | "audio.inspect"
                        | "audio.set_muted"
                )
        })
        .collect()
}

impl Session {
    pub(crate) fn for_replay(desktop: Desktop) -> Self {
        Self {
            id: format!("replay-{}", std::process::id()),
            desktop,
            dry_run: false,
            grants: vec!["inspect".into(), "capture".into(), "semantic_act".into()],
            revision: 1,
            audio_revision: 1,
            outputs: HashMap::new(),
            controls: Vec::new(),
            scroll_parents: Vec::new(),
            history: HashMap::new(),
            images: images::Store::default(),
            decisions: decisions::Client::new(None),
        }
    }

    pub(crate) fn resolve_mark_element(
        &self,
        capture_id: &str,
        mark: usize,
    ) -> Result<rune::ElementInfo, Code> {
        let resolved = self.resolve_mark(json!({"capture": capture_id, "mark": mark}))?;
        let target = resolved["ref"].as_str().ok_or(Code::Internal)?;
        self.element(target)
    }

    fn open(hello: HelloRequest, options: &OfflineOptions) -> Result<(Self, Value), Code> {
        if hello.version != VERSION {
            return Err(Code::UnsupportedVersion);
        }
        if hello.journal
            || hello
                .timing
                .is_some_and(|mode| !mode.supports(Environment::Offline))
        {
            return Err(Code::Unsupported);
        }
        options.validate().map_err(|_| Code::InvalidArgument)?;
        let socket = options.decisions_socket.as_deref();
        let grants = allowed_grants(hello.request, socket);
        let desktop = Desktop::new(FixtureProfile::Rich, &options.variant())
            .map_err(|_| Code::Unavailable)?;
        let id = format!("offline-{}", std::process::id());
        let delivery_modes = images::modes(&grants);
        let welcome = fields(Hello {
            version: VERSION,
            session: id.clone(),
            environment: Environment::Offline,
            timing: Timing::Virtual,
            isolation: Isolation::Offline,
            max_outcome_strength: OutcomeStrength::RenderedOffline,
            limits: Limits::default(),
            granted: grants.clone(),
            expires_in_s: 0,
            delivery_modes,
        })?;
        Ok((
            Self {
                id,
                desktop,
                dry_run: hello.dry_run,
                grants,
                revision: 1,
                audio_revision: 1,
                outputs: HashMap::new(),
                controls: Vec::new(),
                scroll_parents: Vec::new(),
                history: HashMap::new(),
                images: images::Store::default(),
                decisions: decisions::Client::new(socket),
            },
            welcome,
        ))
    }

    fn has(&self, capability: &str) -> bool {
        self.grants.iter().any(|s| s == capability)
    }

    fn require(&self, capability: &str) -> Result<(), Code> {
        self.has(capability).then_some(()).ok_or(Code::Denied)
    }

    fn decode(op: Op, args: &mut Value) -> Result<Command, Code> {
        let command = decode(Environment::Offline, op, args);
        args.as_object_mut()
            .ok_or(Code::InvalidArgument)?
            .remove("require_strength");
        command
    }

    fn route(&mut self, op: Op, mut args: Value) -> Result<Value, images::Failure> {
        if matches!(op, Op::UiScreenshot | Op::UiZoom | Op::ImageRead) {
            return self.image(op, args);
        }
        match Self::decode(op, &mut args)? {
            Command::HarnessReplay(request) => {
                self.require("harness.replay")?;
                crate::replay::execute_inline(request, self.dry_run)
            }
            Command::UiWait(wait) => self.wait(wait),
            Command::UiInspect(_) | Command::UiFind(_) | Command::DesktopSnapshot(_) => {
                self.observe(op, args)
            }
            _ => Err(Code::Unsupported),
        }
        .map_err(Into::into)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum DemoFiles {
    None,
    ReadOnly,
    Workspace(Option<DemoCheck>),
}

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum DemoCheck {
    Create,
    Rename,
}

#[derive(Clone, clap::ValueEnum)]
pub enum App {
    Zenity,
    #[value(skip)]
    Executable {
        path: PathBuf,
        args: Vec<std::ffi::OsString>,
        demo_files: DemoFiles,
    },
}

pub enum Host {
    Isolated { clients: u8, apps: Vec<App> },
    Offline(OfflineOptions),
}

enum Connection {
    Waiting(Host, Option<PathBuf>),
    Offline(Box<Session>),
    Isolated(Box<crate::isolated::Isolated>),
}

impl Connection {
    fn dispatch(&mut self, value: Value) -> Reply {
        let id = match &value["id"] {
            id @ Value::Number(_) => id.clone(),
            id @ Value::String(s) if s.len() <= 128 => id.clone(),
            _ => return reply(Value::Null, Err(Code::InvalidArgument)),
        };
        let Ok(request) = Request::deserialize(value) else {
            return reply(id, Err(Code::Unsupported));
        };
        let args = Value::Object(request.args);
        let result = match (&mut *self, request.op) {
            (Self::Waiting(host, record), Op::Hello) => Self::open(host, args, record.as_deref())
                .map(|(connection, welcome)| {
                    *self = connection;
                    welcome
                }),
            (Self::Waiting(..), _) | (_, Op::Hello) => Err(Code::Denied),
            (Self::Offline(session), op @ (Op::UiAct | Op::InputPerform | Op::Sequence)) => {
                return session.mutate(id, op, args);
            }
            (Self::Offline(session), op) => match session.route(op, args) {
                Ok(fields) => Ok(fields),
                Err(error) => return error.reply(id),
            },
            (Self::Isolated(session), op @ (Op::UiScreenshot | Op::ImageRead)) => {
                match session.image(op, args) {
                    Ok(fields) => Ok(fields),
                    Err(error) => return error.reply(id),
                }
            }
            (Self::Isolated(session), op) => session.route(op, args),
        };
        reply(id, result)
    }

    fn open(host: &Host, args: Value, record: Option<&Path>) -> Result<(Self, Value), Code> {
        let environment = match host {
            Host::Isolated { .. } => Environment::Isolated,
            Host::Offline { .. } => Environment::Offline,
        };
        let Command::Hello(request) = decode(environment, Op::Hello, &args)? else {
            return Err(Code::InvalidArgument);
        };
        match host {
            Host::Isolated { clients, apps } => {
                let (session, welcome) =
                    crate::isolated::Isolated::open(request, *clients, apps.clone(), record)?;
                Ok((Self::Isolated(Box::new(session)), welcome))
            }
            Host::Offline(options) => {
                let (session, welcome) = Session::open(request, options)?;
                Ok((Self::Offline(Box::new(session)), welcome))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_clock_rejects_incompatible_hello_before_launching_the_host() {
        let offline = || Host::Offline(OfflineOptions::default());
        let isolated = |apps| Host::Isolated { clients: 2, apps };
        for (host, timing) in [
            (offline(), "hybrid"),
            (offline(), "realtime"),
            (isolated(vec![]), "hybrid"),
            (isolated(vec![App::Zenity]), "virtual"),
        ] {
            let reply = Connection::Waiting(host, None).dispatch(json!({
                "id":1,"op":"hello","version":1,"timing":timing
            }));
            assert_eq!(reply.error.expect("denied timing").code, Code::Unsupported);
        }
    }
}
