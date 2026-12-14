use kylver_protocol::ipc::{ControlRequest, ControlResponse};

use super::format_response;

mod commands;
mod input;
mod selection;
mod session;
mod status;
mod sync;

fn assert_contains(output: &str, expected: &[&str]) {
    for fragment in expected {
        assert!(
            output.contains(fragment),
            "missing {fragment:?} in {output:?}"
        );
    }
}
