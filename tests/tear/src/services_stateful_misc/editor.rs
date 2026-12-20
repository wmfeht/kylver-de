// SPDX-License-Identifier: MIT

use super::{MiscAction, MiscApp};
use kylver_services::editor::{
    EditorTarget, prepare_editor_target, resolve_editor_command_with_env,
};
use std::fs;
use std::path::{Path, PathBuf};
use tear_host::{Choice, Failure};

pub(super) fn plugin_dirs(tmp: &tempfile::TempDir) -> Result<(PathBuf, PathBuf), Failure> {
    // Bundled plugin dir for editor copy-on-edit tests
    let bundled_dir = tmp.path().join("bundled/my-plugin");
    let user_plugin_dir = tmp.path().join("user/my-plugin");
    fs::create_dir_all(bundled_dir.join("sub"))
        .map_err(|e| Failure::assert("mkdir-bundled", format!("{e}")))?;
    fs::write(bundled_dir.join("init.luau"), b"-- bundled init")
        .map_err(|e| Failure::assert("write-init", format!("{e}")))?;
    fs::write(bundled_dir.join("sub/helper.luau"), b"-- bundled helper")
        .map_err(|e| Failure::assert("write-helper", format!("{e}")))?;
    Ok((bundled_dir, user_plugin_dir))
}

pub(super) struct Environment {
    pub visual: Option<String>,
    pub editor: Option<String>,
    pub has_terminal: bool,
}

impl Environment {
    pub(super) fn resolve(self, app: &mut MiscApp, configured: Option<String>, target: &str) {
        let Self {
            visual,
            editor,
            has_terminal,
        } = self;
        let term_args = vec!["-e".to_owned()];
        let term = if has_terminal {
            Some(("ghostty", term_args.as_slice()))
        } else {
            None
        };
        let res = resolve_editor_command_with_env(
            configured.as_deref(),
            Path::new(target),
            visual.as_deref(),
            editor.as_deref(),
            None,
            term,
        );
        check_resolution(app, target, has_terminal, res);
    }
}

fn check_resolution(
    app: &mut MiscApp,
    target: &str,
    has_terminal: bool,
    res: Option<kylver_services::editor::ResolvedEditor>,
) {
    if target.is_empty() {
        if res.is_some() {
            app.err = Some((
                "editor-empty-target-none".to_owned(),
                "resolve_editor_command accepted empty target".to_owned(),
            ));
        }
    } else {
        match res {
            None => {
                app.err = Some((
                    "editor-nonempty-resolves".to_owned(),
                    format!("resolve_editor_command returned None for target={target:?}"),
                ));
            }
            Some(ed) => {
                check_command(app, &ed, target, has_terminal);
            }
        }
    }
}

fn check_command(
    app: &mut MiscApp,
    ed: &kylver_services::editor::ResolvedEditor,
    target: &str,
    has_terminal: bool,
) {
    if ed.args.last().map(String::as_str) != Some(target) {
        app.err = Some((
            "editor-args-end-with-target".to_owned(),
            format!("editor args {:?} did not end with {target:?}", ed.args),
        ));
    }
    if ed.via_terminal && !has_terminal {
        app.err = Some((
            "editor-no-terminal-without-term".to_owned(),
            format!("via_terminal=true when no terminal provided: {ed:?}"),
        ));
    }
}

pub(super) struct UserPlugin {
    pub precreate_user_file: bool,
    pub user_inside_bundled: bool,
    pub user_is_symlink: bool,
}

fn setup_user_dir(app: &MiscApp, options: &UserPlugin) -> PathBuf {
    let user_inside_bundled = options.user_inside_bundled;
    let _ = fs::remove_dir_all(&app.user_plugin_dir);
    let _ = fs::remove_file(&app.user_plugin_dir);

    let user_dir = if user_inside_bundled {
        app.bundled_dir.join("nested-user")
    } else {
        app.user_plugin_dir.clone()
    };

    populate_user_dir(app, &user_dir, options);
    user_dir
}

fn populate_user_dir(app: &MiscApp, user_dir: &Path, options: &UserPlugin) {
    let UserPlugin {
        precreate_user_file,
        user_inside_bundled,
        user_is_symlink,
    } = *options;
    if user_is_symlink && !user_inside_bundled {
        if let Some(p) = user_dir.parent() {
            let _ = fs::create_dir_all(p);
        }
        #[cfg(unix)]
        let _ = std::os::unix::fs::symlink(&app.bundled_dir, user_dir);
    } else if precreate_user_file && !user_inside_bundled {
        let _ = fs::create_dir_all(user_dir);
        let _ = fs::write(user_dir.join("init.luau"), b"-- USER CUSTOM");
    }
}

fn unsafe_entry(entry_file: &str) -> bool {
    entry_file.trim().is_empty() || entry_file.starts_with('/') || entry_file.contains("..")
}

impl UserPlugin {
    pub(super) fn prepare(self, app: &mut MiscApp, entry_file: String) {
        let user_dir = setup_user_dir(app, &self);
        let UserPlugin {
            precreate_user_file,
            user_inside_bundled,
            user_is_symlink,
        } = self;
        let res = prepare_editor_target(&EditorTarget::BundledPlugin {
            bundled_dir: app.bundled_dir.clone(),
            user_dir,
            entry_file: entry_file.clone(),
        });
        let unsafe_target = unsafe_entry(&entry_file) || user_inside_bundled || user_is_symlink;
        if unsafe_target && res.is_ok() {
            app.err = Some((
                "editor-prepare-rejects-unsafe".to_owned(),
                format!(
                    "prepare_editor_target unexpectedly accepted entry={entry_file:?} inside={user_inside_bundled} symlink={user_is_symlink}"
                ),
            ));
            return;
        }
        if !unsafe_target && entry_file == "init.luau" {
            match res {
                Ok((resolved, created)) => {
                    check_copy(app, &resolved, created, precreate_user_file);
                }
                Err(e) => {
                    app.err = Some((
                        "editor-prepare-valid-succeeds".to_owned(),
                        format!("prepare_editor_target failed for valid bundled plugin: {e}"),
                    ));
                }
            }
        }
    }
}

fn check_copy(app: &mut MiscApp, resolved: &Path, created: bool, precreate_user_file: bool) {
    if precreate_user_file {
        let content = fs::read_to_string(resolved).unwrap_or_default();
        if created || content != "-- USER CUSTOM" {
            app.err = Some((
                "editor-copy-on-edit-non-destructive".to_owned(),
                format!(
                    "preexisting user file overwritten or created={created}: content={content:?}"
                ),
            ));
        }
    } else if !created {
        app.err = Some((
            "editor-copy-on-edit-creates-copy".to_owned(),
            "expected created_user_copy=true on fresh copy".to_owned(),
        ));
    }
}

pub(super) fn choices(out: &mut Vec<Choice<MiscAction>>) {
    out.extend([
        Choice::exact(MiscAction::EditorResolveCheck {
            configured: Some("nvim -u NONE".to_owned()),
            visual: Some("zed".to_owned()),
            editor: None,
            has_terminal: true,
            target: "/tmp/shell.toml".to_owned(),
        }),
        Choice::exact(MiscAction::EditorResolveCheck {
            configured: Some("nvim".to_owned()),
            visual: Some("zed --wait".to_owned()),
            editor: None,
            has_terminal: false,
            target: "/tmp/shell.toml".to_owned(),
        }),
        Choice::exact(MiscAction::EditorResolveCheck {
            configured: Some("env FOO=1 emacs -nw".to_owned()),
            visual: None,
            editor: None,
            has_terminal: true,
            target: "/tmp/file.txt".to_owned(),
        }),
        Choice::exact(MiscAction::EditorResolveCheck {
            configured: None,
            visual: None,
            editor: None,
            has_terminal: false,
            target: "".to_owned(),
        }),
        Choice::exact(MiscAction::EditorPrepareBundled {
            entry_file: "init.luau".to_owned(),
            precreate_user_file: false,
            user_inside_bundled: false,
            user_is_symlink: false,
        }),
        Choice::exact(MiscAction::EditorPrepareBundled {
            entry_file: "init.luau".to_owned(),
            precreate_user_file: true,
            user_inside_bundled: false,
            user_is_symlink: false,
        }),
        Choice::exact(MiscAction::EditorPrepareBundled {
            entry_file: "../escape.luau".to_owned(),
            precreate_user_file: false,
            user_inside_bundled: false,
            user_is_symlink: false,
        }),
        Choice::exact(MiscAction::EditorPrepareBundled {
            entry_file: "init.luau".to_owned(),
            precreate_user_file: false,
            user_inside_bundled: true,
            user_is_symlink: false,
        }),
        Choice::exact(MiscAction::EditorPrepareBundled {
            entry_file: "init.luau".to_owned(),
            precreate_user_file: false,
            user_inside_bundled: false,
            user_is_symlink: true,
        }),
    ]);
}
