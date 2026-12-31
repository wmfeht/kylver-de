// SPDX-License-Identifier: MIT

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettingsDestination {
    pub slug: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub icon: &'static str,
    pub aliases: &'static [&'static str],
    pub direct_in_launcher: bool,
}

pub const SETTINGS_DESTINATIONS: &[SettingsDestination] = &[
    SettingsDestination {
        slug: "appearance",
        title: "Appearance",
        description: "Theme, font, roundness, glow",
        icon: "palette",
        aliases: &["theme", "style", "themes"],
        direct_in_launcher: true,
    },
    SettingsDestination {
        slug: "app-sync",
        title: "App Sync",
        description: "External themes, tone, reducers",
        icon: "refresh",
        aliases: &["appsync", "sync", "theme-sync", "tone"],
        direct_in_launcher: false,
    },
    SettingsDestination {
        slug: "bar",
        title: "Bar",
        description: "Edge, background, 5-zone layout",
        icon: "monitor",
        aliases: &["panel", "zones"],
        direct_in_launcher: true,
    },
    SettingsDestination {
        slug: "launcher",
        title: "Launcher",
        description: "Windows, recents, pins",
        icon: "layout-grid",
        aliases: &["startmenu", "menu", "pins"],
        direct_in_launcher: true,
    },
    SettingsDestination {
        slug: "notifications",
        title: "Notifications",
        description: "Anchor, decks, timeouts, rules",
        icon: "bell",
        aliases: &["notification", "notif", "toasts", "dnd"],
        direct_in_launcher: true,
    },
    SettingsDestination {
        slug: "window-styles",
        title: "Window styles",
        description: "Borders, glow, shadows",
        icon: "app-window",
        aliases: &["windowstyles", "window-style", "styles", "borders"],
        direct_in_launcher: false,
    },
    SettingsDestination {
        slug: "windows",
        title: "Windows & Workspaces",
        description: "Layout, gaps, workspace behavior",
        icon: "layout-master",
        aliases: &[
            "windows-workspaces",
            "windows-and-workspaces",
            "workspaces",
            "workspace",
            "tiling",
            "layouts",
            "layout",
            "gaps",
        ],
        direct_in_launcher: false,
    },
    SettingsDestination {
        slug: "keybinds",
        title: "Keybinds",
        description: "Keyboard shortcuts, chords & keybinds.luau",
        icon: "keyboard",
        aliases: &[
            "keybind",
            "keys",
            "shortcuts",
            "hotkeys",
            "keyboard-shortcuts",
        ],
        direct_in_launcher: true,
    },
    SettingsDestination {
        slug: "extensions",
        title: "Extensions & Scripts",
        description: "Luau plugins, layouts, chrome",
        icon: "code",
        aliases: &["extension", "widgets", "plugins", "scripts", "luau"],
        direct_in_launcher: true,
    },
    SettingsDestination {
        slug: "displays",
        title: "Displays & Color",
        description: "Arrangement, scale, Night Light",
        icon: "monitor",
        aliases: &[
            "display",
            "monitors",
            "monitor",
            "night-light",
            "nightlight",
            "color",
        ],
        direct_in_launcher: false,
    },
    SettingsDestination {
        slug: "input",
        title: "Input",
        description: "Keyboard, mouse, touchpad, cursor",
        icon: "keyboard",
        aliases: &["keyboard", "mouse", "touchpad", "cursor"],
        direct_in_launcher: false,
    },
    SettingsDestination {
        slug: "audio",
        title: "Audio",
        description: "Output, mic meter, app mixer",
        icon: "volume",
        aliases: &["sound", "volume", "mic", "pipewire"],
        direct_in_launcher: false,
    },
    SettingsDestination {
        slug: "network",
        title: "Network",
        description: "Ethernet, Wi-Fi, saved, VPN",
        icon: "wifi",
        aliases: &["wifi", "wi-fi", "ethernet", "vpn"],
        direct_in_launcher: false,
    },
    SettingsDestination {
        slug: "bluetooth",
        title: "Bluetooth",
        description: "Adapter, paired & nearby devices",
        icon: "bluetooth",
        aliases: &["bt"],
        direct_in_launcher: false,
    },
    SettingsDestination {
        slug: "power-lock",
        title: "Power",
        description: "Battery, lid, idle, lock screen",
        icon: "lock",
        aliases: &[
            "powerlock",
            "power",
            "battery",
            "idle",
            "lock",
            "lockscreen",
        ],
        direct_in_launcher: false,
    },
    SettingsDestination {
        slug: "startup",
        title: "Startup Apps",
        description: "XDG autostart applications",
        icon: "rocket",
        aliases: &["autostart", "startup-apps"],
        direct_in_launcher: false,
    },
    SettingsDestination {
        slug: "updates",
        title: "Updates",
        description: "Install source, release channel, update notifications",
        icon: "download",
        aliases: &["update", "upgrade", "version", "channel", "releases"],
        direct_in_launcher: false,
    },
    SettingsDestination {
        slug: "system",
        title: "System & Diagnostics",
        description: "Health, editor, reload, paths",
        icon: "sliders",
        aliases: &[
            "integrations",
            "editor",
            "ipc",
            "about",
            "diagnostics",
            "info",
        ],
        direct_in_launcher: false,
    },
];

#[must_use]
pub fn resolve_settings_page_slug(raw: &str) -> Option<&'static str> {
    let normalized = raw.trim().to_ascii_lowercase();
    if normalized.is_empty() {
        return None;
    }
    SETTINGS_DESTINATIONS
        .iter()
        .filter(|dest| dest.slug != "updates" || kylver_tokens::updates::updater_enabled())
        .find(|dest| dest.slug == normalized || dest.aliases.contains(&normalized.as_str()))
        .map(|dest| dest.slug)
}

pub fn direct_launcher_settings_destinations() -> impl Iterator<Item = &'static SettingsDestination>
{
    SETTINGS_DESTINATIONS
        .iter()
        .filter(|dest| dest.direct_in_launcher)
}
