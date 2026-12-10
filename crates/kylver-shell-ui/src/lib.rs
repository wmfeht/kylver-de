//! Concrete Rune UI chrome for `kylver-shell`: 5-zone status bar, declarative `ViewNode` renderer,
//! centered launcher, quick settings / control center, dock, notifications/OSD, and Unified
//! Interactive Settings.

pub mod bar;
pub mod start_menu;

pub use bar::{
    BAR_HEIGHT, BarBackgroundMode, BarChromePalette, BarGlyph, BarIconButtonSpec, BarMetrics,
    BarSlotKind, DEFAULT_MIN_WORKSPACES, FiveZoneBarOptions, FiveZoneGeometry, FiveZoneSizes,
    FiveZoneSlots, RightIndicatorsHook, STATUS_BAR_ID, STATUS_BAR_SLICES, StatusBar,
    StatusBarActionSink, StatusBarState, WorkspacePillItem, ZoneSpan, bar_icon_button,
    bar_icon_button_el, bar_panel_id, compose_five_zone_bar, compute_five_zone_geometry,
    compute_five_zone_geometry_with_notch, status_bar_driver, status_bar_factory, status_bar_view,
};
pub use start_menu::{
    ContextMenuOrigin, ContextMenuState, HomeFocus, OMACAST_HEIGHT, OMACAST_PIN_GRID_COLS,
    OMACAST_WIDTH, PIN_GRID_COLS, PinnedTile, QUERY_FIELD_KEY, RECENT_FOLDER_ID, START_MENU_HEIGHT,
    START_MENU_ID, START_MENU_SLICES, START_MENU_WIDTH, SearchRow, SearchSection, StartMenu,
    StartMenuState, TreeRow, TreeRowKind, ViewMode,
};
