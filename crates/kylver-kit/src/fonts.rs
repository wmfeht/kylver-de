// SPDX-License-Identifier: MIT

//! Dynamic system Nerd Font discovery, Rune font registration, and CSS font-family stack helpers.
//!
//! Rune intentionally skips Private Use Area (`U+E000..=U+F8FF`, `U+F0000..=U+10FFFF`) codepoints
//! during automatic system fallback lookup, so Nerd Font glyphs only render when a Nerd Font is
//! explicitly registered and appended to the active `(sans, mono)` family stacks. This module
//! discovers the best installed Nerd Font (preferring a proportional `Propo` sibling of
//! fontconfig's active `monospace` face or `Symbols Nerd Font` so icon advance widths match their
//! visual ink), registers its bytes directly via [`rune::text::add_font`], and builds clean
//! deduplicated family lists for Rune runtimes.

use std::collections::HashSet;
use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use rune::Runtime;

use crate::look::Families;

/// Default UI sans-serif family name bundled with Rune (`embedded-fonts`).
pub const DEFAULT_UI_FONT_FAMILY: &str = "Inter";

/// Default monospace family name used as the fallback monospace slot.
pub const DEFAULT_MONO_FONT_FAMILY: &str = "JetBrainsMono Nerd Font";

/// Default fallback Nerd Font family name used when no system Nerd Font can be discovered.
pub const DEFAULT_NERD_FONT_FAMILY: &str = "JetBrainsMono Nerd Font";

/// Maximum directories visited during fallback filesystem font directory scans.
const MAX_FONT_SCAN_DIRS: usize = 512;

/// Upper bound for waiting on `fc-match` / `fc-list` subprocesses before falling back.
const FC_COMMAND_TIMEOUT: Duration = Duration::from_millis(1800);

/// Maximum stdout bytes accepted from a single fontconfig query subprocess (4 MiB).
const MAX_FC_STDOUT_BYTES: u64 = 4 * 1024 * 1024;

/// A candidate font face discovered via fontconfig or filesystem font directories.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FontCandidate {
    /// Family name(s) reported by fontconfig (possibly comma-separated) or inferred from filename.
    pub family: String,
    /// Style name(s) reported by fontconfig (e.g. `"Regular"`, `"Retina,Regular"`, `"Bold"`).
    pub style: String,
    /// Path to the font file on disk.
    pub path: PathBuf,
}

/// Process-wide resolved shell font configuration registered into Rune.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellFonts {
    /// Canonical family name registered for Nerd Font glyphs (e.g. `"FiraCode Nerd Font Propo"` or
    /// `"JetBrainsMono Nerd Font Propo"`).
    pub nerd_family: &'static str,
    /// Path on disk loaded for [`Self::nerd_family`], when a system Nerd Font was discovered.
    pub nerd_font_path: Option<PathBuf>,
    /// CSS font family list for Rune's `Family::Sans` slot (primary UI font + Nerd Font fallback).
    pub sans: &'static str,
    /// CSS font family list for Rune's `Family::Mono` slot (primary mono font + Nerd Font fallback).
    pub mono: &'static str,
}

impl ShellFonts {
    /// Returns the `(sans, mono)` CSS family lists suitable for configuring Rune.
    #[must_use]
    pub const fn app_families(&self) -> (&'static str, &'static str) {
        (self.sans, self.mono)
    }

    /// Builds `(sans, mono)` CSS family lists with an optional custom UI font, preserving the
    /// default sans and monospace fallbacks and any discovered Nerd Font.
    #[must_use]
    pub fn families_with_custom_ui(&self, custom_ui: Option<&str>) -> (String, String) {
        let nerd = self.nerd_font_path.as_ref().map(|_| self.nerd_family);
        build_shell_family_lists(
            custom_ui,
            DEFAULT_UI_FONT_FAMILY,
            DEFAULT_MONO_FONT_FAMILY,
            nerd,
        )
    }

    /// Builds `(sans, mono)` CSS family lists from a [`Families`] token specification while
    /// preserving the discovered Nerd Font fallback for Private Use Area glyphs.
    #[must_use]
    pub fn families_for_look(&self, families: &Families) -> (String, String) {
        let nerd = self.nerd_font_path.as_ref().map(|_| self.nerd_family);
        let sans = join_css_families([
            Some(families.sans.as_str()),
            Some(DEFAULT_UI_FONT_FAMILY),
            nerd,
        ]);
        let mono = join_css_families([
            Some(families.mono.as_str()),
            Some(DEFAULT_MONO_FONT_FAMILY),
            nerd,
        ]);
        (sans, mono)
    }
}

/// Returns the process-wide [`ShellFonts`] configuration, discovering and registering the best
/// installed Nerd Font into Rune on first call.
#[must_use]
pub fn shell_fonts() -> &'static ShellFonts {
    static SHELL_FONTS: OnceLock<ShellFonts> = OnceLock::new();
    SHELL_FONTS.get_or_init(discover_and_register_shell_fonts)
}

/// Returns the active registered Nerd Font family name for explicit glyph elements.
#[must_use]
pub fn active_nerd_font_family() -> &'static str {
    shell_fonts().nerd_family
}

/// Applies an explicit [`ShellFonts`] configuration (and optional [`Families`] overrides) onto
/// `runtime` without triggering host font discovery.
pub fn apply_shell_fonts_to_runtime<S>(
    runtime: &mut Runtime<S>,
    fonts: &ShellFonts,
    families: Option<&Families>,
) {
    match families {
        Some(custom) => {
            let (sans, mono) = fonts.families_for_look(custom);
            runtime.set_font_families(&sans, &mono);
        }
        None => {
            runtime.set_font_families(fonts.sans, fonts.mono);
        }
    }
}

/// Ensures discovered shell fonts are registered in Rune and applies the resolved `(sans, mono)`
/// family lists onto `runtime`.
///
/// When `families` is `Some`, its `sans` and `mono` entries take priority ahead of the default
/// fallbacks while preserving any discovered system Nerd Font for PUA glyphs.
pub fn register_shell_fonts_on_runtime<S>(
    runtime: &mut Runtime<S>,
    families: Option<&Families>,
) -> &'static ShellFonts {
    let fonts = shell_fonts();
    apply_shell_fonts_to_runtime(runtime, fonts, families);
    fonts
}

/// Quotes a single CSS font-family name safely, returning `None` for empty strings, control
/// characters, or names containing both single and double quotes.
#[must_use]
pub fn quote_family(name: &str) -> Option<String> {
    let name = name.trim();
    if name.is_empty() || name.chars().any(char::is_control) {
        return None;
    }
    match (name.contains('"'), name.contains('\'')) {
        (false, _) => Some(format!("\"{name}\"")),
        (true, false) => Some(format!("'{name}'")),
        (true, true) => None,
    }
}

/// Returns `true` if `path` has a font file extension Rune's text engine can register.
#[must_use]
pub fn is_supported_font_path(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            matches!(
                ext.to_ascii_lowercase().as_str(),
                "ttf" | "otf" | "ttc" | "otc"
            )
        })
}

/// Returns `true` when `family` names a Nerd Font patched family or Symbols Nerd Font.
#[must_use]
pub fn is_nerd_family_name(family: &str) -> bool {
    family.split(',').any(|part| {
        let lower = part.trim().to_ascii_lowercase();
        lower.contains("nerd")
            || lower.ends_with(" nf")
            || lower.ends_with(" nfm")
            || lower.ends_with(" nfp")
    })
}

/// Returns `true` when `family` or `path` identifies a Nerd Font patched face or Symbols Nerd Font.
#[must_use]
pub fn is_nerd_font_candidate(family: &str, path: &Path) -> bool {
    if !is_supported_font_path(path) {
        return false;
    }

    if is_nerd_family_name(family) {
        return true;
    }

    let stem_lower = file_stem_lower(path);
    stem_lower.contains("nerd")
        || stem_lower.contains("nerdfont")
        || stem_lower.contains("nerd-font")
        || stem_lower.contains("nerd_font")
}

/// Parses tab-separated `%{family}\t%{style}\t%{file}` lines emitted by `fc-match` or `fc-list`.
#[must_use]
pub fn parse_fc_output(output: &str) -> Vec<FontCandidate> {
    let mut out = Vec::new();
    for line in output.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.splitn(3, '\t');
        let Some(family) = parts.next().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let Some(style) = parts.next().map(str::trim) else {
            continue;
        };
        let Some(file) = parts.next().map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        out.push(FontCandidate {
            family: family.to_owned(),
            style: style.to_owned(),
            path: PathBuf::from(file),
        });
    }
    out
}

/// Selects the best Nerd Font candidate, preferring a proportional `Propo` variant (starting with
/// `preferred_mono` itself if already proportional, then a matching Regular `Propo` sibling of
/// `preferred_mono`, then any other Regular proportional Nerd Font such as `Symbols Nerd Font`,
/// before falling back to `preferred_mono` or the highest-ranked installed Nerd Font).
#[must_use]
pub fn select_best_nerd_font(
    preferred_mono: Option<&FontCandidate>,
    candidates: &[FontCandidate],
) -> Option<FontCandidate> {
    rank_nerd_font_candidates(preferred_mono, candidates)
        .into_iter()
        .next()
}

/// Orders all eligible Nerd Font candidates from most preferred to least preferred (deduplicated by
/// file path).
#[must_use]
pub fn rank_nerd_font_candidates(
    preferred_mono: Option<&FontCandidate>,
    candidates: &[FontCandidate],
) -> Vec<FontCandidate> {
    let mut ranked: Vec<(NerdRankKey, &FontCandidate)> = candidates
        .iter()
        .filter(|c| is_nerd_font_candidate(&c.family, &c.path))
        .map(|c| (nerd_rank_key(c), c))
        .collect();
    ranked.sort_by(|(a, _), (b, _)| a.cmp(b));

    let mut order = CandidateOrder::default();
    if let Some(mono) = preferred_mono.filter(|c| is_nerd_font_candidate(&c.family, &c.path)) {
        if !FaceNames::new(mono).is_proportional() {
            order.prefer_regular_proportional(mono, &ranked);
        }
        order.push(mono);
    }
    for (_, candidate) in ranked {
        order.push(candidate);
    }
    order.faces
}

#[derive(Default)]
struct CandidateOrder {
    faces: Vec<FontCandidate>,
    seen: HashSet<PathBuf>,
}

impl CandidateOrder {
    fn push(&mut self, candidate: &FontCandidate) {
        if self.seen.insert(candidate.path.clone()) {
            self.faces.push(candidate.clone());
        }
    }

    fn prefer_regular_proportional(
        &mut self,
        mono: &FontCandidate,
        ranked: &[(NerdRankKey, &FontCandidate)],
    ) {
        let regular = ranked.iter().filter_map(|(key, face)| {
            (key.variant_penalty == 0 && key.style_penalty == 0).then_some(*face)
        });
        if let Some(base) = nerd_base_family(mono) {
            for face in regular.clone() {
                if nerd_base_family(face).as_deref() == Some(base.as_str()) {
                    self.push(face);
                }
            }
        }
        for face in regular {
            self.push(face);
        }
    }
}

/// Scans `dirs` recursively (bounded) for supported Nerd Font files without invoking external tools.
#[must_use]
pub fn scan_nerd_font_dirs(dirs: &[PathBuf]) -> Vec<FontCandidate> {
    let mut found = Vec::new();
    let mut stack: Vec<PathBuf> = dirs.to_vec();
    let mut visited_dirs: HashSet<PathBuf> = HashSet::new();
    let mut seen_files: HashSet<PathBuf> = HashSet::new();

    while let Some(dir) = stack.pop() {
        let Some(entries) = font_dir_entries(&dir, &mut visited_dirs) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
                continue;
            }
            if !is_nerd_font_candidate("", &path) || !seen_files.insert(path.clone()) {
                continue;
            }
            found.push(FontCandidate {
                family: path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default()
                    .to_owned(),
                style: String::new(),
                path,
            });
        }
    }
    found
}

fn font_dir_entries(dir: &Path, visited: &mut HashSet<PathBuf>) -> Option<fs::ReadDir> {
    let canonical = fs::canonicalize(dir).unwrap_or_else(|_| dir.to_owned());
    if visited.len() >= MAX_FONT_SCAN_DIRS || !visited.insert(canonical) {
        return None;
    }
    fs::read_dir(dir).ok()
}

/// Builds deduplicated, CSS-quoted `(sans, mono)` font family lists from an optional custom UI
/// family, the primary sans family (`base_sans`), the primary monospace family (`base_mono`), and
/// an optional discovered Nerd Font family.
#[must_use]
pub fn build_shell_family_lists(
    custom_ui: Option<&str>,
    base_sans: &str,
    base_mono: &str,
    nerd_family: Option<&str>,
) -> (String, String) {
    let sans = join_css_families([custom_ui, Some(base_sans), nerd_family]);
    let mono = join_css_families([Some(base_mono), nerd_family]);
    (sans, mono)
}

/// Selects the first CSS-quotable family name from `families` satisfying `predicate`.
#[must_use]
pub fn select_registered_family(
    families: &[String],
    mut predicate: impl FnMut(&str) -> bool,
) -> Option<String> {
    families
        .iter()
        .find(|name| quote_family(name).is_some() && predicate(name))
        .cloned()
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct NerdRankKey {
    style_penalty: u8,
    variant_penalty: u8,
    family_tier: u8,
    family_lower: String,
    path: PathBuf,
}

fn file_stem_lower(path: &Path) -> String {
    path.file_stem()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default()
}

fn primary_name_lower(family: &str) -> String {
    family
        .split(',')
        .next()
        .unwrap_or(family)
        .trim()
        .to_ascii_lowercase()
}

struct FaceNames<'a> {
    candidate: &'a FontCandidate,
    family: String,
    stem: String,
}

impl<'a> FaceNames<'a> {
    fn new(candidate: &'a FontCandidate) -> Self {
        Self {
            candidate,
            family: primary_name_lower(&candidate.family),
            stem: file_stem_lower(&candidate.path),
        }
    }

    fn is_mono(&self) -> bool {
        self.candidate.family.split(',').any(|part| {
            let lower = part.trim().to_ascii_lowercase();
            lower.ends_with(" mono") || lower.contains("nerd font mono") || lower.ends_with(" nfm")
        }) || ["nerdfontmono", "nerd-font-mono", "nerd_font_mono"]
            .iter()
            .any(|tag| self.stem.contains(tag))
    }

    fn is_symbols(&self) -> bool {
        self.family.starts_with("symbols nerd") || self.stem.starts_with("symbolsnerd")
    }

    fn is_proportional(&self) -> bool {
        let propo = self.candidate.family.split(',').any(|part| {
            let lower = part.trim().to_ascii_lowercase();
            lower.contains("propo") || lower.ends_with(" nfp")
        }) || self.stem.contains("propo");
        propo || (self.is_symbols() && !self.is_mono())
    }

    fn variant_penalty(&self) -> u8 {
        if self.is_proportional() {
            0
        } else if self.is_mono() {
            2
        } else {
            1
        }
    }

    fn family_tier(&self) -> u8 {
        let matches = |families: &[&str], stems: &[&str]| {
            families
                .iter()
                .any(|prefix| self.family.starts_with(prefix))
                || stems.iter().any(|prefix| self.stem.starts_with(prefix))
        };
        if matches(
            &["jetbrainsmono nerd", "jetbrainsmono nf"],
            &["jetbrainsmononerd"],
        ) {
            0
        } else if matches(
            &[
                "firacode nerd",
                "firacode nf",
                "caskaydiamono nerd",
                "caskaydiacove nerd",
            ],
            &["firacodenerd", "caskaydiamononerd", "caskaydiacovenerd"],
        ) {
            1
        } else if self.is_symbols() {
            2
        } else {
            3
        }
    }

    fn is_regular(&self, style: &str) -> bool {
        if !style.is_empty() {
            return style == "regular";
        }
        self.stem.contains("regular")
            || ![
                "bold",
                "light",
                "medium",
                "thin",
                "black",
                "retina",
                "semibold",
                "extrabold",
            ]
            .iter()
            .any(|weight| self.stem.contains(weight))
    }

    fn style_penalty(&self) -> u8 {
        let style = primary_name_lower(&self.candidate.style);
        let contains = |tags: &[&str]| {
            tags.iter().any(|tag| style.contains(tag))
                || tags.iter().any(|tag| self.stem.contains(tag))
        };
        if contains(&["italic", "oblique"]) {
            return 4;
        }
        if self.is_regular(&style) {
            return 0;
        }
        let medium = matches!(style.as_str(), "retina" | "book" | "medium");
        if medium
            || ["retina", "medium"]
                .iter()
                .any(|tag| self.stem.contains(tag))
        {
            return 1;
        }
        if contains(&["semibold", "bold", "light"]) {
            return 2;
        }
        3
    }
}

fn extract_nerd_base_from_str(lower: &str) -> Option<String> {
    // Marker priority matters when a name contains more than one spelling.
    let before = |marker: &str| lower.split_once(marker).map(|(prefix, _)| prefix);
    let prefix = ["nerd font", "nerdfont", "nerd-font", "nerd_font", " nerd"]
        .into_iter()
        .find_map(before)
        .or_else(|| {
            [" nfp", " nfm", " nf"]
                .into_iter()
                .find_map(|suffix| lower.strip_suffix(suffix))
        })
        .or_else(|| before("nerd"))?;
    let normalized: String = prefix.chars().filter(char::is_ascii_alphanumeric).collect();
    (!normalized.is_empty()).then_some(normalized)
}

fn nerd_base_family(candidate: &FontCandidate) -> Option<String> {
    let family_lower = primary_name_lower(&candidate.family);
    extract_nerd_base_from_str(&family_lower)
        .or_else(|| extract_nerd_base_from_str(&file_stem_lower(&candidate.path)))
}

fn nerd_rank_key(candidate: &FontCandidate) -> NerdRankKey {
    let names = FaceNames::new(candidate);
    NerdRankKey {
        family_tier: names.family_tier(),
        variant_penalty: names.variant_penalty(),
        style_penalty: names.style_penalty(),
        family_lower: names.family,
        path: candidate.path.clone(),
    }
}

fn split_css_family_list(raw: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0usize;
    let mut active_quote: Option<char> = None;

    for (idx, ch) in raw.char_indices() {
        match active_quote {
            Some(q) if ch == q => active_quote = None,
            Some(_) => {}
            None if ch == '"' || ch == '\'' => active_quote = Some(ch),
            None if ch == ',' => {
                parts.push(&raw[start..idx]);
                start = idx + 1;
            }
            None => {}
        }
    }
    parts.push(&raw[start..]);
    parts
}

fn unquote_css_family(entry: &str) -> &str {
    let trimmed = entry.trim();
    for quote in ['"', '\''] {
        if let Some(inner) = trimmed
            .strip_prefix(quote)
            .and_then(|s| s.strip_suffix(quote))
        {
            return inner.trim();
        }
    }
    trimmed
}

fn join_css_families<'a>(families: impl IntoIterator<Item = Option<&'a str>>) -> String {
    let mut out: Vec<String> = Vec::new();
    let mut seen_lower: HashSet<String> = HashSet::new();

    for raw in families.into_iter().flatten() {
        for part in split_css_family_list(raw) {
            let trimmed = unquote_css_family(part);
            if trimmed.is_empty() {
                continue;
            }
            let Some(quoted) = quote_family(trimmed) else {
                continue;
            };
            if seen_lower.insert(trimmed.to_ascii_lowercase()) {
                out.push(quoted);
            }
        }
    }

    out.join(", ")
}

fn default_font_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let home = env::var_os("HOME").map(PathBuf::from);
    let data_home = env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".local/share")));
    if let Some(d) = data_home {
        dirs.push(d.join("fonts"));
    }
    if let Some(h) = home {
        dirs.push(h.join(".fonts"));
    }
    let data_dirs =
        env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".to_owned());
    for dir in data_dirs.split(':').filter(|d| !d.is_empty()) {
        dirs.push(Path::new(dir).join("fonts"));
    }
    dirs
}

fn run_command_stdout_with_timeout(
    program: &str,
    args: &[&str],
    timeout: Duration,
) -> Option<String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .ok()?;

    let stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::channel();
    let reader = thread::spawn(move || {
        let mut buf = Vec::new();
        let mut limited = stdout.take(MAX_FC_STDOUT_BYTES);
        let _ = limited.read_to_end(&mut buf);
        let _ = tx.send(buf);
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    tracing::warn!(
                        program,
                        timeout_ms = timeout.as_millis(),
                        "font discovery subprocess timed out; killing and falling back"
                    );
                    let _ = child.kill();
                    let _ = child.wait();
                    break None;
                }
                thread::sleep(
                    Duration::from_millis(10).min(deadline.saturating_duration_since(now)),
                );
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };

    let status = status?;
    let bytes = rx.recv_timeout(Duration::from_millis(200)).ok()?;
    let _ = reader.join();
    if !status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn query_fc_match(pattern: &str) -> Option<FontCandidate> {
    let stdout = run_command_stdout_with_timeout(
        "fc-match",
        &["--format=%{family}\t%{style}\t%{file}\n", pattern],
        FC_COMMAND_TIMEOUT,
    )?;
    parse_fc_output(&stdout).into_iter().next()
}

fn query_fc_list() -> Vec<FontCandidate> {
    let Some(stdout) = run_command_stdout_with_timeout(
        "fc-list",
        &["--format=%{family}\t%{style}\t%{file}\n"],
        FC_COMMAND_TIMEOUT,
    ) else {
        return Vec::new();
    };
    parse_fc_output(&stdout)
}

#[must_use]
pub fn parse_has_emoji_font(fc_output: &str) -> bool {
    parse_fc_output(fc_output)
        .iter()
        .any(|c| is_supported_font_path(&c.path))
}

#[must_use]
pub fn parse_has_color_emoji_font(fc_output: &str) -> bool {
    fc_output.lines().any(|line| {
        let mut parts = line.trim().splitn(4, '\t');
        let (Some(family), Some(_style), Some(color), Some(file)) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return false;
        };
        !family.trim().is_empty()
            && color.trim().eq_ignore_ascii_case("true")
            && is_supported_font_path(Path::new(file.trim()))
    })
}

#[must_use]
pub fn has_emoji_font() -> bool {
    static HAS_EMOJI: OnceLock<bool> = OnceLock::new();
    *HAS_EMOJI.get_or_init(discover_has_emoji_font)
}

#[must_use]
pub fn has_color_emoji_font() -> bool {
    static HAS_COLOR_EMOJI: OnceLock<bool> = OnceLock::new();
    *HAS_COLOR_EMOJI.get_or_init(discover_has_color_emoji_font)
}

fn discover_has_emoji_font() -> bool {
    if !rune::text::system_fonts_enabled() {
        return false;
    }
    let Some(stdout) = run_command_stdout_with_timeout(
        "fc-list",
        &["--format=%{family}\t%{style}\t%{file}\n", ":charset=1f600"],
        FC_COMMAND_TIMEOUT,
    ) else {
        return false;
    };
    parse_has_emoji_font(&stdout)
}

fn discover_has_color_emoji_font() -> bool {
    if !rune::text::system_fonts_enabled() {
        return false;
    }
    let Some(stdout) = run_command_stdout_with_timeout(
        "fc-list",
        &[
            "--format=%{family}\t%{style}\t%{color}\t%{file}\n",
            ":charset=1f600:color=true",
        ],
        FC_COMMAND_TIMEOUT,
    ) else {
        return false;
    };
    parse_has_color_emoji_font(&stdout)
}

fn register_nerd_font_file(path: &Path) -> Option<String> {
    let bytes = fs::read(path).ok()?;
    let families = rune::text::add_font(bytes);
    select_registered_family(&families, is_nerd_family_name)
}

fn register_preferred_mono(mono: &FontCandidate) -> Option<ShellFonts> {
    if !is_nerd_font_candidate(&mono.family, &mono.path) || !FaceNames::new(mono).is_proportional()
    {
        return None;
    }
    let canonical_family = register_nerd_font_file(&mono.path)?;
    tracing::info!(
        family = %canonical_family,
        path = %mono.path.display(),
        source = "fontconfig-monospace",
        "registered system Nerd Font into Rune"
    );
    Some(build_registered_shell_fonts(
        canonical_family,
        mono.path.clone(),
    ))
}

fn discover_and_register_shell_fonts() -> ShellFonts {
    if !rune::text::system_fonts_enabled() {
        return fallback_shell_fonts();
    }

    let preferred_mono = query_fc_match("monospace:weight=regular:slant=roman");
    if let Some(fonts) = preferred_mono.as_ref().and_then(register_preferred_mono) {
        return fonts;
    }

    let mut candidates = query_fc_list();
    if candidates.is_empty() {
        candidates = scan_nerd_font_dirs(&default_font_dirs());
    }

    for candidate in rank_nerd_font_candidates(preferred_mono.as_ref(), &candidates) {
        if let Some(canonical_family) = register_nerd_font_file(&candidate.path) {
            tracing::info!(
                family = %canonical_family,
                path = %candidate.path.display(),
                source = "system-discovery",
                "registered system Nerd Font into Rune"
            );
            return build_registered_shell_fonts(canonical_family, candidate.path);
        }
    }

    tracing::debug!("no system Nerd Font discovered; falling back to default family configuration");
    fallback_shell_fonts()
}

fn build_registered_shell_fonts(canonical_family: String, path: PathBuf) -> ShellFonts {
    let (sans, mono) = build_shell_family_lists(
        None,
        DEFAULT_UI_FONT_FAMILY,
        DEFAULT_MONO_FONT_FAMILY,
        Some(&canonical_family),
    );
    let nerd_family: &'static str = Box::leak(canonical_family.into_boxed_str());
    let sans_static: &'static str = Box::leak(sans.into_boxed_str());
    let mono_static: &'static str = Box::leak(mono.into_boxed_str());
    ShellFonts {
        nerd_family,
        nerd_font_path: Some(path),
        sans: sans_static,
        mono: mono_static,
    }
}

fn fallback_shell_fonts() -> ShellFonts {
    ShellFonts {
        nerd_family: DEFAULT_NERD_FONT_FAMILY,
        nerd_font_path: None,
        sans: DEFAULT_UI_FONT_FAMILY,
        mono: DEFAULT_MONO_FONT_FAMILY,
    }
}

#[cfg(test)]
mod tests {
    use rune::{Cx, El, Env, Runtime, el};
    use tempfile::TempDir;

    use super::*;

    fn cand(family: &str, style: &str, path: &str) -> FontCandidate {
        FontCandidate {
            family: family.to_owned(),
            style: style.to_owned(),
            path: PathBuf::from(path),
        }
    }

    #[test]
    fn nerd_font_candidate_detection_and_quoting() {
        assert!(is_nerd_font_candidate(
            "FiraCode Nerd Font",
            Path::new("/fonts/FiraCodeNerdFont-Regular.ttf")
        ));
        assert!(is_nerd_font_candidate(
            "JetBrainsMono Nerd Font,JetBrainsMono NF",
            Path::new("/fonts/JetBrainsMonoNerdFont-Regular.ttf")
        ));
        assert!(is_nerd_font_candidate(
            "Symbols Nerd Font",
            Path::new("/fonts/SymbolsNerdFont-Regular.ttf")
        ));
        assert!(is_nerd_font_candidate(
            "",
            Path::new("/fonts/CaskaydiaMonoNerdFont-Regular.ttf")
        ));

        assert!(!is_nerd_font_candidate(
            "Inter",
            Path::new("/fonts/Inter-Regular.ttf")
        ));
        assert!(!is_nerd_font_candidate(
            "FiraCode Nerd Font",
            Path::new("/fonts/FiraCodeNerdFont.woff2")
        ));

        assert_eq!(quote_family("Inter"), Some("\"Inter\"".to_owned()));
        assert_eq!(quote_family("Font \"A\""), Some("'Font \"A\"'".to_owned()));
        assert_eq!(quote_family("Both \"and'"), None);
        assert_eq!(quote_family("   "), None);
        assert_eq!(quote_family("Bad\nName"), None);
    }

    #[test]
    fn parses_fontconfig_lines_and_ranks_proportional_siblings_first() {
        let raw = "\
FiraCode Nerd Font\tRegular\t/fonts/FiraCodeNerdFont-Regular.ttf
FiraCode Nerd Font Propo\tRegular\t/fonts/FiraCodeNerdFontPropo-Regular.ttf
JetBrainsMono Nerd Font Mono\tBold\t/fonts/JetBrainsMonoNerdFontMono-Bold.ttf
Symbols Nerd Font\tRegular\t/fonts/SymbolsNerdFont-Regular.ttf
Inter\tRegular\t/fonts/Inter-Regular.ttf
malformed-line
";
        let parsed = parse_fc_output(raw);
        assert_eq!(parsed.len(), 5);

        let preferred_mono = cand(
            "FiraCode Nerd Font",
            "Regular",
            "/fonts/FiraCodeNerdFont-Regular.ttf",
        );
        let ranked = rank_nerd_font_candidates(Some(&preferred_mono), &parsed);
        assert_eq!(ranked.len(), 4);
        // Matching Propo sibling of preferred_mono wins first.
        assert_eq!(ranked[0].family, "FiraCode Nerd Font Propo");
        // Next proportional Nerd Font (Symbols Nerd Font) beats non-Propo mono.
        assert_eq!(ranked[1].family, "Symbols Nerd Font");
        // Then preferred_mono itself, then Bold Mono variant last.
        assert_eq!(ranked[2].family, "FiraCode Nerd Font");
        assert_eq!(ranked[3].family, "JetBrainsMono Nerd Font Mono");

        let best = select_best_nerd_font(Some(&preferred_mono), &parsed)
            .expect("must pick best nerd font");
        assert_eq!(best.family, "FiraCode Nerd Font Propo");
    }

    #[test]
    fn scans_isolated_temp_font_dirs_and_builds_deduplicated_stacks() {
        let dir = TempDir::new().expect("temp dir");
        let sub = dir.path().join("nerd");
        fs::create_dir_all(&sub).expect("mkdir");
        fs::write(sub.join("JetBrainsMonoNerdFontPropo-Regular.ttf"), b"fake").expect("write");
        fs::write(sub.join("Inter-Regular.ttf"), b"fake").expect("write");
        fs::write(sub.join("SymbolsNerdFont-Regular.woff2"), b"fake").expect("write");

        let found = scan_nerd_font_dirs(&[dir.path().to_path_buf()]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].family, "JetBrainsMonoNerdFontPropo-Regular");

        let (sans, mono) = build_shell_family_lists(
            Some("IBM Plex Sans"),
            DEFAULT_UI_FONT_FAMILY,
            DEFAULT_MONO_FONT_FAMILY,
            Some("JetBrainsMono Nerd Font Propo"),
        );
        assert_eq!(
            sans,
            "\"IBM Plex Sans\", \"Inter\", \"JetBrainsMono Nerd Font Propo\""
        );
        assert_eq!(
            mono,
            "\"JetBrainsMono Nerd Font\", \"JetBrainsMono Nerd Font Propo\""
        );

        // Deduplicates case-insensitively and splits comma-separated CSS family lists cleanly.
        let (dedup_sans, _) = build_shell_family_lists(
            Some("inter"),
            "Inter",
            DEFAULT_MONO_FONT_FAMILY,
            Some("Inter"),
        );
        assert_eq!(dedup_sans, "\"inter\"");

        let (unquoted_list, _) = build_shell_family_lists(
            Some("IBM Plex Sans, Inter"),
            "Inter",
            DEFAULT_MONO_FONT_FAMILY,
            None,
        );
        assert_eq!(unquoted_list, "\"IBM Plex Sans\", \"Inter\"");

        let (quoted_list, _) = build_shell_family_lists(
            Some("\"IBM Plex Sans\", \"Inter\""),
            "Inter",
            DEFAULT_MONO_FONT_FAMILY,
            Some("FiraCode Nerd Font Propo"),
        );
        assert_eq!(
            quoted_list,
            "\"IBM Plex Sans\", \"Inter\", \"FiraCode Nerd Font Propo\""
        );
    }

    #[test]
    fn apply_shell_fonts_to_runtime_stays_isolated_and_keeps_mono_monospace() {
        fn empty_view(_: &(), _: &mut Cx<()>) -> El {
            el().size(100.0, 40.0)
        }

        let synthetic = ShellFonts {
            nerd_family: "FiraCode Nerd Font Propo",
            nerd_font_path: Some(PathBuf::from("/virtual/FiraCodeNerdFontPropo-Regular.ttf")),
            sans: "\"Inter\", \"FiraCode Nerd Font Propo\"",
            mono: "\"JetBrainsMono Nerd Font\", \"FiraCode Nerd Font Propo\"",
        };

        // `families_with_custom_ui` keeps `mono` monospace (never proportional "Inter").
        let (custom_sans, custom_mono) = synthetic.families_with_custom_ui(Some("IBM Plex Sans"));
        assert_eq!(
            custom_sans,
            "\"IBM Plex Sans\", \"Inter\", \"FiraCode Nerd Font Propo\""
        );
        assert_eq!(
            custom_mono,
            "\"JetBrainsMono Nerd Font\", \"FiraCode Nerd Font Propo\""
        );

        let mut rt = Runtime::new((), empty_view, (100.0, 40.0), Env::new(false, 1.0));
        apply_shell_fonts_to_runtime(&mut rt, &synthetic, None);
        assert_eq!(
            rt.font_families(),
            (
                "\"Inter\", \"FiraCode Nerd Font Propo\"",
                "\"JetBrainsMono Nerd Font\", \"FiraCode Nerd Font Propo\""
            )
        );

        // Comma-separated CSS family lists in `Families` split and deduplicate cleanly.
        let custom = Families::new("\"IBM Plex Sans\", \"Inter\"", "FiraCode Nerd Font");
        apply_shell_fonts_to_runtime(&mut rt, &synthetic, Some(&custom));
        let (sans, mono) = rt.font_families();
        assert_eq!(
            sans,
            "\"IBM Plex Sans\", \"Inter\", \"FiraCode Nerd Font Propo\""
        );
        assert_eq!(
            mono,
            "\"FiraCode Nerd Font\", \"JetBrainsMono Nerd Font\", \"FiraCode Nerd Font Propo\""
        );
    }

    #[test]
    fn parses_emoji_font_availability_from_fontconfig_output() {
        assert!(parse_has_emoji_font(
            "Noto Color Emoji\tRegular\t/usr/share/fonts/noto/NotoColorEmoji.ttf\n"
        ));
        assert!(parse_has_emoji_font(
            "Symbola\tRegular\t/usr/share/fonts/Symbola.otf\n"
        ));
        assert!(!parse_has_emoji_font(""));
        assert!(!parse_has_emoji_font(
            "Bad Font\tRegular\t/usr/share/fonts/BadFont.woff2\n"
        ));
        assert!(!parse_has_emoji_font("malformed-line\n"));

        assert!(parse_has_color_emoji_font(
            "Noto Color Emoji\tRegular\tTrue\t/usr/share/fonts/noto/NotoColorEmoji.ttf\n"
        ));
        assert!(!parse_has_color_emoji_font(
            "Symbola\tRegular\tFalse\t/usr/share/fonts/Symbola.otf\n"
        ));
        assert!(!parse_has_color_emoji_font(
            "Bad Color\tRegular\tTrue\t/usr/share/fonts/BadColor.woff2\n"
        ));
        assert!(!parse_has_color_emoji_font(""));
        assert!(!parse_has_color_emoji_font("malformed-line\n"));
    }
}
