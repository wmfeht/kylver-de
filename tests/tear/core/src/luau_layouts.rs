// SPDX-License-Identifier: MIT

mod multi;
mod scroll;

use kylver_tear_support::composite::Composite;

pub fn test() -> Composite {
    Composite::new("luau-layouts", "Bundled Luau layouts: kylver.scroll, dwindle, master, and floating with layout switching, grabs, overview, resize, and hot-reload")
        .part(scroll::ScrollPart)
        .part(multi::MultiLayoutPart)
}
