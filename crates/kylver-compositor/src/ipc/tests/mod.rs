// SPDX-License-Identifier: MIT

use kylver_core::{Action, LayoutValue, WindowId};
use kylver_protocol::ipc::{
    CaptureAction, ControlRequest, ControlResponse, DecorationCommand, Direction, DpmsAction,
    InputCommand, LockAction, MonitorCommand, NightLightCommand, OverviewAction, SyncCommand,
    ThemeCommand, WallpaperCommand,
};
use std::{
    collections::BTreeMap,
    fs,
    io::{Read, Write},
    os::unix::net::{UnixListener, UnixStream},
    path::Path,
    time::Duration,
};

use serde_json::json;

use super::{
    dispatch::{DispatchOutcome, handle_request},
    layout::{MAX_JSON_LAYOUT_VALUE_DEPTH, json_to_layout_value},
    server::{IpcServer, accept_peer_if_authorized},
    shell::{
        BLUETOOTH_SHELL_REPLY_TIMEOUT, SHELL_REPLY_TIMEOUT, SHELL_RESTART_TIMEOUT,
        SYNC_SHELL_COMMAND_ACTION, SYNC_SHELL_COMMAND_TARGET, SYNC_SHELL_REPLY_TIMEOUT,
        format_shell_reply,
    },
};
use crate::{
    shell_protocol::ShellCommandReply, shell_supervisor::ShellOwnershipMode, state::KylverState,
};

mod input;
mod layouts;
mod overview;
mod rules;
mod session;
mod settings_stash;
mod sync;
mod workflows;

mod lock;

#[test]
fn converts_json_values_to_layout_values() {
    assert_eq!(json_to_layout_value(json!(null), 0), LayoutValue::Null);
    assert_eq!(
        json_to_layout_value(json!(true), 0),
        LayoutValue::Bool(true)
    );
    assert_eq!(json_to_layout_value(json!(-42), 0), LayoutValue::Int(-42));
    assert_eq!(
        json_to_layout_value(json!(0.75), 0),
        LayoutValue::Float(0.75)
    );
    assert_eq!(
        json_to_layout_value(json!("+10%"), 0),
        LayoutValue::String("+10%".to_owned())
    );
    assert_eq!(
        json_to_layout_value(json!([1, "a", false]), 0),
        LayoutValue::List(vec![
            LayoutValue::Int(1),
            LayoutValue::String("a".to_owned()),
            LayoutValue::Bool(false),
        ])
    );
    assert_eq!(
        json_to_layout_value(json!({ "k": 3 }), 0),
        LayoutValue::Map(BTreeMap::from([("k".to_owned(), LayoutValue::Int(3))]))
    );
    assert_eq!(
        json_to_layout_value(json!("too-deep"), MAX_JSON_LAYOUT_VALUE_DEPTH),
        LayoutValue::Null
    );
}

#[cfg(debug_assertions)]
#[test]
fn broker_scene_window_mode_selects_exactly_one_backend() {
    use super::{WindowKind, window_kind};

    assert_eq!(window_kind("1"), Some(WindowKind::Native));
    assert_eq!(window_kind("xwayland"), Some(WindowKind::Xwayland));
    for value in ["", "0", "all", "1,xwayland", "XWayland", "xwayland "] {
        assert_eq!(window_kind(value), None);
    }
}
