// SPDX-License-Identifier: MIT

pub const MAX_APPS: usize = 24;
pub const MAX_WINDOWS_PER_APP: usize = 16;
pub const MAX_CONTROLS_PER_WINDOW: usize = 128;
pub const MAX_VISITED_NODES_PER_WINDOW: usize = 1024;
pub const MAX_DEPTH: usize = 32;
pub const MAX_NAME_BYTES: usize = 256;

const STATE_DEFUNCT_BIT: u32 = 1 << 6;
const STATE_SHOWING_BIT: u32 = 1 << 25;
const STATE_VISIBLE_BIT: u32 = 1 << 30;

#[derive(Clone, Copy)]
pub struct NodeRole<'a>(pub &'a str);

impl<'a> NodeRole<'a> {
    pub fn is_password(self) -> bool {
        matches!(
            self.0.trim().to_ascii_lowercase().as_str(),
            "password text" | "password-text" | "password"
        )
    }

    pub fn is_actionable(self) -> bool {
        matches!(
            self.0.trim().to_ascii_lowercase().as_str(),
            "push button"
                | "push-button"
                | "button"
                | "toggle button"
                | "toggle-button"
                | "check box"
                | "check-box"
                | "check menu item"
                | "check-menu-item"
                | "radio button"
                | "radio-button"
                | "radio menu item"
                | "radio-menu-item"
                | "combo box"
                | "combo-box"
                | "menu item"
                | "menu-item"
                | "menu"
                | "menu bar"
                | "menu-bar"
                | "popup menu"
                | "popup-menu"
                | "page tab"
                | "page-tab"
                | "tab"
                | "entry"
                | "text"
                | "password"
                | "password text"
                | "password-text"
                | "link"
                | "slider"
                | "spin button"
                | "spin-button"
                | "list item"
                | "list-item"
                | "tree item"
                | "tree-item"
                | "icon"
                | "desktop icon"
                | "desktop-icon"
                | "table cell"
                | "table-cell"
                | "split button"
                | "split-button"
                | "push button menu"
                | "push-button-menu"
                | "switch"
        )
    }

    pub fn sanitize_name(self, raw: Option<&str>) -> Option<String> {
        if self.is_password() {
            return None;
        }
        raw.and_then(trim_and_truncate)
    }
}

const ROLE_NAMES: [&str; 131] = [
    "invalid",
    "accelerator label",
    "alert",
    "animation",
    "arrow",
    "calendar",
    "canvas",
    "check box",
    "check menu item",
    "color chooser",
    "column header",
    "combo box",
    "date editor",
    "desktop icon",
    "desktop frame",
    "dial",
    "dialog",
    "directory pane",
    "drawing area",
    "file chooser",
    "filler",
    "focus traversable",
    "font chooser",
    "frame",
    "glass pane",
    "html container",
    "icon",
    "image",
    "internal frame",
    "label",
    "layered pane",
    "list",
    "list item",
    "menu",
    "menu bar",
    "menu item",
    "option pane",
    "page tab",
    "page tab list",
    "panel",
    "password text",
    "popup menu",
    "progress bar",
    "push button",
    "radio button",
    "radio menu item",
    "root pane",
    "row header",
    "scroll bar",
    "scroll pane",
    "separator",
    "slider",
    "spin button",
    "split pane",
    "status bar",
    "table",
    "table cell",
    "table column header",
    "table row header",
    "tearoff menu item",
    "terminal",
    "text",
    "toggle button",
    "tool bar",
    "tool tip",
    "tree",
    "tree table",
    "unknown",
    "viewport",
    "window",
    "extended",
    "header",
    "footer",
    "paragraph",
    "ruler",
    "application",
    "autocomplete",
    "editbar",
    "embedded",
    "entry",
    "chart",
    "caption",
    "document frame",
    "heading",
    "page",
    "section",
    "redundant object",
    "form",
    "link",
    "input method window",
    "table row",
    "tree item",
    "document spreadsheet",
    "document presentation",
    "document text",
    "document web",
    "document email",
    "comment",
    "list box",
    "grouping",
    "image map",
    "notification",
    "info bar",
    "level bar",
    "title bar",
    "block quote",
    "audio",
    "video",
    "definition",
    "article",
    "landmark",
    "log",
    "marquee",
    "math",
    "rating",
    "timer",
    "static",
    "math fraction",
    "math root",
    "subscript",
    "superscript",
    "description list",
    "description term",
    "description value",
    "footnote",
    "content deletion",
    "content insertion",
    "mark",
    "suggestion",
    "push button menu",
    "switch",
];

pub fn role_name_from_id(role_id: u32) -> Option<&'static str> {
    let name = *ROLE_NAMES.get(role_id as usize)?;
    (!matches!(name, "invalid" | "unknown" | "extended")).then_some(name)
}

pub fn is_password_role(role: &str) -> bool {
    NodeRole(role).is_password()
}

pub fn is_visible_showing(state: &[u32]) -> bool {
    let word0 = state.first().copied().unwrap_or(0);
    let visible = (word0 & STATE_VISIBLE_BIT) != 0;
    let showing = (word0 & STATE_SHOWING_BIT) != 0;
    let defunct = (word0 & STATE_DEFUNCT_BIT) != 0;
    visible && showing && !defunct
}

pub fn trim_and_truncate(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(truncate_utf8(trimmed, MAX_NAME_BYTES).to_owned())
}

pub fn truncate_utf8(text: &str, max_bytes: usize) -> &str {
    if text.len() <= max_bytes {
        return text;
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

#[derive(Clone, Copy, Default)]
pub struct ExtentsPair {
    pub window: Option<[f64; 4]>,
    pub screen: Option<[f64; 4]>,
}

impl ExtentsPair {
    pub fn for_frame(self) -> Option<[f64; 4]> {
        self.window
            .or_else(|| self.screen.map(|[_, _, w, h]| [0.0, 0.0, w, h]))
    }

    pub fn for_child(self, frame_screen: Option<[f64; 4]>) -> Option<[f64; 4]> {
        if self.window.is_some() {
            return self.window;
        }
        let (screen, frame) = (self.screen?, frame_screen?);
        let converted = [
            screen[0] - frame[0],
            screen[1] - frame[1],
            screen[2],
            screen[3],
        ];
        let finite = converted.into_iter().all(f64::is_finite);
        (finite && converted[2] > 0.0 && converted[3] > 0.0).then_some(converted)
    }
}

pub fn valid_extents(rect: (i32, i32, i32, i32)) -> Option<[f64; 4]> {
    let candidate = [
        f64::from(rect.0),
        f64::from(rect.1),
        f64::from(rect.2),
        f64::from(rect.3),
    ];
    let finite = candidate.into_iter().all(f64::is_finite);
    (finite && candidate[2] > 0.0 && candidate[3] > 0.0).then_some(candidate)
}

pub fn is_blank(value: &str) -> bool {
    value.trim().is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn visible_showing_uses_atspi_bit_positions_and_rejects_defunct() {
        let vis_show = STATE_VISIBLE_BIT | STATE_SHOWING_BIT;
        assert!(is_visible_showing(&[vis_show, 0]));
        assert!(!is_visible_showing(&[STATE_VISIBLE_BIT, 0]));
        assert!(!is_visible_showing(&[STATE_SHOWING_BIT, 0]));
        assert!(!is_visible_showing(&[vis_show | STATE_DEFUNCT_BIT, 0]));
        assert!(!is_visible_showing(&[]));
        // Bits 24 (Sensitive) and 28 (Transient) alone must not pass as showing/visible.
        assert!(!is_visible_showing(&[(1 << 24) | (1 << 28), 0]));
    }

    #[test]
    fn sanitize_name_redacts_password_trims_and_truncates_on_utf8_boundary() {
        assert_eq!(
            NodeRole("password text").sanitize_name(Some("s3cr3t")),
            None
        );
        assert_eq!(
            NodeRole("PASSWORD-TEXT").sanitize_name(Some("s3cr3t")),
            None
        );
        assert_eq!(NodeRole("push button").sanitize_name(Some("   ")), None);
        assert_eq!(NodeRole("push button").sanitize_name(None), None);
        assert_eq!(
            NodeRole("push button").sanitize_name(Some("  Save  ")),
            Some("Save".to_owned())
        );
        let multibyte = "é".repeat(200);
        let truncated = NodeRole("entry")
            .sanitize_name(Some(&multibyte))
            .expect("truncated");
        assert!(truncated.len() <= MAX_NAME_BYTES);
        assert_eq!(truncated.len() % 2, 0);
    }

    #[test]
    fn extents_reject_degenerate_and_convert_screen_fallback() {
        assert_eq!(valid_extents((10, 20, 0, 10)), None);
        assert_eq!(valid_extents((10, 20, 10, -5)), None);
        assert_eq!(
            valid_extents((10, 20, 100, 40)),
            Some([10.0, 20.0, 100.0, 40.0])
        );
        let frame_only_screen = ExtentsPair {
            window: None,
            screen: Some([100.0, 200.0, 800.0, 600.0]),
        };
        assert_eq!(
            frame_only_screen.for_frame(),
            Some([0.0, 0.0, 800.0, 600.0])
        );
        let child_only_screen = ExtentsPair {
            window: None,
            screen: Some([120.0, 230.0, 80.0, 32.0]),
        };
        assert_eq!(
            child_only_screen.for_child(frame_only_screen.screen),
            Some([20.0, 30.0, 80.0, 32.0])
        );
        let child_both = ExtentsPair {
            window: Some([5.0, 6.0, 70.0, 24.0]),
            screen: Some([120.0, 230.0, 80.0, 32.0]),
        };
        assert_eq!(
            child_both.for_child(frame_only_screen.screen),
            Some([5.0, 6.0, 70.0, 24.0])
        );
    }

    #[test]
    fn actionable_role_matches_interactive_roles_only() {
        for role in [
            "push button",
            "button",
            "entry",
            "password text",
            "check box",
            "link",
            "menu item",
            "slider",
            "switch",
        ] {
            assert!(NodeRole(role).is_actionable(), "{role}");
        }
        for role in ["frame", "panel", "filler", "separator", "label"] {
            assert!(!NodeRole(role).is_actionable(), "{role}");
        }
    }

    #[test]
    fn role_name_from_id_matches_atspi_enum_indices() {
        let cases = [
            (0, None),
            (7, Some("check box")),
            (23, Some("frame")),
            (29, Some("label")),
            (32, Some("list item")),
            (39, Some("panel")),
            (40, Some("password text")),
            (43, Some("push button")),
            (62, Some("toggle button")),
            (67, None),
            (70, None),
            (79, Some("entry")),
            (88, Some("link")),
            (91, Some("tree item")),
            (129, Some("push button menu")),
            (130, Some("switch")),
            (131, None),
        ];
        for (id, expected) in cases {
            assert_eq!(role_name_from_id(id), expected, "role id {id}");
        }
        assert!(is_password_role(role_name_from_id(40).expect("password")));
        assert!(NodeRole(role_name_from_id(130).expect("switch")).is_actionable());
    }
}
