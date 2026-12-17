// SPDX-License-Identifier: MIT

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
        if let Some(mut command) = editor_candidate(candidate, terminal) {
            command.args.push(target_str);
            return Some(command);
        }
    }

    let fallback = path_var.and_then(gui_editor_on_path).unwrap_or("xdg-open");
    Some(ResolvedEditor {
        program: fallback.to_owned(),
        args: vec![target_str],
        display_name: fallback.to_owned(),
        via_terminal: false,
    })
}

fn gui_editor_on_path(paths: &OsStr) -> Option<&'static str> {
    FALLBACK_GUI_EDITORS
        .iter()
        .copied()
        .find(|bin| std::env::split_paths(paths).any(|dir| dir.join(bin).is_file()))
}

fn editor_candidate(
    candidate: &str,
    terminal: Option<(&str, &[String])>,
) -> Option<ResolvedEditor> {
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        return None;
    }
    let argv = parse_exec_argv(trimmed);
    let (program, rest) = argv.split_first()?;
    if program.trim().is_empty() {
        return None;
    }
    let effective_bin = effective_editor_binary(program, rest);
    if is_tui_editor(program, rest) {
        let Some((term_bin, term_args)) = terminal else {
            tracing::warn!(
                editor = %effective_bin,
                "skipping TUI editor candidate because no terminal emulator is available"
            );
            return None;
        };
        let mut args = Vec::with_capacity(term_args.len() + 1 + rest.len() + 1);
        args.extend(term_args.iter().cloned());
        args.push(program.clone());
        args.extend(rest.iter().cloned());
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
    Some(ResolvedEditor {
        program: program.clone(),
        args,
        display_name: binary_basename(effective_bin).to_owned(),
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
        } => prepare_plugin_entry(bundled_dir, user_dir, entry_file),
    }
}

fn prepare_plugin_entry(
    bundled_dir: &Path,
    user_dir: &Path,
    entry_file: &str,
) -> Result<(PathBuf, bool), ServiceError> {
    let rel_entry = validate_relative_entry_file(entry_file)?;
    if user_dir.as_os_str().is_empty() {
        return Err(ServiceError::InvalidArgs(
            "bundled plugin user_dir must not be empty".to_owned(),
        ));
    }
    ensure_not_symlink_dir(user_dir)?;
    if bundled_dir.is_dir() {
        ensure_user_dir_outside_bundled(bundled_dir, user_dir)?;
    }

    let user_entry = user_dir.join(&rel_entry);
    if user_entry
        .symlink_metadata()
        .is_ok_and(|meta| meta.file_type().is_file())
    {
        return Ok((user_entry, false));
    }
    if !bundled_dir.is_dir() {
        return Err(ServiceError::Config(format!(
            "bundled plugin directory does not exist: {}",
            bundled_dir.display()
        )));
    }
    copy_dir_non_destructive(bundled_dir, user_dir)?;
    if !user_entry
        .symlink_metadata()
        .is_ok_and(|meta| meta.file_type().is_file())
    {
        return Err(ServiceError::Config(format!(
            "bundled plugin entry `{}` was not found under {}",
            rel_entry.display(),
            bundled_dir.display()
        )));
    }
    Ok((user_entry, true))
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
            if arg.starts_with('-') || arg.contains('=') {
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

fn validate_relative_entry_file(entry_file: &str) -> Result<PathBuf, ServiceError> {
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
    let mut normalized = PathBuf::new();
    let mut has_normal = false;
    for component in path.components() {
        match component {
            Component::Normal(segment) => {
                normalized.push(segment);
                has_normal = true;
            }
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(ServiceError::InvalidArgs(format!(
                    "bundled plugin entry_file contains unsafe path component: {entry_file}"
                )));
            }
        }
    }
    if !has_normal {
        return Err(ServiceError::InvalidArgs(format!(
            "bundled plugin entry_file must name a file: {entry_file}"
        )));
    }
    Ok(normalized)
}

fn ensure_not_symlink_dir(dir: &Path) -> Result<(), ServiceError> {
    match dir.symlink_metadata() {
        Ok(meta) if meta.file_type().is_symlink() => Err(ServiceError::InvalidArgs(format!(
            "bundled plugin user_dir must not be a symlink: {}",
            dir.display()
        ))),
        Ok(meta) if !meta.file_type().is_dir() => Err(ServiceError::InvalidArgs(format!(
            "bundled plugin user_dir is not a directory: {}",
            dir.display()
        ))),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(ServiceError::Io(err)),
    }
}

fn resolve_canonical_with_tail(path: &Path) -> Result<PathBuf, ServiceError> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };

    let mut existing = abs.as_path();
    let mut tail = Vec::new();
    let canonical_base = loop {
        match fs::canonicalize(existing) {
            Ok(base) => break base,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                let Some(file_name) = existing.file_name() else {
                    return Err(ServiceError::Io(err));
                };
                tail.push(file_name.to_os_string());
                let Some(parent) = existing.parent() else {
                    return Err(ServiceError::Io(err));
                };
                existing = parent;
            }
            Err(err) => return Err(ServiceError::Io(err)),
        }
    };

    let mut resolved = canonical_base;
    for segment in tail.into_iter().rev() {
        resolved.push(segment);
    }
    Ok(resolved)
}

fn ensure_user_dir_outside_bundled(
    bundled_dir: &Path,
    user_dir: &Path,
) -> Result<(), ServiceError> {
    let canonical_bundled = fs::canonicalize(bundled_dir)?;
    let canonical_user = resolve_canonical_with_tail(user_dir)?;
    if canonical_user == canonical_bundled || canonical_user.starts_with(&canonical_bundled) {
        return Err(ServiceError::InvalidArgs(format!(
            "bundled plugin user_dir ({}) must not equal or lie inside bundled_dir ({})",
            user_dir.display(),
            bundled_dir.display()
        )));
    }
    Ok(())
}

fn copy_dir_non_destructive(src: &Path, dst: &Path) -> Result<(), ServiceError> {
    ensure_copy_destination(dst)?;
    for entry in fs::read_dir(src)? {
        copy_plugin_entry(&entry?, dst)?;
    }
    Ok(())
}

fn ensure_copy_destination(dst: &Path) -> Result<(), ServiceError> {
    match dst.symlink_metadata() {
        Ok(meta) if meta.file_type().is_symlink() => {
            return Err(ServiceError::InvalidArgs(format!(
                "refusing to copy into symlinked directory: {}",
                dst.display()
            )));
        }
        Ok(meta) if !meta.file_type().is_dir() => {
            return Err(ServiceError::InvalidArgs(format!(
                "refusing to copy into non-directory path: {}",
                dst.display()
            )));
        }
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(dst)?;
        }
        Err(err) => return Err(ServiceError::Io(err)),
    }

    Ok(())
}

fn copy_plugin_entry(entry: &fs::DirEntry, dst: &Path) -> Result<(), ServiceError> {
    let file_type = entry.file_type()?;
    if file_type.is_symlink() {
        return Ok(());
    }
    let src_path = entry.path();
    let dst_path = dst.join(entry.file_name());
    if file_type.is_dir() {
        return copy_plugin_subdirectory(&src_path, &dst_path);
    }
    if file_type.is_file() && dst_path.symlink_metadata().is_err() {
        let bytes = fs::read(&src_path)?;
        write_file_atomic(&dst_path, &bytes)?;
    }
    Ok(())
}

fn copy_plugin_subdirectory(src: &Path, dst: &Path) -> Result<(), ServiceError> {
    match dst.symlink_metadata() {
        Ok(meta) if meta.file_type().is_symlink() || !meta.file_type().is_dir() => {
            return Ok(());
        }
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(err) => return Err(ServiceError::Io(err)),
    }
    copy_dir_non_destructive(src, dst)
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
        assert_editor_precedence(target, &foot_args);
        assert_terminal_wrapping(target, &foot_args, &ghostty_args);
        assert_editor_fallbacks(target, &foot_args);
    }

    fn assert_editor_label(editor: &ResolvedEditor, label: &str, via_terminal: bool) {
        assert_eq!(editor.display_name, label);
        assert_eq!(editor.via_terminal, via_terminal);
    }

    fn assert_editor_precedence(target: &Path, foot_args: &[String]) {
        // 1. Explicit configured editor takes top precedence (with parsed flags).
        let explicit = resolve_editor_command_with_env(
            Some(r#"code --wait --new-window"#),
            target,
            Some("nvim"),
            Some("nano"),
            None,
            Some(("foot", foot_args)),
        )
        .expect("explicit resolves");
        assert_eq!(explicit.program, "code");
        assert_eq!(
            explicit.args,
            vec!["--wait", "--new-window", "/tmp/kylver/shell.toml"]
        );
        assert_editor_label(&explicit, "code", false);

        // 2. $VISUAL wins over $EDITOR when configured_editor is blank.
        let visual = resolve_editor_command_with_env(
            Some("   "),
            target,
            Some("/usr/bin/zed --wait"),
            Some("vim"),
            None,
            Some(("foot", foot_args)),
        )
        .expect("visual resolves");
        assert_eq!(visual.program, "/usr/bin/zed");
        assert_eq!(visual.args, vec!["--wait", "/tmp/kylver/shell.toml"]);
        assert_editor_label(&visual, "zed", false);
    }

    fn assert_terminal_wrapping(target: &Path, foot_args: &[String], ghostty_args: &[String]) {
        // 3. $EDITOR TUI editor wraps in `foot` cleanly.
        let tui_foot = resolve_editor_command_with_env(
            None,
            target,
            None,
            Some("nvim"),
            None,
            Some(("foot", foot_args)),
        )
        .expect("tui foot resolves");
        assert_eq!(tui_foot.program, "foot");
        assert_eq!(tui_foot.args, vec!["nvim", "/tmp/kylver/shell.toml"]);
        assert_editor_label(&tui_foot, "nvim (foot)", true);

        // 4. $EDITOR TUI editor wraps in `ghostty -e` cleanly (including emacs -nw).
        let tui_ghostty = resolve_editor_command_with_env(
            None,
            target,
            None,
            Some("emacs -nw"),
            None,
            Some(("ghostty", ghostty_args)),
        )
        .expect("tui ghostty resolves");
        assert_eq!(tui_ghostty.program, "ghostty");
        assert_eq!(
            tui_ghostty.args,
            vec!["-e", "emacs", "-nw", "/tmp/kylver/shell.toml"]
        );
        assert_editor_label(&tui_ghostty, "emacs (ghostty)", true);

        // GUI emacs without -nw is not wrapped in a terminal.
        let gui_emacs = resolve_editor_command_with_env(
            None,
            target,
            None,
            Some("emacs"),
            None,
            Some(("ghostty", ghostty_args)),
        )
        .expect("gui emacs resolves");
        assert_eq!(gui_emacs.program, "emacs");
        assert!(!gui_emacs.via_terminal);
    }

    fn assert_editor_fallbacks(target: &Path, foot_args: &[String]) {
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
            Some(("foot", foot_args)),
        )
        .expect("gui fallback resolves");
        assert_eq!(gui_fallback.program, "kate");
        assert_eq!(gui_fallback.args, vec!["/tmp/kylver/shell.toml"]);
        assert_editor_label(&gui_fallback, "kate", false);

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
        assert_editor_label(&xdg, "xdg-open", false);

        // Empty target returns None.
        assert!(
            resolve_editor_command_with_env(None, Path::new(""), None, None, None, None).is_none()
        );
    }

    fn assert_copied_files(path1: &Path, user: &Path) {
        assert_eq!(
            fs::read_to_string(path1).expect("read copied entry"),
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
    }

    fn assert_destination_links_preserved(user: &Path, outside: &Path) {
        // Broken symlink in user_dir was NOT overwritten.
        assert!(
            user.join("broken.luau")
                .symlink_metadata()
                .expect("broken symlink still present")
                .file_type()
                .is_symlink()
        );
        // Symlinked destination subdir was NOT written through into `outside`.
        assert!(!outside.join("helper.luau").exists());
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
        assert_copied_files(&path1, &user);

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

    #[test]
    fn bundled_plugin_validates_entry_file_and_rejects_overlapping_user_dir() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let bundled = tmp.path().join("bundled/keybinds");
        let user = tmp.path().join("user/keybinds");
        fs::create_dir_all(&bundled).expect("mkdir bundled");
        fs::write(bundled.join("keybinds.luau"), "-- bundled\n").expect("write bundled");

        for invalid in [
            "",
            "   ",
            ".",
            "./",
            "./.",
            "/abs/path.luau",
            "../escape.luau",
        ] {
            let target = EditorTarget::BundledPlugin {
                bundled_dir: bundled.clone(),
                user_dir: user.clone(),
                entry_file: invalid.to_owned(),
            };
            assert!(
                prepare_editor_target(&target).is_err(),
                "entry_file `{invalid}` must be rejected"
            );
        }

        // user_dir equal to bundled_dir must be rejected.
        let same_dir = EditorTarget::BundledPlugin {
            bundled_dir: bundled.clone(),
            user_dir: bundled.clone(),
            entry_file: "keybinds.luau".to_owned(),
        };
        assert!(prepare_editor_target(&same_dir).is_err());

        // user_dir nested inside bundled_dir must be rejected.
        let nested_dir = EditorTarget::BundledPlugin {
            bundled_dir: bundled.clone(),
            user_dir: bundled.join("nested/override"),
            entry_file: "keybinds.luau".to_owned(),
        };
        assert!(prepare_editor_target(&nested_dir).is_err());

        // Surrounding whitespace in entry_file is trimmed cleanly before joining.
        let padded = EditorTarget::BundledPlugin {
            bundled_dir: bundled,
            user_dir: user.clone(),
            entry_file: "  ./keybinds.luau  ".to_owned(),
        };
        let (resolved, created) = prepare_editor_target(&padded).expect("trimmed entry succeeds");
        assert!(created);
        assert_eq!(resolved, user.join("keybinds.luau"));
    }

    #[cfg(unix)]
    #[test]
    fn copy_on_edit_skips_symlinks_and_preserves_broken_symlinks_and_existing_files() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().expect("tempdir");
        let outside = tmp.path().join("outside");
        let bundled = tmp.path().join("bundled/plugin");
        let user = tmp.path().join("user/plugin");
        fs::create_dir_all(&outside).expect("mkdir outside");
        fs::create_dir_all(bundled.join("sub")).expect("mkdir bundled sub");
        fs::create_dir_all(&user).expect("mkdir user");

        fs::write(outside.join("secret.txt"), "do-not-touch").expect("write outside");
        fs::write(bundled.join("init.luau"), "-- bundled init\n").expect("write init");
        fs::write(bundled.join("keep.luau"), "-- bundled keep\n").expect("write keep");
        fs::write(bundled.join("broken.luau"), "-- bundled broken\n").expect("write broken");
        fs::write(bundled.join("sub/helper.luau"), "-- bundled helper\n").expect("write helper");

        // Symlink inside bundled_dir must be skipped (never copied).
        symlink(outside.join("secret.txt"), bundled.join("linked.txt")).expect("symlink in src");

        // Existing user file and broken symlink in user_dir must be preserved untouched.
        fs::write(user.join("keep.luau"), "-- user custom keep\n").expect("write user keep");
        symlink(tmp.path().join("does-not-exist"), user.join("broken.luau"))
            .expect("broken symlink in user_dir");

        // Symlinked destination subdirectory pointing outside user_dir must NOT be written into.
        symlink(&outside, user.join("sub")).expect("symlinked dst subdir");

        let target = EditorTarget::BundledPlugin {
            bundled_dir: bundled.clone(),
            user_dir: user.clone(),
            entry_file: "init.luau".to_owned(),
        };
        let (path, created) = prepare_editor_target(&target).expect("copy-on-edit");
        assert!(created);
        assert_eq!(path, user.join("init.luau"));

        // Source symlink was skipped.
        assert!(user.join("linked.txt").symlink_metadata().is_err());
        // Existing user file was preserved.
        assert_eq!(
            fs::read_to_string(user.join("keep.luau")).expect("read keep"),
            "-- user custom keep\n"
        );
        assert_destination_links_preserved(&user, &outside);

        // Symlinked root user_dir itself must be rejected.
        let symlink_root = tmp.path().join("user_link");
        symlink(&outside, &symlink_root).expect("symlink root user_dir");
        let bad_root = EditorTarget::BundledPlugin {
            bundled_dir: bundled,
            user_dir: symlink_root,
            entry_file: "init.luau".to_owned(),
        };
        assert!(prepare_editor_target(&bad_root).is_err());
    }
}
