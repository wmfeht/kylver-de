// SPDX-License-Identifier: MIT

use std::collections::BTreeMap;

use tracing::{debug, warn};

use super::{
    CommandRunner, SESSION_ENV_KEYS, SessionEnv, SessionEnvSync, SessionPublishReport,
    set_environment_args,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionEnvSnapshot {
    prior: BTreeMap<String, Option<String>>,
    systemd_updated: bool,
    dbus_updated: bool,
}

impl SessionEnvSnapshot {
    #[must_use]
    pub const fn has_updates(&self) -> bool {
        self.systemd_updated || self.dbus_updated
    }
}

struct SyncCmd<'a> {
    program: &'a str,
    args: &'a [&'a str],
    envs: &'a BTreeMap<String, String>,
    action: &'a str,
}

impl<R: CommandRunner> SessionEnvSync<R> {
    pub fn publish_with_snapshot(
        &self,
        env: &SessionEnv,
    ) -> (SessionPublishReport, SessionEnvSnapshot) {
        if env.is_empty() {
            return (
                SessionPublishReport::default(),
                SessionEnvSnapshot::default(),
            );
        }

        let tracked_keys = tracked_snapshot_keys(env);
        let Some(prior) = self.snapshot_systemd_env(&tracked_keys) else {
            return (
                SessionPublishReport::default(),
                SessionEnvSnapshot::default(),
            );
        };

        let report = self.publish_startup(env);
        let snapshot = SessionEnvSnapshot {
            prior,
            systemd_updated: report.systemd_updated,
            dbus_updated: report.dbus_updated,
        };
        (report, snapshot)
    }

    pub fn restore_snapshot(&self, snapshot: &SessionEnvSnapshot) -> bool {
        if !snapshot.has_updates() {
            return true;
        }

        let (restore_vars, unset_keys) = split_snapshot_prior(&snapshot.prior);
        let mut ok = true;

        if snapshot.systemd_updated {
            if !restore_vars.is_empty() {
                ok &= self.run_restore_systemd_set(&restore_vars);
            }
            if !unset_keys.is_empty() {
                ok &= self.run_restore_systemd_unset(&unset_keys);
            }
        }

        if snapshot.dbus_updated && !restore_vars.is_empty() {
            ok &= self.run_restore_dbus(&restore_vars, snapshot.systemd_updated);
        }

        ok
    }

    fn snapshot_systemd_env(
        &self,
        tracked_keys: &[String],
    ) -> Option<BTreeMap<String, Option<String>>> {
        let out = match self.runner.run_with_timeout(
            "systemctl",
            &["--user", "show-environment"],
            &BTreeMap::new(),
            self.timeout,
        ) {
            Ok(out) if out.success() => out,
            Ok(out) if out.timed_out => {
                warn!(
                    timeout_secs = self.timeout.as_secs(),
                    "systemctl --user show-environment timed out; skipping host activation env publish"
                );
                return None;
            }
            Ok(out) => {
                warn!(
                    status = ?out.status_code,
                    stderr = %out.stderr.trim(),
                    "systemctl --user show-environment failed; skipping host activation env publish"
                );
                return None;
            }
            Err(err) => {
                warn!(
                    error = %err,
                    "systemctl unavailable; skipping host activation env publish"
                );
                return None;
            }
        };

        let current = parse_show_environment(&out.stdout);
        let prior = tracked_keys
            .iter()
            .map(|key| (key.clone(), current.get(key).cloned()))
            .collect();
        Some(prior)
    }

    fn run_restore_systemd_set(&self, restore_vars: &BTreeMap<String, String>) -> bool {
        let assignments: Vec<String> = restore_vars
            .iter()
            .map(|(key, val)| format!("{key}={val}"))
            .collect();
        let args = set_environment_args(&assignments);
        self.run_checked(SyncCmd {
            program: "systemctl",
            args: &args,
            envs: &BTreeMap::new(),
            action: "systemctl --user set-environment (restore)",
        })
    }

    fn run_restore_systemd_unset(&self, unset_keys: &[&str]) -> bool {
        let mut args = Vec::with_capacity(2 + unset_keys.len());
        args.push("--user");
        args.push("unset-environment");
        args.extend_from_slice(unset_keys);
        self.run_checked(SyncCmd {
            program: "systemctl",
            args: &args,
            envs: &BTreeMap::new(),
            action: "systemctl --user unset-environment (restore)",
        })
    }

    fn run_restore_dbus(
        &self,
        restore_vars: &BTreeMap<String, String>,
        systemd_flag: bool,
    ) -> bool {
        let mut args = Vec::with_capacity(1 + restore_vars.len());
        if systemd_flag {
            args.push("--systemd");
        }
        args.extend(restore_vars.keys().map(String::as_str));
        self.run_checked(SyncCmd {
            program: "dbus-update-activation-environment",
            args: &args,
            envs: restore_vars,
            action: "dbus-update-activation-environment (restore)",
        })
    }

    fn run_checked(&self, cmd: SyncCmd<'_>) -> bool {
        match self
            .runner
            .run_with_timeout(cmd.program, cmd.args, cmd.envs, self.timeout)
        {
            Ok(out) if out.success() => true,
            Ok(out) if out.timed_out => {
                warn!(
                    timeout_secs = self.timeout.as_secs(),
                    "{} timed out", cmd.action
                );
                false
            }
            Ok(out) => {
                debug!(
                    status = ?out.status_code,
                    stderr = %out.stderr.trim(),
                    "{} exited non-zero", cmd.action
                );
                false
            }
            Err(err) => {
                debug!(error = %err, "{} unavailable", cmd.action);
                false
            }
        }
    }
}

fn tracked_snapshot_keys(env: &SessionEnv) -> Vec<String> {
    let mut keys = Vec::with_capacity(SESSION_ENV_KEYS.len() + env.len());
    for &core_key in SESSION_ENV_KEYS {
        keys.push(core_key.to_owned());
    }
    keys.extend(
        env.as_map()
            .keys()
            .filter(|key| !SESSION_ENV_KEYS.contains(&key.as_str()))
            .cloned(),
    );
    keys
}

fn split_snapshot_prior(
    prior: &BTreeMap<String, Option<String>>,
) -> (BTreeMap<String, String>, Vec<&str>) {
    let mut restore_vars = BTreeMap::new();
    let mut unset_keys = Vec::new();
    for (key, value) in prior {
        match value {
            Some(val) => {
                restore_vars.insert(key.clone(), val.clone());
            }
            None => unset_keys.push(key.as_str()),
        }
    }
    (restore_vars, unset_keys)
}

pub(super) fn parse_show_environment(stdout: &str) -> BTreeMap<String, String> {
    let mut vars = BTreeMap::new();
    for line in stdout.lines() {
        let Some((key, raw_val)) = line.split_once('=') else {
            continue;
        };
        if !key.is_empty() {
            vars.insert(key.to_owned(), unquote_systemd_value(raw_val));
        }
    }
    vars
}

fn unquote_systemd_value(raw: &str) -> String {
    if let Some(inner) = raw.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        return inner.to_owned();
    }
    if let Some(inner) = raw.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        return unquote_double_quoted(inner);
    }
    raw.to_owned()
}

fn unquote_double_quoted(inner: &str) -> String {
    let mut out = String::with_capacity(inner.len());
    let mut chars = inner.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            if let Some(escaped) = chars.next() {
                out.push(escaped);
            } else {
                out.push('\\');
            }
        } else {
            out.push(ch);
        }
    }
    out
}
