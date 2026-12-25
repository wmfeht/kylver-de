// SPDX-License-Identifier: MIT

use kylver_kit::IconName;

use rune::Tx;

use super::SettingsState;
use crate::host::ConfigFileKind;
use crate::pages;
use crate::search::SearchQuery;

/// Logical left-rail navigation section grouping related [`SettingsPage`]s.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum NavSection {
    /// Theme, app sync, bar, launcher, and notification personalization.
    Personalization,
    /// Keyboard shortcuts and Luau extensions/scripts.
    Workspace,
    /// Displays, input hardware, audio, network, and Bluetooth.
    Devices,
    /// Power/lock, startup apps, system integrations, and about/diagnostics.
    System,
}

impl NavSection {
    /// Uppercase left-rail section heading label.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::Personalization => "PERSONALIZATION",
            Self::Workspace => "DESKTOP",
            Self::Devices => "DEVICES & CONNECTIVITY",
            Self::System => "SYSTEM",
        }
    }

    /// Stable lowercase key used for Rune element keys.
    #[must_use]
    pub const fn key(self) -> &'static str {
        match self {
            Self::Personalization => "personalization",
            Self::Workspace => "desktop",
            Self::Devices => "devices",
            Self::System => "system",
        }
    }
}

/// Active page inside the Kylver Settings window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SettingsPage {
    /// Theme library, swatches, wallpaper, decoration pack, fonts, shape, scrollbars, glass,
    /// effects & motion.
    #[default]
    Appearance,
    /// External theme & settings sync, global ThemeTone, per-target overrides, diff preview &
    /// Luau reducer customization.
    AppSync,
    /// Bar edge, background, scale, floating margins, behavior toggles, and 5-zone builder.
    Bar,
    /// Open windows, recents, top inset, providers, and `pins.toml` management.
    Launcher,
    /// Live D-Bus notification daemon status, DND, test toast, anchor, decks, timeouts, muted apps.
    Notifications,
    Windows,
    /// Declarative keybind chord rebinding (`keybinds.toml`) + `keybinds.luau` editor handoff.
    Keybinds,
    /// Programmatic Luau scripts (layouts, decorations) + installed shell extensions & settings.
    Extensions,
    /// Multi-monitor arrangement, mode/scale/rotation, backlight/DDC brightness, and Night Light.
    Displays,
    /// Keyboard XKB layouts & repeat, mouse pointer profile, touchpad gestures, and cursor theme.
    Input,
    /// PipeWire output/input selection, live mic level meter, per-app mixer, and system sounds.
    Audio,
    /// Active Ethernet/Wi-Fi telemetry, available networks, saved profiles, and VPN toggles.
    Network,
    /// BlueZ adapter controls, discovery scanning, paired devices, and nearby pairing.
    Bluetooth,
    /// Power profiles, battery telemetry & charge limit, lid/button actions, idle & lock screen.
    PowerLock,
    /// XDG autostart `.desktop` applications launched at session login.
    Startup,
    /// Preferred editor, compositor IPC socket, XDG Desktop Portal & session integrations.
    System,
    /// Identity card, extension health summary, configuration paths, reload & reset maintenance.
    About,
}

impl SettingsPage {
    /// All seventeen settings pages in left-rail declaration order.
    pub const ALL: [Self; 17] = [
        Self::Appearance,
        Self::AppSync,
        Self::Bar,
        Self::Launcher,
        Self::Notifications,
        Self::Windows,
        Self::Keybinds,
        Self::Extensions,
        Self::Displays,
        Self::Input,
        Self::Audio,
        Self::Network,
        Self::Bluetooth,
        Self::PowerLock,
        Self::Startup,
        Self::System,
        Self::About,
    ];

    /// Parses a case-insensitive page slug or alias (used by CLI, single-instance socket, and
    /// `kylverctl settings [page]`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let slug = kylver_services::launcher::resolve_settings_page_slug(raw)?;
        match slug {
            "appearance" => Some(Self::Appearance),
            "app-sync" => Some(Self::AppSync),
            "bar" => Some(Self::Bar),
            "launcher" => Some(Self::Launcher),
            "notifications" => Some(Self::Notifications),
            "windows" => Some(Self::Windows),
            "keybinds" => Some(Self::Keybinds),
            "extensions" => Some(Self::Extensions),
            "displays" => Some(Self::Displays),
            "input" => Some(Self::Input),
            "audio" => Some(Self::Audio),
            "network" => Some(Self::Network),
            "bluetooth" => Some(Self::Bluetooth),
            "power-lock" => Some(Self::PowerLock),
            "startup" => Some(Self::Startup),
            "system" => Some(Self::System),
            "about" => Some(Self::About),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettingRowLink {
    pub page: SettingsPage,
    pub scroll_key: &'static str,
    pub focus_key: &'static str,
}

/// Parsed cold- or hot-launch deep-link target supporting `page#section[:connector]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageTarget {
    /// Target settings page.
    pub page: SettingsPage,
    /// Optional intra-page section anchor (e.g. `"hdr"`).
    pub section: Option<String>,
    /// Optional display connector hint (e.g. `"DP-1"`).
    pub connector: Option<String>,
}

impl PageTarget {
    /// Creates a plain [`PageTarget`] targeting `page` with no section or connector anchor.
    #[must_use]
    pub const fn from_page(page: SettingsPage) -> Self {
        Self {
            page,
            section: None,
            connector: None,
        }
    }
}

impl Default for PageTarget {
    fn default() -> Self {
        Self::from_page(SettingsPage::default())
    }
}

impl From<SettingsPage> for PageTarget {
    fn from(page: SettingsPage) -> Self {
        Self::from_page(page)
    }
}

/// Parses `page`, `page#section`, or `page#section:connector` (mapping bare `"hdr"` to
/// `(Displays, Some("hdr"), None)`).
#[must_use]
pub fn parse_page_target(raw: &str) -> Option<PageTarget> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (page_part, rest) = match trimmed.split_once('#') {
        Some((p, r)) => (p.trim(), Some(r.trim())),
        None => (trimmed, None),
    };
    let (page, fallback_section) = if page_part.eq_ignore_ascii_case("hdr") {
        (SettingsPage::Displays, Some("hdr"))
    } else {
        (SettingsPage::parse(page_part)?, None)
    };
    let (section, connector) = match rest.filter(|r| !r.is_empty()) {
        Some(r) => match r.split_once(':') {
            Some((s, c)) => {
                let sec = s.trim().to_ascii_lowercase();
                let conn = c.trim();
                (
                    (!sec.is_empty()).then_some(sec),
                    (!conn.is_empty()).then(|| conn.to_owned()),
                )
            }
            None => (Some(r.to_ascii_lowercase()), None),
        },
        None => (fallback_section.map(str::to_owned), None),
    };
    Some(PageTarget {
        page,
        section,
        connector,
    })
}

/// Maps a deep-link section anchor name to its Rune scroll element key.
#[must_use]
pub(crate) fn scroll_key_for_section(section: &str) -> Option<String> {
    match section.trim().to_ascii_lowercase().as_str() {
        "hdr" => Some("displays-hdr-section".to_owned()),
        "lock-keys" | "lockscreen-keys" => Some("power-lock-keys-section".to_owned()),
        "workspaces" | "workspace" => Some("windows-workspaces-section".to_owned()),
        "spacing" | "gaps" => Some("windows-spacing-section".to_owned()),
        "layout" | "tiling" => Some("windows-layout-section".to_owned()),
        _ => None,
    }
}

impl SettingsPage {
    /// Logical left-rail [`NavSection`] containing this page.
    #[must_use]
    pub const fn section(self) -> NavSection {
        match self {
            Self::Appearance | Self::AppSync | Self::Bar | Self::Launcher | Self::Notifications => {
                NavSection::Personalization
            }
            Self::Windows | Self::Keybinds | Self::Extensions => NavSection::Workspace,
            Self::Displays | Self::Input | Self::Audio | Self::Network | Self::Bluetooth => {
                NavSection::Devices
            }
            Self::PowerLock | Self::Startup | Self::System | Self::About => NavSection::System,
        }
    }

    /// Display title rendered in the main topbar.
    #[must_use]
    pub const fn title(self) -> &'static str {
        self.title_and_key().0
    }

    #[must_use]
    pub const fn config_files(self) -> &'static [ConfigFileKind] {
        match self {
            Self::Appearance
            | Self::Bar
            | Self::Launcher
            | Self::Notifications
            | Self::Windows
            | Self::Extensions
            | Self::Audio => &[ConfigFileKind::Shell],
            Self::PowerLock | Self::System | Self::About => {
                &[ConfigFileKind::Shell, ConfigFileKind::Keybinds]
            }
            Self::Keybinds => &[ConfigFileKind::Keybinds],
            Self::Input => &[ConfigFileKind::Input],
            Self::AppSync => &[ConfigFileKind::Sync],
            Self::Displays | Self::Network | Self::Bluetooth | Self::Startup => &[],
        }
    }

    /// Stable canonical slug key used for UI element keys, navigation, and reset scopes.
    #[must_use]
    pub const fn key(self) -> &'static str {
        self.title_and_key().1
    }

    const fn title_and_key(self) -> (&'static str, &'static str) {
        match self {
            Self::Appearance => ("Appearance", "appearance"),
            Self::AppSync => ("App Sync", "app-sync"),
            Self::Bar => ("Bar", "bar"),
            Self::Launcher => ("Launcher", "launcher"),
            Self::Notifications => ("Notifications", "notifications"),
            Self::Windows => ("Windows & Workspaces", "windows"),
            Self::Keybinds => ("Keybinds", "keybinds"),
            Self::Extensions => ("Extensions & Scripts", "extensions"),
            Self::Displays => ("Displays & Color", "displays"),
            Self::Input => ("Input", "input"),
            Self::Audio => ("Audio", "audio"),
            Self::Network => ("Network", "network"),
            Self::Bluetooth => ("Bluetooth", "bluetooth"),
            Self::PowerLock => ("Power & Lock", "power-lock"),
            Self::Startup => ("Startup Apps", "startup"),
            Self::System => ("System & Integrations", "system"),
            Self::About => ("About & Diagnostics", "about"),
        }
    }
}

/// Left-rail navigation item descriptor.
#[derive(Clone, Copy, Debug)]
pub struct NavEntry {
    /// Target settings page.
    pub page: SettingsPage,
    /// Primary rail label.
    pub label: &'static str,
    /// Short muted subtitle underneath the label.
    pub subtitle: &'static str,
    /// Lucide vector icon.
    pub icon: IconName,
}

/// Grouped section of left-rail navigation entries.
#[derive(Clone, Copy, Debug)]
pub struct NavGroup {
    /// Logical section category.
    pub section: NavSection,
    /// Uppercase section header title.
    pub title: &'static str,
    /// Ordered navigation entries within this section.
    pub entries: &'static [NavEntry],
}

const PERSONALIZATION_ENTRIES: [NavEntry; 5] = [
    NavEntry {
        page: SettingsPage::Appearance,
        label: "Appearance",
        subtitle: "Theme, font, roundness, glow",
        icon: IconName::Palette,
    },
    NavEntry {
        page: SettingsPage::AppSync,
        label: "App Sync",
        subtitle: "External themes, tone, reducers",
        icon: IconName::Refresh,
    },
    NavEntry {
        page: SettingsPage::Bar,
        label: "Bar",
        subtitle: "Edge, background, 5-zone layout",
        icon: IconName::Monitor,
    },
    NavEntry {
        page: SettingsPage::Launcher,
        label: "Launcher",
        subtitle: "Windows, recents, pins",
        icon: IconName::Launcher,
    },
    NavEntry {
        page: SettingsPage::Notifications,
        label: "Notifications",
        subtitle: "Anchor, decks, timeouts, rules",
        icon: IconName::Bell,
    },
];

const WORKSPACE_ENTRIES: [NavEntry; 3] = [
    NavEntry {
        page: SettingsPage::Windows,
        label: "Windows & Workspaces",
        subtitle: "Layout, gaps, workspace behavior",
        icon: IconName::LayoutMaster,
    },
    NavEntry {
        page: SettingsPage::Keybinds,
        label: "Keybinds",
        subtitle: "Shortcut chords & keybinds.luau",
        icon: IconName::Keyboard,
    },
    NavEntry {
        page: SettingsPage::Extensions,
        label: "Extensions",
        subtitle: "Luau plugins, layouts, chrome",
        icon: IconName::Code,
    },
];

const DEVICES_ENTRIES: [NavEntry; 5] = [
    NavEntry {
        page: SettingsPage::Displays,
        label: "Displays & Color",
        subtitle: "Arrangement, scale, Night Light",
        icon: IconName::Monitor,
    },
    NavEntry {
        page: SettingsPage::Input,
        label: "Input",
        subtitle: "Keyboard, mouse, touchpad, cursor",
        icon: IconName::Keyboard,
    },
    NavEntry {
        page: SettingsPage::Audio,
        label: "Audio",
        subtitle: "Output, mic meter, app mixer",
        icon: IconName::Volume,
    },
    NavEntry {
        page: SettingsPage::Network,
        label: "Network",
        subtitle: "Ethernet, Wi-Fi, saved, VPN",
        icon: IconName::Wifi,
    },
    NavEntry {
        page: SettingsPage::Bluetooth,
        label: "Bluetooth",
        subtitle: "Adapter, paired & nearby devices",
        icon: IconName::Bluetooth,
    },
];

const SYSTEM_ENTRIES: [NavEntry; 4] = [
    NavEntry {
        page: SettingsPage::PowerLock,
        label: "Power & Lock",
        subtitle: "Profiles, battery, idle, locker",
        icon: IconName::Lock,
    },
    NavEntry {
        page: SettingsPage::Startup,
        label: "Startup Apps",
        subtitle: "XDG autostart applications",
        icon: IconName::Rocket,
    },
    NavEntry {
        page: SettingsPage::System,
        label: "System",
        subtitle: "Editor, IPC socket, portal",
        icon: IconName::Sliders,
    },
    NavEntry {
        page: SettingsPage::About,
        label: "About",
        subtitle: "Versions, paths, diagnostics",
        icon: IconName::Info,
    },
];

/// Grouped left-rail navigation sections for all 16 Settings pages.
pub const NAV_GROUPS: &[NavGroup] = &[
    NavGroup {
        section: NavSection::Personalization,
        title: NavSection::Personalization.title(),
        entries: &PERSONALIZATION_ENTRIES,
    },
    NavGroup {
        section: NavSection::Workspace,
        title: NavSection::Workspace.title(),
        entries: &WORKSPACE_ENTRIES,
    },
    NavGroup {
        section: NavSection::Devices,
        title: NavSection::Devices.title(),
        entries: &DEVICES_ENTRIES,
    },
    NavGroup {
        section: NavSection::System,
        title: NavSection::System.title(),
        entries: &SYSTEM_ENTRIES,
    },
];

/// Flat canonical left-rail navigation entries for all 17 pages.
pub const NAV_ENTRIES: [NavEntry; 17] = [
    PERSONALIZATION_ENTRIES[0],
    PERSONALIZATION_ENTRIES[1],
    PERSONALIZATION_ENTRIES[2],
    PERSONALIZATION_ENTRIES[3],
    PERSONALIZATION_ENTRIES[4],
    WORKSPACE_ENTRIES[0],
    WORKSPACE_ENTRIES[1],
    WORKSPACE_ENTRIES[2],
    DEVICES_ENTRIES[0],
    DEVICES_ENTRIES[1],
    DEVICES_ENTRIES[2],
    DEVICES_ENTRIES[3],
    DEVICES_ENTRIES[4],
    SYSTEM_ENTRIES[0],
    SYSTEM_ENTRIES[1],
    SYSTEM_ENTRIES[2],
    SYSTEM_ENTRIES[3],
];

impl SettingsState {
    /// Returns `true` if `page` contains any setting matching [`Self::search_query`].
    #[must_use]
    pub fn page_matches_search(&self, page: SettingsPage) -> bool {
        let query = SearchQuery::parse(&self.search_query.text);
        if query.is_empty() {
            return true;
        }
        match page {
            SettingsPage::Appearance => pages::appearance::matches_query(self, &query),
            SettingsPage::AppSync => pages::app_sync::matches_query(self, &query),
            SettingsPage::Bar => pages::bar::matches_query(self, &query),
            SettingsPage::Launcher => pages::launcher::matches_query(self, &query),
            SettingsPage::Notifications => pages::notifications::matches_query(self, &query),
            SettingsPage::Windows => pages::windows::matches_query(self, &query),
            SettingsPage::Keybinds => pages::keybinds::matches_query(self, &query),
            SettingsPage::Extensions => pages::extensions::matches_query(self, &query),
            SettingsPage::Displays => pages::displays::matches_query(self, &query),
            SettingsPage::Input => pages::input::matches_query(self, &query),
            SettingsPage::Audio => pages::audio::matches_query(self, &query),
            SettingsPage::Network => pages::network::matches_query(self, &query),
            SettingsPage::Bluetooth => pages::bluetooth::matches_query(self, &query),
            SettingsPage::PowerLock => pages::power_lock::matches_query(self, &query),
            SettingsPage::Startup => pages::startup::matches_query(self, &query),
            SettingsPage::System => pages::system::matches_query(self, &query),
            SettingsPage::About => pages::about::matches_query(self, &query),
        }
    }

    /// Lists all [`SettingsPage`]s matching the current [`Self::search_query`].
    #[must_use]
    pub fn matching_pages(&self) -> Vec<SettingsPage> {
        SettingsPage::ALL
            .into_iter()
            .filter(|&p| self.page_matches_search(p))
            .collect()
    }

    pub(super) fn save_current_page_scroll(&mut self) {
        if self.pending_scroll_target.is_some() {
            return;
        }
        if self.nav.page_scroll.pending_offset.is_some() {
            return;
        }
        if self.nav.page_scroll.is_awaiting_sync() {
            return;
        }
        self.nav
            .page_scroll
            .save(self.page, self.page_bar.pos().offset[1]);
    }

    pub(crate) fn flush_pending_page_scroll(&mut self, tx: &mut Tx) -> bool {
        if let Some(target_key) = self.pending_scroll_target.take() {
            self.nav.page_scroll.pending_offset = None;
            self.nav.page_scroll.mark_awaiting_sync();
            tx.scroll_into_view_in("settings-page-scroll", &target_key);
            return true;
        }
        if let Some(offset) = self.nav.page_scroll.pending_offset.take() {
            self.nav.page_scroll.mark_awaiting_sync();
            tx.scroll_to_y("settings-page-scroll", offset);
            return true;
        }
        false
    }

    pub(crate) fn flush_pending_rail_scroll(&mut self, tx: &mut Tx) -> bool {
        if !self.nav.rail.pending_scroll {
            return false;
        }
        self.nav.rail.pending_scroll = false;
        tx.scroll_into_view_in(
            "settings-rail-scroll",
            format!("settings-nav-{}", self.page.key()),
        );
        true
    }

    #[must_use]
    pub fn search_return(&self) -> Option<&crate::search_results::SearchReturnState> {
        self.nav.search_return.as_ref()
    }

    pub fn clear_search_return(&mut self) {
        self.nav.search_return = None;
    }

    pub fn is_disclosure_open(&self, id: &str, query_matches_child: bool) -> bool {
        if self.nav.expanded_disclosures.contains(id) {
            return true;
        }
        let searching = !self.search_query.text.trim().is_empty();
        searching
            && query_matches_child
            && self.nav.collapsed_search_disclosures.get(id)
                != Some(&self.search_query.content_revision())
    }

    pub fn toggle_disclosure(&mut self, id: &str, currently_open: bool) {
        if currently_open {
            self.nav.expanded_disclosures.remove(id);
            if !self.search_query.text.trim().is_empty() {
                self.nav
                    .collapsed_search_disclosures
                    .insert(id.to_owned(), self.search_query.content_revision());
            }
        } else {
            self.nav.expanded_disclosures.insert(id.to_owned());
            self.nav.collapsed_search_disclosures.remove(id);
        }
    }

    fn expand_disclosure_for_focus(&mut self, focus_key: &str) {
        if let Some(disc_id) = disclosure_for_focus_key(focus_key) {
            self.nav.expanded_disclosures.insert(disc_id.to_owned());
            self.nav.collapsed_search_disclosures.remove(disc_id);
        }
    }

    pub(crate) fn is_row_revealed(&self, key: &str) -> bool {
        self.nav.revealed_row_key.as_deref() == Some(key)
    }

    pub(crate) fn flush_pending_focus(&mut self, tx: &mut Tx) -> bool {
        let Some(focus_key) = self.nav.pending_focus_target.take() else {
            return false;
        };
        tx.focus_when_shown(focus_key, true);
        true
    }

    pub fn open_search_result(
        &mut self,
        target: crate::search_results::SearchResultTarget,
        tx: &mut Tx,
    ) {
        let query = self.search_query.text.clone();
        let origin_page = self.page;
        let return_focus = Some(format!("settings-search-result-{}", target.id));
        self.nav.search_return =
            (!query.trim().is_empty()).then_some(crate::search_results::SearchReturnState {
                page: origin_page,
                query,
                focus_key: return_focus,
            });
        self.search_query.clear();
        self.navigate_to(target.page);
        self.nav.rail.pending_scroll = true;
        self.nav.page_scroll.pending_offset = None;
        self.nav.page_scroll.mark_awaiting_sync();
        if let Some(conn) = target.connector.as_deref() {
            self.select_display(conn);
        }
        if let Some(ext_id) = target.extension_id.as_deref() {
            self.select_extension(ext_id);
        }
        if let Some(layout_id) = target.layout_id.as_deref() {
            self.select_layout_plugin(layout_id);
        }
        self.expand_disclosure_for_focus(&target.focus_key);
        self.focus_revealed_row(target.scroll_key, target.focus_key, tx);
    }

    pub fn open_setting_row(&mut self, link: SettingRowLink, tx: &mut Tx) {
        self.navigate_to(link.page);
        self.focus_revealed_row(link.scroll_key.to_owned(), link.focus_key.to_owned(), tx);
    }

    fn focus_revealed_row(&mut self, scroll_key: String, focus_key: String, tx: &mut Tx) {
        self.nav.rail.pending_scroll = true;
        self.nav.page_scroll.pending_offset = None;
        self.nav.page_scroll.mark_awaiting_sync();
        self.nav.revealed_row_key = Some(scroll_key.clone());
        self.pending_scroll_target = Some(scroll_key);
        self.nav.pending_focus_target = (!focus_key.is_empty()).then_some(focus_key);
        self.flush_pending_page_scroll(tx);
        self.flush_pending_rail_scroll(tx);
        self.flush_pending_focus(tx);
    }

    pub fn open_workspace_behavior(&mut self, tx: &mut Tx) {
        let count = kylver_services::clamp_workspace_count(self.shell_config.workspace_count);
        let focus = crate::search_results::stepper_focus_key(
            "windows-workspace-count",
            f64::from(count),
            f64::from(kylver_services::MAX_WORKSPACE_COUNT),
        );
        let target = PageTarget {
            page: SettingsPage::Windows,
            section: Some("workspaces".to_owned()),
            connector: None,
        };
        self.apply_page_target(&target);
        self.nav.page_scroll.pending_offset = None;
        self.nav.page_scroll.mark_awaiting_sync();
        self.nav.revealed_row_key = Some("settings-row-windows-workspace-count".to_owned());
        self.nav.pending_focus_target = Some(focus);
        self.flush_pending_page_scroll(tx);
        self.flush_pending_rail_scroll(tx);
        self.flush_pending_focus(tx);
    }

    pub fn return_to_search(&mut self, tx: &mut Tx) -> bool {
        let Some(ret) = self.nav.search_return.take() else {
            return false;
        };
        self.search_query.replace_text(ret.query);
        self.navigate_to(ret.page);
        self.nav.rail.pending_scroll = true;
        let focus = ret
            .focus_key
            .unwrap_or_else(|| "settings-search".to_owned());
        self.nav.pending_focus_target = Some(focus);
        self.flush_pending_rail_scroll(tx);
        self.flush_pending_focus(tx);
        true
    }
}

fn disclosure_for_focus_key(focus_key: &str) -> Option<&'static str> {
    match focus_key {
        "appearance-backdrop-blur" | "appearance-unfocused-mult" => {
            Some("appearance-transparency-tuning")
        }
        "appearance-glow-blur" | "appearance-glow-spread" => Some("appearance-glow-tuning"),
        "appearance-shadow-blur" | "appearance-shadow-spread" | "appearance-shadow-offset-y" => {
            Some("appearance-shadow-tuning")
        }
        "appearance-trans-rule-add-toggle" => Some("appearance-per-app-transparency"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::SettingsPage;

    #[test]
    fn shared_settings_destinations_round_trip_through_page_parse() {
        assert_eq!(
            SettingsPage::parse("keyboard-shortcuts"),
            Some(SettingsPage::Keybinds)
        );
        for dest in kylver_services::launcher::SETTINGS_DESTINATIONS {
            assert_eq!(
                SettingsPage::parse(dest.slug).map(SettingsPage::key),
                Some(dest.slug),
                "shared destination `{}` must round-trip",
                dest.slug
            );
        }
    }
}
