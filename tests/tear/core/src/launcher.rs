// SPDX-License-Identifier: MIT

mod pins;
mod search;

use kylver_tear_support::composite::Composite;

pub fn test() -> Composite {
    Composite::new("launcher", "Launcher PinStore folders and persistence, menu tree, route parsing/resolution, ranked search, exec parsing, and XBEL recent files")
        .part(pins::PinsPart)
        .part(search::SearchPart)
}
