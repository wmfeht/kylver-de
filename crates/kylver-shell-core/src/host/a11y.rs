// SPDX-License-Identifier: MIT

use std::sync::Arc;

use calloop::channel::Sender;

use crate::a11y::{NativeA11yBridge, WakeCallback, at_bridge_enabled};

use super::panels::guard_panel_call;
use super::transport::HostTransport;
use super::{HostRuntime, MountedPanel};

pub(super) fn wake_callback(sender: &Sender<()>) -> WakeCallback {
    let tx = sender.clone();
    Arc::new(move || {
        let _ = tx.send(());
    })
}

fn panel_is_protected(panel: &MountedPanel, session_locked: bool) -> bool {
    panel.protected
        || session_locked
        || guard_panel_call(&panel.panel_id, "is_protected", || {
            panel.driver.is_protected()
        })
        .unwrap_or(true)
}

fn panel_is_visible(panel: &MountedPanel) -> bool {
    panel.last_visible == Some(true)
        && guard_panel_call(&panel.panel_id, "is_visible", || panel.driver.is_visible())
            .unwrap_or(false)
}

fn ensure_bridge<'a>(
    panel: &'a mut MountedPanel,
    wake: Option<&Sender<()>>,
) -> Option<&'a mut NativeA11yBridge> {
    if panel.a11y.is_none() && at_bridge_enabled() {
        panel.a11y = wake.and_then(|tx| NativeA11yBridge::new(Some(wake_callback(tx))));
    }
    panel.a11y.as_mut()
}

pub(super) fn sync_panel_a11y(
    panel: &mut MountedPanel,
    session_locked: bool,
    wake: Option<&Sender<()>>,
) {
    if panel_is_protected(panel, session_locked) {
        panel.a11y = None;
        return;
    }
    if !panel_is_visible(panel) {
        if let Some(bridge) = &mut panel.a11y {
            bridge.blank();
        }
        return;
    }
    let Some(tree) = guard_panel_call(&panel.panel_id, "sanitized_a11y_tree", || {
        panel.driver.sanitized_a11y_tree()
    })
    .flatten() else {
        if let Some(bridge) = &mut panel.a11y {
            bridge.blank();
        }
        return;
    };
    let width = panel.logical_size.0.round().max(1.0) as u32;
    let height = panel.logical_size.1.round().max(1.0) as u32;
    if let Some(bridge) = ensure_bridge(panel, wake) {
        bridge.update_tree(tree, width, height);
    }
}

fn dispatch_panel_actions(panel: &mut MountedPanel) {
    let Some(bridge) = &mut panel.a11y else {
        return;
    };
    let actions = bridge.take_actions();
    if actions.is_empty() {
        return;
    }
    let keys = bridge.keys().clone();
    let _ = guard_panel_call(&panel.panel_id, "apply_a11y_action", || {
        for request in actions {
            let _ = panel.driver.apply_a11y_action(request, &keys);
        }
    });
}

fn flush_panel_a11y(panel: &mut MountedPanel, session_locked: bool, wake: Option<&Sender<()>>) {
    if panel_is_protected(panel, session_locked) {
        panel.a11y = None;
        return;
    }
    if !panel_is_visible(panel) {
        if let Some(bridge) = &mut panel.a11y {
            bridge.blank();
        }
        return;
    }
    dispatch_panel_actions(panel);
    if panel.a11y.as_ref().is_some_and(NativeA11yBridge::requested) {
        sync_panel_a11y(panel, session_locked, wake);
    }
}

impl<T: HostTransport> HostRuntime<T> {
    pub(super) fn flush_a11y(&mut self) {
        let session_locked = self.idle_daemon.lock_status().locked;
        let wake = self.a11y_wake.clone();
        for panel in self.panels.values_mut() {
            flush_panel_a11y(panel, session_locked, wake.as_ref());
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use rune::rune_a11y::{Action, ActionRequest, TreeId};
    use rune::{Cx, El, el};

    use crate::panel_runtime::{ComponentPanelDriver, RunePanelComponent};
    use crate::surface::{
        BarEdge, ComponentHost, PanelDriver, ShellComponent, ShellDispatcher, SurfaceContext,
        SurfaceSpec,
    };

    struct BarState;

    fn bar_view(_: &BarState, _: &mut Cx<BarState>) -> El {
        el().children([el()
            .key("panel-btn")
            .role("button")
            .label("Open")
            .w(60.0)
            .h(24.0)])
    }

    struct ProtectedComp;

    impl ShellComponent for ProtectedComp {
        fn spec(&self) -> SurfaceSpec {
            SurfaceSpec::bar("polkit", BarEdge::Top, 32.0)
        }
        fn is_protected(&self) -> bool {
            true
        }
        fn on_context(&mut self, _: &SurfaceContext) {}
        fn view(&self, _: &SurfaceContext, _: &mut Cx<ComponentHost>) -> El {
            el().key("allow-btn")
                .role("button")
                .label("Allow")
                .w(60.0)
                .h(24.0)
        }
    }

    #[test]
    fn hidden_panel_suppresses_tree_and_actions() {
        let spec = SurfaceSpec::bar("test-bar", BarEdge::Top, 32.0);
        let mut driver = RunePanelComponent::new(spec, BarState, bar_view).expect("panel driver");
        let _ = driver
            .step_frame(0.0, &ShellDispatcher::noop())
            .expect("initial frame");

        driver.set_visible(true);
        let visible_tree = driver.sanitized_a11y_tree().expect("visible tree");
        let btn_id = visible_tree
            .keys
            .iter()
            .find(|(_, k)| k.as_str() == "panel-btn")
            .map(|(id, _)| *id)
            .expect("button id");

        driver.set_visible(false);
        assert!(driver.sanitized_a11y_tree().is_none());
        let req = ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: btn_id,
            data: None,
        };
        assert!(!driver.apply_a11y_action(req, &visible_tree.keys));
    }

    #[test]
    fn protected_panel_suppresses_tree_and_actions() {
        let ctx = SurfaceContext::new(
            "polkit",
            std::sync::Arc::new(kylver_services::ServiceHub::offline().snapshot()),
            None,
            (200.0, 40.0),
            1.0,
            true,
        );
        let mut driver =
            ComponentPanelDriver::new(Box::new(ProtectedComp), ctx, ShellDispatcher::noop())
                .expect("protected driver");
        driver.set_visible(true);
        assert!(driver.sanitized_a11y_tree().is_none());
        let mut keys = HashMap::new();
        keys.insert(rune::rune_a11y::NodeId(2), "allow-btn".to_owned());
        let req = ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: rune::rune_a11y::NodeId(2),
            data: None,
        };
        assert!(!driver.apply_a11y_action(req, &keys));
    }
}
