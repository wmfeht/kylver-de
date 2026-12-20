// SPDX-License-Identifier: MIT

use std::path::PathBuf;

use super::{ServiceHubInner, ServiceSlice};
use crate::{SemanticTokens, ThemeSnapshot};

/// Resolved active window decoration pack snapshot mirrored into `kylver-shell` surfaces.
#[derive(Clone, Debug, PartialEq)]
pub struct ShellDecorationSnapshot {
    /// Active window decoration pack ID (e.g. `"kylver.default"`, `"kylver.neon"`,
    /// `"kylver.minimal"`).
    pub pack_id: String,
    /// Pure-Rust focused window [`kylver_core::DecorationSpec`] evaluated from the active pack.
    pub spec: kylver_core::DecorationSpec,
    /// Monotonic revision bumped whenever the active pack ID or loaded `.luau` rules change.
    pub revision: u64,
}

impl Default for ShellDecorationSnapshot {
    fn default() -> Self {
        let ctx = shell_decoration_context(false);
        let spec = kylver_core::CompiledDecorationSet::builtin_default().evaluate(&ctx);
        Self {
            pack_id: kylver_tokens::DEFAULT_DECORATION_ID.to_owned(),
            spec,
            revision: 1,
        }
    }
}

fn shell_decoration_context(is_light: bool) -> kylver_core::WindowDecorationContext<'static> {
    kylver_core::WindowDecorationContext {
        focused: true,
        is_light,
        decoration_style: kylver_core::DecorationStyle::TilingBorder,
        app_id: "kylver-shell",
        title: "Kylver Shell",
        ..kylver_core::WindowDecorationContext::default()
    }
}

pub(super) fn evaluate_shell_decoration(
    registry: &mut kylver_luau::DecorationPluginRegistry,
    requested_id: &str,
    theme_revision: u64,
    is_light: bool,
) -> ShellDecorationSnapshot {
    use kylver_core::DecorationProvider as _;

    let missing =
        requested_id != registry.active_id() && registry.resolve_id(requested_id).is_none();
    if missing && !registry.roots().is_empty() {
        registry.rescan_and_reload();
    }
    let _ = registry.sync_from_theme(requested_id);
    let ctx = shell_decoration_context(is_light);
    let spec = registry.resolve(&ctx, theme_revision);
    ShellDecorationSnapshot {
        pack_id: registry.active_id().to_owned(),
        spec,
        revision: registry.revision(),
    }
}

pub(super) fn decoration_content_changed(
    prev: &ShellDecorationSnapshot,
    next: &ShellDecorationSnapshot,
) -> bool {
    prev.pack_id != next.pack_id || prev.spec != next.spec
}

/// Discovers `.luau` window decoration packs under `roots` and evaluates the focused shell
/// [`ShellDecorationSnapshot`] matching `tokens.decoration` and `tokens.is_light`.
#[must_use]
pub fn resolve_shell_decoration_from_roots(
    roots: Vec<PathBuf>,
    tokens: &SemanticTokens,
) -> ShellDecorationSnapshot {
    let mut registry =
        kylver_luau::DecorationPluginRegistry::discover(roots, Some(tokens.decoration.as_str()));
    evaluate_shell_decoration(&mut registry, &tokens.decoration, 1, tokens.is_light)
}

impl ServiceHubInner {
    pub(super) fn resolve_decoration_for_theme(
        &self,
        theme: &ThemeSnapshot,
    ) -> ShellDecorationSnapshot {
        let mut reg = self
            .decorations
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        evaluate_shell_decoration(
            &mut reg,
            &theme.tokens.decoration,
            theme.revision,
            theme.tokens.is_light,
        )
    }

    pub(super) fn reload_decorations(&self) -> ShellDecorationSnapshot {
        let theme = self.theme.snapshot();
        let next_dec = {
            let mut reg = self
                .decorations
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            reg.rescan_and_reload();
            evaluate_shell_decoration(
                &mut reg,
                &theme.tokens.decoration,
                theme.revision,
                theme.tokens.is_light,
            )
        };
        self.mutate_slice(ServiceSlice::Theme, |snap| {
            if decoration_content_changed(&snap.decoration, &next_dec) {
                snap.decoration = next_dec.clone();
                true
            } else {
                false
            }
        });
        next_dec
    }
}
