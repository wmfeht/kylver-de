// SPDX-License-Identifier: MIT

use std::collections::{HashMap, VecDeque};
use std::ffi::OsStr;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};

use rune::rune_a11y::{
    Action, ActionData, ActionHandler, ActionRequest, ActivationHandler, DeactivationHandler,
    NodeId, Rect, TreeUpdate,
};

use crate::panel_runtime::CpuPanelRuntime;

mod sanitize;
pub use sanitize::{SanitizedTree, blank_tree, sanitize_runtime_tree, sanitize_tree};

const MAX_PENDING_ACTIONS: usize = 128;

pub type WakeCallback = Arc<dyn Fn() + Send + Sync>;

#[must_use]
pub fn at_bridge_enabled() -> bool {
    at_bridge_enabled_for(std::env::var_os("NO_AT_BRIDGE").as_deref())
}

#[must_use]
pub(crate) fn at_bridge_enabled_for(value: Option<&OsStr>) -> bool {
    value != Some(OsStr::new("1"))
}

#[must_use]
pub const fn is_safe_action(action: Action) -> bool {
    matches!(
        action,
        Action::Click | Action::Increment | Action::Decrement | Action::SetValue
    )
}

#[must_use]
pub fn is_safe_request(request: &ActionRequest) -> bool {
    match (request.action, &request.data) {
        (Action::Click | Action::Increment | Action::Decrement, None) => true,
        (Action::SetValue, Some(ActionData::NumericValue(value))) => value.is_finite(),
        _ => false,
    }
}

pub fn dispatch_action<S: 'static>(
    runtime: &mut CpuPanelRuntime<S>,
    request: ActionRequest,
    keys: &HashMap<NodeId, String>,
) -> bool {
    if !is_safe_request(&request) {
        return false;
    }
    let Some(key) = keys.get(&request.target_node) else {
        return false;
    };
    let handled = runtime
        .runtime_mut()
        .accessibility_action(key, request.action, request.data);
    if handled {
        runtime.mark_dirty();
    }
    handled
}

#[cfg(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android")
))]
mod bridge {
    use rune::rune_a11y::linux::Adapter;

    use super::*;

    struct Shared {
        pending_activation: Arc<AtomicBool>,
        pending_actions: Arc<Mutex<VecDeque<ActionRequest>>>,
        wake: Option<WakeCallback>,
    }

    impl Shared {
        fn new(wake: Option<WakeCallback>) -> Self {
            Self {
                pending_activation: Arc::new(AtomicBool::new(false)),
                pending_actions: Arc::new(Mutex::new(VecDeque::new())),
                wake,
            }
        }
    }

    struct Activate(Arc<AtomicBool>, Option<WakeCallback>);

    impl ActivationHandler for Activate {
        fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
            self.0.store(true, Ordering::Relaxed);
            if let Some(wake) = &self.1 {
                wake();
            }
            None
        }
    }

    struct QueueActions(Arc<Mutex<VecDeque<ActionRequest>>>, Option<WakeCallback>);

    impl ActionHandler for QueueActions {
        fn do_action(&mut self, request: ActionRequest) {
            if !is_safe_request(&request) {
                return;
            }
            if let Ok(mut queue) = self.0.lock()
                && queue.len() < MAX_PENDING_ACTIONS
            {
                queue.push_back(request);
                drop(queue);
                if let Some(wake) = &self.1 {
                    wake();
                }
            }
        }
    }

    struct Deactivate(Arc<AtomicBool>, Arc<Mutex<VecDeque<ActionRequest>>>);

    impl DeactivationHandler for Deactivate {
        fn deactivate_accessibility(&mut self) {
            self.0.store(false, Ordering::Relaxed);
            if let Ok(mut queue) = self.1.lock() {
                queue.clear();
            }
        }
    }

    pub struct NativeA11yBridge {
        adapter: Adapter,
        shared: Shared,
        keys: HashMap<NodeId, String>,
        blanked: bool,
    }

    impl NativeA11yBridge {
        #[must_use]
        pub fn new(wake: Option<WakeCallback>) -> Option<Self> {
            at_bridge_enabled().then(|| Self::build(wake))
        }

        pub(super) fn build(wake: Option<WakeCallback>) -> Self {
            let shared = Shared::new(wake);
            let adapter = Adapter::new(
                Activate(Arc::clone(&shared.pending_activation), shared.wake.clone()),
                QueueActions(Arc::clone(&shared.pending_actions), shared.wake.clone()),
                Deactivate(
                    Arc::clone(&shared.pending_activation),
                    Arc::clone(&shared.pending_actions),
                ),
            );
            Self {
                adapter,
                shared,
                keys: HashMap::new(),
                blanked: false,
            }
        }

        #[must_use]
        pub fn requested(&self) -> bool {
            self.shared
                .pending_activation
                .swap(false, Ordering::Relaxed)
        }

        #[must_use]
        pub fn keys(&self) -> &HashMap<NodeId, String> {
            &self.keys
        }

        pub fn take_actions(&mut self) -> Vec<ActionRequest> {
            let Ok(mut queue) = self.shared.pending_actions.lock() else {
                return Vec::new();
            };
            queue.drain(..).collect()
        }

        pub fn update_tree(&mut self, sanitized: SanitizedTree, width: u32, height: u32) {
            let rect = Rect::new(0.0, 0.0, f64::from(width), f64::from(height));
            self.adapter.set_root_window_bounds(rect, rect);
            self.adapter.update_window_focus_state(sanitized.focused);
            let pending = Arc::clone(&self.shared.pending_activation);
            let keys = &mut self.keys;
            let blanked = &mut self.blanked;
            self.adapter.update_if_active(|| {
                pending.store(false, Ordering::Relaxed);
                *keys = sanitized.keys;
                *blanked = false;
                sanitized.tree
            });
        }

        pub fn update<S: 'static>(&mut self, runtime: &rune::Runtime<S>, width: u32, height: u32) {
            self.update_tree(sanitize_runtime_tree(runtime), width, height);
        }

        pub fn blank(&mut self) {
            self.keys.clear();
            let _ = self.take_actions();
            if self.blanked {
                return;
            }
            let pending = Arc::clone(&self.shared.pending_activation);
            let blanked = &mut self.blanked;
            self.adapter.update_if_active(|| {
                pending.store(false, Ordering::Relaxed);
                *blanked = true;
                blank_tree()
            });
        }

        pub fn dispatch_pending<S: 'static>(&mut self, runtime: &mut CpuPanelRuntime<S>) -> bool {
            let actions = self.take_actions();
            let mut handled = false;
            for request in actions {
                handled |= dispatch_action(runtime, request, &self.keys);
            }
            handled
        }
    }
}

#[cfg(not(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android")
)))]
mod bridge {
    use super::*;

    pub struct NativeA11yBridge {
        keys: HashMap<NodeId, String>,
    }

    impl NativeA11yBridge {
        #[must_use]
        pub fn new(_wake: Option<WakeCallback>) -> Option<Self> {
            None
        }

        #[must_use]
        pub fn requested(&self) -> bool {
            false
        }

        #[must_use]
        pub fn keys(&self) -> &HashMap<NodeId, String> {
            &self.keys
        }

        pub fn take_actions(&mut self) -> Vec<ActionRequest> {
            Vec::new()
        }

        pub fn update_tree(&mut self, _sanitized: SanitizedTree, _width: u32, _height: u32) {}

        pub fn update<S: 'static>(
            &mut self,
            _runtime: &rune::Runtime<S>,
            _width: u32,
            _height: u32,
        ) {
        }

        pub fn blank(&mut self) {}

        pub fn dispatch_pending<S: 'static>(&mut self, _runtime: &mut CpuPanelRuntime<S>) -> bool {
            false
        }
    }
}

pub use bridge::NativeA11yBridge;

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use kylver_protocol::shm_ring::PanelGlassSpec;
    use rune::rune_a11y::{Node, Role, TreeId, TreeInfo, UpdateKind};
    use rune::{Cx, El, el};

    use super::*;

    #[test]
    fn no_at_bridge_env_disables_bridge_creation() {
        assert!(!at_bridge_enabled_for(Some(OsStr::new("1"))));
        assert!(at_bridge_enabled_for(Some(OsStr::new("0"))));
        assert!(at_bridge_enabled_for(None));
        if !at_bridge_enabled() {
            assert!(NativeA11yBridge::new(None).is_none());
        }
    }

    #[test]
    fn password_and_secure_nodes_are_redacted_without_hiding_siblings() {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(2), NodeId(3), NodeId(5)]);

        let mut button = Node::new(Role::Button);
        button.set_label("Save");
        button.set_author_id("save-btn");
        button.add_action(Action::Click);

        let mut password = Node::new(Role::PasswordInput);
        password.set_label("Password");
        password.set_value("hunter2");
        password.set_author_id("pw-field");
        password.add_action(Action::SetValue);
        password.set_children(vec![NodeId(4)]);

        let mut pw_run = Node::new(Role::TextRun);
        pw_run.set_value("hunter2");

        let mut secure = Node::new(Role::TextInput);
        secure.set_label("Secret Token");
        secure.set_value("tok_live_123");
        secure.set_author_id("tok-field");
        secure.add_action(Action::SetValue);
        secure.set_children(vec![NodeId(6)]);

        let mut secure_run = Node::new(Role::TextRun);
        secure_run.set_value("tok_live_123");

        let tree = TreeUpdate {
            nodes: vec![
                (NodeId(1), root),
                (NodeId(2), button),
                (NodeId(3), password),
                (NodeId(4), pw_run),
                (NodeId(5), secure),
                (NodeId(6), secure_run),
            ],
            tree: Some(TreeInfo::new(NodeId(1))),
            tree_id: TreeId::ROOT,
            focus: NodeId(4),
            kind: UpdateKind::Full,
        };

        let sanitized = sanitize_tree(tree, |id| id == NodeId(5));
        assert_eq!(sanitized.tree.focus, NodeId(3));
        assert_eq!(
            sanitized.keys.get(&NodeId(2)).map(String::as_str),
            Some("save-btn")
        );
        assert_eq!(sanitized.keys.len(), 1);

        let by_id: HashMap<NodeId, &Node> = sanitized
            .tree
            .nodes
            .iter()
            .map(|(id, n)| (*id, n))
            .collect();
        assert!(!by_id.contains_key(&NodeId(4)) && !by_id.contains_key(&NodeId(6)));
        assert_eq!(by_id[&NodeId(2)].label(), Some("Save"));
        assert!(by_id[&NodeId(2)].supports_action(Action::Click));

        let pw_node = by_id[&NodeId(3)];
        assert_eq!(
            (pw_node.role(), pw_node.label(), pw_node.value()),
            (Role::PasswordInput, Some("Password"), None)
        );
        assert!(pw_node.children().is_empty() && !pw_node.supports_action(Action::SetValue));

        let sec_node = by_id[&NodeId(5)];
        assert_eq!((sec_node.label(), sec_node.value()), (None, None));
        assert!(sec_node.children().is_empty() && !sec_node.supports_action(Action::SetValue));
    }

    #[test]
    fn blank_tree_exposes_only_an_empty_window_node() {
        let blank = blank_tree();
        assert_eq!(blank.focus, NodeId(1));
        assert_eq!(blank.nodes, vec![(NodeId(1), Node::new(Role::Window))]);
        let root = &blank.nodes[0].1;
        assert!(root.label().is_none() && root.value().is_none() && root.children().is_empty());
    }

    #[test]
    fn safe_request_filter_rejects_non_finite_and_unsupported_actions() {
        let req = |action, data| ActionRequest {
            action,
            target_tree: TreeId::ROOT,
            target_node: NodeId(2),
            data,
        };
        for safe in [
            req(Action::Click, None),
            req(Action::Increment, None),
            req(Action::Decrement, None),
            req(Action::SetValue, Some(ActionData::NumericValue(42.5))),
        ] {
            assert!(is_safe_request(&safe), "expected safe: {safe:?}");
        }
        for unsafe_req in [
            req(Action::Click, Some(ActionData::NumericValue(1.0))),
            req(Action::Click, Some(ActionData::Value("x".into()))),
            req(Action::Increment, Some(ActionData::NumericValue(1.0))),
            req(Action::Decrement, Some(ActionData::NumericValue(1.0))),
            req(Action::SetValue, None),
            req(Action::SetValue, Some(ActionData::Value("42".into()))),
            req(Action::SetValue, Some(ActionData::NumericValue(f64::NAN))),
            req(
                Action::SetValue,
                Some(ActionData::NumericValue(f64::INFINITY)),
            ),
            req(
                Action::SetValue,
                Some(ActionData::NumericValue(f64::NEG_INFINITY)),
            ),
            req(Action::Focus, None),
            req(Action::CustomAction, None),
        ] {
            assert!(
                !is_safe_request(&unsafe_req),
                "expected rejected: {unsafe_req:?}"
            );
        }
    }

    #[cfg(all(
        unix,
        not(target_os = "macos"),
        not(target_os = "ios"),
        not(target_os = "android")
    ))]
    #[test]
    fn blank_does_not_wake_when_adapter_is_inactive() {
        use std::sync::atomic::AtomicUsize;

        let wakes = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&wakes);
        let mut bridge = NativeA11yBridge::build(Some(Arc::new(move || {
            counter.fetch_add(1, Ordering::Relaxed);
        })));
        bridge.blank();
        bridge.blank();
        assert_eq!(wakes.load(Ordering::Relaxed), 0);
    }

    struct ControlsState {
        clicks: Rc<RefCell<u32>>,
        value: Rc<RefCell<f64>>,
    }

    fn controls_view(state: &ControlsState, _cx: &mut Cx<ControlsState>) -> El {
        let clicks = Rc::clone(&state.clicks);
        let value = Rc::clone(&state.value);
        let value_step = Rc::clone(&state.value);
        let value_cur = *state.value.borrow();
        el().children([
            el().key("apply-btn")
                .role("button")
                .label("Apply")
                .w(80.0)
                .h(32.0)
                .on_press(move |_: &mut ControlsState| {
                    *clicks.borrow_mut() += 1;
                }),
            el().key("vol-slider")
                .role("slider")
                .label("Volume")
                .range_value(value_cur, 0.0, 100.0)
                .range_step(5.0)
                .on_step(move |_: &mut ControlsState, delta, _| {
                    let mut v = value_step.borrow_mut();
                    *v = (*v + f64::from(delta) * 5.0).clamp(0.0, 100.0);
                })
                .on_set_value(move |_: &mut ControlsState, next, _| {
                    *value.borrow_mut() = next.clamp(0.0, 100.0);
                })
                .w(120.0)
                .h(24.0),
        ])
    }

    fn send_and_step(
        runtime: &mut CpuPanelRuntime<ControlsState>,
        keys: &HashMap<NodeId, String>,
        request: ActionRequest,
    ) {
        assert!(dispatch_action(runtime, request, keys));
        let _ = runtime
            .step_frame(0.016, PanelGlassSpec::default())
            .expect("action frame");
    }

    #[test]
    fn dispatch_action_forwards_button_clicks_and_slider_changes() {
        let clicks = Rc::new(RefCell::new(0));
        let value = Rc::new(RefCell::new(20.0));
        let state = ControlsState {
            clicks: Rc::clone(&clicks),
            value: Rc::clone(&value),
        };
        let mut runtime =
            CpuPanelRuntime::new("a11y-test", state, controls_view, (240.0, 120.0), 1.0)
                .expect("runtime");
        let _ = runtime
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("frame");

        let sanitized = sanitize_runtime_tree(runtime.runtime());
        let id_for = |name: &str| {
            sanitized
                .keys
                .iter()
                .find(|(_, k)| k.as_str() == name)
                .map(|(id, _)| *id)
                .expect("control id")
        };
        let req = |target_node, action, data| ActionRequest {
            action,
            target_tree: TreeId::ROOT,
            target_node,
            data,
        };
        let (btn_id, slider_id) = (id_for("apply-btn"), id_for("vol-slider"));

        send_and_step(
            &mut runtime,
            &sanitized.keys,
            req(btn_id, Action::Click, None),
        );
        assert_eq!(*clicks.borrow(), 1);
        send_and_step(
            &mut runtime,
            &sanitized.keys,
            req(
                slider_id,
                Action::SetValue,
                Some(ActionData::NumericValue(65.0)),
            ),
        );
        assert_eq!(*value.borrow(), 65.0);
        send_and_step(
            &mut runtime,
            &sanitized.keys,
            req(slider_id, Action::Increment, None),
        );
        assert_eq!(*value.borrow(), 70.0);
        send_and_step(
            &mut runtime,
            &sanitized.keys,
            req(slider_id, Action::Decrement, None),
        );
        assert_eq!(*value.borrow(), 65.0);
    }
}
