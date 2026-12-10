//! Concrete Rune UI chrome for `kylver-shell`: 5-zone status bar, declarative `ViewNode` renderer,
//! centered launcher, quick settings / control center, dock, notifications/OSD, and Unified
//! Interactive Settings.

pub mod start_menu;

pub use start_menu::{
    ContextMenuOrigin, ContextMenuState, HomeFocus, OMACAST_HEIGHT, OMACAST_PIN_GRID_COLS,
    OMACAST_WIDTH, PIN_GRID_COLS, PinnedTile, QUERY_FIELD_KEY, RECENT_FOLDER_ID, START_MENU_HEIGHT,
    START_MENU_ID, START_MENU_SLICES, START_MENU_WIDTH, SearchRow, SearchSection, StartMenu,
    StartMenuState, TreeRow, TreeRowKind, ViewMode,
};
