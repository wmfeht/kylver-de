// SPDX-License-Identifier: MIT

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use kylver_luau::{
    ActionRef, ExtensionManager, HostBridge, HostResult, ModalCtx, ServiceDomain, UiCommand,
    ViewNode,
};
use serde_json::{Value, json};

#[derive(Default)]
struct PortalMockState {
    queue: VecDeque<Value>,
    calls: Vec<(ServiceDomain, String, Value)>,
    ui_commands: Vec<UiCommand>,
}

#[derive(Default)]
struct PortalMockBridge {
    state: Mutex<PortalMockState>,
}

impl PortalMockBridge {
    fn lock_state(&self) -> std::sync::MutexGuard<'_, PortalMockState> {
        self.state.lock().expect("lock portal mock state")
    }

    fn push_request(&self, req: Value) {
        self.lock_state().queue.push_back(req);
    }

    fn clear_calls(&self) {
        let mut s = self.lock_state();
        s.calls.clear();
        s.ui_commands.clear();
    }
}

impl PortalMockState {
    fn remove_request(&mut self, id: Option<&str>) -> Value {
        if let Some(id) = id
            && let Some(pos) = self
                .queue
                .iter()
                .position(|r| r["request_id"].as_str() == Some(id))
        {
            self.queue.remove(pos);
            return Value::Bool(true);
        }
        Value::Bool(false)
    }

    fn dispatch(&mut self, domain: ServiceDomain, method: &str, params: &Value) -> Value {
        self.calls.push((domain, method.to_owned(), params.clone()));
        if domain != ServiceDomain::Portal {
            return json!({ "ok": true });
        }

        match method {
            "active" => self.queue.front().cloned().unwrap_or(Value::Null),
            "snapshot" | "state" | "status" => json!({
                "active": self.queue.front().cloned(),
                "queue_len": self.queue.len(),
            }),
            "confirm" => {
                let req_id = params
                    .as_array()
                    .and_then(|a| a.first())
                    .and_then(Value::as_str);
                self.remove_request(req_id)
            }
            "cancel" => {
                let req_id = params.as_str().map(str::to_owned).or_else(|| {
                    self.queue
                        .front()
                        .and_then(|r| r["request_id"].as_str())
                        .map(str::to_owned)
                });
                self.remove_request(req_id.as_deref())
            }
            _ => Value::Null,
        }
    }
}

impl HostBridge for PortalMockBridge {
    fn ui_command(&self, _ext_id: &str, command: UiCommand) -> HostResult<Value> {
        self.lock_state().ui_commands.push(command);
        Ok(json!({ "ok": true }))
    }

    fn service_call(
        &self,
        _ext_id: &str,
        domain: ServiceDomain,
        method: &str,
        params: Value,
    ) -> HostResult<Value> {
        Ok(self.lock_state().dispatch(domain, method, &params))
    }
}

fn bundled_extensions_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions")
}

fn load_manager(bridge: Arc<PortalMockBridge>) -> ExtensionManager {
    let mut mgr = ExtensionManager::with_dirs(bridge, Some(bundled_extensions_dir()), None);
    let errs = mgr.discover_and_load();
    assert!(
        errs.is_empty(),
        "bundled extensions must load cleanly: {errs:?}"
    );
    mgr
}

fn default_modal_ctx() -> ModalCtx {
    ModalCtx {
        monitor_name: "DP-1".to_owned(),
        monitor_width: 1920,
        monitor_height: 1080,
        scale: 1.0,
        font_scale: 1.0,
        corner_radius: 10.0,
        reduce_motion: false,
        is_light: false,
        args: json!({}),
        open_generation: 1,
        ..ModalCtx::default()
    }
}

fn find_node_by_key<'a>(node: &'a ViewNode, target_key: &str) -> Option<&'a ViewNode> {
    let key = match node {
        ViewNode::Row { props, .. }
        | ViewNode::Col { props, .. }
        | ViewNode::Stack { props, .. }
        | ViewNode::Scroll { props, .. }
        | ViewNode::Grid { props, .. }
        | ViewNode::Box { props, .. }
        | ViewNode::Text { props, .. }
        | ViewNode::Button { props, .. }
        | ViewNode::Toggle { props, .. }
        | ViewNode::Segmented { props, .. }
        | ViewNode::Image { props, .. }
        | ViewNode::Icon { props, .. } => props.events.key.as_deref(),
        _ => None,
    };
    if key == Some(target_key) {
        return Some(node);
    }
    match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for c in children {
                if let Some(found) = find_node_by_key(c, target_key) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

enum Sources {
    Monitors,
    Windows,
    Both,
}

fn sample_request(
    request_id: &str,
    sources: Sources,
    multiple: bool,
    allow_persist: bool,
) -> Value {
    json!({
        "request_id": request_id,
        "app_id": "com.obsproject.Studio",
        "allow_monitors": matches!(sources, Sources::Monitors | Sources::Both),
        "allow_windows": matches!(sources, Sources::Windows | Sources::Both),
        "multiple": multiple,
        "allow_persist": allow_persist,
        "cursor_mode": 2,
        "candidates": [
            {
                "id": "mon:DP-1",
                "kind": "monitor",
                "title": "DP-1",
                "subtitle": "Studio Display",
                "width": 2560,
                "height": 1440,
                "thumbnail_path": "/run/user/1000/kylver-portal-thumbs/dp1.png"
            },
            {
                "id": "mon:HDMI-A-1",
                "kind": "monitor",
                "title": "HDMI-A-1",
                "subtitle": "Side Monitor",
                "width": 1920,
                "height": 1080,
                "thumbnail_path": null
            },
            {
                "id": "win:101",
                "kind": "window",
                "title": "Kylver Architecture Docs",
                "subtitle": "Firefox",
                "app_id": "firefox",
                "width": 1400,
                "height": 900,
                "thumbnail_path": "/run/user/1000/kylver-portal-thumbs/win101.png"
            }
        ]
    })
}

#[track_caller]
fn press_key(mgr: &mut ExtensionManager, key: &str) {
    assert!(
        mgr.on_modal_key("kylver.portal-picker", json!({ "key": key })),
        "picker must handle {key}"
    );
}

fn assert_window_cards(tree: &ViewNode) {
    assert!(find_node_by_key(tree, "portal-card:win:101").is_some());
    assert!(find_node_by_key(tree, "portal-card:mon:DP-1").is_none());
}

fn assert_picker_spec(mgr: &ExtensionManager) {
    assert_eq!(
        mgr.resolve_modal_id("portal-picker").as_deref(),
        Some("kylver.portal-picker")
    );
    let spec = mgr
        .modal_spec("kylver.portal-picker")
        .expect("portal-picker modal spec");
    assert_eq!(spec.width, Some(560.0));
    assert!(!spec.dismiss_on_escape);
    assert!(spec.dismiss_on_outside_click);
}

#[test]
fn portal_picker_single_select_keyboard_nav_thumbnails_and_persist_payload() {
    let bridge = Arc::new(PortalMockBridge::default());
    bridge.push_request(sample_request("req-single", Sources::Both, false, true));
    let mut mgr = load_manager(Arc::clone(&bridge));
    assert_picker_spec(&mgr);
    let ctx = default_modal_ctx();
    let _ = mgr
        .on_modal_open("kylver.portal-picker", json!({}), &ctx)
        .expect("on_modal_open");

    let tree = mgr
        .render_modal("kylver.portal-picker", &ctx)
        .expect("render_modal");
    // Both tabs allowed -> segmented tab control visible
    assert!(find_node_by_key(&tree, "portal-source-tabs").is_some());
    // Persist toggle visible when allow_persist == true
    assert!(find_node_by_key(&tree, "portal-persist-toggle").is_some());
    // Thumbnail Image node rendered for DP-1, fallback box for HDMI-A-1
    let thumb = find_node_by_key(&tree, "portal-thumb-img:mon:DP-1")
        .expect("expected Image node for DP-1 thumbnail");
    assert!(matches!(
        thumb,
        ViewNode::Image { source, .. } if source == "/run/user/1000/kylver-portal-thumbs/dp1.png"
    ));
    assert!(find_node_by_key(&tree, "portal-thumb-fallback:mon:HDMI-A-1").is_some());

    // Share button disabled until at least 1 source is selected; Enter does nothing yet.
    let share_btn = find_node_by_key(&tree, "portal-share-btn").expect("share button");
    assert!(matches!(share_btn, ViewNode::Button { disabled: true, .. }));
    press_key(&mut mgr, "Enter");
    assert!(
        !bridge
            .lock_state()
            .calls
            .iter()
            .any(|(_, m, _)| m == "confirm"),
        "Enter must not confirm before a source is selected"
    );

    // ArrowRight moves focus to second monitor (HDMI-A-1), Space selects it.
    press_key(&mut mgr, "ArrowRight");
    press_key(&mut mgr, "Space");

    // Toggle "Remember this selection" ON.
    mgr.on_action(
        "kylver.portal-picker",
        "toggle_persist",
        json!({ "checked": true }),
    )
    .expect("toggle_persist");

    // Enter confirms with selected_ids = ["mon:HDMI-A-1"] and persist = true.
    press_key(&mut mgr, "Enter");
    let s = bridge.lock_state();
    assert!(
        s.calls.iter().any(|(dom, method, params)| {
            *dom == ServiceDomain::Portal
                && method == "confirm"
                && *params == json!(["req-single", ["mon:HDMI-A-1"], true])
        }),
        "expected portal.confirm(['req-single', ['mon:HDMI-A-1'], true]), calls={:?}",
        s.calls
    );
}

#[test]
fn portal_picker_single_select_rejects_hidden_and_stale_card_actions() {
    let bridge = Arc::new(PortalMockBridge::default());
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();
    let id = "kylver.portal-picker";
    let request = sample_request("req-tabs", Sources::Both, false, false);
    mgr.on_modal_open(id, request, &ctx).expect("open");
    press_key(&mut mgr, "Space");
    press_key(&mut mgr, "Tab");
    let tree = mgr.render_modal(id, &ctx).expect("windows tab");
    assert_window_cards(&tree);
    assert!(matches!(
        find_node_by_key(&tree, "portal-share-btn"),
        Some(ViewNode::Button { disabled: true, .. })
    ));

    // A queued click or double-click from the previous tab must not restore its selection.
    for action in ["select_candidate", "confirm_candidate"] {
        mgr.on_action(
            id,
            action,
            json!({"request_id": "req-tabs", "id": "mon:DP-1"}),
        )
        .expect("deliver stale action");
        press_key(&mut mgr, "Enter");
    }
    press_key(&mut mgr, "Space");
    mgr.on_action(id, "confirm", json!({})).expect("share");
    let state = bridge.lock_state();
    let confirmations: Vec<_> = state
        .calls
        .iter()
        .filter(|(domain, method, _)| *domain == ServiceDomain::Portal && method == "confirm")
        .map(|(_, _, params)| params)
        .collect();
    assert_eq!(confirmations, [&json!(["req-tabs", ["win:101"], false])]);
}

#[test]
fn portal_picker_queued_card_actions_cannot_approve_the_next_request() {
    let bridge = Arc::new(PortalMockBridge::default());
    for id in ["first", "next"] {
        bridge.push_request(sample_request(id, Sources::Both, false, false));
    }
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();
    let id = "kylver.portal-picker";
    mgr.on_modal_open(id, json!({}), &ctx).expect("open");
    let first = mgr.render_modal(id, &ctx).expect("first request");
    let [click, double_click] = monitor_actions(&first);
    press_key(&mut mgr, "Escape");
    for event in [click, double_click] {
        mgr.on_action(id, &event.handler, event.payload.clone().expect("payload"))
            .expect("replay queued action");
        press_key(&mut mgr, "Enter");
        let confirmed = bridge
            .lock_state()
            .calls
            .iter()
            .any(|(_, method, _)| method == "confirm");
        assert!(!confirmed, "stale {} approved next request", event.handler);
    }
    let next = mgr.render_modal(id, &ctx).expect("second request");
    let [_, current] = monitor_actions(&next);
    mgr.on_action(
        id,
        &current.handler,
        current.payload.clone().expect("payload"),
    )
    .expect("current double click");
    assert!(bridge.lock_state().calls.iter().any(|(_, method, params)| {
        method == "confirm" && *params == json!(["next", ["mon:DP-1"], false])
    }));
}

fn monitor_actions(tree: &ViewNode) -> [&ActionRef; 2] {
    let Some(ViewNode::Col { props, .. }) = find_node_by_key(tree, "portal-card:mon:DP-1") else {
        panic!("missing monitor card");
    };
    [
        props.events.on_press.as_ref().expect("select"),
        props.events.on_double_press.as_ref().expect("confirm"),
    ]
}

#[test]
fn portal_picker_multi_select_tab_switching_and_tab_filtering() {
    let bridge = Arc::new(PortalMockBridge::default());
    bridge.push_request(sample_request("req-multi", Sources::Both, true, false));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();

    let _ = mgr
        .on_modal_open("kylver.portal-picker", json!({}), &ctx)
        .expect("open multi");
    let tree = mgr
        .render_modal("kylver.portal-picker", &ctx)
        .expect("render multi");
    // allow_persist == false hides toggle
    assert!(find_node_by_key(&tree, "portal-persist-toggle").is_none());
    // Multi-select renders checkbox badge on cards
    assert!(find_node_by_key(&tree, "portal-card-check:mon:DP-1").is_some());

    // Select first monitor with Space, switch to Windows tab with Tab, select window with Space.
    press_key(&mut mgr, "Space");
    press_key(&mut mgr, "Tab");
    let win_tree = mgr
        .render_modal("kylver.portal-picker", &ctx)
        .expect("render windows tab");
    assert_window_cards(&win_tree);

    press_key(&mut mgr, "Space");
    press_key(&mut mgr, "Enter");

    assert!(
        bridge
            .lock_state()
            .calls
            .iter()
            .any(|(dom, method, params)| {
                *dom == ServiceDomain::Portal
                    && method == "confirm"
                    && *params == json!(["req-multi", ["mon:DP-1", "win:101"], false])
            }),
        "expected multi-select confirm across tabs; calls={:?}",
        bridge.lock_state().calls
    );

    // Windows-only request hides tab switcher and shows only window cards.
    bridge.push_request(sample_request(
        "req-win-only",
        Sources::Windows,
        false,
        false,
    ));
    let _ = mgr
        .on_modal_open("kylver.portal-picker", json!({}), &ctx)
        .expect("open win-only");
    let win_only_tree = mgr
        .render_modal("kylver.portal-picker", &ctx)
        .expect("render win-only");
    assert!(find_node_by_key(&win_only_tree, "portal-source-tabs").is_none());
    assert_window_cards(&win_only_tree);

    // Escape cancels cleanly via shell.portal.cancel(request_id).
    press_key(&mut mgr, "Escape");
    assert!(
        bridge
            .lock_state()
            .calls
            .iter()
            .any(|(dom, method, params)| {
                *dom == ServiceDomain::Portal
                    && method == "cancel"
                    && *params == json!("req-win-only")
            }),
        "Escape must call shell.portal.cancel"
    );
}

#[test]
fn portal_picker_outside_click_cancels_request_and_closed_modal_ignores_events() {
    let bridge = Arc::new(PortalMockBridge::default());
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();

    // Closed modal ignores portal.changed with zero host calls.
    bridge.clear_calls();
    let notified = mgr.deliver_event("portal.changed", json!({ "queue_len": 1 }));
    assert!(!notified.iter().any(|id| id == "kylver.portal-picker"));
    assert!(bridge.lock_state().calls.is_empty());

    // Open with active request, then simulate outside_click close -> must call shell.portal.cancel!
    bridge.push_request(sample_request(
        "req-outside",
        Sources::Monitors,
        false,
        false,
    ));
    let _ = mgr
        .on_modal_open("kylver.portal-picker", json!({}), &ctx)
        .expect("open");
    bridge.clear_calls();

    mgr.on_modal_close("kylver.portal-picker", "outside_click");
    assert!(
        bridge
            .lock_state()
            .calls
            .iter()
            .any(|(dom, method, params)| {
                *dom == ServiceDomain::Portal
                    && method == "cancel"
                    && *params == json!("req-outside")
            }),
        "on_close(outside_click) must cancel unresolved portal request; calls={:?}",
        bridge.lock_state().calls
    );
}

fn card_style<'a>(tree: &'a ViewNode, key: &str) -> &'a kylver_luau::NodeStyle {
    let Some(ViewNode::Col { props, .. }) = find_node_by_key(tree, key) else {
        panic!("missing card {key}");
    };
    &props.style
}

fn text_value<'a>(tree: &'a ViewNode, key: &str) -> &'a str {
    let Some(ViewNode::Text { text, .. }) = find_node_by_key(tree, key) else {
        panic!("missing text {key}");
    };
    text.as_str()
}

fn assert_card_style(tree: &ViewNode, key: &str, expected: (&str, &str, f32)) {
    let style = card_style(tree, key);
    assert_eq!(style.bg.as_deref(), Some(expected.0));
    assert_eq!(style.border_color.as_deref(), Some(expected.1));
    assert_eq!(style.border_width, Some(expected.2));
}

#[test]
fn portal_picker_distinguishes_focus_and_selection_card_styles() {
    let bridge = Arc::new(PortalMockBridge::default());
    bridge.push_request(sample_request("req-style", Sources::Both, true, false));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();
    let id = "kylver.portal-picker";

    let _ = mgr.on_modal_open(id, json!({}), &ctx).expect("open");
    press_key(&mut mgr, "Space");
    let selected_tree = mgr.render_modal(id, &ctx).expect("render selected");
    assert_card_style(
        &selected_tree,
        "portal-card:mon:DP-1",
        ("accent.bg", "accent", 2.0),
    );

    press_key(&mut mgr, "ArrowRight");
    let moved_tree = mgr.render_modal(id, &ctx).expect("render moved focus");
    assert_card_style(
        &moved_tree,
        "portal-card:mon:DP-1",
        ("accent.bg", "accent", 1.0),
    );
    assert_card_style(
        &moved_tree,
        "portal-card:mon:HDMI-A-1",
        ("surface.raised", "text.strong", 2.0),
    );
}

#[test]
fn portal_picker_summary_remove_and_clear_honor_request_id() {
    let bridge = Arc::new(PortalMockBridge::default());
    bridge.push_request(sample_request("req-1", Sources::Both, true, false));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();
    let id = "kylver.portal-picker";

    let _ = mgr.on_modal_open(id, json!({}), &ctx).expect("open req-1");
    press_key(&mut mgr, "Space");
    press_key(&mut mgr, "Tab");
    press_key(&mut mgr, "Space");
    let mixed = mgr.render_modal(id, &ctx).expect("render mixed");
    assert!(find_node_by_key(&mixed, "portal-selection-summary").is_some());
    assert_eq!(text_value(&mixed, "portal-selection-name:mon:DP-1"), "DP-1");
    assert_eq!(
        text_value(&mixed, "portal-selection-dims:mon:DP-1"),
        "2560×1440"
    );
    assert_eq!(
        text_value(&mixed, "portal-selection-name:win:101"),
        "Kylver Architecture Docs"
    );
    assert_eq!(
        text_value(&mixed, "portal-footer-summary-text"),
        "Selected: 1 display, 1 window"
    );

    mgr.on_action(
        id,
        "remove_selection",
        json!({ "request_id": "stale", "id": "mon:DP-1" }),
    )
    .expect("stale remove");
    mgr.on_action(id, "clear_selection", json!({ "request_id": "stale" }))
        .expect("stale clear");
    let after_stale = mgr.render_modal(id, &ctx).expect("render after stale");
    assert!(find_node_by_key(&after_stale, "portal-selection-item:mon:DP-1").is_some());

    mgr.on_action(
        id,
        "remove_selection",
        json!({ "request_id": "req-1", "id": "mon:DP-1" }),
    )
    .expect("remove monitor");
    let after_remove = mgr.render_modal(id, &ctx).expect("render after remove");
    assert!(find_node_by_key(&after_remove, "portal-selection-item:mon:DP-1").is_none());
    assert!(find_node_by_key(&after_remove, "portal-selection-item:win:101").is_some());
    assert_eq!(
        text_value(&after_remove, "portal-footer-summary-prefix"),
        "Window: "
    );
    assert_eq!(
        text_value(&after_remove, "portal-footer-summary-value"),
        "Kylver Architecture Docs"
    );

    mgr.on_action(id, "clear_selection", json!({ "request_id": "req-1" }))
        .expect("clear selection");
    let cleared = mgr.render_modal(id, &ctx).expect("render cleared");
    assert!(find_node_by_key(&cleared, "portal-selection-summary").is_none());
    assert!(matches!(
        find_node_by_key(&cleared, "portal-share-btn"),
        Some(ViewNode::Button { disabled: true, .. })
    ));
}

fn assert_text_props(tree: &ViewNode, key: &str, expected: &str, (wrap, ellipsize): (bool, bool)) {
    let Some(ViewNode::Text { text, props, .. }) = find_node_by_key(tree, key) else {
        panic!("missing text {key}");
    };
    assert_eq!(text, expected);
    assert_eq!(props.style.wrap, wrap);
    assert_eq!(props.style.ellipsize, ellipsize);
}

fn assert_footer_action_styles(tree: &ViewNode) {
    let Some(ViewNode::Button {
        props: cancel_props,
        ..
    }) = find_node_by_key(tree, "portal-cancel-btn")
    else {
        panic!("missing cancel button");
    };
    assert_eq!(cancel_props.style.border_width, Some(1.0));
    assert_eq!(
        cancel_props.style.border_color.as_deref(),
        Some("text.muted")
    );
    assert_eq!(cancel_props.style.color.as_deref(), Some("text.strong"));

    let Some(ViewNode::Button {
        disabled,
        props: share_props,
        ..
    }) = find_node_by_key(tree, "portal-share-btn")
    else {
        panic!("missing share button");
    };
    assert!(!disabled);
    assert_eq!(share_props.style.bg.as_deref(), Some("surface.accent"));
    assert_eq!(share_props.style.color.as_deref(), Some("text.inverse"));
}

#[test]
fn portal_picker_separates_heading_from_full_wrapped_requester_id() {
    let long_id = "org.example.VideoConference.ExtendedDesktopSharingPreview";
    let bridge = Arc::new(PortalMockBridge::default());
    bridge.push_request(json!({
        "request_id": "req-658",
        "app_id": long_id,
        "allow_monitors": true,
        "allow_windows": true,
        "multiple": false,
        "allow_persist": true,
        "cursor_mode": 1,
        "candidates": [
            { "id": "desktop", "kind": "monitor", "title": "Desktop" },
            { "id": "side", "kind": "monitor", "title": "Side display" },
            { "id": "win1", "kind": "window", "title": "Notes", "app_id": "org.example.Notes" }
        ]
    }));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();
    let id = "kylver.portal-picker";
    assert_eq!(mgr.modal_spec(id).expect("spec").card_padding, Some(0.0));

    let _ = mgr.on_modal_open(id, json!({}), &ctx).expect("open");
    press_key(&mut mgr, "Space");
    let tree = mgr.render_modal(id, &ctx).expect("render monitors");
    assert_text_props(&tree, "portal-title", "Share your screen", (true, false));
    assert_text_props(
        &tree,
        "portal-requester-label",
        "Requested by",
        (false, false),
    );
    assert_text_props(&tree, "portal-requester-id", long_id, (true, false));
    assert!(find_node_by_key(&tree, "portal-card-check:desktop").is_some());
    assert!(find_node_by_key(&tree, "portal-card-check:side").is_none());
    assert_eq!(
        text_value(&tree, "portal-footer-summary-prefix"),
        "Entire screen: "
    );
    assert_eq!(text_value(&tree, "portal-footer-summary-value"), "Desktop");
    assert_footer_action_styles(&tree);

    press_key(&mut mgr, "Tab");
    press_key(&mut mgr, "Space");
    let win_tree = mgr.render_modal(id, &ctx).expect("render windows");
    assert_eq!(text_value(&win_tree, "portal-requester-id"), long_id);
    assert_eq!(
        text_value(&win_tree, "portal-footer-summary-prefix"),
        "Window: "
    );
    assert_eq!(
        text_value(&win_tree, "portal-footer-summary-value"),
        "Notes"
    );
}

#[test]
fn portal_picker_renders_window_icon_images_when_present() {
    let bridge = Arc::new(PortalMockBridge::default());
    bridge.push_request(json!({
        "request_id": "req-win-icons",
        "app_id": "org.mozilla.firefox",
        "allow_monitors": false,
        "allow_windows": true,
        "multiple": true,
        "allow_persist": false,
        "cursor_mode": 1,
        "candidates": [
            {
                "id": "win:no-thumb",
                "kind": "window",
                "title": "Mail",
                "app_id": "org.example.Mail",
                "icon_name": "mail-unread",
                "icon_path": "/run/user/1000/win-1.png"
            },
            {
                "id": "win:with-thumb",
                "kind": "window",
                "title": "Browser",
                "app_id": "org.example.Browser",
                "thumbnail_path": "/tmp/browser-thumb.png",
                "icon_path": "/run/user/1000/win-2.png"
            }
        ]
    }));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();
    let id = "kylver.portal-picker";
    let _ = mgr.on_modal_open(id, json!({}), &ctx).expect("open");
    press_key(&mut mgr, "Space");
    let tree = mgr.render_modal(id, &ctx).expect("render");

    match find_node_by_key(&tree, "portal-thumb-icon:win:no-thumb") {
        Some(ViewNode::Image { source, .. }) => assert_eq!(source, "/run/user/1000/win-1.png"),
        other => panic!("expected fallback window icon image, got {other:?}"),
    }
    match find_node_by_key(&tree, "portal-card-icon:win:with-thumb") {
        Some(ViewNode::Image { source, .. }) => assert_eq!(source, "/run/user/1000/win-2.png"),
        other => panic!("expected thumbnail title-row icon image, got {other:?}"),
    }
    match find_node_by_key(&tree, "portal-selection-icon:win:no-thumb") {
        Some(ViewNode::Image { source, .. }) => assert_eq!(source, "/run/user/1000/win-1.png"),
        other => panic!("expected selection summary icon image, got {other:?}"),
    }
}

#[test]
fn portal_picker_wallpaper_preview_renders_confirms_cancels_and_guards_stale_actions() {
    let bridge = Arc::new(PortalMockBridge::default());
    bridge.push_request(json!({
        "request_id": "wp-req-1",
        "app_id": "org.example.LongImageViewerApp",
        "mode": "wallpaper-preview",
        "allow_monitors": false,
        "allow_windows": false,
        "multiple": false,
        "allow_persist": false,
        "cursor_mode": 1,
        "candidates": [],
        "wallpaper": {
            "target": "lockscreen",
            "filename": "aurora.png",
            "preview_path": "/run/user/1000/kylver-portal-thumbs/wp-req-1/preview.png",
            "width": 3840,
            "height": 2160
        }
    }));

    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();
    let id = "kylver.portal-picker";
    let _ = mgr.on_modal_open(id, json!({}), &ctx).expect("open");
    let tree = mgr.render_modal(id, &ctx).expect("render");

    match find_node_by_key(&tree, "portal-title") {
        Some(ViewNode::Text { text, .. }) => assert_eq!(text, "Set wallpaper"),
        other => panic!("expected Set wallpaper heading, got {other:?}"),
    }
    match find_node_by_key(&tree, "portal-requester-id") {
        Some(ViewNode::Text { text, .. }) => {
            assert_eq!(text, "org.example.LongImageViewerApp");
        }
        other => panic!("expected wrapped requester id, got {other:?}"),
    }
    match find_node_by_key(&tree, "portal-wallpaper-preview-img") {
        Some(ViewNode::Image { source, .. }) => {
            assert_eq!(
                source,
                "/run/user/1000/kylver-portal-thumbs/wp-req-1/preview.png"
            );
        }
        other => panic!("expected preview image node, got {other:?}"),
    }
    match find_node_by_key(&tree, "portal-wallpaper-target-label") {
        Some(ViewNode::Text { text, .. }) => assert_eq!(text, "Lock screen"),
        other => panic!("expected Lock screen target label, got {other:?}"),
    }

    bridge.clear_calls();
    mgr.on_action(id, "confirm_wallpaper", json!({ "request_id": "stale-id" }))
        .expect("stale confirm");
    assert!(bridge.lock_state().calls.is_empty());

    mgr.on_action(id, "confirm_wallpaper", json!({ "request_id": "wp-req-1" }))
        .expect("valid confirm");
    let confirmed = bridge.lock_state().calls.iter().any(|(d, m, p)| {
        *d == ServiceDomain::Portal
            && m == "confirm"
            && p == &json!(["wp-req-1", ["wallpaper"], false])
    });
    assert!(confirmed, "expected confirm call for wallpaper preview");

    bridge.push_request(json!({
        "request_id": "wp-req-2",
        "app_id": "org.example.Viewer",
        "mode": "wallpaper-preview",
        "allow_monitors": false,
        "allow_windows": false,
        "multiple": false,
        "allow_persist": false,
        "cursor_mode": 1,
        "candidates": [],
        "wallpaper": {
            "target": "background",
            "filename": "sunset.jpg",
            "width": 1920,
            "height": 1080
        }
    }));
    let _ = mgr.on_modal_open(id, json!({}), &ctx).expect("open 2");
    let fallback_tree = mgr.render_modal(id, &ctx).expect("render fallback");
    assert!(find_node_by_key(&fallback_tree, "portal-wallpaper-preview-fallback").is_some());
    bridge.clear_calls();
    press_key(&mut mgr, "Escape");
    let cancelled =
        bridge.lock_state().calls.iter().any(|(d, m, p)| {
            *d == ServiceDomain::Portal && m == "cancel" && p == &json!("wp-req-2")
        });
    assert!(cancelled, "Escape must cancel wallpaper preview");

    bridge.push_request(json!({
        "request_id": "wp-req-3",
        "app_id": "org.example.Viewer",
        "mode": "wallpaper-preview",
        "allow_monitors": false,
        "allow_windows": false,
        "multiple": false,
        "allow_persist": false,
        "cursor_mode": 1,
        "candidates": [],
        "wallpaper": {
            "target": "both",
            "filename": "forest.png",
            "width": 0,
            "height": 0
        }
    }));
    let _ = mgr.on_modal_open(id, json!({}), &ctx).expect("open 3");
    bridge.clear_calls();
    mgr.on_modal_close(id, "outside_click");
    let closed_cancel =
        bridge.lock_state().calls.iter().any(|(d, m, p)| {
            *d == ServiceDomain::Portal && m == "cancel" && p == &json!("wp-req-3")
        });
    assert!(closed_cancel, "outside_click must cancel wallpaper preview");
}

#[test]
fn portal_picker_global_shortcuts_renders_captures_toggles_and_confirms() {
    let bridge = Arc::new(PortalMockBridge::default());
    bridge.push_request(json!({
        "request_id": "gs-req-1",
        "app_id": "com.discordapp.Discord",
        "mode": "global-shortcuts",
        "allow_monitors": false,
        "allow_windows": false,
        "multiple": false,
        "allow_persist": false,
        "cursor_mode": 1,
        "candidates": [],
        "shortcuts": {
            "configure_only": false,
            "items": [
                {
                    "id": "ptt",
                    "description": "Push to Talk",
                    "trigger": "CTRL+ALT+v",
                    "preferred_trigger": "CTRL+ALT+v",
                    "enabled": true,
                    "conflict": "com.obsproject.Studio (record)"
                }
            ]
        }
    }));

    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();
    let id = "kylver.portal-picker";
    let _ = mgr.on_modal_open(id, json!({}), &ctx).expect("open");
    let tree = mgr.render_modal(id, &ctx).expect("render");
    assert_eq!(text_value(&tree, "portal-title"), "Allow global shortcuts");
    assert_eq!(
        text_value(&tree, "portal-requester-id"),
        "com.discordapp.Discord"
    );
    assert_eq!(
        text_value(&tree, "portal-shortcut-conflict:ptt"),
        "Conflicts with com.obsproject.Studio (record)"
    );

    mgr.on_action(
        id,
        "capture_shortcut",
        json!({ "request_id": "gs-req-1", "id": "ptt" }),
    )
    .expect("enter capture");
    let capturing = mgr.render_modal(id, &ctx).expect("render capturing");
    assert!(find_node_by_key(&capturing, "portal-shortcut-mouse4:ptt").is_some());
    bridge.clear_calls();
    press_key(&mut mgr, "Escape");
    assert!(
        bridge.lock_state().calls.is_empty(),
        "Escape during shortcut capture must exit capture without cancelling the modal"
    );

    mgr.on_action(
        id,
        "capture_shortcut",
        json!({ "request_id": "gs-req-1", "id": "ptt" }),
    )
    .expect("re-enter capture");
    mgr.on_action(
        id,
        "set_shortcut_trigger",
        json!({ "request_id": "gs-req-1", "id": "ptt", "trigger": "BTN_SIDE" }),
    )
    .expect("set mouse4");
    mgr.on_action(
        id,
        "toggle_shortcut",
        json!({ "request_id": "gs-req-1", "id": "ptt", "checked": true }),
    )
    .expect("ensure enabled");

    bridge.clear_calls();
    mgr.on_action(id, "confirm_shortcuts", json!({ "request_id": "gs-req-1" }))
        .expect("confirm");
    let confirmed = bridge.lock_state().calls.iter().any(|(d, m, p)| {
        *d == ServiceDomain::Portal
            && m == "confirm"
            && p == &json!([
                "gs-req-1",
                ["[{\"id\":\"ptt\",\"trigger\":\"BTN_SIDE\",\"enabled\":true}]"],
                false
            ])
    });
    assert!(
        confirmed,
        "expected confirm call with updated BTN_SIDE decision; calls={:?}",
        bridge.lock_state().calls
    );
}

#[test]
fn portal_picker_remote_desktop_standalone_and_combined_flows() {
    let bridge = Arc::new(PortalMockBridge::default());
    bridge.push_request(json!({
        "request_id": "rd-standalone-1",
        "app_id": "com.rustdesk.RustDesk",
        "mode": "remote-desktop",
        "allow_monitors": false,
        "allow_windows": false,
        "multiple": false,
        "allow_persist": true,
        "cursor_mode": 1,
        "candidates": [],
        "remote_desktop": {
            "device_types": 3,
            "has_screencast": false
        }
    }));

    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();
    let id = "kylver.portal-picker";
    let _ = mgr
        .on_modal_open(id, json!({}), &ctx)
        .expect("open standalone");
    let tree = mgr.render_modal(id, &ctx).expect("render standalone");
    assert_eq!(text_value(&tree, "portal-title"), "Allow remote control");
    assert_eq!(
        text_value(&tree, "portal-requester-id"),
        "com.rustdesk.RustDesk"
    );
    assert!(find_node_by_key(&tree, "portal-rd-device:1").is_some());
    assert!(find_node_by_key(&tree, "portal-rd-device:2").is_some());
    assert!(find_node_by_key(&tree, "portal-rd-device:4").is_none());
    assert!(find_node_by_key(&tree, "portal-candidate-grid").is_none());

    // Default-OFF permissions keep Allow disabled until explicitly granted.
    assert!(matches!(
        find_node_by_key(&tree, "portal-share-btn"),
        Some(ViewNode::Button { disabled: true, .. })
    ));

    // Attempting to enable unrequested Touchscreen bit (4) or stale request_id is ignored.
    mgr.on_action(
        id,
        "toggle_device",
        json!({ "request_id": "stale", "bit": 2, "checked": true }),
    )
    .expect("ignore stale request_id");
    mgr.on_action(
        id,
        "toggle_device",
        json!({ "request_id": "rd-standalone-1", "bit": 4, "checked": true }),
    )
    .expect("ignore unrequested bit");
    // Explicitly enable Pointer (2) only.
    mgr.on_action(
        id,
        "toggle_device",
        json!({ "request_id": "rd-standalone-1", "bit": 2, "checked": true }),
    )
    .expect("enable pointer");
    mgr.on_action(id, "toggle_persist", json!({ "checked": true }))
        .expect("enable persist");
    bridge.clear_calls();
    mgr.on_action(
        id,
        "confirm_remote_desktop",
        json!({ "request_id": "rd-standalone-1" }),
    )
    .expect("confirm standalone");
    assert!(
        bridge.lock_state().calls.iter().any(|(d, m, p)| {
            *d == ServiceDomain::Portal
                && m == "confirm"
                && p == &json!([
                    "rd-standalone-1",
                    ["{\"device_types\":2,\"selected_ids\":[]}"],
                    true
                ])
        }),
        "expected standalone remote-desktop confirm with device_types=2; calls={:?}",
        bridge.lock_state().calls
    );

    // Combined RemoteDesktop + ScreenCast flow requires selecting at least one source.
    bridge.push_request(json!({
        "request_id": "rd-combined-1",
        "app_id": "com.example.RemoteSupport",
        "mode": "remote-desktop",
        "allow_monitors": true,
        "allow_windows": true,
        "multiple": false,
        "allow_persist": true,
        "cursor_mode": 2,
        "candidates": [
            { "id": "monitor:DP-1", "kind": "monitor", "title": "DP-1", "width": 2560, "height": 1440 }
        ],
        "remote_desktop": {
            "device_types": 7,
            "has_screencast": true
        }
    }));
    let _ = mgr
        .on_modal_open(id, json!({}), &ctx)
        .expect("open combined");
    let comb_tree = mgr.render_modal(id, &ctx).expect("render combined");
    assert_eq!(
        text_value(&comb_tree, "portal-title"),
        "Share screen & allow remote control"
    );
    assert!(matches!(
        find_node_by_key(&comb_tree, "portal-share-btn"),
        Some(ViewNode::Button {
            disabled: true,
            label,
            ..
        }) if label == "Share"
    ));
    for bit in [1, 2, 4] {
        mgr.on_action(
            id,
            "toggle_device",
            json!({ "request_id": "rd-combined-1", "bit": bit, "checked": true }),
        )
        .expect("enable device");
    }
    let ready_tree = mgr.render_modal(id, &ctx).expect("render combined ready");
    assert!(matches!(
        find_node_by_key(&ready_tree, "portal-share-btn"),
        Some(ViewNode::Button { label, .. }) if label == "Share & Allow"
    ));
    press_key(&mut mgr, "Space");
    bridge.clear_calls();
    press_key(&mut mgr, "Enter");
    assert!(
        bridge.lock_state().calls.iter().any(|(d, m, p)| {
            *d == ServiceDomain::Portal
                && m == "confirm"
                && p == &json!([
                    "rd-combined-1",
                    ["{\"device_types\":7,\"selected_ids\":[\"monitor:DP-1\"]}"],
                    false
                ])
        }),
        "expected combined remote-desktop confirm; calls={:?}",
        bridge.lock_state().calls
    );
}

#[test]
fn portal_picker_input_capture_consent_and_subset_flow() {
    let bridge = Arc::new(PortalMockBridge::default());
    bridge.push_request(json!({
        "request_id": "ic-1",
        "app_id": "com.deskflow.Deskflow",
        "mode": "input-capture",
        "allow_monitors": false,
        "allow_windows": false,
        "multiple": false,
        "allow_persist": true,
        "cursor_mode": 1,
        "candidates": [],
        "input_capture": {
            "capabilities": 3
        }
    }));

    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();
    let id = "kylver.portal-picker";
    let _ = mgr
        .on_modal_open(id, json!({}), &ctx)
        .expect("open input capture");
    let tree = mgr.render_modal(id, &ctx).expect("render input capture");
    assert_eq!(text_value(&tree, "portal-title"), "Allow input capture");
    assert_eq!(
        text_value(&tree, "portal-requester-id"),
        "com.deskflow.Deskflow"
    );
    assert!(find_node_by_key(&tree, "portal-rd-device:1").is_some());
    assert!(find_node_by_key(&tree, "portal-rd-device:2").is_some());
    assert!(find_node_by_key(&tree, "portal-rd-device:4").is_none());
    assert!(find_node_by_key(&tree, "portal-candidate-grid").is_none());

    // Default-OFF capabilities keep Allow disabled; footer displays release chord.
    assert!(matches!(
        find_node_by_key(&tree, "portal-share-btn"),
        Some(ViewNode::Button { disabled: true, .. })
    ));
    assert_eq!(
        text_value(&tree, "portal-footer-summary-text"),
        "Release anytime with Super+Escape"
    );

    // Unrequested touchscreen bit and stale request_id are ignored.
    mgr.on_action(
        id,
        "toggle_device",
        json!({ "request_id": "ic-1", "bit": 4, "checked": true }),
    )
    .expect("ignore unrequested bit");
    mgr.on_action(
        id,
        "toggle_device",
        json!({ "request_id": "stale", "bit": 2, "checked": true }),
    )
    .expect("ignore stale request_id");
    let disabled_tree = mgr.render_modal(id, &ctx).expect("render disabled");
    assert!(matches!(
        find_node_by_key(&disabled_tree, "portal-share-btn"),
        Some(ViewNode::Button { disabled: true, .. })
    ));

    // Enable pointer only, toggle persist, and confirm.
    mgr.on_action(
        id,
        "toggle_device",
        json!({ "request_id": "ic-1", "bit": 2, "checked": true }),
    )
    .expect("enable ptr");
    mgr.on_action(id, "toggle_persist", json!({ "checked": true }))
        .expect("enable persist");
    bridge.clear_calls();
    mgr.on_action(id, "confirm_input_capture", json!({ "request_id": "ic-1" }))
        .expect("confirm input capture");
    assert!(
        bridge.lock_state().calls.iter().any(|(d, m, p)| {
            *d == ServiceDomain::Portal
                && m == "confirm"
                && p == &json!(["ic-1", ["{\"capabilities\":2}"], true])
        }),
        "expected input-capture confirm with capabilities=2; calls={:?}",
        bridge.lock_state().calls
    );
}

#[test]
fn portal_picker_normalizes_captured_keys_flags_duplicates_and_toggles_wallpaper_focus() {
    let bridge = Arc::new(PortalMockBridge::default());
    bridge.push_request(json!({
        "request_id": "gs-norm-1",
        "app_id": "org.example.Shortcuts",
        "mode": "global-shortcuts",
        "allow_monitors": false,
        "allow_windows": false,
        "multiple": false,
        "allow_persist": false,
        "cursor_mode": 1,
        "candidates": [],
        "shortcuts": {
            "configure_only": false,
            "items": [
                { "id": "a", "description": "Mute", "trigger": "CTRL+m", "enabled": true },
                { "id": "b", "description": "Push", "trigger": "F9", "enabled": true }
            ]
        }
    }));

    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();
    let id = "kylver.portal-picker";
    let _ = mgr.on_modal_open(id, json!({}), &ctx).expect("open gs");

    // Capture Debug-formatted Command('m') with ctrl=true on shortcut "b" -> "CTRL+m", flagging duplicate conflict.
    mgr.on_action(
        id,
        "capture_shortcut",
        json!({ "request_id": "gs-norm-1", "id": "b" }),
    )
    .expect("capture b");
    assert!(mgr.on_modal_key(id, json!({ "key": "Command('m')", "ctrl": true })));
    let dup_tree = mgr.render_modal(id, &ctx).expect("render dup");
    assert!(matches!(
        find_node_by_key(&dup_tree, "portal-shortcut-capture:b"),
        Some(ViewNode::Button { label, .. }) if label == "CTRL+m"
    ));
    assert_eq!(
        text_value(&dup_tree, "portal-shortcut-conflict:a"),
        "Conflicts with another shortcut in this dialog"
    );
    assert_eq!(
        text_value(&dup_tree, "portal-shortcut-conflict:b"),
        "Conflicts with another shortcut in this dialog"
    );

    // Unmodified letter key is rejected during capture.
    mgr.on_action(
        id,
        "capture_shortcut",
        json!({ "request_id": "gs-norm-1", "id": "b" }),
    )
    .expect("re-capture b");
    assert!(mgr.on_modal_key(id, json!({ "key": "a" })));
    let still_cap = mgr.render_modal(id, &ctx).expect("still capturing");
    assert!(matches!(
        find_node_by_key(&still_cap, "portal-shortcut-capture:b"),
        Some(ViewNode::Button { label, .. }) if label == "Press keys…"
    ));
    assert!(mgr.on_modal_key(id, json!({ "key": "Function(10)" })));
    let fixed_tree = mgr.render_modal(id, &ctx).expect("render fixed");
    assert!(matches!(
        find_node_by_key(&fixed_tree, "portal-shortcut-capture:b"),
        Some(ViewNode::Button { label, .. }) if label == "F10"
    ));
    assert!(find_node_by_key(&fixed_tree, "portal-shortcut-conflict:a").is_none());

    mgr.on_action(id, "cancel", json!({ "request_id": "gs-norm-1" }))
        .expect("cancel gs-norm-1");

    // Wallpaper Tab moves focus to Cancel so Enter cancels instead of confirming.
    bridge.push_request(json!({
        "request_id": "wp-focus-1",
        "app_id": "org.example.Viewer",
        "mode": "wallpaper-preview",
        "allow_monitors": false,
        "allow_windows": false,
        "multiple": false,
        "allow_persist": false,
        "cursor_mode": 1,
        "candidates": [],
        "wallpaper": { "target": "background", "filename": "sky.png", "width": 800, "height": 600 }
    }));
    let _ = mgr.on_modal_open(id, json!({}), &ctx).expect("open wp");
    bridge.clear_calls();
    press_key(&mut mgr, "Tab");
    press_key(&mut mgr, "Enter");
    assert!(
        bridge.lock_state().calls.iter().any(|(d, m, p)| {
            *d == ServiceDomain::Portal && m == "cancel" && p == &json!("wp-focus-1")
        }),
        "Tab then Enter on wallpaper preview must cancel; calls={:?}",
        bridge.lock_state().calls
    );

    // InputCapture masks out Touchscreen bit (4) even when supplied in request payload.
    bridge.push_request(json!({
        "request_id": "ic-mask-1",
        "app_id": "com.deskflow.Deskflow",
        "mode": "input-capture",
        "allow_monitors": false,
        "allow_windows": false,
        "multiple": false,
        "allow_persist": false,
        "cursor_mode": 1,
        "candidates": [],
        "input_capture": { "capabilities": 7, "release_chord": "Ctrl+Alt+Escape" }
    }));
    let _ = mgr.on_modal_open(id, json!({}), &ctx).expect("open ic");
    let ic_tree = mgr.render_modal(id, &ctx).expect("render ic");
    assert!(find_node_by_key(&ic_tree, "portal-rd-device:4").is_none());
    assert_eq!(
        text_value(&ic_tree, "portal-footer-summary-text"),
        "Release anytime with Ctrl+Alt+Escape"
    );
}

fn collect_text_values(node: &ViewNode, out: &mut Vec<String>) {
    match node {
        ViewNode::Text { text, .. } => out.push(text.clone()),
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for child in children {
                collect_text_values(child, out);
            }
        }
        _ => {}
    }
}

#[test]
fn portal_picker_sanitizes_app_id_on_utf8_boundary() {
    let bridge = Arc::new(PortalMockBridge::default());
    let mut mgr = load_manager(bridge.clone());
    let ctx = default_modal_ctx();
    let expected = "a".repeat(255);
    let boundary_app_id = format!("{expected}é");
    assert_eq!(boundary_app_id.len(), 257);
    bridge.push_request(json!({
        "request_id": "utf8-app-id-1",
        "app_id": boundary_app_id,
        "mode": "wallpaper-preview",
        "allow_monitors": false,
        "allow_windows": false,
        "multiple": false,
        "allow_persist": false,
        "cursor_mode": 1,
        "candidates": [],
        "wallpaper": { "target": "background", "filename": "sky.png", "width": 800, "height": 600 }
    }));
    let id = "kylver.portal-picker";
    let _ = mgr.on_modal_open(id, json!({}), &ctx).expect("open wp");
    let tree = mgr.render_modal(id, &ctx).expect("render wp");
    let mut texts = Vec::new();
    collect_text_values(&tree, &mut texts);
    assert!(
        texts.iter().all(|t| !t.contains('\u{fffd}')),
        "rendered text must not contain replacement char: {texts:?}"
    );
    assert!(
        texts.iter().any(|t| t.contains(&expected)),
        "expected clean 255-byte prefix without split multi-byte char: {texts:?}"
    );
}
