// SPDX-License-Identifier: MIT

use std::hash::{BuildHasher, RandomState};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use kylver_protocol::automation::{
    Capability, Environment, ErrorCode, Limits, OutcomeStrength, Reply, Request,
    command::{Command, Cursor, Inspect, Predicate, Scope, Selector, Subject, Wait, Within},
};
use kylver_protocol::ipc::broker::{
    TrustedExecutable,
    panel::{MAX_DEPTH, PanelTree},
    scene::{HANDSHAKE, InspectPanel, PanelScene},
};

use crate::grants::{Access, Caller, Cancellation, Target};
use crate::references::{Delivery, References};
use crate::scene::SceneWatch;

mod observation;
#[cfg(test)]
mod tests;

pub struct PanelInspection {
    watch: SceneWatch,
    scene: PanelScene,
    tree: PanelTree,
    surface: String,
    frame_id: u64,
    cursor: Cursor,
    snapshot: Option<Cursor>,
    continuation: Option<Page>,
    grant: Option<Arc<()>>,
}

#[derive(Clone, Copy)]
struct Page {
    cursor: Cursor,
    offset: usize,
    depth: u8,
    include_non_actionable: bool,
}

enum Selection {
    Snapshot {
        unchanged: bool,
    },
    Controls {
        indices: Vec<usize>,
        next: Option<Page>,
    },
    Found(usize),
    Stable(u64),
}

impl Selection {
    fn indices(&self) -> &[usize] {
        match self {
            Self::Controls { indices, .. } => indices,
            Self::Found(index) => std::slice::from_ref(index),
            _ => &[],
        }
    }
}

impl PanelInspection {
    pub async fn open(
        socket: &Path,
        compositor: TrustedExecutable,
        scope: InspectPanel,
        shell_generation: u64,
        deadline: Instant,
    ) -> Option<Self> {
        if shell_generation == 0 {
            return None;
        }
        let handshake = deadline.min(Instant::now() + HANDSHAKE);
        let (watch, tree) = SceneWatch::observe(socket, compositor, scope, deadline).await?;
        let panel = Self::new(scope, shell_generation, watch, tree).ok()?;
        (panel.watch.current().is_some() && Instant::now() < handshake).then_some(panel)
    }

    pub fn new(
        scope: InspectPanel,
        shell_generation: u64,
        watch: SceneWatch,
        tree: PanelTree,
    ) -> Result<Self, ErrorCode> {
        let scene = *watch.current().ok_or(ErrorCode::Revoked)?;
        if scene.scope != scope
            || shell_generation == 0
            || scene.shell_generation != shell_generation
        {
            return Err(ErrorCode::Denied);
        }
        tree.validate(&scene)?;
        let namespace = RandomState::new();
        Ok(Self {
            watch,
            scene,
            tree,
            surface: format!("s{:016x}", namespace.hash_one(0u8)),
            frame_id: namespace.hash_one(1u8) >> 11,
            cursor: Cursor(namespace.hash_one(2u8) >> 12),
            snapshot: None,
            continuation: None,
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
            generation: self.scene.shell_generation,
        }
    }

    #[cfg(debug_assertions)]
    pub(crate) fn current(&self) -> bool {
        self.watch.current().is_some()
    }

    fn check_watch(&self, refs: &mut References) -> Result<(), ErrorCode> {
        if self.watch.current().is_none() {
            refs.invalidate(&self.access().target);
            return Err(ErrorCode::Revoked);
        }
        Ok(())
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
        self.check_watch(refs)?;
        let grant = self
            .grant
            .get_or_insert_with(|| Arc::clone(permit.identity()));
        if !Arc::ptr_eq(grant, permit.identity()) {
            refs.invalidate(&access.target);
            return Err(ErrorCode::Denied);
        }
        let cancellation = permit.cancellation().clone();
        let selection = self.select(request.command, &cancellation).await;
        let snapshots = selection
            .as_ref()
            .map(|s| self.snapshots(s.indices()))
            .unwrap_or_default();
        self.check_watch(refs)?;
        let delivery = Delivery {
            caller,
            access: &access,
            permit,
            now: Instant::now(),
        };
        let targets = refs.bind_batch(delivery, snapshots)?;
        let result = selection.and_then(|selected| self.reply(request.id, selected, targets));
        self.check_watch(refs)?;
        if cancellation.cancelled(Instant::now()) {
            refs.invalidate(&access.target);
            return Err(ErrorCode::Revoked);
        }
        result
    }

    async fn select(
        &mut self,
        command: Command,
        cancellation: &Cancellation,
    ) -> Result<Selection, ErrorCode> {
        match command {
            Command::DesktopSnapshot(query) => {
                self.require_scope(query.scope.as_ref())?;
                if query.changes_since.is_some() && query.changes_since != self.snapshot {
                    return Err(ErrorCode::CursorExpired);
                }
                Ok(Selection::Snapshot {
                    unchanged: query.changes_since.is_some(),
                })
            }
            Command::UiInspect(query) => self.inspect(query),
            Command::UiFind(query) => {
                let Within::Surface { surface } = query.within else {
                    return Err(ErrorCode::Denied);
                };
                self.require_surface(&surface)?;
                let Selector::Named { role, name } = query.selector else {
                    return Err(ErrorCode::Unsupported);
                };
                let mut matches = self
                    .tree
                    .nodes
                    .iter()
                    .enumerate()
                    .filter(|(_, node)| node.role == role && node.name.as_ref() == Some(&name));
                let (index, _) = matches.next().ok_or(ErrorCode::NotFound)?;
                if matches.next().is_some() {
                    return Err(ErrorCode::Ambiguous);
                }
                Ok(Selection::Found(index))
            }
            Command::UiWait(Wait {
                until: Some(Predicate::Surface { surface, stable_ms }),
                timeout_ms,
                request_id: None,
            }) => {
                self.require_surface(&surface)?;
                let timeout = timeout_ms.unwrap_or(Limits::default().max_wait_ms);
                self.watch
                    .wait_stable(
                        Duration::from_millis(stable_ms),
                        Duration::from_millis(timeout),
                        cancellation,
                    )
                    .await?;
                Ok(Selection::Stable(stable_ms))
            }
            _ => Err(ErrorCode::Unsupported),
        }
    }

    fn require_scope(&self, scope: Option<&Scope>) -> Result<(), ErrorCode> {
        let Some(Scope::Surface(surface)) = scope else {
            return Err(ErrorCode::Denied);
        };
        self.require_surface(surface)
    }

    fn require_surface(&self, surface: &str) -> Result<(), ErrorCode> {
        if surface != self.surface {
            return Err(ErrorCode::Denied);
        }
        Ok(())
    }

    fn inspect(&self, query: Inspect) -> Result<Selection, ErrorCode> {
        let Subject::Scope { scope } = query.subject else {
            return Err(ErrorCode::Denied);
        };
        self.require_scope(Some(&scope))?;
        let depth = query.depth.unwrap_or(MAX_DEPTH);
        if depth > MAX_DEPTH {
            return Err(ErrorCode::InvalidArgument);
        }
        let include_non_actionable = query.include_non_actionable;
        let offset = match query.cursor {
            None => 0,
            Some(cursor) => {
                self.continuation
                    .filter(|p| {
                        p.cursor == cursor
                            && p.depth == depth
                            && p.include_non_actionable == include_non_actionable
                    })
                    .ok_or(ErrorCode::CursorExpired)?
                    .offset
            }
        };
        let limit = query.max_items.unwrap_or(64);
        let mut matches = self
            .tree
            .nodes
            .iter()
            .enumerate()
            .skip(offset)
            .filter(|(_, n)| n.depth <= depth && (include_non_actionable || !n.actions.is_empty()))
            .map(|(index, _)| index);
        let indices = matches.by_ref().take(limit).collect();
        let next = matches.next().map(|offset| Page {
            cursor: Cursor(self.cursor.0 + 1),
            offset,
            depth,
            include_non_actionable,
        });
        Ok(Selection::Controls { indices, next })
    }
}
