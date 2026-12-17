// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::{ControlRequest, ControlResponse};

use super::format_response;

mod commands;
mod input;
mod selection;
mod session;
mod status;
mod sync;

#[test]
fn table_aligns_columns_wider_than_u16_by_character_count() {
    let wide = "é".repeat(65_536);
    let expected = format!("X{}  STATE\n{wide}  -", " ".repeat(65_535));
    let table = super::table::format_table(&["X", "STATE"], &[vec![wide, "-".to_owned()]]);
    assert_eq!(table, expected);
}

fn assert_contains(output: &str, expected: &[&str]) {
    for fragment in expected {
        assert!(
            output.contains(fragment),
            "missing {fragment:?} in {output:?}"
        );
    }
}
