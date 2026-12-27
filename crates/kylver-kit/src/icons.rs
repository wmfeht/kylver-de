// SPDX-License-Identifier: MIT AND ISC
// Lucide and Feather SVG notices: data/licenses/Lucide-ISC.txt

use rune::{Color, El, Icon, icon as rune_icon};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum IconStrokeContext {
    #[default]
    Interface,
    Grid,
}

#[must_use]
pub fn stroke_scale(points: f32, context: IconStrokeContext) -> f32 {
    let base = match context {
        IconStrokeContext::Interface => 1.0_f32,
        IconStrokeContext::Grid => 0.5_f32,
    };
    let large = if points.is_finite() && points > 64.0 {
        (64.0_f32 / points).powf(0.35)
    } else {
        1.0
    };
    base * large
}

macro_rules! lucide_svg {
    ($body:literal) => {
        concat!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><g fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">"#,
            $body,
            r#"</g></svg>"#
        )
    };
}

macro_rules! define_icons {
    ($( $(#[$doc:meta])* $variant:ident = $id:literal => $svg:expr, )*) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
        #[non_exhaustive]
        pub enum IconName {
            $( $(#[$doc])* $variant, )*
        }

        impl IconName {
            pub const ALL: &'static [IconName] = &[$(IconName::$variant),*];

            #[must_use]
            pub const fn id(self) -> &'static str {
                match self {
                    $(IconName::$variant => $id,)*
                }
            }

            #[must_use]
            pub fn from_id(raw: &str) -> Option<Self> {
                let normalized = raw.trim().to_ascii_lowercase().replace('_', "-");
                let lookup = |key: &str| match key {
                    $($id => Some(IconName::$variant),)*
                    _ => None,
                };
                lookup(&normalized)
                    .or_else(|| normalized.strip_prefix("kylver-").and_then(lookup))
            }
        }

        static LUCIDE_SVGS: [&str; IconName::ALL.len()] = [
            $($svg,)*
        ];

        static LUCIDE_ICONS: [Icon; IconName::ALL.len()] = [
            $(Icon::svg(concat!("kylver-", $id), $svg),)*
        ];
    };
}

const KYLVER_PANES_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="currentColor"><path fill-rule="evenodd" d="M2 5Q2 2 5 2H8V22H5Q2 22 2 19ZM10.25 2H19.25L10.25 11ZM22 4V20L14 12ZM10.25 13 19.25 22H10.25Z"/></svg>"#;

define_icons! {
    // Brand, shell, bar & launcher
    KylverLogo = "kylver-logo" => KYLVER_PANES_SVG,
    Launcher = "launcher" => lucide_svg!(r#"<rect width="7" height="7" x="3" y="3" rx="1"/><rect width="7" height="7" x="14" y="3" rx="1"/><rect width="7" height="7" x="14" y="14" rx="1"/><rect width="7" height="7" x="3" y="14" rx="1"/>"#),
    Menu = "menu" => lucide_svg!(r#"<line x1="4" x2="20" y1="12" y2="12"/><line x1="4" x2="20" y1="6" y2="6"/><line x1="4" x2="20" y1="18" y2="18"/>"#),
    Search = "search" => lucide_svg!(r#"<circle cx="11" cy="11" r="8"/><path d="m21 21-4.3-4.3"/>"#),
    List = "list" => lucide_svg!(r#"<path d="M3 12h.01"/><path d="M3 18h.01"/><path d="M3 6h.01"/><path d="M8 12h13"/><path d="M8 18h13"/><path d="M8 6h13"/>"#),
    ListFilter = "list-filter" => lucide_svg!(r#"<path d="M3 6h18"/><path d="M7 12h10"/><path d="M10 18h4"/>"#),
    Pencil = "pencil" => lucide_svg!(r#"<path d="M21.174 6.812a1 1 0 0 0-3.986-3.987L3.842 16.174a2 2 0 0 0-.5.83l-1.321 4.352a.5.5 0 0 0 .623.622l4.353-1.32a2 2 0 0 0 .83-.497z"/><path d="m15 5 4 4"/>"#),
    Settings = "settings" => lucide_svg!(r#"<path d="M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z"/><circle cx="12" cy="12" r="3"/>"#),
    Sliders = "sliders" => lucide_svg!(r#"<line x1="21" x2="14" y1="4" y2="4"/><line x1="10" x2="3" y1="4" y2="4"/><line x1="21" x2="12" y1="12" y2="12"/><line x1="8" x2="3" y1="12" y2="12"/><line x1="21" x2="16" y1="20" y2="20"/><line x1="12" x2="3" y1="20" y2="20"/><line x1="14" x2="14" y1="2" y2="6"/><line x1="8" x2="8" y1="10" y2="14"/><line x1="16" x2="16" y1="18" y2="22"/>"#),
    Palette = "palette" => lucide_svg!(r#"<circle cx="13.5" cy="6.5" r=".5" fill="currentColor"/><circle cx="17.5" cy="10.5" r=".5" fill="currentColor"/><circle cx="8.5" cy="7.5" r=".5" fill="currentColor"/><circle cx="6.5" cy="12.5" r=".5" fill="currentColor"/><path d="M12 2C6.5 2 2 6.5 2 12s4.5 10 10 10c.926 0 1.648-.746 1.648-1.688 0-.437-.18-.835-.437-1.125-.29-.289-.438-.652-.438-1.125a1.64 1.64 0 0 1 1.668-1.668h1.996c3.051 0 5.555-2.503 5.555-5.554C21.965 6.012 17.461 2 12 2z"/>"#),
    Bell = "bell" => lucide_svg!(r#"<path d="M10.268 21a2 2 0 0 0 3.464 0"/><path d="M3.262 15.326A1 1 0 0 0 4 17h16a1 1 0 0 0 .74-1.673C19.41 13.956 18 12.499 18 8A6 6 0 0 0 6 8c0 4.499-1.411 5.956-2.738 7.326"/>"#),
    BellOff = "bell-off" => lucide_svg!(r#"<path d="M10.268 21a2 2 0 0 0 3.464 0"/><path d="M17 17H4a1 1 0 0 1-.74-1.673C4.59 13.956 6 12.499 6 8a6 6 0 0 1 .258-1.742"/><path d="m2 2 20 20"/><path d="M8.668 3.01A6 6 0 0 1 18 8c0 2.687.77 4.653 1.707 6.05"/>"#),
    Clock = "clock" => lucide_svg!(r#"<circle cx="12" cy="12" r="10"/><polyline points="12 6 12 12 16 14"/>"#),
    Calendar = "calendar" => lucide_svg!(r#"<path d="M8 2v4"/><path d="M16 2v4"/><rect width="18" height="18" x="3" y="4" rx="2"/><path d="M3 10h18"/>"#),
    Terminal = "terminal" => lucide_svg!(r#"<polyline points="4 17 10 11 4 5"/><line x1="12" x2="20" y1="19" y2="19"/>"#),
    Globe = "globe" => lucide_svg!(r#"<circle cx="12" cy="12" r="10"/><path d="M12 2a14.5 14.5 0 0 0 0 20 14.5 14.5 0 0 0 0-20"/><path d="M2 12h20"/>"#),
    Code = "code" => lucide_svg!(r#"<polyline points="16 18 22 12 16 6"/><polyline points="8 6 2 12 8 18"/>"#),
    Keyboard = "keyboard" => lucide_svg!(r#"<rect width="20" height="16" x="2" y="4" rx="2"/><path d="M6 8h.001"/><path d="M10 8h.001"/><path d="M14 8h.001"/><path d="M18 8h.001"/><path d="M8 12h.001"/><path d="M12 12h.001"/><path d="M16 12h.001"/><path d="M7 16h10"/>"#),
    Monitor = "monitor" => lucide_svg!(r#"<rect width="20" height="14" x="2" y="3" rx="2"/><line x1="8" x2="16" y1="21" y2="21"/><line x1="12" x2="12" y1="17" y2="21"/>"#),
    ScreenShare = "screen-share" => lucide_svg!(r#"<path d="M13 3H4a2 2 0 0 0-2 2v10a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2v-3"/><path d="M8 21h8"/><path d="M12 17v4"/><path d="m17 8 5-5"/><path d="M17 3h5v5"/>"#),
    Activity = "activity" => lucide_svg!(r#"<path d="M22 12h-2.48a2 2 0 0 0-1.93 1.46l-2.35 8.36a.25.25 0 0 1-.48 0L9.24 2.18a.25.25 0 0 0-.48 0l-2.35 8.36A2 2 0 0 1 4.49 12H2"/>"#),
    Server = "server" => lucide_svg!(r#"<rect width="20" height="8" x="2" y="2" rx="2" ry="2"/><rect width="20" height="8" x="2" y="14" rx="2" ry="2"/><line x1="6" x2="6.01" y1="6" y2="6"/><line x1="6" x2="6.01" y1="18" y2="18"/>"#),
    Info = "info" => lucide_svg!(r#"<circle cx="12" cy="12" r="10"/><path d="M12 16v-4"/><path d="M12 8h.01"/>"#),
    Help = "help" => lucide_svg!(r#"<circle cx="12" cy="12" r="10"/><path d="M9.09 9a3 3 0 0 1 5.83 1c0 2-3 3-3 3"/><path d="M12 17h.01"/>"#),
    Warning = "warning" => lucide_svg!(r#"<path d="m21.73 18-8-14a2 2 0 0 0-3.48 0l-8 14A2 2 0 0 0 4 21h16a2 2 0 0 0 1.73-3"/><path d="M12 9v4"/><path d="M12 17h.01"/>"#),
    Error = "error" => lucide_svg!(r#"<circle cx="12" cy="12" r="10"/><path d="m15 9-6 6"/><path d="m9 9 6 6"/>"#),
    Success = "success" => lucide_svg!(r#"<circle cx="12" cy="12" r="10"/><path d="m9 12 2 2 4-4"/>"#),

    // Power & session
    Power = "power" => lucide_svg!(r#"<path d="M12 2v10"/><path d="M18.4 6.6a9 9 0 1 1-12.77.04"/>"#),
    Lock = "lock" => lucide_svg!(r#"<rect width="18" height="11" x="3" y="11" rx="2" ry="2"/><path d="M7 11V7a5 5 0 0 1 10 0v4"/>"#),
    Unlock = "unlock" => lucide_svg!(r#"<rect width="18" height="11" x="3" y="11" rx="2" ry="2"/><path d="M7 11V7a5 5 0 0 1 9.9-1"/>"#),
    Key = "key" => lucide_svg!(r#"<path d="m15.5 7.5 2.3 2.3a1 1 0 0 0 1.4 0l2.1-2.1a1 1 0 0 0 0-1.4L19 4"/><path d="m21 2-9.6 9.6"/><circle cx="7.5" cy="15.5" r="5.5"/>"#),
    User = "user" => lucide_svg!(r#"<path d="M19 21v-2a4 4 0 0 0-4-4H9a4 4 0 0 0-4 4v2"/><circle cx="12" cy="7" r="4"/>"#),
    HardDrive = "hard-drive" => lucide_svg!(r#"<line x1="22" x2="2" y1="12" y2="12"/><path d="M5.45 5.11 2 12v6a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2v-6l-3.45-6.89A2 2 0 0 0 16.76 4H7.24a2 2 0 0 0-1.79 1.11z"/><line x1="6" x2="6.01" y1="16" y2="16"/><line x1="10" x2="10.01" y1="16" y2="16"/>"#),
    Moon = "moon" => lucide_svg!(r#"<path d="M12 3a6 6 0 0 0 9 9 9 9 0 1 1-9-9Z"/>"#),
    LogOut = "log-out" => lucide_svg!(r#"<path d="M9 21H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h4"/><polyline points="16 17 21 12 16 7"/><line x1="21" x2="9" y1="12" y2="12"/>"#),
    Refresh = "refresh" => lucide_svg!(r#"<path d="M3 12a9 9 0 0 1 9-9 9.75 9.75 0 0 1 6.74 2.74L21 8"/><path d="M21 3v5h-5"/><path d="M21 12a9 9 0 0 1-9 9 9.75 9.75 0 0 1-6.74-2.74L3 16"/><path d="M8 16H3v5"/>"#),
    RotateCcw = "rotate-ccw" => lucide_svg!(r#"<path d="M3 12a9 9 0 1 0 9-9 9.75 9.75 0 0 0-6.74 2.74L3 8"/><path d="M3 3v5h5"/>"#),
    RotateCw = "rotate-cw" => lucide_svg!(r#"<path d="M21 12a9 9 0 1 1-9-9c2.52 0 4.93 1 6.74 2.74L21 8"/><path d="M21 3v5h-5"/>"#),

    // Audio
    Volume = "volume" => lucide_svg!(r#"<polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5"/><path d="M15.54 8.46a5 5 0 0 1 0 7.07"/><path d="M19.07 4.93a10 10 0 0 1 0 14.14"/>"#),
    VolumeLow = "volume-low" => lucide_svg!(r#"<polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5"/><path d="M15.54 8.46a5 5 0 0 1 0 7.07"/>"#),
    VolumeMute = "volume-mute" => lucide_svg!(r#"<polygon points="11 5 6 9 2 9 2 15 6 15 11 19 11 5"/><line x1="22" x2="16" y1="9" y2="15"/><line x1="16" x2="22" y1="9" y2="15"/>"#),
    Mic = "mic" => lucide_svg!(r#"<path d="M12 2a3 3 0 0 0-3 3v7a3 3 0 0 0 6 0V5a3 3 0 0 0-3-3Z"/><path d="M19 10v2a7 7 0 0 1-14 0v-2"/><line x1="12" x2="12" y1="19" y2="22"/>"#),
    MicOff = "mic-off" => lucide_svg!(r#"<line x1="2" x2="22" y1="2" y2="22"/><path d="M18.89 13.23A7.12 7.12 0 0 0 19 12v-2"/><path d="M5 10v2a7 7 0 0 0 12 5"/><path d="M15 9.34V5a3 3 0 0 0-5.68-1.33"/><path d="M9 9v3a3 3 0 0 0 5.12 2.12"/><line x1="12" x2="12" y1="19" y2="22"/>"#),

    // Network & Bluetooth
    Wifi = "wifi" => lucide_svg!(r#"<path d="M12 20h.01"/><path d="M2 8.82a15 15 0 0 1 20 0"/><path d="M5 12.859a10 10 0 0 1 14 0"/><path d="M8.5 16.429a5 5 0 0 1 7 0"/>"#),
    WifiOff = "wifi-off" => lucide_svg!(r#"<path d="M12 20h.01"/><path d="M8.5 16.429a5 5 0 0 1 7 0"/><path d="M5 12.859a10 10 0 0 1 5.17-2.69"/><path d="M19 12.859a10 10 0 0 0-2.007-1.523"/><path d="M2 8.82a15 15 0 0 1 4.177-2.643"/><path d="M22 8.82a15 15 0 0 0-11.288-3.764"/><path d="m2 2 20 20"/>"#),
    Ethernet = "ethernet" => lucide_svg!(r#"<path d="m15 20 3-3h2a2 2 0 0 0 2-2V6a2 2 0 0 0-2-2H4a2 2 0 0 0-2 2v9a2 2 0 0 0 2 2h2l3 3z"/><path d="M6 8v1"/><path d="M10 8v1"/><path d="M14 8v1"/><path d="M18 8v1"/>"#),
    Network = "network" => lucide_svg!(r#"<rect x="16" y="16" width="6" height="6" rx="1"/><rect x="2" y="16" width="6" height="6" rx="1"/><rect x="9" y="2" width="6" height="6" rx="1"/><path d="M5 16v-3a1 1 0 0 1 1-1h12a1 1 0 0 1 1 1v3"/><path d="M12 12V8"/>"#),
    Bluetooth = "bluetooth" => lucide_svg!(r#"<path d="m7 7 10 10-5 5V2l5 5L7 17"/>"#),
    BluetoothOff = "bluetooth-off" => lucide_svg!(r#"<path d="m17 17-5 5V12l-5 5"/><path d="m2 2 20 20"/><path d="M14.5 9.5 17 7l-5-5v4.5"/>"#),

    // Battery
    Battery = "battery" => lucide_svg!(r#"<rect width="16" height="10" x="2" y="7" rx="2" ry="2"/><line x1="22" x2="22" y1="11" y2="13"/><line x1="6" x2="6" y1="11" y2="13"/><line x1="10" x2="10" y1="11" y2="13"/><line x1="14" x2="14" y1="11" y2="13"/>"#),
    BatteryCharging = "battery-charging" => lucide_svg!(r#"<path d="M15 7h1a2 2 0 0 1 2 2v6a2 2 0 0 1-2 2h-2"/><path d="M6 7H4a2 2 0 0 0-2 2v6a2 2 0 0 0 2 2h1"/><path d="m11 7-3 5h4l-3 5"/><line x1="22" x2="22" y1="11" y2="13"/>"#),
    BatteryLow = "battery-low" => lucide_svg!(r#"<rect width="16" height="10" x="2" y="7" rx="2" ry="2"/><line x1="22" x2="22" y1="11" y2="13"/><line x1="6" x2="6" y1="11" y2="13"/>"#),

    // Media
    Play = "play" => lucide_svg!(r#"<polygon points="6 3 20 12 6 21 6 3"/>"#),
    Pause = "pause" => lucide_svg!(r#"<rect x="14" y="4" width="4" height="16" rx="1"/><rect x="6" y="4" width="4" height="16" rx="1"/>"#),
    SkipBack = "skip-back" => lucide_svg!(r#"<polygon points="19 20 9 12 19 4 19 20"/><line x1="5" x2="5" y1="19" y2="5"/>"#),
    SkipForward = "skip-forward" => lucide_svg!(r#"<polygon points="5 4 15 12 5 20 5 4"/><line x1="19" x2="19" y1="5" y2="19"/>"#),
    Music = "music" => lucide_svg!(r#"<path d="M9 18V5l12-2v13"/><circle cx="6" cy="18" r="3"/><circle cx="18" cy="16" r="3"/>"#),
    Video = "video" => lucide_svg!(r#"<path d="m16 13 5.223 3.482a.5.5 0 0 0 .777-.416V7.87a.5.5 0 0 0-.752-.432L16 10.5"/><rect x="2" y="6" width="14" height="12" rx="2"/>"#),
    Camera = "camera" => lucide_svg!(r#"<path d="M14.5 4h-5L7 7H4a2 2 0 0 0-2 2v9a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2V9a2 2 0 0 0-2-2h-3l-2.5-3z"/><circle cx="12" cy="13" r="3"/>"#),
    Crop = "crop" => lucide_svg!(r#"<path d="M6 2v14a2 2 0 0 0 2 2h14"/><path d="M18 22V8a2 2 0 0 0-2-2H2"/>"#),
    Square = "square" => lucide_svg!(r#"<rect width="16" height="16" x="4" y="4" rx="2"/>"#),
    SquareDashed = "square-dashed" => lucide_svg!(r#"<path d="M5 3a2 2 0 0 0-2 2"/><path d="M19 3a2 2 0 0 1 2 2"/><path d="M21 19a2 2 0 0 1-2 2"/><path d="M5 21a2 2 0 0 1-2-2"/><path d="M9 3h1"/><path d="M9 21h1"/><path d="M14 3h1"/><path d="M14 21h1"/><path d="M3 9v1"/><path d="M21 9v1"/><path d="M3 14v1"/><path d="M21 14v1"/>"#),
    SquareMousePointer = "square-mouse-pointer" => lucide_svg!(r#"<path d="M12.034 12.681a.498.498 0 0 1 .647-.647l9 3.5a.5.5 0 0 1-.033.943l-3.444 1.068a1 1 0 0 0-.66.66l-1.067 3.443a.5.5 0 0 1-.943.033z"/><path d="M21 11V5a2 2 0 0 0-2-2H5a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h6"/>"#),
    Image = "image" => lucide_svg!(r#"<rect width="18" height="18" x="3" y="3" rx="2" ry="2"/><circle cx="9" cy="9" r="2"/><path d="m21 15-3.086-3.086a2 2 0 0 0-2.828 0L6 21"/>"#),
    ImagePlus = "image-plus" => lucide_svg!(r#"<path d="M16 5h6"/><path d="M19 2v6"/><path d="M21 11.5V19a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h7.5"/><path d="m21 15-3.086-3.086a2 2 0 0 0-2.828 0L6 21"/><circle cx="9" cy="9" r="2"/>"#),

    // Window & chrome
    AppWindow = "app-window" => lucide_svg!(r#"<rect x="2" y="4" width="20" height="16" rx="2"/><path d="M10 4v4"/><path d="M2 8h20"/><path d="M6 4v4"/>"#),
    Minimize = "minimize" => lucide_svg!(r#"<line x1="5" x2="19" y1="12" y2="12"/>"#),
    Maximize = "maximize" => lucide_svg!(r#"<rect width="16" height="16" x="4" y="4" rx="2"/>"#),
    Restore = "restore" => lucide_svg!(r#"<rect width="12" height="12" x="4" y="8" rx="1.5"/><path d="M8 8V6a2 2 0 0 1 2-2h8a2 2 0 0 1 2 2v8a2 2 0 0 1-2 2h-2"/>"#),
    Close = "close" => lucide_svg!(r#"<path d="M18 6 6 18"/><path d="m6 6 12 12"/>"#),
    Fullscreen = "fullscreen" => lucide_svg!(r#"<path d="M8 3H5a2 2 0 0 0-2 2v3"/><path d="M21 8V5a2 2 0 0 0-2-2h-3"/><path d="M3 16v3a2 2 0 0 0 2 2h3"/><path d="M16 21h3a2 2 0 0 0 2-2v-3"/>"#),

    // Pin, files, folders & apps
    Pin = "pin" => lucide_svg!(r#"<path d="M12 17v5"/><path d="M9 10.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24V16a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-.76a2 2 0 0 0-1.11-1.79l-1.78-.9A2 2 0 0 1 15 10.76V7a1 1 0 0 1 1-1 2 2 0 0 0 0-4H8a2 2 0 0 0 0 4 1 1 0 0 1 1 1z"/>"#),
    PinOff = "pin-off" => lucide_svg!(r#"<path d="M12 17v5"/><path d="M15 9.34V7a1 1 0 0 1 1-1 2 2 0 0 0 0-4H7.89"/><path d="m2 2 20 20"/><path d="M9 9v1.76a2 2 0 0 1-1.11 1.79l-1.78.9A2 2 0 0 0 5 15.24V16a1 1 0 0 0 1 1h11"/>"#),
    Eye = "eye" => lucide_svg!(r#"<path d="M2.062 12.348a1 1 0 0 1 0-.696 10.75 10.75 0 0 1 19.876 0 1 1 0 0 1 0 .696 10.75 10.75 0 0 1-19.876 0"/><circle cx="12" cy="12" r="3"/>"#),
    EyeOff = "eye-off" => lucide_svg!(r#"<path d="M10.733 5.076a10.744 10.744 0 0 1 11.205 6.575 1 1 0 0 1 0 .696 10.747 10.747 0 0 1-1.444 2.49"/><path d="M14.084 14.158a3 3 0 0 1-4.242-4.242"/><path d="M17.479 17.499a10.75 10.75 0 0 1-15.417-5.151 1 1 0 0 1 0-.696 10.75 10.75 0 0 1 4.446-5.143"/><path d="m2 2 20 20"/>"#),
    Cloud = "cloud" => lucide_svg!(r#"<path d="M17.5 19H9a7 7 0 1 1 6.71-9h1.79a4.5 4.5 0 1 1 0 9Z"/>"#),
    Gamepad2 = "gamepad-2" => lucide_svg!(r#"<line x1="6" x2="10" y1="11" y2="11"/><line x1="8" x2="8" y1="9" y2="13"/><line x1="15" x2="15.01" y1="12" y2="12"/><line x1="18" x2="18.01" y1="10" y2="10"/><path d="M17.32 5H6.68a4 4 0 0 0-3.978 3.59c-.006.052-.01.101-.017.152C2.604 9.416 2 14.456 2 16a3 3 0 0 0 3 3c1 0 1.5-.5 2-1l1.414-1.414A2 2 0 0 1 9.828 16h4.344a2 2 0 0 1 1.414.586L17 18c.5.5 1 1 2 1a3 3 0 0 0 3-3c0-1.545-.604-6.584-.685-7.258-.007-.05-.011-.1-.017-.151A4 4 0 0 0 17.32 5z"/>"#),
    Inbox = "inbox" => lucide_svg!(r#"<polyline points="22 12 16 12 14 15 10 15 8 12 2 12"/><path d="M5.45 5.11 2 12v6a2 2 0 0 0 2 2h16a2 2 0 0 0 2-2v-6l-3.45-6.89A2 2 0 0 0 16.76 4H7.24a2 2 0 0 0-1.79 1.11z"/>"#),
    Folder = "folder" => lucide_svg!(r#"<path d="M20 20a2 2 0 0 0 2-2V8a2 2 0 0 0-2-2h-7.9a2 2 0 0 1-1.69-.9L9.6 3.9A2 2 0 0 0 7.93 3H4a2 2 0 0 0-2 2v13a2 2 0 0 0 2 2Z"/>"#),
    FolderOpen = "folder-open" => lucide_svg!(r#"<path d="m6 14 1.5-2.9A2 2 0 0 1 9.24 10H20a2 2 0 0 1 1.94 2.5l-1.54 6a2 2 0 0 1-1.95 1.5H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h3.9a2 2 0 0 1 1.69.9l.81 1.2a2 2 0 0 0 1.67.9H18a2 2 0 0 1 2 2v2"/>"#),
    File = "file" => lucide_svg!(r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/>"#),
    FileText = "file-text" => lucide_svg!(r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="M10 9H8"/><path d="M16 13H8"/><path d="M16 17H8"/>"#),
    FileCode = "file-code" => lucide_svg!(r#"<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="m10 13-2 2 2 2"/><path d="m14 17 2-2-2-2"/>"#),
    Home = "home" => lucide_svg!(r#"<path d="M15 21v-8a1 1 0 0 0-1-1h-4a1 1 0 0 0-1 1v8"/><path d="M3 10a2 2 0 0 1 .709-1.528l7-5.999a2 2 0 0 1 2.582 0l7 5.999A2 2 0 0 1 21 10v9a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2z"/>"#),
    Download = "download" => lucide_svg!(r#"<path d="M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4"/><polyline points="7 10 12 15 17 10"/><line x1="12" x2="12" y1="15" y2="3"/>"#),
    Trash = "trash" => lucide_svg!(r#"<path d="M3 6h18"/><path d="M19 6v14c0 1-1 2-2 2H7c-1 0-2-1-2-2V6"/><path d="M8 6V4c0-1 1-2 2-2h4c1 0 2 1 2 2v2"/>"#),
    Copy = "copy" => lucide_svg!(r#"<rect width="14" height="14" x="8" y="8" rx="2" ry="2"/><path d="M4 16c-1.1 0-2-.9-2-2V4c0-1.1.9-2 2-2h10c1.1 0 2 .9 2 2"/>"#),
    Clipboard = "clipboard" => lucide_svg!(r#"<rect width="8" height="4" x="8" y="2" rx="1" ry="1"/><path d="M16 4h2a2 2 0 0 1 2 2v14a2 2 0 0 1-2 2H6a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2h2"/>"#),
    ExternalLink = "external-link" => lucide_svg!(r#"<path d="M15 3h6v6"/><path d="M10 14 21 3"/><path d="M18 13v6a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V8a2 2 0 0 1 2-2h6"/>"#),
    Apps = "apps" => lucide_svg!(r#"<rect width="7" height="7" x="14" y="3" rx="1"/><path d="M10 21V8a1 1 0 0 0-1-1H4a1 1 0 0 0-1 1v12a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-5a1 1 0 0 0-1-1H3"/>"#),
    Blocks = "blocks" => lucide_svg!(r#"<rect width="7" height="7" x="14" y="3" rx="1"/><path d="M10 21V8a1 1 0 0 0-1-1H4a1 1 0 0 0-1 1v12a1 1 0 0 0 1 1h12a1 1 0 0 0 1-1v-5a1 1 0 0 0-1-1H3"/>"#),
    Puzzle = "puzzle" => lucide_svg!(r#"<path d="M15.39 4.39a1 1 0 0 0 1.68-.474 2.5 2.5 0 1 1 3.014 3.015 1 1 0 0 0-.474 1.68l1.683 1.682a2.414 2.414 0 0 1 0 3.414L19.61 15.39a1 1 0 0 1-1.68-.474 2.5 2.5 0 1 0-3.014 3.015 1 1 0 0 1 .474 1.68l-1.683 1.682a2.414 2.414 0 0 1-3.414 0L8.61 19.61a1 1 0 0 0-1.68.474 2.5 2.5 0 1 1-3.014-3.015 1 1 0 0 0 .474-1.68l-1.683-1.682a2.414 2.414 0 0 1 0-3.414L4.39 8.61a1 1 0 0 1 1.68.474 2.5 2.5 0 1 0 3.014-3.015 1 1 0 0 1-.474-1.68l1.683-1.682a2.414 2.414 0 0 1 3.414 0z"/>"#),
    PackagePlus = "package-plus" => lucide_svg!(r#"<path d="M16 16h6"/><path d="M19 13v6"/><path d="M21 10V8a2 2 0 0 0-1-1.73l-7-4a2 2 0 0 0-2 0l-7 4A2 2 0 0 0 3 8v8a2 2 0 0 0 1 1.73l7 4a2 2 0 0 0 2 0l2-1.14"/><path d="m7.5 4.27 9 5.15"/><polyline points="3.29 7 12 12 20.71 7"/><line x1="12" x2="12" y1="22" y2="12"/>"#),
    MessageSquare = "message-square" => lucide_svg!(r#"<path d="M21 15a2 2 0 0 1-2 2H7l-4 4V5a2 2 0 0 1 2-2h14a2 2 0 0 1 2 2z"/>"#),
    Calculator = "calculator" => lucide_svg!(r#"<rect width="16" height="20" x="4" y="2" rx="2"/><line x1="8" x2="16" y1="6" y2="6"/><line x1="16" x2="16" y1="14" y2="18"/><path d="M16 10h.01"/><path d="M12 10h.01"/><path d="M8 10h.01"/><path d="M12 14h.01"/><path d="M8 14h.01"/><path d="M12 18h.01"/><path d="M8 18h.01"/>"#),
    GitBranch = "git-branch" => lucide_svg!(r#"<line x1="6" x2="6" y1="3" y2="15"/><circle cx="18" cy="6" r="3"/><circle cx="6" cy="18" r="3"/><path d="M18 9a9 9 0 0 1-9 9"/>"#),

    // UI controls & navigation
    Check = "check" => lucide_svg!(r#"<path d="M20 6 9 17l-5-5"/>"#),
    CheckCheck = "check-check" => lucide_svg!(r#"<path d="M18 6 7 17l-5-5"/><path d="m22 10-7.5 7.5L13 16"/>"#),
    Plus = "plus" => lucide_svg!(r#"<path d="M5 12h14"/><path d="M12 5v14"/>"#),
    Minus = "minus" => lucide_svg!(r#"<path d="M5 12h14"/>"#),
    ChevronLeft = "chevron-left" => lucide_svg!(r#"<path d="m15 18-6-6 6-6"/>"#),
    ChevronRight = "chevron-right" => lucide_svg!(r#"<path d="m9 18 6-6-6-6"/>"#),
    ChevronUp = "chevron-up" => lucide_svg!(r#"<path d="m18 15-6-6-6 6"/>"#),
    ChevronDown = "chevron-down" => lucide_svg!(r#"<path d="m6 9 6 6 6-6"/>"#),
    ArrowLeft = "arrow-left" => lucide_svg!(r#"<path d="m12 19-7-7 7-7"/><path d="M19 12H5"/>"#),
    ArrowRight = "arrow-right" => lucide_svg!(r#"<path d="M5 12h14"/><path d="m12 5 7 7-7 7"/>"#),
    CornerDownLeft = "corner-down-left" => lucide_svg!(r#"<polyline points="9 10 4 15 9 20"/><path d="M20 4v7a4 4 0 0 1-4 4H4"/>"#),
    ArrowUp = "arrow-up" => lucide_svg!(r#"<path d="m5 12 7-7 7 7"/><path d="M12 19V5"/>"#),
    ArrowDown = "arrow-down" => lucide_svg!(r#"<path d="M12 5v14"/><path d="m19 12-7 7-7-7"/>"#),
    CornerDownRight = "corner-down-right" => lucide_svg!(r#"<polyline points="15 10 20 15 15 20"/><path d="M4 4v7a4 4 0 0 0 4 4h12"/>"#),
    MoreHorizontal = "more-horizontal" => lucide_svg!(r#"<circle cx="12" cy="12" r="1"/><circle cx="19" cy="12" r="1"/><circle cx="5" cy="12" r="1"/>"#),
    GripVertical = "grip-vertical" => lucide_svg!(r#"<circle cx="9" cy="12" r="1"/><circle cx="9" cy="5" r="1"/><circle cx="9" cy="19" r="1"/><circle cx="15" cy="12" r="1"/><circle cx="15" cy="5" r="1"/><circle cx="15" cy="19" r="1"/>"#),

    // Compositor workspace layout icons
    LayoutMaster = "layout-master" => lucide_svg!(r#"<rect width="18" height="18" x="3" y="3" rx="2"/><path d="M12 3v18"/><path d="M12 12h9"/>"#),
    LayoutDwindle = "layout-dwindle" => lucide_svg!(r#"<rect width="18" height="18" x="3" y="3" rx="2"/><path d="M12 3v18"/><path d="M12 12h9"/><path d="M16.5 12v9"/>"#),
    LayoutScroll = "layout-scroll" => lucide_svg!(r#"<rect width="10" height="18" x="7" y="3" rx="2"/><path d="M3 6v12"/><path d="M21 6v12"/>"#),
    LayoutFloating = "layout-floating" => lucide_svg!(r#"<rect width="12" height="10" x="3" y="4" rx="2"/><rect width="12" height="10" x="9" y="10" rx="2"/>"#),
    LayoutGrid = "layout-grid" => lucide_svg!(r#"<rect width="18" height="18" x="3" y="3" rx="2"/><path d="M3 12h18"/><path d="M12 3v18"/>"#),

    // Daily-driver settings & launcher routes
    Sun = "sun" => lucide_svg!(r#"<circle cx="12" cy="12" r="4"/><path d="M12 2v2"/><path d="M12 20v2"/><path d="m4.93 4.93 1.41 1.41"/><path d="m17.66 17.66 1.41 1.41"/><path d="M2 12h2"/><path d="M20 12h2"/><path d="m6.34 17.66-1.41 1.41"/><path d="m19.07 4.93-1.41 1.41"/>"#),
    Shield = "shield" => lucide_svg!(r#"<path d="M20 13c0 5-3.5 7.5-7.66 8.95a1 1 0 0 1-.67-.01C7.5 20.5 4 18 4 13V6a1 1 0 0 1 1-1c2 0 4.5-1.2 6.24-2.72a1.17 1.17 0 0 1 1.52 0C14.51 3.81 17 5 19 5a1 1 0 0 1 1 1z"/>"#),
    ShieldAlert = "shield-alert" => lucide_svg!(r#"<path d="M20 13c0 5-3.5 7.5-7.66 8.95a1 1 0 0 1-.67-.01C7.5 20.5 4 18 4 13V6a1 1 0 0 1 1-1c2 0 4.5-1.2 6.24-2.72a1.17 1.17 0 0 1 1.52 0C14.51 3.81 17 5 19 5a1 1 0 0 1 1 1z"/><path d="M12 8v4"/><path d="M12 16h.01"/>"#),
    Mouse = "mouse" => lucide_svg!(r#"<rect x="5" y="2" width="14" height="20" rx="7"/><path d="M12 6v4"/>"#),
    Touchpad = "touchpad" => lucide_svg!(r#"<rect width="20" height="16" x="2" y="4" rx="2"/><path d="M2 14h20"/><path d="M12 20v-6"/>"#),
    Headphones = "headphones" => lucide_svg!(r#"<path d="M3 14h3a2 2 0 0 1 2 2v3a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-7a9 9 0 0 1 18 0v7a2 2 0 0 1-2 2h-1a2 2 0 0 1-2-2v-3a2 2 0 0 1 2-2h3"/>"#),
    Zap = "zap" => lucide_svg!(r#"<path d="M4 14a1 1 0 0 1-.78-1.63l9.9-10.2a.5.5 0 0 1 .86.46l-1.92 6.02A1 1 0 0 0 13 10h7a1 1 0 0 1 .78 1.63l-9.9 10.2a.5.5 0 0 1-.86-.46l1.92-6.02A1 1 0 0 0 11 14z"/>"#),
    Rocket = "rocket" => lucide_svg!(r#"<path d="M4.5 16.5c-1.5 1.26-2 5-2 5s3.74-.5 5-2c.71-.84.7-2.13-.09-2.91a2.18 2.18 0 0 0-2.91-.09z"/><path d="m12 15-3-3a22 22 0 0 1 2-3.95A12.88 12.88 0 0 1 22 2c0 2.72-.78 7.5-6 11a22.35 22.35 0 0 1-4 2z"/><path d="M9 12H4s.55-3.03 2-4c1.62-1.08 5 0 5 0"/><path d="M12 15v5s3.03-.55 4-2c1.08-1.62 0-5 0-5"/>"#),
    Smile = "smile" => lucide_svg!(r#"<circle cx="12" cy="12" r="10"/><path d="M8 14s1.5 2 4 2 4-2 4-2"/><line x1="9" x2="9.01" y1="9" y2="9"/><line x1="15" x2="15.01" y1="9" y2="9"/>"#),
    SwatchBook = "swatch-book" => lucide_svg!(r#"<path d="M11 17a4 4 0 0 1-8 0V5a2 2 0 0 1 2-2h4a2 2 0 0 1 2 2Z"/><path d="M16.7 13H19a2 2 0 0 1 2 2v4a2 2 0 0 1-2 2H7"/><path d="M 7 17h.01"/><path d="m11 8 2.3-2.3a2.4 2.4 0 0 1 3.404.004L18.6 7.6a2.4 2.4 0 0 1 .026 3.434L9.9 19.8"/>"#),
    Record = "record" => lucide_svg!(r#"<circle cx="12" cy="12" r="10"/><circle cx="12" cy="12" r="3" fill="currentColor"/>"#),
}

#[must_use]
pub const fn lucide(name: IconName) -> &'static str {
    LUCIDE_SVGS[name as usize]
}

#[must_use]
pub const fn icon(name: IconName) -> &'static Icon {
    &LUCIDE_ICONS[name as usize]
}

#[must_use]
pub fn icon_el(name: IconName, size: f32, color: Color) -> El {
    render_icon(icon(name), size, color)
}

#[must_use]
pub fn render_icon(art: &'static Icon, size: f32, color: Color) -> El {
    let safe_size = if size.is_finite() && size > 0.0 {
        size
    } else {
        16.0
    };
    rune_icon(art, safe_size)
        .icon_stroke_scale(stroke_scale(safe_size, IconStrokeContext::Interface))
        .color(color)
        .a11y_hidden()
}

#[must_use]
pub fn resolve_layout_icon(layout_id: &str) -> Option<IconName> {
    let lower = layout_id.trim().to_ascii_lowercase();
    let short = lower.rsplit('.').next().unwrap_or(&lower);
    let slug = short.strip_prefix("layout-").unwrap_or(short);
    match slug {
        "master" | "tall" | "tile" => Some(IconName::LayoutMaster),
        "dwindle" | "bsp" | "spiral" => Some(IconName::LayoutDwindle),
        "scroll" | "scrolling" | "niri" => Some(IconName::LayoutScroll),
        "floating" | "float" => Some(IconName::LayoutFloating),
        "grid" | "columns" => Some(IconName::LayoutGrid),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug)]
pub struct AppIconSpec {
    pub name: IconName,
    pub art: &'static Icon,
    pub branded_tile: bool,
}

impl AppIconSpec {
    #[must_use]
    pub const fn new(name: IconName) -> Self {
        Self {
            name,
            art: icon(name),
            branded_tile: false,
        }
    }

    #[must_use]
    pub const fn branded(name: IconName) -> Self {
        Self {
            name,
            art: icon(name),
            branded_tile: true,
        }
    }
}

#[must_use]
pub fn resolve_app_icon(
    item_id: &str,
    app_id: &str,
    label: &str,
    is_container: bool,
    is_tui: bool,
    is_web_app: bool,
) -> AppIconSpec {
    // Only trusted Kylver IDs may claim the branded mark; titles never do.
    if is_trusted_kylver_identity(item_id) || is_trusted_kylver_identity(app_id) {
        return AppIconSpec::branded(IconName::KylverLogo);
    }

    let identity = format!("{item_id} {app_id}").to_ascii_lowercase();
    if let Some(name) = match_icon_for_text(&identity, is_container) {
        return AppIconSpec::new(name);
    }

    let label_lower = label.to_ascii_lowercase();
    if let Some(name) = match_icon_for_text(&label_lower, is_container) {
        return AppIconSpec::new(name);
    }

    let fallback = if is_container {
        IconName::Folder
    } else if is_web_app {
        IconName::Globe
    } else if is_tui {
        IconName::Terminal
    } else {
        IconName::AppWindow
    };

    AppIconSpec::new(fallback)
}

#[must_use]
pub fn readable_app_name(app_id: &str) -> &str {
    let trimmed = app_id.trim();
    let trimmed = trimmed.strip_suffix(".desktop").unwrap_or(trimmed);
    if trimmed.is_empty() || !trimmed.contains(['.', '/']) {
        return trimmed;
    }
    let mut parts = trimmed
        .rsplit(['.', '/'])
        .map(str::trim)
        .filter(|seg| !seg.is_empty());
    let Some(last) = parts.next() else {
        return "";
    };
    let mut candidate = last;
    for prev in parts {
        if !is_generic_app_id_segment(candidate) {
            return candidate;
        }
        candidate = prev;
    }
    // Avoid falling back to a reverse-domain prefix like "com" or "org".
    last
}

const FILE_MANAGER_KEYWORDS: &[&str] = &["files", "strata", "nautilus", "dolphin", "thunar"];

const GENERIC_APP_ID_SEGMENTS: &[&str] = &[
    "desktop", "dev", "app", "beta", "nightly", "canary", "preview", "bin",
];

const KYLVER_EXACT_IDS: &[&str] = &["kylver", "kylver-settings", "kylver-shell"];

const KYLVER_ID_PREFIXES: &[&str] = &["org.kylver.", "com.kylver.", "io.kylver.", "kylver."];

fn is_trusted_kylver_identity(raw: &str) -> bool {
    let lower = raw.trim().to_ascii_lowercase();
    let without_desktop = lower.strip_suffix(".desktop").unwrap_or(&lower);
    let id = without_desktop
        .strip_prefix("apps.")
        .unwrap_or(without_desktop);
    if id.is_empty() {
        return false;
    }
    KYLVER_EXACT_IDS.contains(&id)
        || KYLVER_ID_PREFIXES
            .iter()
            .any(|prefix| id.strip_prefix(prefix).is_some_and(|rest| !rest.is_empty()))
}

fn is_generic_app_id_segment(segment: &str) -> bool {
    GENERIC_APP_ID_SEGMENTS
        .iter()
        .any(|generic| segment.eq_ignore_ascii_case(generic))
}

fn match_icon_for_text(haystack: &str, is_container: bool) -> Option<IconName> {
    if haystack.trim().is_empty() {
        return None;
    }
    APP_ICON_RULES
        .iter()
        .find_map(|rule| rule.match_icon(haystack, is_container))
        .or_else(|| contains_any(haystack, FILE_MANAGER_KEYWORDS).then_some(IconName::Folder))
}

enum KeywordRule {
    Any(IconName, &'static [&'static str]),
    Container(IconName, &'static [&'static str]),
}

impl KeywordRule {
    fn match_icon(&self, haystack: &str, is_container: bool) -> Option<IconName> {
        match *self {
            Self::Any(name, words) => contains_any(haystack, words).then_some(name),
            Self::Container(name, words) => {
                (contains_any(haystack, words) && is_container).then_some(name)
            }
        }
    }
}

// First match wins, including overlaps like "clock"/"lock" and "obsidian"/"obs".
const APP_ICON_RULES: &[KeywordRule] = {
    use KeywordRule::{Any, Container};

    &[
        Any(
            IconName::Terminal,
            &[
                "terminal",
                "ghostty",
                "alacritty",
                "kitty",
                "foot",
                "wezterm",
                "tmux",
                "shell",
                "bash",
            ],
        ),
        Any(IconName::Keyboard, &["keybinding", "keyboard", "hotkey"]),
        Any(IconName::Info, &["about", "info", "manual"]),
        Container(IconName::Help, &["help", "learn"]),
        Container(IconName::Sliders, &["trigger", "toggle", "slider"]),
        Any(IconName::Trash, &["remove", "uninstall", "trash"]),
        Any(IconName::Clock, &["clock", "time", "date", "recent"]),
        Any(IconName::Wifi, &["wifi", "wi-fi", "wireless"]),
        Any(IconName::Bluetooth, &["bluetooth", "bluez"]),
        Any(IconName::Network, &["network", "vpn", "dns", "ethernet"]),
        Any(
            IconName::Monitor,
            &["display", "monitor", "screen", "top-bar", "bar"],
        ),
        Any(IconName::Volume, &["audio", "volume", "sound", "pipewire"]),
        Any(
            IconName::Server,
            &["k9s", "kubernetes", "kubectl", "server"],
        ),
        Any(
            IconName::Apps,
            &["docker", "lazydocker", "podman", "container"],
        ),
        Any(
            IconName::Activity,
            &["btop", "htop", "activity", "system monitor"],
        ),
        Any(IconName::Bell, &["notify", "notification", "alert"]),
        Any(
            IconName::Globe,
            &[
                "firefox", "chromium", "chrome", "brave", "browser", "zen", "vivaldi",
            ],
        ),
        Any(
            IconName::Code,
            &[
                "neovim", "nvim", "vim", "vscode", "code", "zed", "cursor", "opencode", "helix",
                "emacs", "ide",
            ],
        ),
        Any(
            IconName::FileText,
            &["obsidian", "notes", "markdown", "notion", "docs"],
        ),
        Any(IconName::Calendar, &["calendar", "schedule"]),
        Any(IconName::Calculator, &["calculator", "calc", "qalculate"]),
        Any(
            IconName::MessageSquare,
            &[
                "discord",
                "slack",
                "signal",
                "whatsapp",
                "telegram",
                "messages",
                "comms",
                "mail",
                "thunderbird",
            ],
        ),
        Any(IconName::Music, &["spotify", "music", "cider", "mpd"]),
        Any(IconName::Video, &["youtube", "mpv", "vlc", "video", "obs"]),
        Any(
            IconName::Image,
            &["photos", "imv", "gimp", "image", "screenshot", "wallpaper"],
        ),
        Any(IconName::Lock, &["lock"]),
        Any(IconName::Moon, &["suspend", "sleep", "hibernate"]),
        Any(IconName::LogOut, &["logout", "log out"]),
        Any(IconName::RotateCcw, &["reboot", "restart"]),
        Any(IconName::Refresh, &["reload"]),
        Any(IconName::Power, &["shutdown", "power"]),
        Any(IconName::Palette, &["appearance", "theme", "style"]),
        Any(IconName::Settings, &["setup", "config", "settings"]),
        Any(IconName::GitBranch, &["git", "lazygit", "github"]),
    ]
};

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use rune::{Cx, Env, Runtime, col};

    use super::*;

    #[test]
    fn every_icon_name_produces_valid_svg_and_rasterizes_in_rune() {
        let mut ids = HashSet::new();
        for &name in IconName::ALL {
            let id = name.id();
            assert!(ids.insert(id), "duplicate IconName id `{id}` for {name:?}");
            assert_eq!(IconName::from_id(id), Some(name));
            assert_eq!(
                IconName::from_id(&format!("kylver-{}", id.replace('-', "_"))),
                Some(name)
            );

            let svg = lucide(name);
            assert!(
                svg.starts_with("<svg ") && svg.ends_with("</svg>"),
                "icon `{id}` must be a complete SVG element"
            );
            assert!(
                svg.contains(r#"viewBox="0 0 24 24""#),
                "icon `{id}` must declare a 24x24 viewBox"
            );

            let art = icon(name);
            assert_eq!(
                art.view_box(),
                Some([0.0, 0.0, 24.0, 24.0]),
                "Rune failed to parse viewBox for `{id}`"
            );

            let cov = rune::text::icon_coverage(art, 24);
            assert!(
                cov.iter().any(|&px| px > 0),
                "icon `{id}` rasterized to completely empty coverage"
            );
        }
    }

    #[test]
    fn every_icon_el_builds_and_lays_out_in_rune_runtime() {
        fn view(_state: &(), _cx: &mut Cx<()>) -> El {
            let mut root = col().w(120.0).gap(2.0);
            for &name in IconName::ALL {
                root = root.child(icon_el(name, 16.0, Color::WHITE));
            }
            root
        }

        let height = (IconName::ALL.len() as f32 * 20.0).max(2000.0);
        let mut rt = Runtime::new((), view, (200.0, height), Env::new(false, 1.0));
        rt.frame(1.0 / 60.0);
        assert!(rt.instances.len() >= IconName::ALL.len());
    }

    #[test]
    fn resolves_layout_and_app_icons() {
        assert_eq!(
            resolve_layout_icon("layout-master"),
            Some(IconName::LayoutMaster)
        );
        assert_eq!(
            resolve_layout_icon("kylver.dwindle"),
            Some(IconName::LayoutDwindle)
        );
        assert_eq!(resolve_layout_icon("scroll"), Some(IconName::LayoutScroll));
        assert_eq!(
            resolve_layout_icon("floating"),
            Some(IconName::LayoutFloating)
        );
        assert_eq!(resolve_layout_icon("unknown-custom"), None);

        let kylver = resolve_app_icon("kylver.settings", "kylver", "Kylver", false, false, false);
        assert!(kylver.branded_tile);
        assert_eq!(kylver.name, IconName::KylverLogo);

        let term = resolve_app_icon("apps.foot", "foot", "Foot Terminal", false, false, false);
        assert!(!term.branded_tile);
        assert_eq!(term.name, IconName::Terminal);

        assert_eq!(
            resolve_app_icon("session.reboot", "", "Reboot", false, false, false).name,
            IconName::RotateCcw
        );
        assert_eq!(
            resolve_app_icon(
                "appearance.reload-theme",
                "",
                "Reload Theme",
                false,
                false,
                false
            )
            .name,
            IconName::Refresh
        );
        assert_eq!(IconName::from_id("rotate-ccw"), Some(IconName::RotateCcw));
        assert_eq!(IconName::RotateCcw.id(), "rotate-ccw");
        assert_eq!(IconName::from_id("rotate-cw"), Some(IconName::RotateCw));
        assert_eq!(IconName::RotateCw.id(), "rotate-cw");

        let web = resolve_app_icon("apps.portal", "portal", "Custom Portal", false, false, true);
        assert_eq!(web.name, IconName::Globe);
    }

    #[test]
    fn app_icon_priority_respects_overlaps_and_container_gates() {
        for (label, container, expected) in [
            ("Clock", false, IconName::Clock),
            ("Obsidian", false, IconName::FileText),
            ("Help Settings", true, IconName::Help),
            ("Help Settings", false, IconName::Settings),
            ("Toggle Wifi", true, IconName::Sliders),
            ("Toggle Wifi", false, IconName::Wifi),
            ("Custom", true, IconName::Folder),
            ("Custom", false, IconName::Globe),
        ] {
            let spec = resolve_app_icon("", "", label, container, true, true);
            assert_eq!(spec.name, expected, "{label}, container={container}");
        }
    }

    #[test]
    fn known_app_ids_and_untrusted_titles_never_claim_kylver_brand() {
        for (item_id, app_id, label, expected) in [
            ("", "foot", "agy ~/d/kylver-de", IconName::Terminal),
            ("", "foot", "Kylver Settings", IconName::Terminal),
            ("apps.foot", "foot", "Kylver Terminal", IconName::Terminal),
            ("", "dev.zed.Zed", "kylver-de — README.md", IconName::Code),
            (
                "",
                "dev.zed.Zed",
                "Kylver Settings — lib.rs",
                IconName::Code,
            ),
            (
                "",
                "org.mozilla.firefox",
                "wmfeht/kylver-de: Wayland DE",
                IconName::Globe,
            ),
            (
                "",
                "org.gnome.Nautilus",
                "kylver-de — music",
                IconName::Folder,
            ),
            ("", "com.example.unknown", "kylver-de", IconName::AppWindow),
            ("", "", "kylver-de", IconName::AppWindow),
            (
                "",
                "com.example.unknown",
                "Kylver Settings",
                IconName::Settings,
            ),
            (
                "apps.kylver-de",
                "kylver-de",
                "Repository Viewer",
                IconName::AppWindow,
            ),
            ("", "com.example.kylver-notes", "Notes", IconName::FileText),
            ("", "dev.example.kylver", "Editor", IconName::AppWindow),
            ("", "05-not-kylver.desktop", "Tool", IconName::AppWindow),
            ("", "org.kylver.", "Broken ID", IconName::AppWindow),
        ] {
            let spec = resolve_app_icon(item_id, app_id, label, false, false, false);
            assert!(
                !spec.branded_tile,
                "({item_id:?}, {app_id:?}, {label:?}) must not use branded tile"
            );
            assert_eq!(spec.name, expected, "({item_id:?}, {app_id:?}, {label:?})");
        }
    }

    #[test]
    fn trusted_kylver_identities_keep_brand_mark_across_title_changes() {
        for (item_id, app_id, label) in [
            ("", "org.kylver.Settings", "Kylver Settings"),
            ("", "org.kylver.Settings", "Appearance"),
            ("", "org.kylver.Settings", "Terminal"),
            ("", "org.kylver.Settings.desktop", "Settings"),
            ("apps.kylver", "kylver", "Kylver Settings"),
            ("preferences-system", "kylver-settings", "Kylver Settings"),
            ("kylver-settings.desktop", "preferences-system", "Settings"),
            ("apps.kylver-settings", "kylver-settings", "Settings"),
            ("kylver.settings", "kylver", "Kylver"),
            ("", "kylver-shell", "Shell"),
            ("", "com.kylver.strata", "Files"),
            ("", "io.kylver.strata", "Files"),
        ] {
            let spec = resolve_app_icon(item_id, app_id, label, false, false, false);
            assert!(
                spec.branded_tile,
                "({item_id:?}, {app_id:?}, {label:?}) must use branded tile"
            );
            assert_eq!(
                spec.name,
                IconName::KylverLogo,
                "({item_id:?}, {app_id:?}, {label:?})"
            );
        }
    }

    #[test]
    fn readable_app_name_prefers_product_segment_over_reverse_domain() {
        for (raw, expected) in [
            ("dev.zed.Zed", "Zed"),
            ("org.kylver.Settings", "Settings"),
            ("org.kylver.Settings.desktop", "Settings"),
            ("ai.opencode.desktop.dev", "opencode"),
            ("org.mozilla.firefox", "firefox"),
            ("com.mitchellh.ghostty", "ghostty"),
            ("com.discord.libdiscord", "libdiscord"),
            ("foot", "foot"),
            ("brave-browser", "brave-browser"),
            ("foo.bar/", "bar"),
            ("foo.", "foo"),
            ("org.app.dev", "dev"),
            ("org.dev", "dev"),
            ("org.desktop", "org"),
            ("   dev.zed.Zed   ", "Zed"),
            ("", ""),
            ("   ", ""),
            ("...", ""),
        ] {
            assert_eq!(readable_app_name(raw), expected, "raw={raw:?}");
        }
    }

    #[test]
    fn optical_stroke_scale_thins_large_icons() {
        assert_eq!(stroke_scale(16.0, IconStrokeContext::Interface), 1.0);
        assert_eq!(stroke_scale(64.0, IconStrokeContext::Interface), 1.0);
        assert!(stroke_scale(128.0, IconStrokeContext::Interface) < 1.0);
        assert_eq!(stroke_scale(32.0, IconStrokeContext::Grid), 0.5);
    }

    #[test]
    fn settings_icons_round_trip_through_id() {
        let expected = [
            (IconName::CornerDownLeft, "corner-down-left"),
            (IconName::CornerDownRight, "corner-down-right"),
            (IconName::ExternalLink, "external-link"),
            (IconName::Keyboard, "keyboard"),
            (IconName::Blocks, "blocks"),
            (IconName::Puzzle, "puzzle"),
            (IconName::PackagePlus, "package-plus"),
            (IconName::ImagePlus, "image-plus"),
            (IconName::Trash, "trash"),
            (IconName::Refresh, "refresh"),
            (IconName::Play, "play"),
            (IconName::Pin, "pin"),
            (IconName::Check, "check"),
            (IconName::CheckCheck, "check-check"),
            (IconName::ChevronUp, "chevron-up"),
            (IconName::ChevronDown, "chevron-down"),
            (IconName::Info, "info"),
            (IconName::AppWindow, "app-window"),
            (IconName::Monitor, "monitor"),
            (IconName::Plus, "plus"),
            (IconName::Close, "close"),
            (IconName::FileCode, "file-code"),
            (IconName::GripVertical, "grip-vertical"),
            (IconName::List, "list"),
            (IconName::ListFilter, "list-filter"),
            (IconName::Pencil, "pencil"),
        ];
        for (variant, id) in expected {
            assert_eq!(variant.id(), id);
            assert_eq!(IconName::from_id(id), Some(variant));
        }
        let grip_cov = rune::text::icon_coverage(icon(IconName::GripVertical), 24);
        assert!(
            grip_cov.iter().any(|&px| px > 0),
            "grip-vertical icon must rasterize non-empty coverage"
        );
        let img_plus_cov = rune::text::icon_coverage(icon(IconName::ImagePlus), 24);
        assert!(
            img_plus_cov.iter().any(|&px| px > 0),
            "image-plus icon must rasterize non-empty coverage"
        );
    }

    #[test]
    fn kylver_logo_matches_panes_reference_svg_and_preserves_lucide_defaults() {
        let svg = lucide(IconName::KylverLogo);
        let reference = include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../docs/branding/kylver-panes.svg"
        ));

        let ref_svg = strip_svg_metadata(reference);
        assert_eq!(
            svg, ref_svg,
            "KylverLogo SVG must match docs/branding/kylver-panes.svg"
        );
        for required in [
            r#"viewBox="0 0 24 24""#,
            r#"width="24" height="24""#,
            r#"fill="currentColor""#,
            r#"fill-rule="evenodd""#,
        ] {
            assert!(svg.contains(required), "KylverLogo SVG missing {required}");
        }
        for forbidden in ["stroke", "<polygon"] {
            assert!(
                !svg.contains(forbidden),
                "KylverLogo SVG must not contain {forbidden}"
            );
        }

        assert_eq!(IconName::from_id("kylver-logo"), Some(IconName::KylverLogo));
        assert_eq!(IconName::KylverLogo.id(), "kylver-logo");

        let lucide_default = lucide(IconName::Launcher);
        for expected in [
            r#"fill="none""#,
            r#"stroke="currentColor""#,
            r#"stroke-width="2""#,
        ] {
            assert!(
                lucide_default.contains(expected),
                "Lucide default icon missing {expected}"
            );
        }
    }

    #[test]
    fn kylver_logo_rasterizes_four_filled_panes_with_clear_k_gaps() {
        let art = icon(IconName::KylverLogo);
        for px in [15_u32, 19, 23, 24, 30, 38, 45] {
            assert_panes_coverage_at(art, px);
        }

        // Filled-only geometry must ignore optical stroke-weight scaling.
        let unscaled = rune::text::icon_coverage(art, 24);
        let scaled = rune::text::icon_coverage_scaled(art, 24, 2.0);
        assert_eq!(unscaled, scaled);
    }

    fn assert_panes_coverage_at(art: &'static Icon, px: u32) {
        let cov = rune::text::icon_coverage(art, px);
        let filled_points = [
            (5.0, 5.0),
            (5.0, 12.0),
            (5.0, 19.0),
            (12.0, 4.0),
            (20.0, 12.0),
            (12.0, 20.0),
        ];
        for (vx, vy) in filled_points {
            assert!(
                sample_coverage(&cov, px, vx, vy) >= 200,
                "pane interior ({vx}, {vy}) must be solidly filled at {px}px"
            );
        }

        let gap_points = [
            (9.125, 5.0),
            (9.125, 19.0),
            (12.0, 12.0),
            (16.0, 8.0),
            (16.0, 16.0),
        ];
        let max_gap = if px <= 19 { 96 } else { 0 };
        for (vx, vy) in gap_points {
            let alpha = sample_coverage(&cov, px, vx, vy);
            assert!(
                alpha <= max_gap,
                "K gap ({vx}, {vy}) must stay clear at {px}px (got {alpha}, max {max_gap})"
            );
        }

        if px >= 24 {
            assert_clear_corners_and_margins(&cov, px);
        }
    }

    fn assert_clear_corners_and_margins(cov: &[u8], px: u32) {
        // Pixel (2, 2) at 24px spans [2, 3) and grazes the Q(2,2) corner curve (~24/255).
        for (vx, vy) in [(2.3, 2.3), (2.3, 21.7)] {
            let alpha = sample_coverage(cov, px, vx, vy);
            assert!(
                alpha <= 32,
                "rounded left corner ({vx}, {vy}) must stay low at {px}px (got {alpha})"
            );
        }
        for (vx, vy) in [(0.5, 12.0), (23.5, 12.0), (12.0, 0.5), (12.0, 23.5)] {
            assert_eq!(
                sample_coverage(cov, px, vx, vy),
                0,
                "outer margin ({vx}, {vy}) must stay empty at {px}px"
            );
        }
    }

    fn strip_svg_metadata(raw: &str) -> String {
        let mut out = String::new();
        let mut rest = raw;
        while let Some(start) = rest.find("<!--") {
            out.push_str(&rest[..start]);
            rest = rest[start + 4..]
                .find("-->")
                .map_or("", |end| &rest[start + 4 + end + 3..]);
        }
        out.push_str(rest);
        if let Some(start) = out.find("<title>")
            && let Some(end) = out[start..].find("</title>")
        {
            out.replace_range(start..start + end + "</title>".len(), "");
        }
        out.lines().map(str::trim).collect()
    }

    fn sample_coverage(cov: &[u8], px: u32, vx: f32, vy: f32) -> u8 {
        let x = ((vx / 24.0) * px as f32)
            .floor()
            .clamp(0.0, (px - 1) as f32) as usize;
        let y = ((vy / 24.0) * px as f32)
            .floor()
            .clamp(0.0, (px - 1) as f32) as usize;
        cov[y * px as usize + x]
    }

    #[test]
    fn component_09_daily_driver_icons_round_trip_and_render_valid_svg() {
        let expected = [
            (IconName::Sun, "sun"),
            (IconName::Shield, "shield"),
            (IconName::Mouse, "mouse"),
            (IconName::Touchpad, "touchpad"),
            (IconName::Headphones, "headphones"),
            (IconName::Zap, "zap"),
            (IconName::Rocket, "rocket"),
            (IconName::Smile, "smile"),
            (IconName::SwatchBook, "swatch-book"),
        ];
        for (variant, id) in expected {
            assert_eq!(variant.id(), id);
            assert_eq!(IconName::from_id(id), Some(variant));
            assert_eq!(IconName::from_id(&id.replace('-', "_")), Some(variant));
            let svg = lucide(variant);
            assert!(svg.starts_with("<svg ") && svg.ends_with("</svg>"));
            assert!(svg.contains(r#"viewBox="0 0 24 24""#));
            let cov = rune::text::icon_coverage(icon(variant), 24);
            assert!(
                cov.iter().any(|&px| px > 0),
                "icon `{id}` must rasterize non-empty coverage"
            );
        }
    }
}
