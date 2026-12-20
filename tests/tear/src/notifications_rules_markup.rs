// SPDX-License-Identifier: MIT

mod choices;
mod dbus;
mod images;
mod markup;

use kylver_services::notifications::{
    NotificationRule, NotificationUrgency, NotificationsConfig, RawImageData, RuleDecision,
    RuleMatchContext, evaluate_rules, glob_matches_ci, is_app_muted,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum NotifAction {
    ToggleDnd,
    ToggleFullscreen,
    ToggleQuietOnFullscreen,
    ToggleCriticalBypass,
    AddConfigMute(String),
    ClearConfigMute,
    AddRuntimeMute(String),
    ClearRuntimeMute,
    PushRule(RuleSpec),
    ClearRules,
    EvaluateCheck {
        app_name: String,
        desktop_entry: Option<String>,
        category: Option<String>,
        urgency: u8,
        summary: String,
    },
    MarkupCheck {
        raw_body: String,
        app_name: String,
        desktop_entry: Option<String>,
    },
    UrlCheck(String),
    EntityCheck(String),
    ImageDataCheck {
        width: i32,
        height: i32,
        rowstride: i32,
        has_alpha: bool,
        bits_per_sample: i32,
        channels: i32,
        data_len: usize,
    },
    PathSafetyCheck(String),
    DbusHintsCheck(DbusHintCase),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RuleSpec {
    pub app_name: Option<String>,
    pub desktop_entry: Option<String>,
    pub category: Option<String>,
    pub urgency: Option<u8>,
    pub summary_contains: Option<String>,
    pub ignore: bool,
    pub mute: bool,
    pub bypass_dnd: bool,
    pub urgency_override: Option<u8>,
    pub timeout_ms: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum DbusHintCase {
    ValidFull,
    FallbackImageDataWhenPrimaryInvalid,
    FallbackImagePathWhenPrimaryNonString,
    HugeFloatValue,
    NonFiniteFloatValue,
    SyncTagPrecedence,
    NestedVariantUrgency,
}

fn urgency_from_u8(v: u8) -> NotificationUrgency {
    match v {
        0 => NotificationUrgency::Low,
        2 => NotificationUrgency::Critical,
        _ => NotificationUrgency::Normal,
    }
}

pub struct NotifApp {
    pub config: NotificationsConfig,
    pub dnd: bool,
    pub fullscreen_active: bool,
    pub runtime_muted: BTreeSet<String>,
    pub err: Option<(String, String)>,
}

#[derive(Clone, Debug, Serialize)]
pub struct NotifSnap {
    pub dnd: bool,
    pub fullscreen_active: bool,
    pub rule_count: usize,
    pub config_muted_count: usize,
    pub runtime_muted_count: usize,
}

pub struct NotifHost;

impl Host for NotifHost {
    type App = NotifApp;
    type Action = NotifAction;
    type Reply = ();
    type Snap = NotifSnap;

    fn open(&self, _ctx: &HostCtx) -> Result<NotifApp, Failure> {
        Ok(NotifApp {
            config: NotificationsConfig::default(),
            dnd: false,
            fullscreen_active: false,
            runtime_muted: BTreeSet::new(),
            err: None,
        })
    }

    fn act(&self, app: &mut NotifApp, action: NotifAction, _ctx: &HostCtx) -> Result<(), Failure> {
        app.err = None;
        match action {
            NotifAction::ToggleDnd => app.dnd = !app.dnd,
            NotifAction::ToggleFullscreen => app.fullscreen_active = !app.fullscreen_active,
            NotifAction::ToggleQuietOnFullscreen => {
                app.config.quiet_on_fullscreen = !app.config.quiet_on_fullscreen;
            }
            NotifAction::ToggleCriticalBypass => {
                app.config.critical_bypasses_dnd = !app.config.critical_bypasses_dnd;
            }
            NotifAction::AddConfigMute(name) => app.add_config_mute(name),
            NotifAction::ClearConfigMute => app.config.muted_apps.clear(),
            NotifAction::AddRuntimeMute(name) => {
                app.runtime_muted.insert(name);
            }
            NotifAction::ClearRuntimeMute => app.runtime_muted.clear(),
            NotifAction::PushRule(spec) => app.push_rule(spec),
            NotifAction::ClearRules => app.config.rules.clear(),
            NotifAction::EvaluateCheck {
                app_name,
                desktop_entry,
                category,
                urgency,
                summary,
            } => {
                let ctx = RuleMatchContext {
                    app_name: &app_name,
                    desktop_entry: desktop_entry.as_deref(),
                    category: category.as_deref(),
                    urgency: urgency_from_u8(urgency),
                    summary: &summary,
                };
                app.err = app.check_rules(&ctx).err();
            }
            NotifAction::MarkupCheck {
                raw_body,
                app_name,
                desktop_entry,
            } => {
                app.err = markup::check(&raw_body, &app_name, desktop_entry.as_deref()).err();
            }
            NotifAction::UrlCheck(raw) => app.err = markup::check_url(&raw).err(),
            NotifAction::EntityCheck(raw) => app.err = markup::check_entities(&raw).err(),
            NotifAction::ImageDataCheck {
                width,
                height,
                rowstride,
                has_alpha,
                bits_per_sample,
                channels,
                data_len,
            } => {
                let raw = RawImageData {
                    width,
                    height,
                    rowstride,
                    has_alpha,
                    bits_per_sample,
                    channels,
                    data: vec![0x80; data_len],
                };
                app.err = images::check(&raw).err();
            }
            NotifAction::PathSafetyCheck(path) => app.err = images::check_path(&path).err(),
            NotifAction::DbusHintsCheck(case) => app.err = dbus::check(case).err(),
        }
        Ok(())
    }

    fn observe(&self, app: &NotifApp, _ctx: &HostCtx) -> Option<NotifSnap> {
        Some(NotifSnap {
            dnd: app.dnd,
            fullscreen_active: app.fullscreen_active,
            rule_count: app.config.rules.len(),
            config_muted_count: app.config.muted_apps.len(),
            runtime_muted_count: app.runtime_muted.len(),
        })
    }
}

impl NotifApp {
    fn add_config_mute(&mut self, name: String) {
        if self.config.muted_apps.len() < 8 {
            self.config.muted_apps.push(name);
        }
    }

    fn push_rule(&mut self, spec: RuleSpec) {
        if self.config.rules.len() < 6 {
            self.config.rules.push(NotificationRule {
                app_name: spec.app_name,
                desktop_entry: spec.desktop_entry,
                category: spec.category,
                urgency: spec.urgency.map(urgency_from_u8),
                summary_contains: spec.summary_contains,
                ignore: spec.ignore,
                mute: spec.mute,
                bypass_dnd: spec.bypass_dnd,
                urgency_override: spec.urgency_override.map(urgency_from_u8),
                timeout_ms: spec.timeout_ms,
            });
        }
    }

    fn check_rules(&self, ctx: &RuleMatchContext<'_>) -> Result<(), (String, String)> {
        let dec = evaluate_rules(
            &self.config,
            self.dnd,
            self.fullscreen_active,
            &self.runtime_muted,
            ctx,
        );
        check_decision(&dec)?;
        check_globs(ctx.app_name)?;
        if let Some(de) = ctx.desktop_entry {
            self.check_desktop_mute(ctx.app_name, de)?;
        }
        Ok(())
    }

    fn check_desktop_mute(&self, app_name: &str, de: &str) -> Result<(), (String, String)> {
        let de_stem = de.trim().to_ascii_lowercase();
        let de_stem = de_stem.strip_suffix(".desktop").unwrap_or(&de_stem);
        if de_stem.is_empty() {
            return Ok(());
        }
        let has_matching_desktop_mute = self
            .config
            .muted_apps
            .iter()
            .chain(self.runtime_muted.iter())
            .any(|m| {
                let ml = m.trim().to_ascii_lowercase();
                let m_stem = ml.strip_suffix(".desktop").unwrap_or(&ml);
                !m_stem.is_empty() && m_stem == de_stem
            });
        if has_matching_desktop_mute
            && !is_app_muted(&self.config, &self.runtime_muted, app_name, Some(de))
        {
            return Err((
                "muted-desktop-entry-suffix-symmetry".to_owned(),
                format!("expected app={app_name:?} desktop_entry={de:?} to be muted"),
            ));
        }
        Ok(())
    }
}

fn fully_suppressed(dec: &RuleDecision) -> bool {
    !dec.show_toast && dec.silenced && dec.suppress_sound
}

fn delivery_blocked(dec: &RuleDecision) -> bool {
    dec.ignore || dec.silenced || dec.suppress_sound
}

fn check_decision(dec: &RuleDecision) -> Result<(), (String, String)> {
    if dec.ignore && !fully_suppressed(dec) {
        return Err((
            "ignore-implies-silent-no-toast".to_owned(),
            format!("inconsistent ignored decision: {dec:?}"),
        ));
    }
    if dec.show_toast && delivery_blocked(dec) {
        return Err((
            "show-toast-implies-not-silenced".to_owned(),
            format!("inconsistent show_toast decision: {dec:?}"),
        ));
    }
    Ok(())
}

fn check_globs(app_name: &str) -> Result<(), (String, String)> {
    if !glob_matches_ci("*", app_name) {
        return Err((
            "glob-star-matches-all".to_owned(),
            format!("glob_matches_ci(\"*\", {app_name:?}) was false"),
        ));
    }
    if !glob_matches_ci(&app_name.to_uppercase(), &app_name.to_lowercase()) {
        return Err((
            "glob-self-case-insensitive".to_owned(),
            format!("glob_matches_ci failed self-match on {app_name:?}"),
        ));
    }
    Ok(())
}

pub struct NotificationsRulesMarkupTest;

impl Test for NotificationsRulesMarkupTest {
    type State = ();
    type Action = NotifAction;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "notifications-rules-markup".to_owned(),
            description: Some(
                "Notification delivery rules, glob/mute matching, HTML/Pango markup sanitization, image bounds, and D-Bus hint parsing".to_owned(),
            ),
            max_steps: Some(25),
            bug: None,
            services: None,
            hosts: vec!["notif".to_owned()],
            concurrency: None,
            allow_pending: None,
            processes: None,
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host("notif", NotifHost)
    }

    fn state(&self) {}

    fn choices(&self, _w: &World<'_, ()>) -> Vec<Choice<NotifAction>> {
        choices::all()
    }

    fn act(&self, w: &mut World<'_, ()>, action: NotifAction) -> Result<(), Failure> {
        w.send("notif", action);
        Ok(())
    }

    fn check(&self, w: &World<'_, ()>) -> Result<(), Failure> {
        let app = w.app::<NotifApp>("notif");
        if let Some((ref name, ref msg)) = app.err {
            return Err(Failure::assert(name.clone(), msg.clone()));
        }
        Ok(())
    }
}
