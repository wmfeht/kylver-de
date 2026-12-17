// SPDX-License-Identifier: MIT

use std::sync::{Arc, Mutex};

use mlua::Lua;
use serde_json::{Value, json};

use super::*;
use crate::host_bridge::HostBridge;

#[derive(Default)]
struct RecordingBridge {
    calls: Mutex<Vec<(String, String, Value)>>,
}

impl RecordingBridge {
    fn record(
        &self,
        domain: ServiceDomain,
        method: &str,
        params: Value,
    ) -> crate::HostResult<Value> {
        self.calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(call(domain.as_str(), method, params));
        Ok(json!({ "ok": true }))
    }

    fn take_calls(&self) -> Vec<(String, String, Value)> {
        let mut guard = self
            .calls
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        std::mem::take(&mut *guard)
    }
}

impl HostBridge for RecordingBridge {
    fn compositor_call(
        &self,
        _ext_id: &str,
        method: &str,
        params: Value,
    ) -> crate::HostResult<Value> {
        self.record(ServiceDomain::Compositor, method, params)
    }

    fn power_call(&self, _ext_id: &str, method: &str, params: Value) -> crate::HostResult<Value> {
        self.record(ServiceDomain::Power, method, params)
    }

    fn media_call(&self, _ext_id: &str, method: &str, params: Value) -> crate::HostResult<Value> {
        self.record(ServiceDomain::Media, method, params)
    }

    fn clipboard_call(
        &self,
        _ext_id: &str,
        method: &str,
        params: Value,
    ) -> crate::HostResult<Value> {
        self.record(ServiceDomain::Clipboard, method, params)
    }

    fn network_call(&self, _ext_id: &str, method: &str, params: Value) -> crate::HostResult<Value> {
        self.record(ServiceDomain::Network, method, params)
    }

    fn fcitx5_call(&self, _ext_id: &str, method: &str, params: Value) -> crate::HostResult<Value> {
        self.record(ServiceDomain::Fcitx5, method, params)
    }

    fn theme_call(&self, _ext_id: &str, method: &str, params: Value) -> crate::HostResult<Value> {
        self.record(ServiceDomain::Theme, method, params)
    }
}

fn call(domain: &str, method: &str, params: Value) -> (String, String, Value) {
    (domain.to_owned(), method.to_owned(), params)
}

fn setup_shell(
    caps: &[ExtensionCapability],
) -> (Lua, Arc<RecordingBridge>, Arc<Mutex<ExtensionBindings>>) {
    let lua = Lua::new();
    let bridge = Arc::new(RecordingBridge::default());
    let bindings = Arc::new(Mutex::new(ExtensionBindings::default()));
    let shell = register_shell_module(
        &lua,
        "test.ext",
        caps,
        &serde_json::Map::new(),
        Arc::clone(&bridge) as Arc<dyn HostBridge>,
        Arc::clone(&bindings),
    )
    .expect("register shell module");
    lua.globals().set("shell", shell).expect("set shell global");
    (lua, bridge, bindings)
}

#[test]
fn monitor_topic_requires_compositor_capability() {
    assert_eq!(
        required_capability_for_topic("monitor.changed"),
        Some(ExtensionCapability::Compositor)
    );
    let (lua_denied, _, _) = setup_shell(&[]);
    assert!(
        lua_denied
            .load(r#"shell.on("monitor.changed")"#)
            .exec()
            .is_err()
    );

    let (lua_allowed, _, bindings) = setup_shell(&[ExtensionCapability::Compositor]);
    lua_allowed
        .load(r#"shell.on("monitor.changed")"#)
        .exec()
        .expect("subscribe monitor.changed");
    assert!(
        bindings
            .lock()
            .expect("lock bindings")
            .subscribed_topics
            .contains("monitor.changed")
    );
}

#[test]
fn kbd_brightness_and_night_light_enforce_strict_finite_integer_validation() {
    let (lua, bridge, _) = setup_shell(&[ExtensionCapability::Compositor]);

    run_monitor_calls(&lua);
    check_monitor_calls(&bridge);
    check_monitor_rejections(&lua, &bridge);
}

fn run_monitor_calls(lua: &Lua) {
    lua.load(
        r#"
        shell.compositor.kbd_brightness_set(0)
        shell.compositor.kbd_brightness_set(100)
        shell.monitor.kbd_brightness_set({ percent = 50 })
        shell.compositor.kbd_brightness_adjust(-25)
        shell.monitor.kbd_brightness_adjust({ delta = 25 })
        shell.compositor.night_light_set(true, 3800)
        shell.monitor.night_light_set(false)
        shell.compositor.night_light_set({ enabled = true, temperature_k = 4200, mode = "manual" })
        shell.monitor.snapshot()
        shell.monitor.call("snapshot")
        shell.compositor.keybinds()
        "#,
    )
    .exec()
    .expect("valid monitor/compositor calls");
}

fn check_monitor_calls(bridge: &RecordingBridge) {
    let calls = bridge.take_calls();
    assert_eq!(
        calls,
        vec![
            call("compositor", "kbd_brightness_set", json!({ "percent": 0 })),
            call(
                "compositor",
                "kbd_brightness_set",
                json!({ "percent": 100 })
            ),
            call("compositor", "kbd_brightness_set", json!({ "percent": 50 })),
            call(
                "compositor",
                "kbd_brightness_adjust",
                json!({ "delta": -25 })
            ),
            call(
                "compositor",
                "kbd_brightness_adjust",
                json!({ "delta": 25 })
            ),
            call(
                "compositor",
                "night_light_set",
                json!({ "enabled": true, "kelvin": 3800 })
            ),
            call("compositor", "night_light_set", json!({ "enabled": false })),
            call(
                "compositor",
                "night_light_set",
                json!({ "enabled": true, "mode": "manual", "temperature_k": 4200 })
            ),
            call("compositor", "monitor_snapshot", Value::Null),
            call("compositor", "monitor_snapshot", Value::Null),
            call("compositor", "keybinds", Value::Null),
        ]
    );
}

fn assert_rejected_without_host_calls(lua: &Lua, bridge: &RecordingBridge, scripts: &[&str]) {
    for &bad_script in scripts {
        assert!(
            lua.load(bad_script).exec().is_err(),
            "expected strict rejection for `{bad_script}`"
        );
    }
    assert!(bridge.take_calls().is_empty());
}

fn check_monitor_rejections(lua: &Lua, bridge: &RecordingBridge) {
    // Reject NaN, Inf, fractional, and out-of-range values with zero silent coercion.
    assert_rejected_without_host_calls(
        lua,
        bridge,
        &[
            "shell.compositor.kbd_brightness_set(0/0)",
            "shell.compositor.kbd_brightness_set(math.huge)",
            "shell.compositor.kbd_brightness_set(-1)",
            "shell.compositor.kbd_brightness_set(101)",
            "shell.compositor.kbd_brightness_set(12.5)",
            "shell.compositor.kbd_brightness_adjust(0/0)",
            "shell.compositor.kbd_brightness_adjust(math.huge)",
            "shell.compositor.kbd_brightness_adjust(101)",
            "shell.compositor.kbd_brightness_adjust(-101)",
            "shell.compositor.kbd_brightness_adjust(5.5)",
            "shell.compositor.night_light_set(true, 0/0)",
            "shell.compositor.night_light_set(true, math.huge)",
            "shell.compositor.night_light_set(true, -3500)",
            "shell.compositor.night_light_set({ enabled = true, kelvin = 0/0 })",
            "shell.compositor.night_light_set('manual')",
        ],
    );
}

#[test]
fn power_session_action_and_capabilities_enforce_validation_and_capability_gating() {
    let (lua_denied, _, _) = setup_shell(&[]);
    assert!(
        lua_denied
            .load("shell.power.capabilities()")
            .exec()
            .is_err()
    );
    assert!(
        lua_denied
            .load(r#"shell.power.session_action("reboot", false)"#)
            .exec()
            .is_err()
    );

    let (lua, bridge, _) = setup_shell(&[ExtensionCapability::Power]);
    lua.load(
        r#"
        shell.power.capabilities()
        shell.power.session_action("logout")
        shell.power.session_action("reboot", true)
        shell.power.session_action({ action = "shutdown", skip_confirm = false })
        shell.power.session_action("poweroff", true)
        "#,
    )
    .exec()
    .expect("valid power calls");

    assert_eq!(
        bridge.take_calls(),
        vec![
            call("power", "capabilities", Value::Null),
            call(
                "power",
                "session_action",
                json!({ "action": "logout", "skip_confirm": false })
            ),
            call(
                "power",
                "session_action",
                json!({ "action": "reboot", "skip_confirm": true })
            ),
            call(
                "power",
                "session_action",
                json!({ "action": "shutdown", "skip_confirm": false })
            ),
            call(
                "power",
                "session_action",
                json!({ "action": "shutdown", "skip_confirm": true })
            ),
        ]
    );

    assert_rejected_without_host_calls(
        &lua,
        &bridge,
        &[
            r#"shell.power.session_action("hibernate")"#,
            r#"shell.power.session_action("")"#,
            r#"shell.power.session_action(123)"#,
            r#"shell.power.session_action("reboot", 1)"#,
            r#"shell.power.session_action("reboot", "true")"#,
            r#"shell.power.session_action({ action = "reboot", skip_confirm = "yes" })"#,
        ],
    );
}

#[test]
fn wave8_bindings_enforce_strict_validation_and_capability_gating() {
    check_wave8_denials();
    // Valid calls with all capabilities enabled.
    let (lua, bridge, _) = setup_shell(&[
        ExtensionCapability::Media,
        ExtensionCapability::Clipboard,
        ExtensionCapability::Network,
        ExtensionCapability::Power,
        ExtensionCapability::Fcitx5,
        ExtensionCapability::Compositor,
        ExtensionCapability::Theme,
    ]);
    run_wave8_calls(&lua);
    check_wave8_calls(&bridge);
    check_wave8_rejections(&lua, &bridge);
}

fn check_wave8_denials() {
    // Capability denial when capabilities are missing.
    let (lua_denied, _, _) = setup_shell(&[]);
    for denied_script in [
        "shell.media.seek(5000000)",
        "shell.media.set_position(1000000)",
        "shell.media.refresh_position()",
        r#"shell.clipboard.pin("abc")"#,
        r#"shell.clipboard.unpin("abc")"#,
        r#"shell.clipboard.toggle_pin("abc")"#,
        "shell.clipboard.clear(true)",
        "shell.network.vpn_list()",
        r#"shell.network.vpn_connect("wg0")"#,
        r#"shell.network.vpn_disconnect("wg0")"#,
        "shell.power.set_charge_limit(true, 80)",
        "shell.power.top_up_once()",
        "shell.power.cancel_top_up()",
        r#"shell.fcitx5.set_im("mozc")"#,
        "shell.compositor.brightness_list()",
        "shell.compositor.night_light_status()",
        "shell.compositor.set_night_light(true, 3800)",
        "shell.compositor.toggle_night_light()",
        "shell.compositor.cycle_xkb_layout(1)",
        "shell.compositor.set_xkb_layout(0)",
    ] {
        assert!(
            lua_denied.load(denied_script).exec().is_err(),
            "expected capability denial for `{denied_script}`"
        );
    }
}

fn run_wave8_calls(lua: &Lua) {
    lua.load(
        r#"
        shell.media.seek(-5000000)
        shell.media.seek({ offset_us = 10000000 })
        shell.media.set_position(0)
        shell.media.set_position({ position_us = 42000000 })
        shell.media.refresh_position()
        shell.clipboard.pin("entry-1")
        shell.clipboard.unpin("entry-1")
        shell.clipboard.toggle_pin("entry-2")
        shell.clipboard.clear()
        shell.clipboard.clear(true)
        shell.clipboard.clear({ include_pinned = false })
        shell.network.vpn_list()
        shell.network.vpn_connect("vpn-uuid-1")
        shell.network.vpn_disconnect({ uuid = "vpn-uuid-1" })
        shell.power.set_charge_limit(true, 80)
        shell.power.set_charge_limit(false)
        shell.power.set_charge_limit({ enabled = true, percent = 95 })
        shell.power.top_up_once()
        shell.power.cancel_top_up()
        shell.fcitx5.set_im("mozc")
        shell.compositor.brightness_list()
        shell.compositor.brightness_get()
        shell.compositor.brightness_get("DP-1")
        shell.compositor.brightness_get({ output = "eDP-1" })
        shell.compositor.brightness_set(70, "DP-1")
        shell.compositor.brightness_adjust(-10, "eDP-1")
        shell.compositor.night_light_status()
        shell.compositor.set_night_light(true, 4000)
        shell.compositor.toggle_night_light()
        shell.compositor.cycle_xkb_layout()
        shell.compositor.cycle_xkb_layout(-1)
        shell.compositor.set_xkb_layout(1)
        shell.theme.preview_colors("nord")
        shell.theme.preview_colors()
        shell.theme.remove("my-theme")
        shell.theme.set_text_size(14.5)
        shell.theme.set_text_size({ size = 16 })
        "#,
    )
    .exec()
    .expect("valid wave 8.1 calls");
}

fn check_wave8_calls(bridge: &RecordingBridge) {
    assert_eq!(
        bridge.take_calls(),
        vec![
            call("media", "seek", json!({ "offset_us": -5_000_000 })),
            call("media", "seek", json!({ "offset_us": 10_000_000 })),
            call("media", "set_position", json!({ "position_us": 0 })),
            call(
                "media",
                "set_position",
                json!({ "position_us": 42_000_000 })
            ),
            call("media", "refresh_position", Value::Null),
            call("clipboard", "pin", json!({ "id": "entry-1" })),
            call("clipboard", "unpin", json!({ "id": "entry-1" })),
            call("clipboard", "toggle_pin", json!({ "id": "entry-2" })),
            call("clipboard", "clear", json!({ "include_pinned": false })),
            call("clipboard", "clear", json!({ "include_pinned": true })),
            call("clipboard", "clear", json!({ "include_pinned": false })),
            call("network", "vpn_list", Value::Null),
            call("network", "vpn_connect", json!({ "uuid": "vpn-uuid-1" })),
            call("network", "vpn_disconnect", json!({ "uuid": "vpn-uuid-1" })),
            call("power", "set_charge_limit", json!([true, 80])),
            call("power", "set_charge_limit", json!([false])),
            call(
                "power",
                "set_charge_limit",
                json!({ "enabled": true, "percent": 95 })
            ),
            call("power", "top_up_once", Value::Null),
            call("power", "cancel_top_up", Value::Null),
            call("fcitx5", "set_current_im", json!("mozc")),
            call("compositor", "brightness_list", Value::Null),
            call("compositor", "brightness_get", Value::Null),
            call("compositor", "brightness_get", json!("DP-1")),
            call("compositor", "brightness_get", json!({ "output": "eDP-1" })),
            call("compositor", "brightness_set", json!([70, "DP-1"])),
            call("compositor", "brightness_adjust", json!([-10, "eDP-1"])),
            call("compositor", "night_light_get", Value::Null),
            call(
                "compositor",
                "night_light_set",
                json!({ "enabled": true, "kelvin": 4000 })
            ),
            call("compositor", "toggle_night_light", Value::Null),
            call("compositor", "switch_keyboard_layout", Value::Null),
            call("compositor", "switch_keyboard_layout", json!(-1)),
            call("compositor", "set_keyboard_layout", json!(1)),
            call("theme", "preview_colors", json!("nord")),
            call("theme", "preview_colors", Value::Null),
            call("theme", "remove", json!("my-theme")),
            call("theme", "set_text_size", json!(14.5)),
            call("theme", "set_text_size", json!({ "size": 16.0 })),
        ]
    );
}

fn check_wave8_rejections(lua: &Lua, bridge: &RecordingBridge) {
    // Strict rejection of NaN, Inf, fractional, negative, out-of-bounds, and wrong-type args.
    assert_rejected_without_host_calls(
        lua,
        bridge,
        &[
            "shell.media.seek(0/0)",
            "shell.media.seek(math.huge)",
            "shell.media.seek(1.5)",
            r#"shell.media.seek("100")"#,
            "shell.media.set_position(-1)",
            "shell.media.set_position(0/0)",
            "shell.media.set_position(math.huge)",
            "shell.media.set_position(2.5)",
            r#"shell.clipboard.pin("")"#,
            r#"shell.clipboard.unpin("   ")"#,
            "shell.clipboard.toggle_pin(123)",
            r#"shell.clipboard.clear("yes")"#,
            r#"shell.clipboard.clear({ include_pinned = 1 })"#,
            r#"shell.network.vpn_connect("")"#,
            "shell.network.vpn_disconnect(42)",
            "shell.power.set_charge_limit(true, 49)",
            "shell.power.set_charge_limit(true, 96)",
            "shell.power.set_charge_limit(true, 0/0)",
            "shell.power.set_charge_limit(true, math.huge)",
            "shell.power.set_charge_limit(true, 75.5)",
            r#"shell.power.set_charge_limit("true", 80)"#,
            r#"shell.fcitx5.set_im("")"#,
            "shell.fcitx5.set_im(99)",
            "shell.compositor.brightness_get(0/0)",
            "shell.compositor.brightness_get(math.huge)",
            "shell.compositor.brightness_get(123)",
            "shell.compositor.brightness_get({ output = 0/0 })",
            "shell.compositor.brightness_set(0/0)",
            "shell.compositor.brightness_set(math.huge)",
            "shell.compositor.brightness_set(101)",
            "shell.compositor.brightness_set(-1)",
            "shell.compositor.brightness_set(50.5)",
            "shell.compositor.brightness_set({ percent = 50.5 })",
            "shell.compositor.brightness_set({ percent = 50, output = 123 })",
            "shell.compositor.brightness_set({ percent = 50, connector = 0/0 })",
            "shell.compositor.brightness_adjust(0/0)",
            "shell.compositor.brightness_adjust(101)",
            "shell.compositor.brightness_adjust(5.5)",
            "shell.compositor.brightness_adjust({ delta = 5, output = 123 })",
            "shell.compositor.cycle_xkb_layout(0/0)",
            "shell.compositor.cycle_xkb_layout(1.5)",
            "shell.compositor.set_xkb_layout(-1)",
            "shell.compositor.set_xkb_layout(0/0)",
            "shell.compositor.set_night_light(true, 0/0)",
            "shell.theme.preview_colors(0/0)",
            "shell.theme.preview_colors(math.huge)",
            "shell.theme.preview_colors(true)",
            "shell.theme.preview_colors({ slug = 123 })",
            r#"shell.theme.remove("")"#,
            "shell.theme.remove(0/0)",
            "shell.theme.set_text_size(0/0)",
            "shell.theme.set_text_size(math.huge)",
            "shell.theme.set_text_size(1e300)",
            "shell.theme.set_text_size(0)",
            "shell.theme.set_text_size(-12)",
            "shell.theme.set_text_size({ size = 0/0 })",
        ],
    );
}

#[test]
fn brightness_validates_later_aliases_but_forwards_only_the_first_match() {
    let (lua, bridge, _) = setup_shell(&[ExtensionCapability::Compositor]);
    lua.load(r#"
        shell.monitor.brightness_set({ percent = 20, value = 30, connector = " DP-1 ", output = "DP-2" })
        shell.monitor.brightness_get({ connector = "  ", name = "DP-3", extra = true })
    "#).exec().expect("valid aliases");
    assert_eq!(
        bridge.take_calls(),
        vec![
            call(
                "compositor",
                "brightness_set",
                json!({"percent":20,"connector":"DP-1"})
            ),
            call("compositor", "brightness_get", json!({"name":"DP-3"})),
        ]
    );
    for (script, message) in [
        (
            "shell.monitor.brightness_set({ percent = 20, value = 101, output = false })",
            "expects integer percent in 0..=100, got 101",
        ),
        (
            "shell.monitor.brightness_adjust({ delta = 0, step = 1.5 })",
            "expects a finite 32-bit integer, got 1.5",
        ),
        (
            "shell.monitor.brightness_get({ name = 'DP-3', output = false })",
            "expects optional string connector/output, got boolean",
        ),
        (
            "shell.monitor.brightness_get({ connector = ' ', extra = true })",
            "expects optional string `connector`/`monitor`/`name`/`output`",
        ),
    ] {
        let err = lua.load(script).exec().expect_err(script);
        assert!(err.to_string().contains(message), "{err}");
    }
    assert!(bridge.take_calls().is_empty());
}
