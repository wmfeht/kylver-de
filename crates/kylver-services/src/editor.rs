//! Native zero-bash text editor resolution, detached launching, and safe copy-on-edit for
//! immutable bundled `.luau` plugins.

use std::ffi::OsStr;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use crate::ServiceError;
use crate::config::write_file_atomic;
use crate::launcher::actions::{detect_terminal_command, parse_exec_argv, spawn_detached_tracked};

/// Known terminal-based text editors that must be wrapped in a terminal emulator when launched
/// from a graphical desktop session.
const TUI_EDITORS: &[&str] = &[
    "nvim", "vim", "vi", "nano", "hx", "helix", "micro", "kak", "joe", "jed",
];

/// Fallback GUI editors probed in `$PATH` when no explicit editor (`shell.toml`, `$VISUAL`, or
/// `$EDITOR`) is configured.
const FALLBACK_GUI_EDITORS: &[&str] = &[
    "zed",
    "code",
    "codium",
    "kate",
    "gnome-text-editor",
    "subl",
    "mousepad",
];

/// Target file, configuration directory, or bundled Luau plugin to open in a text editor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditorTarget {
    /// Opens an existing or new user configuration file directly, creating parent directories if
    /// needed.
    File(PathBuf),
    /// Opens a configuration directory in the resolved editor or `xdg-open`, creating the
    /// directory if it does not exist yet.
    Directory(PathBuf),
    /// Safe copy-on-edit target for a bundled plugin (workflow, layout, decoration, or shell
    /// extension) stored in an immutable system or repo directory.
    ///
    /// If `user_dir.join(&entry_file)` already exists, opens it directly without modifying any
    /// files; otherwise copies bundled files into `user_dir` without overwriting any existing
    /// user files and opens `user_dir.join(&entry_file)`.
    BundledPlugin {
        /// Immutable source directory containing bundled plugin files (`manifest.toml`, `*.luau`).
        bundled_dir: PathBuf,
        /// Per-user override directory under `~/.config/kylver/...`.
        user_dir: PathBuf,
        /// Safe relative entry filename inside the plugin directory (e.g. `"keybinds.luau"`).
        entry_file: String,
    },
}

/// Concrete resolved text editor command ready to execute.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResolvedEditor {
    /// Executable program name or path (the terminal emulator when `via_terminal == true`).
    pub program: String,
    /// Arguments passed to [`Self::program`], ending with the target path.
    pub args: Vec<String>,
    /// Short human-readable label suitable for UI status badges (e.g. `"nvim (foot)"`, `"zed"`).
    pub display_name: String,
    /// `true` when a TUI editor was automatically wrapped in a detected terminal emulator.
    pub via_terminal: bool,
}

/// Outcome metadata returned after launching a target in the resolved text editor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenEditorOutcome {
    /// Concrete filesystem path opened in the editor.
    pub path: PathBuf,
    /// Resolved editor command that was spawned.
    pub editor: ResolvedEditor,
    /// `true` when copy-on-edit materialized a new user override from a bundled plugin.
    pub created_user_copy: bool,
}

/// Resolves the best native editor command for `target_path` using the live process environment:
/// 1. `configured_editor` (`shell.toml` `[general] editor`, parsed via [`parse_exec_argv`])
/// 2. `$VISUAL`
/// 3. `$EDITOR`
/// 4. TUI editors automatically wrapped with [`detect_terminal_command`]
/// 5. Common GUI editors found on `$PATH` (`zed`, `code`, `codium`, `kate`, `gnome-text-editor`,
///    `subl`, `mousepad`)
/// 6. Final fallback: `xdg-open <target_path>`
///
/// Returns `None` only when `target_path` is empty.
#[must_use]
pub fn resolve_editor_command(
    configured_editor: Option<&str>,
    target_path: &Path,
) -> Option<ResolvedEditor> {
    let visual = std::env::var("VISUAL").ok();
    let editor = std::env::var("EDITOR").ok();
    let path_var = std::env::var_os("PATH");
    let detected_terminal = detect_terminal_command();
    let terminal_ref = detected_terminal
        .as_ref()
        .map(|(bin, args)| (bin.as_str(), args.as_slice()));

    resolve_editor_command_with_env(
        configured_editor,
        target_path,
        visual.as_deref(),
        editor.as_deref(),
        path_var.as_deref(),
        terminal_ref,
    )
}

/// Pure, deterministic variant of [`resolve_editor_command`] accepting explicit environment inputs
/// so unit tests never mutate process environment variables.
#[must_use]
pub fn resolve_editor_command_with_env(
    configured_editor: Option<&str>,
    target_path: &Path,
    visual: Option<&str>,
    editor: Option<&str>,
    path_var: Option<&OsStr>,
    terminal: Option<(&str, &[String])>,
) -> Option<ResolvedEditor> {
    if target_path.as_os_str().is_empty() {
        return None;
    }
    let target_str = target_path.to_string_lossy().into_owned();

    // 1..3. Explicit override -> $VISUAL -> $EDITOR
    for candidate in [configured_editor, visual, editor].into_iter().flatten() {
        let trimmed = candidate.trim();
        if trimmed.is_empty() {
            continue;
        }
        let argv = parse_exec_argv(trimmed);
        let Some((program, rest)) = argv.split_first() else {
            continue;
        };
        if program.trim().is_empty() {
            continue;
        }

        let effective_bin = effective_editor_binary(program, rest);
        let is_tui = is_tui_editor(program, rest);
        if is_tui {
            let Some((term_bin, term_args)) = terminal else {
                tracing::warn!(
                    editor = %effective_bin,
                    "skipping TUI editor candidate because no terminal emulator is available"
                );
                continue;
            };
            let mut args = Vec::with_capacity(term_args.len() + 1 + rest.len() + 1);
            args.extend(term_args.iter().cloned());
            args.push(program.clone());
            args.extend(rest.iter().cloned());
            args.push(target_str);
            return Some(ResolvedEditor {
                program: term_bin.to_owned(),
                args,
                display_name: format!(
                    "{} ({})",
                    binary_basename(effective_bin),
                    binary_basename(term_bin)
                ),
                via_terminal: true,
            });
        }

        let mut args = Vec::with_capacity(rest.len() + 1);
        args.extend(rest.iter().cloned());
        args.push(target_str);
        return Some(ResolvedEditor {
            program: program.clone(),
            args,
            display_name: binary_basename(effective_bin).to_owned(),
            via_terminal: false,
        });
    }

    // 5. Fallback GUI editors on $PATH
    if let Some(paths) = path_var {
        for &gui_bin in FALLBACK_GUI_EDITORS {
            if std::env::split_paths(paths).any(|dir| dir.join(gui_bin).is_file()) {
                return Some(ResolvedEditor {
                    program: gui_bin.to_owned(),
                    args: vec![target_str],
                    display_name: gui_bin.to_owned(),
                    via_terminal: false,
                });
            }
        }
    }

    // 6. Final fallback: xdg-open
    Some(ResolvedEditor {
        program: "xdg-open".to_owned(),
        args: vec![target_str],
        display_name: "xdg-open".to_owned(),
        via_terminal: false,
    })
}

/// Returns a short display name for the currently active/detected text editor (e.g. `"zed"`,
/// `"nvim (foot)"`, or `"xdg-open"`).
#[must_use]
pub fn detect_editor_display_name(configured_editor: Option<&str>) -> String {
    resolve_editor_command(configured_editor, Path::new("."))
        .map_or_else(|| "xdg-open".to_owned(), |resolved| resolved.display_name)
}

/// Prepares `target` on disk and returns `(resolved_path, created_user_copy)`.
///
/// - [`EditorTarget::File`]: ensures parent directories exist.
/// - [`EditorTarget::Directory`]: ensures the directory exists.
/// - [`EditorTarget::BundledPlugin`]: if `user_dir.join(&entry_file)` already exists, returns it
///   directly with `created_user_copy == false` without touching any existing files; otherwise
///   copies bundled files from `bundled_dir` into `user_dir` without overwriting any existing
///   files, returning `(user_dir.join(&entry_file), true)`.
///
/// # Errors
/// Returns [`ServiceError::InvalidArgs`], [`ServiceError::Config`], or [`ServiceError::Io`] if
/// the target path is empty, `entry_file` contains unsafe path traversal components, `bundled_dir`
/// does not exist, or filesystem operations fail.
pub fn prepare_editor_target(target: &EditorTarget) -> Result<(PathBuf, bool), ServiceError> {
    match target {
        EditorTarget::File(path) => {
            if path.as_os_str().is_empty() {
                return Err(ServiceError::InvalidArgs(
                    "editor file target path must not be empty".to_owned(),
                ));
            }
            if let Some(parent) = path.parent()
                && !parent.as_os_str().is_empty()
            {
                fs::create_dir_all(parent)?;
            }
            Ok((path.clone(), false))
        }
        EditorTarget::Directory(dir) => {
            if dir.as_os_str().is_empty() {
                return Err(ServiceError::InvalidArgs(
                    "editor directory target path must not be empty".to_owned(),
                ));
            }
            fs::create_dir_all(dir)?;
            Ok((dir.clone(), false))
        }
        EditorTarget::BundledPlugin {
            bundled_dir,
            user_dir,
            entry_file,
        } => {
            validate_relative_entry_file(entry_file)?;
            if user_dir.as_os_str().is_empty() {
                return Err(ServiceError::InvalidArgs(
                    "bundled plugin user_dir must not be empty".to_owned(),
                ));
            }
            let user_entry = user_dir.join(entry_file);
            if user_entry.is_file() {
                return Ok((user_entry, false));
            }
            if !bundled_dir.is_dir() {
                return Err(ServiceError::Config(format!(
                    "bundled plugin directory does not exist: {}",
                    bundled_dir.display()
                )));
            }
            copy_dir_non_destructive(bundled_dir, user_dir)?;
            if !user_entry.is_file() {
                return Err(ServiceError::Config(format!(
                    "bundled plugin entry `{entry_file}` was not found under {}",
                    bundled_dir.display()
                )));
            }
            Ok((user_entry, true))
        }
    }
}

/// Prepares `target` (performing safe copy-on-edit when needed), resolves the native text editor
/// command, spawns it detached with stdio silenced and `WAYLAND_SOCKET` stripped, and tracks the
/// child process for non-blocking zombie reaping.
///
/// # Errors
/// Returns [`ServiceError`] if target preparation, editor resolution, or process spawning fails.
pub fn open_in_editor(
    target: &EditorTarget,
    configured_editor: Option<&str>,
) -> Result<OpenEditorOutcome, ServiceError> {
    let (path, created_user_copy) = prepare_editor_target(target)?;
    let editor = resolve_editor_command(configured_editor, &path).ok_or_else(|| {
        ServiceError::Launcher(format!(
            "failed to resolve text editor for {}",
            path.display()
        ))
    })?;

    let mut cmd = Command::new(&editor.program);
    cmd.args(&editor.args);
    let display_cmd = if editor.args.is_empty() {
        editor.program.clone()
    } else {
        format!("{} {}", editor.program, editor.args.join(" "))
    };
    spawn_detached_tracked(cmd, display_cmd)?;

    Ok(OpenEditorOutcome {
        path,
        editor,
        created_user_copy,
    })
}

fn binary_basename(program: &str) -> &str {
    Path::new(program)
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or(program)
}

fn effective_editor_binary<'a>(program: &'a str, rest: &'a [String]) -> &'a str {
    if binary_basename(program).eq_ignore_ascii_case("env") {
        for arg in rest {
            if arg == "--" || arg.starts_with('-') || arg.contains('=') {
                continue;
            }
            return arg.as_str();
        }
    }
    program
}

fn is_tui_editor(program: &str, rest: &[String]) -> bool {
    let effective = binary_basename(effective_editor_binary(program, rest)).to_ascii_lowercase();
    if TUI_EDITORS.contains(&effective.as_str()) {
        return true;
    }
    if effective == "emacs" {
        return rest
            .iter()
            .any(|arg| arg == "-nw" || arg == "--no-window-system");
    }
    false
}

fn validate_relative_entry_file(entry_file: &str) -> Result<(), ServiceError> {
    let trimmed = entry_file.trim();
    if trimmed.is_empty() {
        return Err(ServiceError::InvalidArgs(
            "bundled plugin entry_file must not be empty".to_owned(),
        ));
    }
    let path = Path::new(trimmed);
    if path.is_absolute() {
        return Err(ServiceError::InvalidArgs(format!(
            "bundled plugin entry_file must be relative: {entry_file}"
        )));
    }
    for component in path.components() {
        if matches!(
            component,
            Component::ParentDir | Component::RootDir | Component::Prefix(_)
        ) {
            return Err(ServiceError::InvalidArgs(format!(
                "bundled plugin entry_file contains unsafe path component: {entry_file}"
            )));
        }
    }
    Ok(())
}

fn copy_dir_non_destructive(src: &Path, dst: &Path) -> Result<(), ServiceError> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            continue;
        }
        let src_path = entry.path();
        let dst_path = dst.join(entry.file_name());
        if file_type.is_dir() {
            copy_dir_non_destructive(&src_path, &dst_path)?;
        } else if file_type.is_file() && !dst_path.exists() {
            let bytes = fs::read(&src_path)?;
            write_file_atomic(&dst_path, &bytes)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;

    #[test]
    fn resolves_configured_editor_visual_editor_tui_gui_and_xdg_open() {
        let target = Path::new("/tmp/kylver/shell.toml");
        let foot_args: Vec<String> = Vec::new();
        let ghostty_args: Vec<String> = vec!["-e".to_owned()];

        // 1. Explicit configured editor takes top precedence (with parsed flags).
        let explicit = resolve_editor_command_with_env(
            Some(r#"code --wait --new-window"#),
            target,
            Some("nvim"),
            Some("nano"),
            None,
            Some(("foot", &foot_args)),
        )
        .expect("explicit resolves");
        assert_eq!(explicit.program, "code");
        assert_eq!(
            explicit.args,
            vec!["--wait", "--new-window", "/tmp/kylver/shell.toml"]
        );
        assert_eq!(explicit.display_name, "code");
        assert!(!explicit.via_terminal);

        // 2. $VISUAL wins over $EDITOR when configured_editor is blank.
        let visual = resolve_editor_command_with_env(
            Some("   "),
            target,
            Some("/usr/bin/zed --wait"),
            Some("vim"),
            None,
            Some(("foot", &foot_args)),
        )
        .expect("visual resolves");
        assert_eq!(visual.program, "/usr/bin/zed");
        assert_eq!(visual.args, vec!["--wait", "/tmp/kylver/shell.toml"]);
        assert_eq!(visual.display_name, "zed");
        assert!(!visual.via_terminal);

        // 3. $EDITOR TUI editor wraps in `foot` cleanly.
        let tui_foot = resolve_editor_command_with_env(
            None,
            target,
            None,
            Some("nvim"),
            None,
            Some(("foot", &foot_args)),
        )
        .expect("tui foot resolves");
        assert_eq!(tui_foot.program, "foot");
        assert_eq!(tui_foot.args, vec!["nvim", "/tmp/kylver/shell.toml"]);
        assert_eq!(tui_foot.display_name, "nvim (foot)");
        assert!(tui_foot.via_terminal);

        // 4. $EDITOR TUI editor wraps in `ghostty -e` cleanly (including emacs -nw).
        let tui_ghostty = resolve_editor_command_with_env(
            None,
            target,
            None,
            Some("emacs -nw"),
            None,
            Some(("ghostty", &ghostty_args)),
        )
        .expect("tui ghostty resolves");
        assert_eq!(tui_ghostty.program, "ghostty");
        assert_eq!(
            tui_ghostty.args,
            vec!["-e", "emacs", "-nw", "/tmp/kylver/shell.toml"]
        );
        assert_eq!(tui_ghostty.display_name, "emacs (ghostty)");
        assert!(tui_ghostty.via_terminal);

        // GUI emacs without -nw is not wrapped in a terminal.
        let gui_emacs = resolve_editor_command_with_env(
            None,
            target,
            None,
            Some("emacs"),
            None,
            Some(("ghostty", &ghostty_args)),
        )
        .expect("gui emacs resolves");
        assert_eq!(gui_emacs.program, "emacs");
        assert!(!gui_emacs.via_terminal);

        // 5. Fallback GUI editor detection on $PATH.
        let bin_dir = tempfile::tempdir().expect("tempdir");
        fs::write(bin_dir.path().join("kate"), b"#!/bin/sh\n").expect("write stub kate");
        let path_env = OsString::from(bin_dir.path().as_os_str());
        let gui_fallback = resolve_editor_command_with_env(
            None,
            target,
            None,
            None,
            Some(path_env.as_os_str()),
            Some(("foot", &foot_args)),
        )
        .expect("gui fallback resolves");
        assert_eq!(gui_fallback.program, "kate");
        assert_eq!(gui_fallback.args, vec!["/tmp/kylver/shell.toml"]);
        assert_eq!(gui_fallback.display_name, "kate");
        assert!(!gui_fallback.via_terminal);

        // 6. Final fallback: xdg-open when no editor or GUI binary is available.
        let empty_dir = tempfile::tempdir().expect("empty dir");
        let empty_path = OsString::from(empty_dir.path().as_os_str());
        let xdg = resolve_editor_command_with_env(
            None,
            target,
            None,
            None,
            Some(empty_path.as_os_str()),
            None,
        )
        .expect("xdg fallback resolves");
        assert_eq!(xdg.program, "xdg-open");
        assert_eq!(xdg.args, vec!["/tmp/kylver/shell.toml"]);
        assert_eq!(xdg.display_name, "xdg-open");
        assert!(!xdg.via_terminal);

        // Empty target returns None.
        assert!(
            resolve_editor_command_with_env(None, Path::new(""), None, None, None, None).is_none()
        );
    }

    #[test]
    fn copy_on_edit_materializes_once_and_never_overwrites_user_edits() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let bundled = tmp.path().join("usr/share/kylver/workflows/keybinds");
        let user = tmp.path().join("config/kylver/workflows/keybinds");
        fs::create_dir_all(bundled.join("helpers")).expect("mkdir bundled");
        fs::write(bundled.join("manifest.toml"), "id = \"kylver.keybinds\"\n")
            .expect("write manifest");
        fs::write(bundled.join("keybinds.luau"), "-- bundled default\n").expect("write entry");
        fs::write(bundled.join("helpers/extra.luau"), "-- helper\n").expect("write helper");

        let target = EditorTarget::BundledPlugin {
            bundled_dir: bundled.clone(),
            user_dir: user.clone(),
            entry_file: "keybinds.luau".to_owned(),
        };

        // First edit copies all bundled files into user_dir.
        let (path1, created1) = prepare_editor_target(&target).expect("first prepare");
        assert!(created1);
        assert_eq!(path1, user.join("keybinds.luau"));
        assert_eq!(
            fs::read_to_string(&path1).expect("read copied entry"),
            "-- bundled default\n"
        );
        assert_eq!(
            fs::read_to_string(user.join("manifest.toml")).expect("read copied manifest"),
            "id = \"kylver.keybinds\"\n"
        );
        assert_eq!(
            fs::read_to_string(user.join("helpers/extra.luau")).expect("read copied helper"),
            "-- helper\n"
        );

        // User customizes the entry file; bundled version changes later.
        fs::write(&path1, "-- user custom keybinds!\n").expect("write user edit");
        fs::write(bundled.join("keybinds.luau"), "-- newer bundled default\n")
            .expect("update bundled");

        // Second edit opens user file without overwriting user edits.
        let (path2, created2) = prepare_editor_target(&target).expect("second prepare");
        assert!(!created2);
        assert_eq!(path2, path1);
        assert_eq!(
            fs::read_to_string(&path2).expect("read preserved user edit"),
            "-- user custom keybinds!\n"
        );

        // Reject path traversal in entry_file.
        let bad_target = EditorTarget::BundledPlugin {
            bundled_dir: bundled,
            user_dir: user,
            entry_file: "../escape.luau".to_owned(),
        };
        assert!(prepare_editor_target(&bad_target).is_err());
    }

    #[test]
    fn prepares_file_and_directory_targets_and_spawns_tracked_editor() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let file_path = tmp.path().join("nested/config/shell.toml");
        let (resolved_file, created) =
            prepare_editor_target(&EditorTarget::File(file_path.clone())).expect("prepare file");
        assert_eq!(resolved_file, file_path);
        assert!(!created);
        assert!(file_path.parent().expect("parent").is_dir());

        let dir_path = tmp.path().join("nested/layouts");
        let (resolved_dir, dir_created) =
            prepare_editor_target(&EditorTarget::Directory(dir_path.clone())).expect("prepare dir");
        assert_eq!(resolved_dir, dir_path);
        assert!(!dir_created);
        assert!(dir_path.is_dir());

        // Spawning a benign command (`true`) succeeds and is reaped cleanly.
        let outcome =
            open_in_editor(&EditorTarget::File(file_path.clone()), Some("true")).expect("spawn");
        assert_eq!(outcome.path, file_path);
        assert_eq!(outcome.editor.program, "true");
        assert!(!outcome.created_user_copy);
    }
}
