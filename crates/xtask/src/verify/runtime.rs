// SPDX-License-Identifier: MIT

use super::{FORBIDDEN_BUILD_PATH_FRAGMENTS, UNEXPANDED_PLACEHOLDERS, contains_path_needle};
use crate::{DBUS_TEMPLATES, NVIDIA_PROFILE_DEST, SYSTEMD_PRESET_DEST, SYSTEMD_UNITS};
use std::path::Path;

pub(super) struct Runtime<'a> {
    pub(super) needles: &'a [String],
    pub(super) errors: &'a mut Vec<String>,
}

pub(super) struct Config<'a> {
    pub(super) label: &'a str,
    pub(super) content: &'a str,
}

impl Config<'_> {
    fn lines(&self) -> impl Iterator<Item = &str> {
        self.content
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
    }

    fn require(&self, present: bool, item: &str, errors: &mut Vec<String>) {
        if !present {
            errors.push(format!("{}: missing required {item}", self.label));
        }
    }
}

struct Directive<'a> {
    key: &'a str,
    value: &'a str,
}

impl<'a> Directive<'a> {
    fn parse(line: &'a str) -> Option<Self> {
        let (key, value) = line.split_once('=')?;
        Some(Self {
            key: key.trim(),
            value: value.trim(),
        })
    }
}

impl Runtime<'_> {
    pub(super) fn verify(
        &mut self,
        prefix: &Path,
        pam: &Path,
        mut read: impl FnMut(&Path, &mut Vec<String>) -> Option<String>,
    ) {
        let mut check = |path: &Path, validate: &dyn Fn(&mut Self, Config<'_>)| {
            if let Some(content) = read(path, self.errors) {
                validate(
                    self,
                    Config {
                        label: &path.display().to_string(),
                        content: &content,
                    },
                );
            }
        };
        let systemd = prefix.join("lib/systemd/user");
        for (_, unit, _) in SYSTEMD_UNITS {
            check(&systemd.join(unit), &|runtime, file| {
                runtime.systemd(unit, file)
            });
        }
        check(&prefix.join(SYSTEMD_PRESET_DEST), &Self::systemd_preset);
        let dbus = prefix.join("share/dbus-1/services");
        for (_, name) in DBUS_TEMPLATES {
            check(&dbus.join(name), &Self::dbus);
        }
        check(
            &prefix.join("share/xdg-desktop-portal/portals/kylver.portal"),
            &Self::portal,
        );
        check(
            &prefix.join("share/xdg-desktop-portal/kylver-portals.conf"),
            &Self::portal_config,
        );
        check(
            &prefix.join("share/wayland-sessions/kylver.desktop"),
            &|runtime, file| runtime.desktop(file, true),
        );
        check(
            &prefix.join("share/applications/kylver-settings.desktop"),
            &|runtime, file| runtime.desktop(file, false),
        );
        check(&prefix.join(NVIDIA_PROFILE_DEST), &Self::nvidia_profile);
        check(pam, &Self::pam);
    }

    fn check_path(&mut self, file: &Config<'_>, directive: &Directive<'_>) {
        let label = file.label;
        let key = directive.key;
        let value = directive.value;
        let errors = &mut *self.errors;
        let matched_destdir_needle = self
            .needles
            .iter()
            .find(|needle| contains_path_needle(value, needle));
        if let Some(needle) = matched_destdir_needle {
            errors.push(format!(
                "{label}: `{key}=` leaks staging destdir `{needle}` in `{value}`"
            ));
        }
        for fragment in FORBIDDEN_BUILD_PATH_FRAGMENTS {
            if value.contains(fragment)
                && !matched_destdir_needle.is_some_and(|needle| needle.contains(fragment))
            {
                errors.push(format!(
                    "{label}: `{key}=` leaks forbidden build/staging path fragment `{fragment}` in `{value}`"
                ));
            }
        }

        self.check_placeholders(file, directive);
    }

    fn check_placeholders(&mut self, file: &Config<'_>, directive: &Directive<'_>) {
        let label = file.label;
        let key = directive.key;
        let value = directive.value;
        let errors = &mut *self.errors;
        for placeholder in UNEXPANDED_PLACEHOLDERS {
            if value.contains(placeholder) {
                errors.push(format!(
                    "{label}: `{key}=` contains unexpanded template placeholder `{placeholder}` in `{value}`"
                ));
            }
        }
    }

    fn absolute_exec(&mut self, file: &Config<'_>, directive: &Directive<'_>) -> bool {
        let label = file.label;
        let Directive { key, value } = *directive;
        if value.is_empty() {
            self.errors
                .push(format!("{label}: `{key}=` directive is empty"));
            return false;
        }
        let absolute = match key {
            "ExecStart" | "ExecCondition" => systemd_exec_is_absolute(value),
            _ => exec_is_absolute(value),
        };
        if !absolute {
            self.errors.push(format!(
                "{label}: `{key}=` must invoke an absolute runtime path, found `{value}`"
            ));
        }
        self.check_path(file, directive);
        true
    }

    pub(super) fn systemd(&mut self, unit_name: &str, file: Config<'_>) {
        let mut unit = Unit::default();
        for line in file.lines() {
            if line.starts_with(';') {
                continue;
            }
            if line.starts_with('[') && line.ends_with(']') {
                unit.section(line);
            } else if let Some(directive) = Directive::parse(line) {
                self.systemd_directive(&file, &mut unit, &directive);
            }
        }
        unit.require_sections(unit_name, &file, self.errors);
    }

    fn systemd_directive(&mut self, file: &Config<'_>, unit: &mut Unit, directive: &Directive<'_>) {
        if directive.key == "ExecStart" {
            if self.absolute_exec(file, directive) && unit.in_service {
                unit.has_exec_start = true;
            }
        } else if directive.key == "ExecCondition" {
            self.absolute_exec(file, directive);
        } else if directive.key.starts_with("Exec") && !directive.value.is_empty() {
            self.check_path(file, directive);
        }
    }

    fn dbus(&mut self, file: Config<'_>) {
        let mut service = Service::default();
        for line in file.lines() {
            if line.eq_ignore_ascii_case("[D-BUS Service]") {
                service.header(line);
            } else if let Some(directive) = Directive::parse(line) {
                self.dbus_directive(&file, &mut service, &directive);
            }
        }
        service.require_keys(&file, self.errors);
    }

    fn dbus_directive(
        &mut self,
        file: &Config<'_>,
        service: &mut Service,
        directive: &Directive<'_>,
    ) {
        match directive.key {
            "Name" if !directive.value.is_empty() => service.has_name = true,
            "SystemdService" if !directive.value.is_empty() => service.has_systemd_service = true,
            "Exec" if self.absolute_exec(file, directive) => service.has_exec = true,
            _ => {}
        }
    }

    fn desktop(&mut self, file: Config<'_>, session: bool) {
        let mut entry = Desktop {
            session,
            ..Desktop::default()
        };
        for line in file.lines() {
            if line == "[Desktop Entry]" {
                entry.has_desktop_entry = true;
            } else if let Some(directive) = Directive::parse(line) {
                self.desktop_directive(&file, &mut entry, &directive);
            }
        }
        entry.require_keys(&file, self.errors);
    }

    fn desktop_directive(
        &mut self,
        file: &Config<'_>,
        entry: &mut Desktop,
        directive: &Directive<'_>,
    ) {
        match directive.key {
            "Exec" if directive.value.is_empty() => self
                .errors
                .push(format!("{}: `Exec=` key is empty", file.label)),
            "Exec" => {
                entry.has_exec = true;
                self.check_path(file, directive);
            }
            _ if entry.session => self.session_directive(file, entry, directive),
            _ => {}
        }
    }

    fn session_directive(
        &mut self,
        file: &Config<'_>,
        entry: &mut Desktop,
        directive: &Directive<'_>,
    ) {
        match directive.key {
            "TryExec" if !directive.value.is_empty() => self.check_path(file, directive),
            "DesktopNames" if names_kylver(directive.value) => entry.has_desktop_names = true,
            _ => {}
        }
    }

    fn portal(&mut self, file: Config<'_>) {
        let Config { label, content } = file;
        let errors = &mut *self.errors;
        let mut has_portal_section = false;
        let mut has_dbus_name = false;
        let mut has_use_in = false;
        for line in content.lines().map(str::trim) {
            match line {
                "[portal]" => has_portal_section = true,
                "DBusName=org.freedesktop.impl.portal.desktop.kylver" => has_dbus_name = true,
                _ if line.strip_prefix("UseIn=").is_some_and(valid_use_in) => has_use_in = true,
                _ => {}
            }
        }
        if !has_portal_section {
            errors.push(format!("{label}: missing required `[portal]` section"));
        }
        if !has_dbus_name {
            errors.push(format!(
                "{label}: missing required `DBusName=org.freedesktop.impl.portal.desktop.kylver`"
            ));
        }
        if !has_use_in {
            errors.push(format!("{label}: missing required `UseIn=kylver;`"));
        }
    }

    fn portal_config(&mut self, file: Config<'_>) {
        let Config { label, content } = file;
        let errors = &mut *self.errors;
        let has_preferred = content.lines().any(|line| line.trim() == "[preferred]");
        if !has_preferred {
            errors.push(format!("{label}: missing required `[preferred]` section"));
        }
    }

    fn nvidia_profile(&mut self, file: Config<'_>) {
        let Config { label, content } = file;
        let errors = &mut *self.errors;
        if let Err(err) = super::json::validate_non_empty_json_container(content.trim()) {
            errors.push(format!("{label}: invalid NVIDIA profile JSON ({err})"));
            return;
        }
        for token in ["\"procname\"", "\"kylver\"", "\"GL4718a5\""] {
            if !content.contains(token) {
                errors.push(format!("{label}: missing required token {token}"));
            }
        }
    }

    fn systemd_preset(&mut self, file: Config<'_>) {
        let lines: Vec<&str> = file.lines().collect();
        for unit in ["kylver.service", "kylver-shell.service"] {
            let expected = format!("enable {unit}");
            file.require(
                lines.iter().any(|line| *line == expected),
                &format!("`{expected}` directive"),
                self.errors,
            );
        }
    }

    fn pam(&mut self, file: Config<'_>) {
        let Config { label, content } = file;
        let errors = &mut *self.errors;
        match content.lines().next() {
            Some(first_line) if first_line.starts_with("#%PAM-1.0") => {}
            Some(first_line) => {
                errors.push(format!(
                    "{label}: first line must start with `#%PAM-1.0`, found `{first_line}`"
                ));
            }
            None => {
                errors.push(format!(
                    "{label}: PAM policy file is empty (first line must start with `#%PAM-1.0`)"
                ));
            }
        }
    }
}

fn names_kylver(value: &str) -> bool {
    value.split(';').any(|item| item.trim() == "kylver")
}

fn valid_use_in(value: &str) -> bool {
    names_kylver(value) && value.contains("kylver;")
}

#[derive(Default)]
struct Unit {
    has_unit: bool,
    has_service: bool,
    has_exec_start: bool,
    in_service: bool,
}

impl Unit {
    fn section(&mut self, line: &str) {
        match line {
            "[Unit]" => self.has_unit = true,
            "[Service]" => self.has_service = true,
            _ => {}
        }
        self.in_service = line == "[Service]";
    }

    fn require_sections(self, unit_name: &str, file: &Config<'_>, errors: &mut Vec<String>) {
        file.require(self.has_unit, "`[Unit]` section header", errors);
        if unit_name.ends_with(".service") {
            file.require(self.has_service, "`[Service]` section header", errors);
            file.require(
                self.has_exec_start,
                "`ExecStart=` directive inside `[Service]`",
                errors,
            );
        }
    }
}

#[derive(Default)]
struct Service {
    has_name: bool,
    has_exec: bool,
    has_systemd_service: bool,
    has_exact_header: bool,
    wrong_case_header: Option<String>,
}

impl Service {
    fn header(&mut self, line: &str) {
        if line == "[D-BUS Service]" {
            self.has_exact_header = true;
        } else {
            self.wrong_case_header = Some(line.to_owned());
        }
    }

    fn require_keys(self, file: &Config<'_>, errors: &mut Vec<String>) {
        let label = file.label;
        if let Some(wrong) = self.wrong_case_header {
            errors.push(format!(
                "{label}: invalid D-Bus section header `{wrong}`; must be exact `[D-BUS Service]`"
            ));
        } else {
            file.require(
                self.has_exact_header,
                "exact `[D-BUS Service]` header",
                errors,
            );
        }
        file.require(self.has_name, "`Name=` key", errors);
        file.require(self.has_exec, "`Exec=` key", errors);
        file.require(self.has_systemd_service, "`SystemdService=` key", errors);
    }
}

#[derive(Default)]
struct Desktop {
    session: bool,
    has_desktop_entry: bool,
    has_exec: bool,
    has_desktop_names: bool,
}

impl Desktop {
    fn require_keys(self, file: &Config<'_>, errors: &mut Vec<String>) {
        file.require(self.has_desktop_entry, "`[Desktop Entry]` section", errors);
        file.require(self.has_exec, "`Exec=` key", errors);
        if self.session {
            file.require(self.has_desktop_names, "`DesktopNames=kylver`", errors);
        }
    }
}

pub(super) fn systemd_exec_is_absolute(value: &str) -> bool {
    let rest = value.trim_start_matches(['-', '@', ':', '+', '!']);
    exec_is_absolute(rest)
}

fn exec_is_absolute(rest: &str) -> bool {
    rest.starts_with('/') || rest.starts_with("\"/") || rest.starts_with("'/")
}
