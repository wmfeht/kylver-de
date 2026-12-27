// SPDX-License-Identifier: MIT

use kylver_kit::{IconName, KylverLook};
use kylver_services::BarBackgroundMode;
use rune::{Cursor, El, Tx, row, text};

use crate::controls::{
    BadgeTone, RowSpec, action_button, badge_pill, mix_srgb, option_row, small_medium_font,
};
use crate::host::format_theme_display_name;
use crate::state::{SettingRowLink, SettingsState};

pub(super) struct LinkTarget {
    pub row: SettingRowLink,
    pub button_key: &'static str,
    pub button_label: &'static str,
}

pub(super) struct LinkNav {
    pub target: LinkTarget,
    pub return_to: SettingRowLink,
}

pub(super) struct SummaryBadge {
    pub label: String,
    pub tone: BadgeTone,
}

impl SummaryBadge {
    pub(super) fn new(label: impl Into<String>, tone: BadgeTone) -> Self {
        Self {
            label: label.into(),
            tone,
        }
    }
}

pub(super) fn summary_row(
    look: &KylverLook,
    spec: RowSpec<'_>,
    badge: SummaryBadge,
    target: LinkTarget,
) -> El {
    let controls = summary_controls(look, badge, target, None);
    option_row(look, spec, controls)
}

pub(super) fn summary_row_with_return(
    look: &KylverLook,
    spec: RowSpec<'_>,
    badge: SummaryBadge,
    nav: LinkNav,
) -> El {
    let controls = summary_controls(look, badge, nav.target, Some(nav.return_to));
    option_row(look, spec, controls)
}

fn summary_controls(
    look: &KylverLook,
    badge: SummaryBadge,
    target: LinkTarget,
    return_to: Option<SettingRowLink>,
) -> El {
    row()
        .gap(8.0)
        .flex_wrap()
        .min_w(0.0)
        .max_w_full()
        .items_center()
        .child(badge_pill(look, badge.label, badge.tone))
        .child(action_button(
            look,
            target.button_key.to_owned(),
            target.button_label,
            Some(IconName::ArrowRight),
            false,
            false,
            move |s, tx| open_target(s, target.row, return_to, tx),
        ))
}

fn open_target(
    state: &mut SettingsState,
    row: SettingRowLink,
    return_to: Option<SettingRowLink>,
    tx: &mut Tx,
) {
    if let Some(origin) = return_to {
        state.open_setting_row_from(row, origin, tx);
    } else {
        state.open_setting_row(row, tx);
    }
}

pub(super) fn active_decoration_pack_name(state: &SettingsState) -> String {
    let active_id = state.theme_snapshot.tokens.decoration.as_str();
    state
        .decorations
        .iter()
        .find(|d| d.id == active_id)
        .map(|d| d.name.clone())
        .unwrap_or_else(|| format_theme_display_name(active_id))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct BarShadowGlowSummary {
    pub source: String,
    pub shadow_on: bool,
    pub glow_on: bool,
    pub transparent: bool,
}

impl BarShadowGlowSummary {
    pub(super) fn short_value(&self) -> String {
        if self.transparent {
            return "Hidden (Transparent)".to_owned();
        }
        format!(
            "Shadow {} \u{00B7} Glow {}",
            on_off_label(self.shadow_on),
            on_off_label(self.glow_on)
        )
    }
}

pub(super) const fn on_off_label(on: bool) -> &'static str {
    if on { "On" } else { "Off" }
}

fn decoration_layer_active(layers: &[kylver_kit::ShellShadowSpec]) -> bool {
    layers.iter().any(|layer| layer.color.a > 1e-4)
}

fn decoration_bar_summary(state: &SettingsState) -> BarShadowGlowSummary {
    let pack = active_decoration_pack_name(state);
    let source = if bar_inherits_shell_decorations(state) {
        format!("Inherited from {pack} \u{00B7} Floating")
    } else {
        format!("Inherited from {pack}")
    };
    let fx = &state.look.effects;
    let (shadow_on, glow_on) = match state.look.decoration.as_ref() {
        Some(dec) => (
            decoration_layer_active(&dec.shadows),
            decoration_layer_active(&dec.glows),
        ),
        None => (fx.shadow_on, fx.glow_on),
    };
    BarShadowGlowSummary {
        source,
        shadow_on,
        glow_on,
        transparent: false,
    }
}

fn bar_managed_source(fx: &kylver_kit::SurfaceEffects) -> &'static str {
    if !fx.shadow_on && !fx.glow_on {
        "Parent effects off"
    } else if fx.bar_shadow || fx.bar_glow {
        "Overridden in Bar"
    } else {
        "Managed in Bar"
    }
}

pub(super) fn bar_shadow_glow_summary(state: &SettingsState) -> BarShadowGlowSummary {
    if bar_is_transparent(state) {
        return BarShadowGlowSummary {
            source: "Bar background is transparent".to_owned(),
            shadow_on: false,
            glow_on: false,
            transparent: true,
        };
    }
    if bar_decoration_override_active(state) {
        return decoration_bar_summary(state);
    }
    let fx = &state.look.effects;
    BarShadowGlowSummary {
        source: bar_managed_source(fx).to_owned(),
        shadow_on: fx.shadow_on && fx.bar_shadow,
        glow_on: fx.glow_on && fx.bar_glow,
        transparent: false,
    }
}

pub(super) fn shadow_glow_summary_row(
    look: &KylverLook,
    spec: RowSpec<'_>,
    summary: &BarShadowGlowSummary,
    nav: LinkNav,
) -> El {
    let mut controls = row()
        .gap(look.space.lg)
        .flex_wrap()
        .min_w(0.0)
        .max_w_full()
        .items_center();

    if summary.transparent {
        controls = controls.child(badge_pill(look, "Hidden (Transparent)", BadgeTone::Muted));
    } else {
        controls = controls
            .child(effect_state_pair(look, "Shadow", summary.shadow_on))
            .child(effect_state_pair(look, "Glow", summary.glow_on));
    }

    let target = nav.target;
    let return_to = nav.return_to;
    controls = controls.child(trailing_icon_link_button(
        look,
        target.button_key.to_owned(),
        target.button_label,
        move |s, tx| s.open_setting_row_from(target.row, return_to, tx),
    ));

    option_row(look, spec, controls)
}

fn effect_state_pair(look: &KylverLook, label: &str, on: bool) -> El {
    let c = &look.kit.c;
    let value_color = if on { c.success.fg } else { c.text_muted };
    row()
        .gap(look.space.xs + look.space.xxs)
        .items_center()
        .child(
            text(label.to_owned())
                .font(small_medium_font(look))
                .color(c.text_muted),
        )
        .child(
            text(on_off_label(on))
                .font(small_medium_font(look))
                .color(value_color),
        )
}

pub(crate) fn trailing_icon_link_button(
    look: &KylverLook,
    key: String,
    label: &str,
    on_press: impl Fn(&mut SettingsState, &mut Tx) + 'static,
) -> El {
    let c = &look.kit.c;
    let label_owned = label.to_owned();
    let fill = look.transparency.opaque(look.bg_bar);
    let border = mix_srgb(look.border_base, c.text_base, 0.45);
    row()
        .key(key)
        .role("button")
        .label(label_owned.clone())
        .min_h(30.0)
        .px(11.0)
        .py(5.0)
        .gap(6.0)
        .items_center()
        .radius(look.round(8.0))
        .fill(fill)
        .border(1.0, border)
        .focusable(true)
        .focus_ring(2.0, -2.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .hover(c.hover)
        .press(c.pressed)
        .press_on_return()
        .on_press(on_press)
        .child(
            text(label_owned)
                .font(small_medium_font(look))
                .color(c.text_strong)
                .a11y_hidden(),
        )
        .child(look.icon_el(IconName::ArrowRight, 14.0, c.text_strong))
}

pub(super) fn bar_is_transparent(state: &SettingsState) -> bool {
    state.shell_config.bar.background == BarBackgroundMode::Transparent
}

pub(super) fn bar_inherits_shell_decorations(state: &SettingsState) -> bool {
    state.shell_config.bar.floating
        && state
            .theme_snapshot
            .tokens
            .effects
            .shell_inherit_decorations
}

pub(super) fn bar_decoration_override_active(state: &SettingsState) -> bool {
    state.theme_snapshot.tokens.effects.bar_decoration_effects
        || bar_inherits_shell_decorations(state)
}

fn bar_flag_effective(
    state: &SettingsState,
    inherited_label: &'static str,
    enabled: bool,
) -> (&'static str, BadgeTone) {
    if bar_is_transparent(state) {
        ("Hidden (Transparent)", BadgeTone::Muted)
    } else if bar_inherits_shell_decorations(state) {
        (inherited_label, BadgeTone::Accent)
    } else if enabled {
        ("On", BadgeTone::Accent)
    } else {
        ("Off", BadgeTone::Muted)
    }
}

pub(super) fn bar_deco_effective(state: &SettingsState) -> (&'static str, BadgeTone) {
    bar_flag_effective(
        state,
        "On (Inherited \u{00B7} Floating)",
        state.theme_snapshot.tokens.effects.bar_decoration_effects,
    )
}

pub(super) fn bar_border_effective(state: &SettingsState) -> (&'static str, BadgeTone) {
    bar_flag_effective(
        state,
        "Inherited (Floating)",
        state.theme_snapshot.tokens.effects.bar_border,
    )
}

pub(super) fn bar_effect_effective(
    state: &SettingsState,
    parent_on: bool,
    parent_name: &'static str,
    bar_on: bool,
) -> (String, BadgeTone) {
    if bar_is_transparent(state) {
        return ("Hidden (Transparent)".to_owned(), BadgeTone::Muted);
    }
    if bar_decoration_override_active(state) {
        return ("Overridden by decoration".to_owned(), BadgeTone::Warning);
    }
    if !parent_on {
        return (format!("Off ({parent_name} off)"), BadgeTone::Muted);
    }
    if bar_on {
        ("On".to_owned(), BadgeTone::Accent)
    } else {
        ("Off".to_owned(), BadgeTone::Muted)
    }
}

pub(super) fn notification_chime_effective(state: &SettingsState) -> (&'static str, BadgeTone) {
    if !state.shell_config.notifications.sound_enabled {
        ("Off", BadgeTone::Muted)
    } else if state.diagnostics.notifications_status.dnd {
        ("On (DND active)", BadgeTone::Warning)
    } else {
        ("On", BadgeTone::Accent)
    }
}
