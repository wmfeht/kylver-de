// SPDX-License-Identifier: MIT

use std::borrow::Cow;

use kylver_kit::{IconName, KylverLook};
use kylver_protocol::ipc::OutputSummary;
use kylver_services::{
    LidCloseAction, LidCloseOutcome, PowerButtonAction, PowerTriggerAction,
    evaluate_lid_close_policy, is_internal_connector,
};
use rune::{El, col, row, text};

use crate::controls::{
    BadgeTone, ChoiceOption, ChoiceSpec, RowSpec, badge_pill, card_surface, choice_menu,
    option_row, readable_body_ink, row_desc_font, row_title_font,
};

use crate::search::{SearchMeta, SearchQuery};
use crate::state::SettingsState;

const LID_ACTION_META: SearchMeta = SearchMeta::new(
    "power-lid-close-action",
    "When the lid closes",
    "Applies to both battery and AC power (stored in [lock] lid_close_action).",
    "power lid close action battery ac plugged clamshell suspend lock internal panel ignore nothing",
);
const POWER_BUTTON_META: SearchMeta = SearchMeta::new(
    "power-button-action",
    "Power button",
    "Action triggered when pressing the hardware power button.",
    "power button key hardware ask menu lock suspend shutdown nothing",
);

pub(super) fn matches_query(query: &SearchQuery) -> bool {
    LID_ACTION_META.matches(query) || POWER_BUTTON_META.matches(query)
}

const LID_CHOICES: [LidCloseAction; 4] = [
    LidCloseAction::LockAndSuspend,
    LidCloseAction::DisableInternalPanel,
    LidCloseAction::LockOnly,
    LidCloseAction::Ignore,
];

const BUTTON_CHOICES: [PowerTriggerAction; 5] = [
    PowerTriggerAction::Ask,
    PowerTriggerAction::Lock,
    PowerTriggerAction::Suspend,
    PowerTriggerAction::Shutdown,
    PowerTriggerAction::Nothing,
];

const fn lid_action_label(action: LidCloseAction) -> &'static str {
    match action {
        LidCloseAction::LockAndSuspend => "Lock and suspend",
        LidCloseAction::DisableInternalPanel => "Disable internal panel",
        LidCloseAction::LockOnly => "Lock only",
        LidCloseAction::Ignore => "Do nothing",
    }
}

const fn effective_outcome_label(outcome: LidCloseOutcome) -> &'static str {
    match outcome {
        LidCloseOutcome::LockAndSuspend => "Lock and suspend",
        LidCloseOutcome::DisableInternalPanel => "Turn off internal panel",
        LidCloseOutcome::LockOnly => "Lock without suspend",
        LidCloseOutcome::Ignore => "Do nothing",
    }
}

const fn trigger_label(action: PowerTriggerAction) -> &'static str {
    match action {
        PowerTriggerAction::Suspend => "Suspend",
        PowerTriggerAction::Lock => "Lock",
        PowerTriggerAction::Nothing => "Do Nothing",
        PowerTriggerAction::Shutdown => "Shutdown",
        PowerTriggerAction::Hibernate => "Hibernate",
        PowerTriggerAction::Ask => "Ask",
    }
}

const fn trigger_to_power_button_action(action: PowerTriggerAction) -> PowerButtonAction {
    match action {
        PowerTriggerAction::Ask => PowerButtonAction::ShowPowerMenu,
        PowerTriggerAction::Lock => PowerButtonAction::Lock,
        PowerTriggerAction::Suspend | PowerTriggerAction::Hibernate => PowerButtonAction::Suspend,
        PowerTriggerAction::Shutdown => PowerButtonAction::Shutdown,
        PowerTriggerAction::Nothing => PowerButtonAction::Ignore,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EffectiveLidPolicy {
    battery_present: bool,
    on_battery: bool,
    has_external_display: bool,
    battery_no_external: LidCloseOutcome,
    battery_with_external: LidCloseOutcome,
    ac_no_external: LidCloseOutcome,
    ac_with_external: LidCloseOutcome,
}

impl EffectiveLidPolicy {
    fn from_state(state: &SettingsState) -> Self {
        let configured = state.shell_config.lock.lid_close_action;
        let has_external_display = has_enabled_external_display(&state.displays.outputs);
        let no_external = evaluate_lid_close_policy(configured, false);
        let with_external = evaluate_lid_close_policy(configured, true);
        Self {
            battery_present: state.power_lock.power.battery.is_present,
            on_battery: state.power_lock.power.on_battery,
            has_external_display,
            battery_no_external: no_external,
            battery_with_external: with_external,
            ac_no_external: no_external,
            ac_with_external: with_external,
        }
    }

    const fn active_outcome(self) -> LidCloseOutcome {
        match (
            self.on_battery && self.battery_present,
            self.has_external_display,
        ) {
            (true, true) => self.battery_with_external,
            (true, false) => self.battery_no_external,
            (false, true) => self.ac_with_external,
            (false, false) => self.ac_no_external,
        }
    }

    fn active_differs_from_undocked(self) -> bool {
        let undocked = if self.on_battery && self.battery_present {
            self.battery_no_external
        } else {
            self.ac_no_external
        };
        self.active_outcome() != undocked
    }

    fn compact_subtitle(self) -> String {
        if self.battery_with_external != self.battery_no_external {
            format!(
                "With an external display: {}",
                effective_outcome_label(self.battery_with_external).to_ascii_lowercase()
            )
        } else {
            "Applies to both battery and AC power".to_owned()
        }
    }

    fn description(self) -> String {
        let power_label = if self.battery_present && self.on_battery {
            "battery"
        } else {
            "AC power"
        };
        let display_label = if self.has_external_display {
            "external display connected"
        } else {
            "no external display"
        };
        format!(
            "Without external display: {} (battery & AC). \
             With external display: {} (battery & AC). \
             Current: {power_label}, {display_label}.",
            effective_outcome_label(self.battery_no_external),
            effective_outcome_label(self.battery_with_external),
        )
    }
}

fn has_enabled_external_display(outputs: &[OutputSummary]) -> bool {
    outputs
        .iter()
        .any(|out| out.enabled && !is_internal_connector(&out.name))
}

struct ActionMenu<T: Copy + PartialEq + 'static> {
    spec: RowSpec<'static>,
    current: T,
    choices: &'static [T],
    label: fn(T) -> &'static str,
    apply: fn(&mut SettingsState, T),
}

impl<T: Copy + PartialEq + 'static> ActionMenu<T> {
    fn control(self, state: &SettingsState, menu_layer: &mut Vec<El>) -> (RowSpec<'static>, El) {
        let label = self.label;
        let apply = self.apply;
        let options = self
            .choices
            .iter()
            .copied()
            .map(|action| {
                ChoiceOption::new(label(action), self.current == action, move |s, _| {
                    apply(s, action);
                })
            })
            .collect();
        let control = choice_menu(
            state,
            &state.look,
            ChoiceSpec {
                id: Cow::Borrowed(self.spec.key),
                title: Cow::Borrowed(self.spec.title),
                current: label(self.current).to_owned(),
                disabled: false,
                options,
            },
            menu_layer,
        );
        (self.spec, control)
    }

    fn row(self, state: &SettingsState, menu_layer: &mut Vec<El>) -> El {
        let (spec, control) = self.control(state, menu_layer);
        option_row(&state.look, spec, control)
    }
}

fn lid_leading(look: &KylverLook, subtitle: String, stack_control: bool) -> El {
    let c = &look.kit.c;
    let muted_ink = readable_body_ink(
        look,
        card_surface(look),
        rune::Color::TRANSPARENT,
        c.text_muted,
    );
    let copy = col()
        .grow(1.0)
        .shrink()
        .min_w(if stack_control { 0.0 } else { 180.0 })
        .gap(2.0)
        .child(
            text(LID_ACTION_META.label)
                .key("settings-row-title-power-lid-close-action")
                .font(row_title_font(look))
                .color(c.text_base)
                .truncate(),
        )
        .child(
            text(subtitle)
                .font(row_desc_font(look))
                .color(muted_ink)
                .wrap(),
        );
    row()
        .gap(14.0)
        .items_center()
        .child(
            row()
                .w(20.0)
                .center()
                .child(look.icon_el(IconName::Monitor, 16.0, muted_ink)),
        )
        .child(copy)
}

fn lid_menu_row(state: &SettingsState, stack_control: bool, menu_layer: &mut Vec<El>) -> El {
    let look = &state.look;
    let subtitle = EffectiveLidPolicy::from_state(state).compact_subtitle();
    let (_, control) = ActionMenu {
        spec: LID_ACTION_META.row_spec(),
        current: state.shell_config.lock.lid_close_action,
        choices: &LID_CHOICES,
        label: lid_action_label,
        apply: SettingsState::set_lid_close_action,
    }
    .control(state, menu_layer);
    let leading = lid_leading(look, subtitle, stack_control);

    if stack_control {
        return col()
            .key("settings-row-power-lid-close-action")
            .w_full()
            .min_w(0.0)
            .px(18.0)
            .py(14.0)
            .gap(10.0)
            .child(leading.w_full().min_w(0.0))
            .child(row().w_full().min_w(0.0).justify_end().child(control));
    }

    row()
        .key("settings-row-power-lid-close-action")
        .w_full()
        .min_w(0.0)
        .px(18.0)
        .py(14.0)
        .flex_wrap()
        .gaps(10.0, 20.0)
        .items_center()
        .child(leading.grow(1.0).shrink().min_w(200.0))
        .child(control)
}

fn effective_policy_row(state: &SettingsState, look: &KylverLook) -> El {
    let policy = EffectiveLidPolicy::from_state(state);
    let desc = policy.description();
    let tone = if policy.active_differs_from_undocked() {
        BadgeTone::Accent
    } else {
        BadgeTone::Muted
    };
    let badge = badge_pill(look, effective_outcome_label(policy.active_outcome()), tone)
        .key("power-lid-close-effective-badge");
    option_row(
        look,
        RowSpec::new("power-lid-close-effective", "Effective lid behavior", &desc).indented(),
        badge,
    )
}

pub(super) fn lid_rows(
    state: &SettingsState,
    query: &SearchQuery,
    stack_control: bool,
    menu_layer: &mut Vec<El>,
) -> Vec<El> {
    if !LID_ACTION_META.matches(query) {
        return Vec::new();
    }
    let mut rows = vec![lid_menu_row(state, stack_control, menu_layer)];
    if !query.is_empty() {
        rows.push(effective_policy_row(state, &state.look));
    }
    rows
}

pub(super) fn power_button_row(
    state: &SettingsState,
    query: &SearchQuery,
    menu_layer: &mut Vec<El>,
) -> Option<El> {
    if !POWER_BUTTON_META.matches(query) {
        return None;
    }
    Some(
        ActionMenu {
            spec: POWER_BUTTON_META.row_spec(),
            current: state.shell_config.power.power_button,
            choices: &BUTTON_CHOICES,
            label: trigger_label,
            apply: |s, action| {
                s.update_shell_config(|cfg| {
                    cfg.power.power_button = action;
                    cfg.lock.power_button_action = trigger_to_power_button_action(action);
                });
            },
        }
        .row(state, menu_layer),
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use kylver_protocol::ipc::OutputSummary;
    use kylver_protocol::shm_ring::PanelGlassSpec;
    use kylver_services::{LidCloseAction, LidCloseOutcome, ShellConfig};
    use kylver_shell_core::CpuPanelRuntime;
    use tempfile::TempDir;

    use super::*;
    use crate::host::{InMemorySettingsHost, KylverSettingsHost};
    use crate::state::{SettingsPage, SettingsState};
    use crate::{APP_ID, SETTINGS_HEIGHT, SETTINGS_WIDTH, view};

    fn make_output(name: &str, enabled: bool) -> OutputSummary {
        OutputSummary {
            name: name.to_owned(),
            enabled,
            ..OutputSummary::default()
        }
    }

    fn live_elements(rt: &CpuPanelRuntime<SettingsState>) -> Vec<rune::ElementInfo> {
        rt.runtime()
            .elements()
            .into_iter()
            .filter(|el| !el.exiting)
            .collect()
    }

    fn expected_outcome(action: LidCloseAction, has_external: bool) -> LidCloseOutcome {
        match (action, has_external) {
            (LidCloseAction::LockAndSuspend, false) => LidCloseOutcome::LockAndSuspend,
            (LidCloseAction::LockAndSuspend, true) => LidCloseOutcome::DisableInternalPanel,
            (LidCloseAction::DisableInternalPanel, false) => LidCloseOutcome::LockOnly,
            (LidCloseAction::DisableInternalPanel, true) => LidCloseOutcome::DisableInternalPanel,
            (LidCloseAction::LockOnly, _) => LidCloseOutcome::LockOnly,
            (LidCloseAction::Ignore, _) => LidCloseOutcome::Ignore,
        }
    }

    #[test]
    fn lid_choices_persist_exact_action_and_match_effective_policy_matrix() {
        let host = Arc::new(InMemorySettingsHost::new());
        let trait_host: Arc<dyn KylverSettingsHost> =
            Arc::clone(&host) as Arc<dyn KylverSettingsHost>;
        let mut state = SettingsState::new(trait_host, SettingsPage::PowerLock);
        let tmp = TempDir::new().expect("tempdir");
        let cfg_path = tmp.path().join("shell.toml");
        // Seed a non-default value so diff-based save_atomic writes LockAndSuspend explicitly.
        std::fs::write(&cfg_path, "[lock]\nlid_close_action = \"ignore\"\n")
            .expect("seed shell.toml");

        for action in LID_CHOICES {
            state.set_lid_close_action(action);
            assert_eq!(state.shell_config.lock.lid_close_action, action);

            state
                .shell_config
                .save_atomic(&cfg_path)
                .expect("save shell.toml");
            let raw = std::fs::read_to_string(&cfg_path).expect("read shell.toml");
            assert!(
                raw.contains(&format!("lid_close_action = \"{}\"", action.as_str())),
                "shell.toml must persist exact lid_close_action for {action:?}:\n{raw}"
            );
            let reloaded = ShellConfig::load_from_path(&cfg_path).expect("reload shell.toml");
            assert_eq!(reloaded.lock.lid_close_action, action);

            assert_policy_matrix(&mut state, action);
        }
    }

    fn assert_policy_matrix(state: &mut SettingsState, action: LidCloseAction) {
        let undocked_expected = expected_outcome(action, false);
        let docked_expected = expected_outcome(action, true);
        for (on_battery, has_external) in
            [(true, false), (true, true), (false, false), (false, true)]
        {
            state.power_lock.power.battery.is_present = true;
            state.power_lock.power.on_battery = on_battery;
            state.displays.outputs = if has_external {
                vec![make_output("eDP-1", true), make_output("DP-1", true)]
            } else {
                vec![make_output("eDP-1", true)]
            };

            let policy = EffectiveLidPolicy::from_state(state);
            let expected = if has_external {
                docked_expected
            } else {
                undocked_expected
            };
            assert_eq!(
                policy.active_outcome(),
                expected,
                "{action:?}, on_battery={on_battery}, has_external={has_external}"
            );
            assert_eq!(policy.battery_no_external, undocked_expected);
            assert_eq!(policy.ac_no_external, undocked_expected);
            assert_eq!(policy.battery_with_external, docked_expected);
            assert_eq!(policy.ac_with_external, docked_expected);
        }
    }

    #[test]
    fn disabled_external_output_counts_as_no_external_display() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::PowerLock);
        state.set_lid_close_action(LidCloseAction::LockAndSuspend);
        state.power_lock.power.battery.is_present = true;
        state.power_lock.power.on_battery = true;
        state.displays.outputs = vec![make_output("eDP-1", true), make_output("DP-1", false)];

        let policy = EffectiveLidPolicy::from_state(&state);
        assert!(!policy.has_external_display);
        assert_eq!(policy.active_outcome(), LidCloseOutcome::LockAndSuspend);
        assert!(!policy.active_differs_from_undocked());

        state.displays.outputs = vec![make_output("eDP-1", true), make_output("DP-1", true)];
        let docked = EffectiveLidPolicy::from_state(&state);
        assert!(docked.has_external_display);
        assert_eq!(
            docked.active_outcome(),
            LidCloseOutcome::DisableInternalPanel
        );
        assert!(docked.active_differs_from_undocked());
    }

    #[test]
    fn lid_action_menu_excludes_shutdown_and_exposes_only_supported_choices() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::PowerLock);
        state.open_choice = Some("power-lid-close-action".to_owned());

        let mut rt =
            CpuPanelRuntime::new(APP_ID, state, view, (SETTINGS_WIDTH, SETTINGS_HEIGHT), 1.0)
                .expect("create CpuPanelRuntime for lid action menu");
        let commit = rt
            .step_frame(0.0, PanelGlassSpec::default())
            .expect("step frame")
            .expect("frame commit");
        rt.on_frame_done(commit.slot_idx, commit.frame_seq);

        let els = live_elements(&rt);
        assert!(
            els.iter()
                .all(|el| el.key.as_deref() != Some("settings-row-power-lid-close-battery"))
        );
        assert!(
            els.iter()
                .all(|el| el.key.as_deref() != Some("settings-row-power-lid-close-ac"))
        );
        assert!(
            els.iter()
                .any(|el| el.key.as_deref() == Some("settings-row-power-lid-close-action"))
        );

        let option_labels: Vec<String> = els
            .iter()
            .filter(|el| {
                el.key
                    .as_deref()
                    .is_some_and(|k| k.starts_with("settings-choice-power-lid-close-action-opt-"))
            })
            .filter_map(|el| el.label.clone())
            .collect();
        let expected_labels: Vec<&str> = LID_CHOICES
            .iter()
            .map(|&action| lid_action_label(action))
            .collect();
        assert_eq!(option_labels, expected_labels);
        assert!(
            option_labels
                .iter()
                .all(|l| !l.eq_ignore_ascii_case("Shutdown")),
            "lid close menu must never offer unsupported Shutdown: {option_labels:?}"
        );
    }

    #[test]
    fn effective_policy_text_reflects_both_power_sources_and_external_display() {
        let host: Arc<dyn KylverSettingsHost> = Arc::new(InMemorySettingsHost::new());
        let mut state = SettingsState::new(host, SettingsPage::PowerLock);
        state.set_lid_close_action(LidCloseAction::LockAndSuspend);
        state.power_lock.power.battery.is_present = true;
        state.power_lock.power.on_battery = true;
        state.displays.outputs = vec![make_output("eDP-1", true), make_output("DP-1", true)];

        let docked_battery = EffectiveLidPolicy::from_state(&state).description();
        assert!(
            docked_battery.contains("Without external display: Lock and suspend (battery & AC).")
        );
        assert!(
            docked_battery
                .contains("With external display: Turn off internal panel (battery & AC).")
        );
        assert!(docked_battery.contains("Current: battery, external display connected."));

        state.power_lock.power.on_battery = false;
        state.displays.outputs = vec![make_output("eDP-1", true)];
        let undocked_ac = EffectiveLidPolicy::from_state(&state).description();
        assert!(undocked_ac.contains("Current: AC power, no external display."));

        state.power_lock.power.battery.is_present = false;
        state.power_lock.power.on_battery = true;
        let desktop = EffectiveLidPolicy::from_state(&state).description();
        assert!(desktop.contains("Current: AC power, no external display."));
    }
}
