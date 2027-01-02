// SPDX-License-Identifier: MIT

use kylver_protocol::ipc::WindowRuleSummary;
use kylver_tokens::{
    RuleSourceLayer, TransparencyMode, TransparencyRuleSection, TransparencyRuleUpsert,
    WindowRuleMatch, hdr::MatchPattern, sanitize_rule_id,
};

use super::SettingsState;

#[derive(Debug, Clone, Default)]
pub struct TransparencyUiState {
    pub add_open: bool,
    pub draft: TransparencyRuleDraft,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TransparencyRuleDraft {
    pub app_id: String,
    pub label: String,
    pub mode: Option<TransparencyMode>,
    pub opacity_percent: u8,
    pub unfocused_percent: u8,
    pub blur: bool,
    pub fullscreen_exempt: bool,
}

impl Default for TransparencyRuleDraft {
    fn default() -> Self {
        Self {
            app_id: String::new(),
            label: String::new(),
            mode: None,
            opacity_percent: 88,
            unfocused_percent: 92,
            blur: true,
            fullscreen_exempt: true,
        }
    }
}

fn slugify_rule_id(raw: &str) -> String {
    let mut slug = String::with_capacity(raw.len());
    let mut prev_dash = false;
    for ch in raw.trim().chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() || lower == '_' {
            slug.push(lower);
            prev_dash = false;
        } else if !prev_dash && !slug.is_empty() {
            slug.push('-');
            prev_dash = true;
        }
    }
    let trimmed = slug.trim_matches('-');
    if trimmed.is_empty() {
        "window-transparency".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn unique_rule_id(rules: &[WindowRuleSummary], base: &str) -> String {
    if rules.iter().all(|r| r.id != base) {
        return base.to_owned();
    }
    for n in 2..=999 {
        let candidate = format!("{base}-{n}");
        if rules.iter().all(|r| r.id != candidate) {
            return candidate;
        }
    }
    base.to_owned()
}

impl SettingsState {
    pub fn reload_window_rules(&mut self) {
        self.window_rules = self.host.load_window_rules();
    }

    #[must_use]
    pub fn transparency_rules(&self) -> Vec<&WindowRuleSummary> {
        self.window_rules
            .iter()
            .filter(|r| r.config.transparency.is_some())
            .collect()
    }

    pub fn add_transparency_rule_from_draft(&mut self) {
        let app_id = self.transparency_ui.draft.app_id.trim().to_owned();
        if app_id.is_empty() {
            self.save_error =
                Some("Enter an application app_id to add a transparency rule.".to_owned());
            return;
        }
        let base_slug = slugify_rule_id(&app_id);
        let id = unique_rule_id(&self.window_rules, &base_slug);
        let clean_id = match sanitize_rule_id(&id) {
            Ok(v) => v,
            Err(err) => {
                self.save_error = Some(err.to_string());
                return;
            }
        };
        let opacity = (f32::from(self.transparency_ui.draft.opacity_percent.clamp(0, 100)) / 100.0)
            .clamp(0.0, 1.0);
        let unfocused = (f32::from(self.transparency_ui.draft.unfocused_percent.clamp(0, 200))
            / 100.0)
            .clamp(0.0, 2.0);
        let label = if self.transparency_ui.draft.label.trim().is_empty() {
            app_id.clone()
        } else {
            self.transparency_ui.draft.label.trim().to_owned()
        };
        let spec = TransparencyRuleUpsert {
            id: clean_id,
            label: Some(label),
            priority: None,
            enabled: Some(true),
            matcher: Some(WindowRuleMatch {
                app_id: Some(MatchPattern::Exact(app_id)),
                ..WindowRuleMatch::default()
            }),
            transparency: TransparencyRuleSection {
                mode: self.transparency_ui.draft.mode,
                opacity: Some(opacity),
                unfocused_multiplier: Some(unfocused),
                blur: Some(self.transparency_ui.draft.blur),
                fullscreen_exempt: self.transparency_ui.draft.fullscreen_exempt,
            },
        };
        self.apply_transparency_upsert(spec, true);
    }

    pub fn update_transparency_rule_section(
        &mut self,
        id: &str,
        mutate: impl FnOnce(&mut TransparencyRuleSection),
    ) {
        let Some(existing) = self.window_rules.iter().find(|r| r.id == id) else {
            return;
        };
        let mut section = existing.config.transparency.clone().unwrap_or_default();
        mutate(&mut section);
        let spec = TransparencyRuleUpsert {
            id: existing.id.clone(),
            label: None,
            priority: None,
            enabled: Some(existing.config.rule.enabled),
            matcher: None,
            transparency: section,
        };
        self.apply_transparency_upsert(spec, false);
    }

    pub fn clear_transparency_rule(&mut self, id: &str) {
        match self.host.clear_window_transparency_rule(id) {
            Ok(_) => {
                self.save_error = None;
                self.window_rules = self.host.load_window_rules();
            }
            Err(err) => self.save_error = Some(err),
        }
    }

    pub fn suppress_window_rule(&mut self, id: &str) {
        match self.host.suppress_window_rule(id) {
            Ok(_) => {
                self.save_error = None;
                self.window_rules = self.host.load_window_rules();
            }
            Err(err) => self.save_error = Some(err),
        }
    }

    #[must_use]
    pub fn rule_is_bundled(&self, id: &str) -> bool {
        self.window_rules
            .iter()
            .any(|r| r.id == id && r.layer == RuleSourceLayer::System)
    }

    fn apply_transparency_upsert(&mut self, spec: TransparencyRuleUpsert, reset_draft: bool) {
        match self.host.upsert_window_transparency_rule(&spec) {
            Ok(_) => {
                self.save_error = None;
                self.window_rules = self.host.load_window_rules();
                if reset_draft {
                    self.transparency_ui.draft = TransparencyRuleDraft::default();
                    self.transparency_ui.add_open = false;
                }
            }
            Err(err) => self.save_error = Some(err),
        }
    }
}
