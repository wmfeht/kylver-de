// SPDX-License-Identifier: MIT

mod diagnostics;
mod reset;

use std::borrow::Cow;

use kylver_kit::{IconName, KylverLook};
use rune::{Color, El, Span, col, el, row, text};

use crate::controls::{
    ApplyFieldSpec, BadgeTone, action_button, badge_pill, card_surface, conflict_link_pill,
    group_card, icon_button, keyed_apply_text_field_flex, option_row, page_title_font,
    readable_body_ink, row_desc_font, row_title_font, section_heading, shell_disabled_banner,
};
use crate::host::{ExtensionHealth, ReloadAllReport, ReloadStatus};
use crate::search::{SearchMeta, SearchQuery};
use crate::search_results::{HitSpec, SearchResult};
use crate::state::{SettingsPage, SettingsState};

pub use diagnostics::{format_session_env_value, read_session_environment};
pub(crate) use reset::reset_confirmation_modal;

pub const SEARCH_KEYWORDS: &str = "system diagnostics about integrations editor terminal emulator foot ghostty kitty alacritty wezterm visual xdg-open compositor ipc socket connected offline portal desktop dark light accent session wayland env advanced environment version kylver smithay vulkan wgpu rune memfd luau extensions active configured unavailable disabled error errors paths theme.toml themes shell.toml input.toml keybinds.toml layouts.toml pins.toml hdr.toml workflows layouts decorations shortcut kylverctl reload all retry reset defaults maintenance";

const IDENTITY_META: SearchMeta = SearchMeta::new(
    "about-identity-card",
    "Kylver \u{00B7} Desktop Settings",
    "kylver-de \u{00B7} Smithay \u{00B7} Vulkan/wgpu \u{00B7} Rune memfd Bridge \u{00B7} Luau VM",
    concat!(
        "about diagnostics kylver desktop settings version ",
        env!("CARGO_PKG_VERSION"),
        " smithay vulkan wgpu rune memfd bridge luau vm"
    ),
);
const EXT_DIAG_DEFAULT_DESC: &str =
    "Live health summary across all discovered bundled and user shell extensions.";
const EXT_DIAG_UNAVAILABLE_DESC: &str = "Shell IPC is unavailable; showing widgets from bar configuration instead of running extensions.";
const EXT_DIAG_DISABLED_DESC: &str = "Kylver Shell is disabled; showing widgets from bar configuration instead of running extensions.";
const EXT_DIAG_META: SearchMeta = SearchMeta::new(
    "about-extension-health",
    "Installed Luau extensions",
    EXT_DIAG_DEFAULT_DESC,
    "extension diagnostics active configured unavailable disabled error errors health",
);
const RUNTIME_DIAG_META: SearchMeta = SearchMeta::new(
    "about-runtime-services",
    "Desktop services",
    "Connection state for the kylver compositor IPC and org.freedesktop.Notifications daemon.",
    "runtime diagnostics compositor ipc notification daemon dbus status active offline standby dnd",
);
const PREFERRED_EDITOR_META: SearchMeta = SearchMeta::new(
    "system-preferred-editor",
    "Preferred text editor",
    "Command used when opening .toml or .luau files from Settings. Leave blank for automatic detection.",
    "system integrations preferred text editor visual xdg-open code nvim zed detected",
);
const PREFERRED_TERMINAL_META: SearchMeta = SearchMeta::new(
    "system-preferred-terminal",
    "Preferred terminal",
    "Terminal emulator used for shortcuts, Terminal=true apps, and TUI editors. Leave blank for automatic detection.",
    "system integrations preferred terminal emulator foot ghostty kitty alacritty wezterm detected",
);
const RELOAD_ALL_META: SearchMeta = SearchMeta::new(
    "about-reload-all",
    "Reload desktop configuration",
    "Reload compositor, shell, workflows, input.toml, and theme.toml.",
    "maintenance reload all retry theme shell input.toml keybinds extensions decorations workflows unreachable failed",
);

fn ext_diag_meta(counts: &ExtensionHealthCounts, shell_disabled: bool) -> SearchMeta {
    let description = if shell_disabled {
        EXT_DIAG_DISABLED_DESC
    } else if counts.configured > 0 {
        EXT_DIAG_UNAVAILABLE_DESC
    } else {
        EXT_DIAG_DEFAULT_DESC
    };
    SearchMeta::new(
        EXT_DIAG_META.id,
        EXT_DIAG_META.label,
        description,
        EXT_DIAG_META.aliases,
    )
}

#[must_use]
pub fn error_count_label(count: usize) -> String {
    if count == 1 {
        "1 error".to_owned()
    } else {
        format!("{count} errors")
    }
}

#[must_use]
pub fn matches_search(state: &SettingsState, needle: &str) -> bool {
    matches_query(state, &SearchQuery::parse(needle))
}

#[must_use]
pub fn matches_query(state: &SettingsState, query: &SearchQuery) -> bool {
    if query.is_empty() {
        return true;
    }
    let ext_meta = ext_diag_meta(
        &ExtensionHealthCounts::from_extensions(&state.extensions),
        state.is_shell_disabled(),
    );
    let static_metas = [
        IDENTITY_META,
        ext_meta,
        RUNTIME_DIAG_META,
        RELOAD_ALL_META,
        reset::RESET_DEFAULTS_META,
    ];
    static_metas.iter().any(|meta| meta.matches(query))
        || matches_preferred_apps(&state.diagnostics, query)
        || diagnostics::matches_query(state, query)
}

fn matches_preferred_apps(diag: &crate::host::SettingsDiagnostics, query: &SearchQuery) -> bool {
    PREFERRED_EDITOR_META.matches_with(query, &[&diag.detected_editor])
        || PREFERRED_TERMINAL_META.matches_with(query, &[&diag.detected_terminal])
}

#[must_use]
pub fn search_hits(state: &SettingsState, query: &SearchQuery) -> Vec<SearchResult> {
    if query.is_empty() {
        return Vec::new();
    }
    let diag = &state.diagnostics;
    let mut hits = Vec::new();
    if PREFERRED_EDITOR_META.matches_with(query, &[&diag.detected_editor]) {
        hits.push(preferred_command_hit(
            PREFERRED_EDITOR_META,
            &diag.detected_editor,
        ));
    }
    if PREFERRED_TERMINAL_META.matches_with(query, &[&diag.detected_terminal]) {
        hits.push(preferred_command_hit(
            PREFERRED_TERMINAL_META,
            &diag.detected_terminal,
        ));
    }
    hits
}

fn preferred_command_hit(meta: SearchMeta, detected: &str) -> SearchResult {
    SearchResult::from_spec(HitSpec {
        id: meta.id.to_owned(),
        page: SettingsPage::System,
        destination: Cow::Borrowed("System \u{00B7} Defaults"),
        title: meta.label.to_owned(),
        current_value: detected.to_owned(),
        scroll_key: format!("settings-row-{}", meta.id),
        focus_key: format!("settings-text-{}", meta.id),
    })
}

#[must_use]
pub fn build(state: &SettingsState) -> Vec<El> {
    let look = &state.look;
    let query = SearchQuery::parse(&state.search_query.text);

    let mut out = Vec::new();
    let mut first = true;

    if let Some(card) = identity_card(state, look, &query) {
        out.push(card);
        first = false;
    }
    if let Some(card) = health_section(state, look, &query) {
        out.push(section_heading(look, "HEALTH & SERVICES", first));
        first = false;
        if let Some(msg) = state.shell_disabled_message() {
            out.push(shell_disabled_banner(
                look,
                "system-shell-disabled-banner",
                msg,
            ));
        }
        out.push(card);
    }
    if let Some(card) = diagnostics::dependency_diagnostics_section(state, look, &query) {
        out.push(section_heading(look, "DIAGNOSTICS", first));
        first = false;
        out.push(card);
    }
    if let Some(card) = editor_reload_section(state, look, &query) {
        out.push(section_heading(look, "DEFAULTS & RELOAD", first));
        first = false;
        out.push(card);
    }
    if let Some(card) = diagnostics::diagnostics_paths_section(state, look, &query) {
        out.push(section_heading(look, "DIAGNOSTICS & PATHS", first));
        first = false;
        out.push(card);
    }
    if let Some(card) = reset::reset_section(look, &query) {
        out.push(section_heading(look, "RESET", first));
        out.push(card);
    }

    out
}

fn identity_card(state: &SettingsState, look: &KylverLook, query: &SearchQuery) -> Option<El> {
    if !IDENTITY_META.matches(query) {
        return None;
    }
    let build = &state.updates.build_info;
    let kit = &look.kit;
    let c = &kit.c;

    let badge = el()
        .key("about-identity-logo")
        .size(54.0, 54.0)
        .center()
        .radius(look.round(12.0))
        .fill(kit.alpha(c.bg_accent, 0.16))
        .border(1.0, kit.alpha(c.bg_accent, 0.45))
        .child(look.icon_el(IconName::KylverLogo, 30.0, c.icon_accent));

    let mut title_row = row()
        .gap(10.0)
        .flex_wrap()
        .items_center()
        .child(
            text("Kylver \u{00B7} Desktop Settings")
                .key("about-identity-title")
                .font(page_title_font(look))
                .color(c.text_base),
        )
        .child(badge_pill(
            look,
            format!("v{}", build.version),
            BadgeTone::Accent,
        ));
    if let Some(commit) = build.short_commit() {
        title_row = title_row.child(badge_pill(look, commit, BadgeTone::Muted));
    }

    let stack_subtitle = text(
        "kylver-de \u{00B7} Smithay \u{00B7} Vulkan/wgpu \u{00B7} Rune memfd Bridge \u{00B7} Luau VM",
    )
    .key("about-identity-stack")
    .font(row_desc_font(look))
    .color(c.text_muted)
    .wrap();

    let updater_label = if !kylver_tokens::updates::updater_enabled() {
        "Updater: disabled"
    } else if state.shell_config.updates.auto_check {
        "Auto-check: on"
    } else {
        "Auto-check: off"
    };
    let metadata_row = row()
        .key("about-identity-install-meta")
        .gap(8.0)
        .flex_wrap()
        .items_center()
        .pt(2.0)
        .child(badge_pill(
            look,
            format!("Source: {}", state.updates.install_source.display_name()),
            BadgeTone::Muted,
        ))
        .child(badge_pill(look, updater_label, BadgeTone::Muted));

    let card_row = row()
        .key("about-identity-card")
        .w_full()
        .min_w(0.0)
        .px(20.0)
        .py(18.0)
        .gap(16.0)
        .items_center()
        .child(badge)
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(4.0)
                .child(title_row)
                .child(stack_subtitle)
                .child(metadata_row),
        );

    group_card(look, vec![Some(card_row)])
}

fn health_section(state: &SettingsState, look: &KylverLook, query: &SearchQuery) -> Option<El> {
    let mut rows = Vec::new();
    let counts = ExtensionHealthCounts::from_extensions(&state.extensions);
    let shell_disabled = state.is_shell_disabled();
    let ext_meta = ext_diag_meta(&counts, shell_disabled);

    if ext_meta.matches(query) {
        rows.push(Some(extension_health_row(
            look,
            &counts,
            ext_meta,
            shell_disabled,
        )));
    }
    if RUNTIME_DIAG_META.matches(query) {
        rows.push(Some(runtime_services_row(state)));
    }
    group_card(look, rows)
}

#[derive(Default)]
struct ExtensionHealthCounts {
    active: usize,
    configured: usize,
    disabled: usize,
    errors: usize,
}

impl ExtensionHealthCounts {
    fn from_extensions(extensions: &[crate::host::ExtensionSettingsDescriptor]) -> Self {
        let mut counts = Self::default();
        for ext in extensions {
            match &ext.health {
                ExtensionHealth::Active => counts.active += 1,
                ExtensionHealth::Configured => counts.configured += 1,
                ExtensionHealth::Disabled => counts.disabled += 1,
                ExtensionHealth::Error(_) => counts.errors += 1,
            }
        }
        counts
    }
}

fn extension_health_row(
    look: &KylverLook,
    counts: &ExtensionHealthCounts,
    meta: SearchMeta,
    shell_disabled: bool,
) -> El {
    option_row(
        look,
        meta.row_spec(),
        extension_health_pills(look, counts, shell_disabled),
    )
}

fn extension_health_pills(
    look: &KylverLook,
    counts: &ExtensionHealthCounts,
    shell_disabled: bool,
) -> El {
    let mut pills = row().gap(8.0).flex_wrap().items_center();
    pills = push_availability_pills(pills, look, counts, shell_disabled);
    pills
        .child(badge_pill(
            look,
            format!("{} disabled", counts.disabled),
            BadgeTone::Muted,
        ))
        .child(error_health_control(look, counts.errors))
}

fn push_availability_pills(
    mut pills: El,
    look: &KylverLook,
    counts: &ExtensionHealthCounts,
    shell_disabled: bool,
) -> El {
    if counts.configured > 0 {
        let (label, tone) = if shell_disabled {
            ("Shell disabled", BadgeTone::Muted)
        } else {
            ("Shell unavailable", BadgeTone::Warning)
        };
        pills = pills.child(badge_pill(look, label, tone)).child(badge_pill(
            look,
            format!("{} configured", counts.configured),
            BadgeTone::Muted,
        ));
    }
    if counts.configured == 0 || counts.active > 0 {
        pills = pills.child(badge_pill(
            look,
            format!("{} active", counts.active),
            BadgeTone::Accent,
        ));
    }
    pills
}

fn error_health_control(look: &KylverLook, errors: usize) -> El {
    let label = error_count_label(errors);
    if errors == 0 {
        return badge_pill(look, label, BadgeTone::Muted);
    }
    conflict_link_pill(
        look,
        "about-extension-errors-link".to_owned(),
        label,
        |s, tx| {
            if let Some(ext_id) = s.open_extension_errors() {
                crate::pages::plugin_drawer::reveal_extension(&ext_id, tx);
            }
        },
    )
}

fn runtime_services_row(state: &SettingsState) -> El {
    let look = &state.look;
    let diag = &state.diagnostics;
    let (comp_label, comp_tone) = if diag.compositor_connected {
        ("Compositor: Connected", BadgeTone::Accent)
    } else {
        ("Compositor: Offline", BadgeTone::Danger)
    };

    let nstat = &diag.notifications_status;
    let (notif_label, notif_tone) = if nstat.dbus_owned {
        if nstat.dnd {
            ("Notifications: Active (DND)", BadgeTone::Accent)
        } else {
            ("Notifications: Active", BadgeTone::Accent)
        }
    } else {
        ("Notifications: Standby", BadgeTone::Muted)
    };

    let shell_offline = state
        .extensions
        .iter()
        .any(|ext| matches!(ext.health, ExtensionHealth::Configured));

    let mut pills = row()
        .gap(8.0)
        .flex_wrap()
        .items_center()
        .child(badge_pill(look, comp_label, comp_tone));
    if state.is_shell_disabled() {
        pills = pills.child(badge_pill(look, "Shell: Disabled", BadgeTone::Muted));
    } else if shell_offline {
        pills = pills.child(badge_pill(look, "Shell: Unavailable", BadgeTone::Warning));
    }
    pills = pills.child(badge_pill(look, notif_label, notif_tone));

    option_row(look, RUNTIME_DIAG_META.row_spec(), pills)
}

fn editor_reload_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let mut rows = Vec::new();
    let diag = &state.diagnostics;
    if PREFERRED_EDITOR_META.matches_with(query, &[&diag.detected_editor]) {
        rows.push(Some(preferred_editor_row(state)));
    }
    if PREFERRED_TERMINAL_META.matches_with(query, &[&diag.detected_terminal]) {
        rows.push(Some(preferred_terminal_row(state)));
    }
    if RELOAD_ALL_META.matches(query) {
        rows.push(Some(reload_row(look)));
        if let Some(report) = &state.last_reload_report
            && report.has_failures()
        {
            rows.push(Some(reload_status_row(look, report)));
        }
    }
    group_card(look, rows)
}

const PREFERRED_EDITOR_HELP: &str = "Leave blank to use $VISUAL, then $EDITOR, then xdg-open.";
const PREFERRED_EDITOR_HELP_TOKENS: [&str; 3] = ["$VISUAL", "$EDITOR", "xdg-open"];
const PREFERRED_TERMINAL_HELP: &str =
    "Leave blank to use $TERMINAL, then installed terminals on $PATH.";
const PREFERRED_TERMINAL_HELP_TOKENS: [&str; 2] = ["$TERMINAL", "$PATH"];

struct PreferredCommandRowSpec<'a> {
    key: &'static str,
    title: &'static str,
    clear_label: &'static str,
    current: &'a str,
    detected: &'a str,
    help: &'static str,
    help_tokens: &'static [&'static str],
    on_set: fn(&mut SettingsState, Option<String>),
}

fn emphasized_spans(body: &str, tokens: &[&str], color: Color) -> Vec<Span> {
    let mut spans = Vec::new();
    let mut cursor = 0;
    for token in tokens {
        if let Some(rel) = body[cursor..].find(token) {
            let start = cursor + rel;
            let end = start + token.len();
            let mut span = Span::new(start, end);
            span.weight = Some(600.0);
            span.color = Some(color);
            spans.push(span);
            cursor = end;
        }
    }
    spans
}

fn preferred_command_header(
    look: &KylverLook,
    spec: &PreferredCommandRowSpec<'_>,
    has_override: bool,
) -> El {
    let c = &look.kit.c;
    let backdrop = card_surface(look);
    let muted_ink = readable_body_ink(look, backdrop, Color::TRANSPARENT, c.text_muted);
    let strong_ink = readable_body_ink(look, backdrop, Color::TRANSPARENT, c.text_strong);

    let mut title_line = row()
        .grow(1.0)
        .shrink()
        .min_w(120.0)
        .gap(look.space.xs)
        .items_center()
        .child(
            text(spec.title)
                .key(format!("settings-row-title-{}", spec.key))
                .font(row_title_font(look))
                .color(c.text_base)
                .shrink()
                .min_w(0.0)
                .truncate(),
        );
    if has_override {
        title_line = title_line.child(
            el().key(format!("settings-override-dot-{}", spec.key))
                .size(6.0, 6.0)
                .radius(3.0)
                .fill(c.bg_accent)
                .a11y_hidden(),
        );
    }

    let detected_body = format!("Detected: {}", spec.detected);
    let mut detected_span = Span::new(
        detected_body.len() - spec.detected.len(),
        detected_body.len(),
    );
    detected_span.weight = Some(600.0);
    detected_span.color = Some(strong_ink);
    let detected_label = text(detected_body)
        .key(format!("{}-detected", spec.key))
        .font(row_desc_font(look))
        .color(muted_ink)
        .spans(vec![detected_span])
        .shrink()
        .min_w(0.0)
        .max_w_full()
        .wrap();

    row()
        .w_full()
        .min_w(0.0)
        .flex_wrap()
        .gaps(4.0, 12.0)
        .items_center()
        .child(title_line)
        .child(detected_label)
}

fn preferred_command_help(look: &KylverLook, spec: &PreferredCommandRowSpec<'_>) -> El {
    let c = &look.kit.c;
    let backdrop = card_surface(look);
    let muted_ink = readable_body_ink(look, backdrop, Color::TRANSPARENT, c.text_muted);
    let strong_ink = readable_body_ink(look, backdrop, Color::TRANSPARENT, c.text_strong);
    let spans = emphasized_spans(spec.help, spec.help_tokens, strong_ink);

    text(spec.help)
        .key(format!("{}-help", spec.key))
        .font(row_desc_font(look))
        .color(muted_ink)
        .spans(spans)
        .w_full()
        .min_w(0.0)
        .wrap()
}

fn preferred_command_row(state: &SettingsState, spec: PreferredCommandRowSpec<'_>) -> El {
    let look = &state.look;
    let has_override = !spec.current.is_empty();
    let on_set = spec.on_set;

    let trailing = has_override.then(|| {
        icon_button(
            look,
            format!("{}-clear", spec.key),
            spec.clear_label,
            IconName::Close,
            false,
            move |s, _| on_set(s, None),
        )
    });

    let input_row = keyed_apply_text_field_flex(
        state,
        look,
        ApplyFieldSpec {
            key: spec.key,
            label: spec.title,
            placeholder: "",
            current_value: spec.current,
            min_width: 160.0,
            trailing,
        },
        move |s, value, _| {
            let next = if value.trim().is_empty() {
                None
            } else {
                Some(value)
            };
            on_set(s, next);
        },
    );

    col()
        .key(format!("settings-row-{}", spec.key))
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(15.0)
        .gap(10.0)
        .child(preferred_command_header(look, &spec, has_override))
        .child(input_row)
        .child(preferred_command_help(look, &spec))
}

fn preferred_editor_row(state: &SettingsState) -> El {
    preferred_command_row(
        state,
        PreferredCommandRowSpec {
            key: "system-preferred-editor",
            title: "Preferred text editor",
            clear_label: "Clear preferred editor override",
            current: state.shell_config.general.editor.as_deref().unwrap_or(""),
            detected: &state.diagnostics.detected_editor,
            help: PREFERRED_EDITOR_HELP,
            help_tokens: &PREFERRED_EDITOR_HELP_TOKENS,
            on_set: SettingsState::set_preferred_editor,
        },
    )
}

fn preferred_terminal_row(state: &SettingsState) -> El {
    preferred_command_row(
        state,
        PreferredCommandRowSpec {
            key: "system-preferred-terminal",
            title: "Preferred terminal",
            clear_label: "Clear preferred terminal override",
            current: state.shell_config.general.terminal.as_deref().unwrap_or(""),
            detected: &state.diagnostics.detected_terminal,
            help: PREFERRED_TERMINAL_HELP,
            help_tokens: &PREFERRED_TERMINAL_HELP_TOKENS,
            on_set: SettingsState::set_preferred_terminal,
        },
    )
}

fn reload_row(look: &KylverLook) -> El {
    let reload_btn = action_button(
        look,
        "about-reload-all".to_owned(),
        "Reload All",
        Some(IconName::Refresh),
        true,
        false,
        |s, _| s.reload_all(),
    );
    option_row(look, RELOAD_ALL_META.row_spec(), reload_btn)
}

fn reload_status_row(look: &KylverLook, report: &ReloadAllReport) -> El {
    let c = &look.kit.c;
    let retry_btn = action_button(
        look,
        "about-reload-retry".to_owned(),
        "Retry",
        Some(IconName::Refresh),
        false,
        false,
        |s, _| s.reload_all(),
    );
    let pills = row()
        .key("about-reload-subsystem-pills")
        .gap(6.0)
        .flex_wrap()
        .items_center()
        .children(report.outcomes.iter().map(|outcome| {
            let (status_label, tone) = match &outcome.status {
                ReloadStatus::Ok => ("OK", BadgeTone::Success),
                ReloadStatus::Unreachable(_) => ("Unreachable", BadgeTone::Warning),
                ReloadStatus::Failed(_) => ("Failed", BadgeTone::Danger),
            };
            badge_pill(
                look,
                format!("{}: {status_label}", outcome.subsystem.display_name()),
                tone,
            )
        }));

    row()
        .key("about-reload-report")
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(12.0)
        .gap(12.0)
        .items_center()
        .child(
            col()
                .grow(1.0)
                .shrink()
                .min_w(0.0)
                .gap(8.0)
                .child(pills)
                .child(
                    text(report.summary_message())
                        .font(row_desc_font(look))
                        .color(c.text_muted)
                        .wrap(),
                ),
        )
        .child(retry_btn)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kylver_protocol::shm_ring::PanelGlassSpec;
    use kylver_shell_core::CpuPanelRuntime;
    use rune::FontSmoothing;

    use super::*;
    use crate::host::{InMemorySettingsHost, KylverSettingsHost};
    use crate::state::{SettingsPage, SettingsState};
    use crate::{APP_ID, SETTINGS_HEIGHT, SETTINGS_WIDTH, view};

    #[test]
    fn merged_system_page_sections_pluralization_and_env_formatting() {
        assert_eq!(error_count_label(0), "0 errors");
        assert_eq!(error_count_label(1), "1 error");
        assert_eq!(error_count_label(3), "3 errors");
        assert_eq!(format_session_env_value(Some("Kylver")), "Kylver");
        assert_eq!(format_session_env_value(Some("  wayland-1  ")), "wayland-1");
        assert_eq!(format_session_env_value(Some("   ")), "Not set");
        assert_eq!(format_session_env_value(None), "Not set");

        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::System);

        // Identity card + 5 sections (Health & Services, Diagnostics, Defaults & Reload, Diagnostics & Paths, Reset).
        let els = build(&state);
        assert_eq!(els.len(), 11);

        for word in [
            "session", "wayland", "desktop", "hdr.toml", "reload", "reset",
        ] {
            assert!(matches_search(&state, word), "must match `{word}`");
            state.search_query.replace_text(word.to_owned());
            assert!(!build(&state).is_empty(), "must render for `{word}`");
        }
        for forbidden in [
            "monitor",
            "display",
            "resolution",
            "refresh rate",
            "rotation",
        ] {
            assert!(!SEARCH_KEYWORDS.contains(forbidden));
            assert!(!matches_search(&state, forbidden));
        }
    }

    #[test]
    fn headless_cpu_panel_runtime_renders_merged_system_page() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let state = SettingsState::new(host, SettingsPage::System);

        let mut rt =
            CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
                .expect("create CpuPanelRuntime for System");
        assert_eq!(rt.font_smoothing(), FontSmoothing::Off);

        let commit = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("step System page frame")
            .expect("System page frame commit");
        assert!(commit.instance_count > 10);
        rt.on_frame_done(commit.slot_idx, commit.frame_seq);
    }
}
