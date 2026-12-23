// SPDX-License-Identifier: MIT

mod bus;
mod tree;

use kylver_protocol::automation::{
    Environment, OutcomeStrength, Request,
    command::{Command, Selector, Subject, Within},
};
use kylver_protocol::ipc::{CompositorSnapshot, SceneTarget};
use serde_json::{Value, json};

use super::{Code, Isolated, Op, Response, images::ApplicationControl, input};

pub(super) use bus::Bus;

struct Query {
    window: String,
    limit: usize,
    selector: Option<(String, String)>,
}

impl Query {
    fn decode(op: Op, args: Value) -> Result<Self, Code> {
        let request = Request {
            id: 0.into(),
            op,
            args: args.as_object().ok_or(Code::InvalidArgument)?.clone(),
        };
        let typed = request.decode(Environment::Isolated, OutcomeStrength::Committed)?;
        match typed.command {
            Command::UiInspect(inspect) => {
                let Subject::Bound { target } = inspect.subject else {
                    return Err(Code::Unsupported);
                };
                if inspect.cursor.is_some() || inspect.depth.is_some() {
                    return Err(Code::Unsupported);
                }
                Ok(Self {
                    window: target,
                    limit: inspect.max_items.unwrap_or(128),
                    selector: None,
                })
            }
            Command::UiFind(find) => {
                let Within::Window { window } = find.within else {
                    return Err(Code::Unsupported);
                };
                let Selector::Named { role, name } = find.selector else {
                    return Err(Code::Unsupported);
                };
                Ok(Self {
                    window,
                    limit: 128,
                    selector: Some((role, name)),
                })
            }
            _ => Err(Code::Unsupported),
        }
    }

    fn response(&self, tree: tree::Tree) -> Response {
        let Some((role, name)) = &self.selector else {
            return Ok(
                json!({"source":"atspi","surface":self.window,"controls":tree.controls,"truncated":tree.truncated}),
            );
        };
        if tree.truncated {
            return Err(Code::Unavailable);
        }
        let mut matches = tree
            .controls
            .iter()
            .filter(|c| &c.role == role && &c.name == name);
        let control = matches.next().ok_or(Code::NotFound)?;
        if matches.next().is_some() {
            return Err(Code::Ambiguous);
        }
        let mut result =
            json!({"source":"atspi","surface":self.window,"role":control.role,"name":control.name});
        if let Some(bounds) = control.bounds_px {
            result["bounds_px"] = json!(bounds);
        }
        Ok(result)
    }
}

fn validate(scene: &CompositorSnapshot, fixtures: &[u64], window: u64) -> Result<(), Code> {
    let target = scene
        .windows
        .iter()
        .find(|w| w.id == window)
        .ok_or(Code::StaleTarget)?;
    if scene
        .windows
        .iter()
        .any(|w| w.id != window && !fixtures.contains(&w.id))
    {
        return Err(Code::Ambiguous);
    }
    if target.stashed
        || scene.overview.as_ref().is_some_and(|o| o.active)
        || scene
            .blocking_modal
            .as_ref()
            .is_some_and(|m| m != &SceneTarget::Window { window_id: window })
    {
        return Err(Code::Blocked);
    }
    Ok(())
}

fn overlay_controls(tree: tree::Tree) -> Result<Vec<ApplicationControl>, Code> {
    if tree.truncated {
        return Err(Code::Unavailable);
    }
    let controls: Vec<_> = tree
        .controls
        .into_iter()
        .filter_map(|node| {
            Some(ApplicationControl {
                bounds_px: node.bounds_px?,
                role: node.role,
                name: node.name,
            })
        })
        .collect();
    if controls.is_empty() {
        return Err(Code::Unavailable);
    }
    Ok(controls)
}

impl Isolated {
    pub(super) fn discover(&mut self, op: Op, args: Value) -> Response {
        self.require("inspect")?;
        let query = Query::decode(op, args)?;
        let window = self.refs.resolve_window(&self.id, &query.window)?;
        let before = self.snapshot()?;
        let (tree, _) = self.inspect_window(&before, window, query.limit)?;
        query.response(tree)
    }

    pub(super) fn window_controls(
        &mut self,
        before: &CompositorSnapshot,
        window: u64,
    ) -> Result<Vec<ApplicationControl>, Code> {
        let (tree, after) = self.inspect_window(before, window, 128)?;
        input::guard(&after, window, Some(before.structural_revision))?;
        overlay_controls(tree)
    }

    fn inspect_window(
        &mut self,
        before: &CompositorSnapshot,
        window: u64,
        limit: usize,
    ) -> Result<(tree::Tree, CompositorSnapshot), Code> {
        let mut fixtures = self.fixtures.clone();
        fixtures.extend(self.apps.iter().map(|app| app.window_id()));
        let group = self.apps.len() > 1;
        let app = self.application(before, window)?;
        if app.window_id() != window {
            return Err(Code::Ambiguous);
        }
        if group {
            fixtures.extend(
                before
                    .windows
                    .iter()
                    .filter(|w| w.modal_parent.is_some())
                    .map(|w| w.id),
            );
        }
        let bus = app.bus.as_ref().ok_or(Code::Unavailable)?;
        validate(before, &fixtures, window)?;
        let tree = bus.inspect(limit)?;
        let after = self.snapshot()?;
        self.application(&after, window)?;
        validate(&after, &fixtures, window)?;
        if before.structural_revision != after.structural_revision
            || before.windows.iter().find(|w| w.id == window)
                != after.windows.iter().find(|w| w.id == window)
        {
            return Err(Code::StaleTarget);
        }
        Ok((tree, after))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_protocol::ipc::WindowSummary;
    use tree::{Control, Tree};

    #[test]
    fn isolated_atspi_bounds_requests_and_rejects_unsupported_options() {
        for limit in [0, 129] {
            assert!(matches!(
                Query::decode(Op::UiInspect, json!({"ref":"window","max_items":limit})),
                Err(Code::InvalidArgument)
            ));
        }
        for extra in [
            json!({"ref":"window","depth":2}),
            json!({"scope":"desktop"}),
            json!({"ref":"window","cursor":1}),
        ] {
            assert!(matches!(
                Query::decode(Op::UiInspect, extra),
                Err(Code::Unsupported)
            ));
        }
        assert_eq!(
            Query::decode(Op::UiInspect, json!({"ref":"window","max_items":1}))
                .expect("valid")
                .limit,
            1
        );
    }

    #[test]
    fn isolated_atspi_find_and_inspect_report_only_available_bounds() {
        let find = Query::decode(
            Op::UiFind,
            json!({"within":{"window":"w1"},"role":"button","name":"Save"}),
        )
        .expect("selector");
        let inspect = Query::decode(Op::UiInspect, json!({"ref":"w1"})).expect("inspection");
        for bounds_px in [None, Some([-4, 3, 50, 23])] {
            let tree = || Tree {
                controls: vec![Control {
                    role: "button".into(),
                    name: "Save".into(),
                    parent: None,
                    bounds_px,
                }],
                truncated: false,
            };
            let list = inspect.response(tree()).expect("controls");
            let found = find.response(tree()).expect("match");
            let expected = bounds_px.map(|bounds| json!(bounds));
            assert_eq!(list["controls"][0].get("bounds_px"), expected.as_ref());
            assert_eq!(found.get("bounds_px"), expected.as_ref());
        }
    }

    #[test]
    fn isolated_atspi_overlays_reject_incomplete_trees_and_skip_missing_geometry() {
        let button = |bounds_px| Control {
            name: "Save".into(),
            role: "button".into(),
            parent: None,
            bounds_px,
        };
        let valid = [40, 25, 70, 22];
        let mut tree = Tree {
            controls: vec![button(None)],
            truncated: false,
        };
        assert!(matches!(overlay_controls(tree), Err(Code::Unavailable)));
        tree = Tree {
            controls: vec![button(Some(valid))],
            truncated: true,
        };
        assert!(matches!(overlay_controls(tree), Err(Code::Unavailable)));
        tree = Tree {
            controls: vec![button(None), button(Some(valid))],
            truncated: false,
        };
        let result = overlay_controls(tree).expect("complete control map");
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].bounds_px, valid);
    }

    #[test]
    fn isolated_atspi_never_picks_a_duplicate_or_partial_match() {
        let find = Query::decode(
            Op::UiFind,
            json!({"within":{"window":"w1"},"role":"button","name":"Connect"}),
        )
        .expect("selector");
        let button = || Control {
            role: "button".into(),
            name: "Connect".into(),
            parent: None,
            bounds_px: None,
        };
        let mut tree = Tree::default();
        assert_eq!(find.response(tree), Err(Code::NotFound));
        tree = Tree {
            controls: vec![button()],
            truncated: true,
        };
        assert_eq!(find.response(tree), Err(Code::Unavailable));
        tree = Tree {
            controls: vec![button(), button()],
            truncated: false,
        };
        assert_eq!(find.response(tree), Err(Code::Ambiguous));
    }

    #[test]
    fn isolated_atspi_allows_fixture_closure_but_rejects_unrecognized_windows() {
        let window = |id| WindowSummary {
            id,
            ..Default::default()
        };
        let mut scene = CompositorSnapshot {
            windows: vec![window(1), window(2), window(3)],
            ..Default::default()
        };
        scene.windows.remove(0);
        assert_eq!(validate(&scene, &[1, 2], 3), Ok(()));
        scene.windows.remove(0);
        assert_eq!(validate(&scene, &[1, 2], 3), Ok(()));
        scene.windows.push(window(4));
        assert_eq!(validate(&scene, &[1, 2], 3), Err(Code::Ambiguous));
    }

    #[test]
    fn isolated_atspi_rechecks_the_selected_window_and_original_fixtures() {
        let window = |id| WindowSummary {
            id,
            ..Default::default()
        };
        let mut scene = CompositorSnapshot {
            windows: vec![window(1), window(2), window(3)],
            ..Default::default()
        };
        assert_eq!(validate(&scene, &[1, 2], 3), Ok(()));
        scene.blocking_modal = Some(SceneTarget::Window { window_id: 3 });
        assert_eq!(validate(&scene, &[1, 2], 3), Ok(()));
        scene.blocking_modal = Some(SceneTarget::Window { window_id: 2 });
        assert_eq!(validate(&scene, &[1, 2], 3), Err(Code::Blocked));
        scene.blocking_modal = None;
        assert_eq!(validate(&scene, &[1, 2], 4), Err(Code::StaleTarget));
        assert_eq!(validate(&scene, &[1, 4], 3), Err(Code::Ambiguous));
        scene.windows[2].stashed = true;
        assert_eq!(validate(&scene, &[1, 2], 3), Err(Code::Blocked));
        scene.windows.push(window(4));
        assert_eq!(validate(&scene, &[1, 2], 3), Err(Code::Ambiguous));
    }
}
