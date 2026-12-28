// SPDX-License-Identifier: MIT

use kylver_services::{ThemeOwnership, validate_clone_theme_name};
use rune::Tx;

use super::SettingsState;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResetStockModalState {
    pub slug: String,
    pub name: String,
    pub return_focus_key: &'static str,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CloneThemeModalState {
    pub source_slug: String,
    pub source_name: String,
    pub source_is_modified: bool,
    pub name_draft: String,
    pub validation_error: Option<String>,
    pub submit_error: Option<String>,
}

impl CloneThemeModalState {
    #[must_use]
    pub fn display_error(&self) -> Option<&str> {
        self.validation_error
            .as_deref()
            .or(self.submit_error.as_deref())
    }

    #[must_use]
    pub fn can_submit(&self) -> bool {
        self.validation_error.is_none() && !self.name_draft.trim().is_empty()
    }

    #[must_use]
    pub const fn is_retry(&self) -> bool {
        self.submit_error.is_some() && self.validation_error.is_none()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ThemeOwnershipUiState {
    pub reset_modal: Option<ResetStockModalState>,
    pub clone_modal: Option<CloneThemeModalState>,
}

impl SettingsState {
    pub fn open_reset_stock_modal(&mut self, slug: &str, tx: &mut Tx) {
        self.open_reset_stock_modal_from(slug, "appearance-reset-to-stock", tx);
    }

    pub fn open_reset_stock_modal_from(
        &mut self,
        slug: &str,
        return_focus_key: &'static str,
        tx: &mut Tx,
    ) {
        let Some(entry) = self.theme_catalog.iter().find(|e| e.slug == slug) else {
            return;
        };
        if entry.ownership != ThemeOwnership::Modified {
            return;
        }
        let error = (!entry.stock_available).then(|| {
            format!(
                "The stock version of {} is currently unavailable. Keeping your configuration intact.",
                entry.name
            )
        });
        self.theme_ownership_ui.reset_modal = Some(ResetStockModalState {
            slug: entry.slug.clone(),
            name: entry.name.clone(),
            return_focus_key,
            error,
        });
        self.open_choice = None;
        tx.focus("theme-reset-cancel", true);
    }

    pub fn cancel_reset_stock_modal(&mut self, tx: &mut Tx) {
        if let Some(modal) = self.theme_ownership_ui.reset_modal.take() {
            tx.focus(modal.return_focus_key, true);
        }
    }

    pub fn confirm_reset_stock_modal(&mut self, tx: &mut Tx) {
        let Some(modal) = self.theme_ownership_ui.reset_modal.clone() else {
            return;
        };
        let fresh_catalog = self.host.theme_catalog();
        let fresh_snap = self.host.theme_snapshot();
        if kylver_tokens::normalize_theme_slug(&fresh_snap.active_preset) != modal.slug {
            self.set_reset_modal_error(format!(
                "The active theme changed while this dialog was open. Keeping {} intact.",
                modal.name
            ));
            tx.focus("theme-reset-cancel", true);
            return;
        }
        match fresh_catalog.iter().find(|e| e.slug == modal.slug) {
            Some(entry) if entry.ownership == ThemeOwnership::Modified && entry.stock_available => {
            }
            Some(entry) if !entry.stock_available => {
                self.set_reset_modal_error(format!(
                    "The stock version of {} is currently unavailable. Keeping your configuration intact.",
                    modal.name
                ));
                tx.focus("theme-reset-cancel", true);
                return;
            }
            _ => {
                self.set_reset_modal_error(format!(
                    "{} is no longer a modified stock theme. Keeping your configuration intact.",
                    modal.name
                ));
                tx.focus("theme-reset-cancel", true);
                return;
            }
        }
        let prev_families = self.look.families.clone();
        match self.host.reset_theme_to_stock(&modal.slug) {
            Ok(()) => {
                self.theme_ownership_ui.reset_modal = None;
                self.finish_theme_ownership_mutation(
                    format!("Restored {} to stock defaults", modal.name),
                    &prev_families,
                    tx,
                );
                tx.focus("appearance-clone-theme", true);
            }
            Err(err) => {
                self.set_reset_modal_error(err);
                tx.focus("theme-reset-cancel", true);
            }
        }
    }

    pub fn open_clone_theme_modal(&mut self, slug: &str, tx: &mut Tx) {
        let Some(entry) = self.theme_catalog.iter().find(|e| e.slug == slug) else {
            return;
        };
        let default_name = suggest_clone_name(&entry.name, &self.theme_catalog);
        self.draft_edits.insert(
            "theme-clone-name".to_owned(),
            rune::TextEdit::new(&default_name),
        );
        self.theme_ownership_ui.clone_modal = Some(CloneThemeModalState {
            source_slug: entry.slug.clone(),
            source_name: entry.name.clone(),
            source_is_modified: entry.ownership == ThemeOwnership::Modified,
            name_draft: default_name,
            validation_error: None,
            submit_error: None,
        });
        self.open_choice = None;
        tx.focus("theme-clone-name", true);
    }

    pub fn cancel_clone_theme_modal(&mut self, tx: &mut Tx) {
        if self.theme_ownership_ui.clone_modal.take().is_some() {
            tx.focus("appearance-clone-theme", true);
        }
    }

    pub fn update_clone_theme_name(&mut self, raw: String) {
        let validation_error =
            validate_clone_theme_name(&raw, self.theme_catalog.iter().map(|e| e.slug.as_str()))
                .err();
        if let Some(modal) = self.theme_ownership_ui.clone_modal.as_mut() {
            modal.name_draft = raw;
            modal.validation_error = validation_error;
            modal.submit_error = None;
        }
    }

    pub fn confirm_clone_theme_modal(&mut self, tx: &mut Tx) {
        let Some(modal) = self.theme_ownership_ui.clone_modal.clone() else {
            return;
        };
        if let Err(err) = validate_clone_theme_name(
            &modal.name_draft,
            self.theme_catalog.iter().map(|e| e.slug.as_str()),
        ) {
            self.set_clone_validation_error(err);
            return;
        }
        let prev_families = self.look.families.clone();
        match self.host.clone_theme(&modal.source_slug, &modal.name_draft) {
            Ok(_) => {
                let new_name = modal.name_draft.trim().to_owned();
                self.theme_ownership_ui.clone_modal = None;
                self.finish_theme_ownership_mutation(
                    format!("Created and activated {new_name}"),
                    &prev_families,
                    tx,
                );
                tx.focus("appearance-clone-theme", true);
            }
            Err(err) => self.set_clone_submit_error(err),
        }
    }

    fn finish_theme_ownership_mutation(
        &mut self,
        banner: String,
        prev_families: &kylver_kit::Families,
        tx: &mut Tx,
    ) {
        self.save_error = None;
        self.set_status_banner(banner);
        self.refresh_from_host();
        if self.look.families != *prev_families {
            self.sync_font_families(tx);
            self.pending_font_sync = false;
        }
    }

    fn set_reset_modal_error(&mut self, err: String) {
        if let Some(modal) = self.theme_ownership_ui.reset_modal.as_mut() {
            modal.error = Some(err);
        }
    }

    fn set_clone_validation_error(&mut self, err: String) {
        if let Some(modal) = self.theme_ownership_ui.clone_modal.as_mut() {
            modal.validation_error = Some(err);
        }
    }

    fn set_clone_submit_error(&mut self, err: String) {
        if let Some(modal) = self.theme_ownership_ui.clone_modal.as_mut() {
            modal.submit_error = Some(err);
        }
    }
}

fn suggest_clone_name(base_name: &str, catalog: &[crate::host::ThemeCatalogEntry]) -> String {
    let existing = || catalog.iter().map(|e| e.slug.as_str());
    let candidate = format!("{base_name} Copy");
    if validate_clone_theme_name(&candidate, existing()).is_ok() {
        return candidate;
    }
    for n in 2..=99 {
        let numbered = format!("{base_name} Copy {n}");
        if validate_clone_theme_name(&numbered, existing()).is_ok() {
            return numbered;
        }
    }
    candidate
}
