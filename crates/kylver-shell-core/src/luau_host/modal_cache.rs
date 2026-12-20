// SPDX-License-Identifier: MIT

//! Panel membership and modal aliases for re-entrant callbacks.

use std::collections::{HashMap, HashSet};

use kylver_luau::{ExtensionKind, ExtensionManager, ModalSpec};

/// Cached modal extension specs and command aliases allowing [`super::RealHostBridge`] to resolve modal
/// commands without ever locking [`ExtensionManager`] synchronously during a re-entrant callback.
#[derive(Clone, Debug, Default)]
pub(super) struct ModalRegistryCache {
    specs: HashMap<String, ModalSpec>,
    aliases: HashMap<String, String>,
    panel_extensions: HashSet<String>,
}

impl ModalRegistryCache {
    pub(super) fn rebuild_from(&mut self, mgr: &ExtensionManager) {
        self.specs.clear();
        self.aliases.clear();
        self.panel_extensions.clear();
        for ext in mgr.list_extensions() {
            if ext.manifest.has_kind(ExtensionKind::Panel) {
                self.panel_extensions.insert(ext.id.clone());
            }
            if let Some(spec) = ext.manifest.effective_modal_spec() {
                self.register_modal(ext.id, spec);
            }
        }
    }

    fn register_modal(&mut self, id: String, spec: ModalSpec) {
        for alias in &spec.commands {
            let norm = alias.trim().to_ascii_lowercase();
            if !norm.is_empty() {
                self.aliases.insert(norm, id.clone());
            }
        }
        self.specs.insert(id, spec);
    }

    pub(super) fn is_panel_extension(&self, ext_id: &str) -> bool {
        self.panel_extensions.contains(ext_id)
    }

    pub(super) fn resolve(&self, modal_id_or_alias: &str) -> (String, ModalSpec) {
        if let Some(spec) = self.specs.get(modal_id_or_alias) {
            return (modal_id_or_alias.to_owned(), spec.clone());
        }
        let norm = modal_id_or_alias.trim().to_ascii_lowercase();
        if let Some(resolved_id) = self.aliases.get(&norm) {
            let spec = self.specs.get(resolved_id).cloned().unwrap_or_default();
            return (resolved_id.clone(), spec);
        }
        (modal_id_or_alias.to_owned(), ModalSpec::default())
    }
}
