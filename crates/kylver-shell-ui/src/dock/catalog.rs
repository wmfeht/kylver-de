// SPDX-License-Identifier: MIT

use std::cell::OnceCell;
use std::collections::HashMap;
use std::path::PathBuf;

use crate::{ScaledImagePool, ScaledImageStatus};
use kylver_kit::{KylverLook, icons};
use kylver_services::launcher::{
    AppBadge, DesktopApp, PinStore, default_pins_path, find_desktop_app_for_window,
    load_desktop_apps, sanitize_window_icon_name, spawn_desktop_app_with_env,
};
use kylver_services::{DEFAULT_ICON_CACHE_CAPACITY, XdgIconCache, is_symbolic_icon};
use rune::{El, Pixels, SurfaceFit, el};

pub struct Catalog {
    apps: Vec<DesktopApp>,
    by_id: HashMap<String, usize>,
    icons: HashMap<String, IconSource>,
    pool: ScaledImagePool,
    pins: PinStore,
    destination: Result<PathBuf, String>,
}

struct IconSource {
    index: usize,
    decoded: OnceCell<Option<Icon>>,
}

struct Icon {
    pixels: Pixels,
    symbolic: bool,
}

impl Icon {
    fn load(pool: &ScaledImagePool, app: &DesktopApp) -> Option<Self> {
        let path = app.icon_path.as_ref()?.to_str()?;
        let ScaledImageStatus::Ready(image) = pool.get_or_load(path, Some(96.0), Some(96.0)) else {
            return None;
        };
        Some(Self {
            pixels: image.to_rune_pixels(),
            symbolic: is_symbolic_icon(&app.icon_name) || is_symbolic_icon(path),
        })
    }

    fn view(&self, size: f32, look: &KylverLook) -> El {
        let image = el()
            .size(size, size)
            .pixels_fit(&self.pixels, SurfaceFit::Fit)
            .a11y_hidden();
        if self.symbolic {
            image.pixels_tint(look.text_base)
        } else {
            image
        }
    }
}

impl Catalog {
    #[must_use]
    pub fn load() -> Self {
        let cache = XdgIconCache::new(DEFAULT_ICON_CACHE_CAPACITY);
        Self::from_apps(load_desktop_apps(Some(&cache)), default_pins_path())
    }

    pub(super) fn from_apps(apps: Vec<DesktopApp>, launcher: Option<PathBuf>) -> Self {
        let (pins, destination) = load_pins(launcher, &apps);
        let mut by_id = HashMap::with_capacity(apps.len());
        let mut icons = HashMap::new();
        let pool = ScaledImagePool::new(48);
        for (index, app) in apps.iter().enumerate() {
            by_id.insert(app.desktop_id.clone(), index);
            if app.icon_path.is_some() {
                icons
                    .entry(app.icon_name.clone())
                    .or_insert_with(|| IconSource {
                        index,
                        decoded: OnceCell::new(),
                    });
            }
        }
        Self {
            apps,
            by_id,
            icons,
            pool,
            pins,
            destination,
        }
    }

    fn app(&self, id: &str) -> Option<&DesktopApp> {
        self.apps.get(*self.by_id.get(id)?)
    }

    pub(super) fn pins(&self) -> Vec<String> {
        self.pins
            .ids()
            .into_iter()
            .filter(|id| self.by_id.contains_key(id))
            .collect()
    }

    pub(super) fn match_id(&self, app_id: &str) -> Option<String> {
        let id = app_id.trim();
        self.app(id)
            .or_else(|| self.app(id.strip_suffix(".desktop")?))
            .or_else(|| find_desktop_app_for_window(&self.apps, id))
            .map(|app| app.desktop_id.clone())
    }

    pub(super) fn name(&self, id: &str) -> Option<&str> {
        self.app(id).map(|app| app.name.as_str())
    }

    pub fn launch(&self, id: &str, env: &[(&str, &str)]) -> Result<(), String> {
        let app = self
            .app(id)
            .ok_or_else(|| format!("Application unavailable: {id}"))?;
        spawn_desktop_app_with_env(app, None, env).map_err(|err| err.to_string())
    }

    pub fn pin(&mut self, id: &str, pinned: bool) -> Result<(), String> {
        if pinned && !self.by_id.contains_key(id) {
            return Err(format!("Application unavailable: {id}"));
        }
        let mut next = self.pins.clone();
        if pinned {
            next.pin(id);
        } else {
            next.unpin(id);
        }
        self.save(next)
    }

    pub fn reorder(&mut self, id: &str, target: &str, after: bool) -> Result<(), String> {
        if !self.pins.is_pinned(id) || !self.pins.is_pinned(target) {
            return Err("Both applications must be pinned to reorder them".into());
        }
        let mut next = self.pins.clone();
        next.place_relative_to_item(id, target, after);
        self.save(next)
    }

    fn save(&mut self, next: PinStore) -> Result<(), String> {
        if next == self.pins {
            return Ok(());
        }
        let path = self.destination.as_ref().map_err(String::clone)?;
        next.save(path).map_err(|err| err.to_string())?;
        self.pins = next;
        Ok(())
    }

    pub(super) fn icon(
        &self,
        (id, icon_name): (&str, Option<&str>),
        size: f32,
        look: &KylverLook,
    ) -> El {
        if let Some(icon) = self.cached_icon(id, icon_name) {
            return icon.view(size, look);
        }
        look.icon_el(self.fallback(id), size, look.text_base)
    }

    fn cached_icon(&self, id: &str, icon_name: Option<&str>) -> Option<&Icon> {
        icon_name
            .and_then(sanitize_window_icon_name)
            .and_then(|name| self.load_icon(name))
            .or_else(|| self.load_icon(&self.app(id)?.icon_name))
    }

    fn load_icon(&self, name: &str) -> Option<&Icon> {
        let source = self.icons.get(name)?;
        source
            .decoded
            .get_or_init(|| Icon::load(&self.pool, &self.apps[source.index]))
            .as_ref()
    }

    fn fallback(&self, id: &str) -> icons::IconName {
        self.app(id).map_or(icons::IconName::AppWindow, |app| {
            icons::resolve_app_icon(
                &app.id,
                id,
                &app.name,
                false,
                app.badge == AppBadge::Tui,
                app.badge == AppBadge::WebApp,
            )
            .name
        })
    }
}

fn load_pins(
    launcher: Option<PathBuf>,
    apps: &[DesktopApp],
) -> (PinStore, Result<PathBuf, String>) {
    let destination = launcher
        .as_ref()
        .map(|path| path.with_file_name("dock-pins.toml"))
        .ok_or_else(|| "Dock configuration directory unavailable".to_owned())
        .and_then(|path| match PinStore::load(&path) {
            Ok(store) => Ok((path, store)),
            Err(err) => Err(format!("Cannot read dock pins: {err}")),
        });
    let destination = match destination {
        Ok((path, store)) if store.was_loaded_from_disk() => return (store, Ok(path)),
        Ok((path, _)) => Ok(path),
        Err(err) => {
            tracing::warn!(error = %err, "dock pins are read-only");
            Err(err)
        }
    };
    let launcher = PinStore::load_effective(launcher.as_deref(), apps);
    let ids = launcher
        .ids()
        .into_iter()
        .filter_map(|id| id.strip_prefix("apps.").map(str::to_owned));
    (PinStore::from_ids(ids), destination)
}

#[cfg(test)]
mod tests {
    use super::*;
    use kylver_services::launcher::load_desktop_apps_from;
    use std::fs;
    use std::path::Path;

    fn fixture(dir: &Path) -> Catalog {
        for id in ["Editor", "Browser"] {
            fs::write(dir.join(format!("{id}.desktop")), format!(
                "[Desktop Entry]\nType=Application\nName={id}\nExec=true\nStartupWMClass={id}Class\n"
            )).expect("write desktop entry");
        }
        let apps = load_desktop_apps_from(&[dir.to_owned()], None);
        Catalog::from_apps(apps, Some(dir.join("pins.toml")))
    }

    #[test]
    fn matches_window_aliases_but_only_launches_installed_ids() {
        let temp = tempfile::tempdir().expect("temp directory");
        let mut catalog = fixture(temp.path());
        for alias in ["Editor.desktop", "editorclass", "apps.Editor"] {
            assert_eq!(catalog.match_id(alias).as_deref(), Some("Editor"));
        }
        assert!(catalog.launch("true", &[]).is_err());
        assert!(catalog.pin("true", true).is_err());
    }

    #[test]
    fn changes_to_seeded_pins_leave_launcher_folders_intact() {
        let temp = tempfile::tempdir().expect("temp directory");
        let path = temp.path().join("pins.toml");
        let original = r#"
            [[entries]]
            kind = "folder"
            id = "work"
            name = "Work"
            items = [{ id = "apps.Editor", label = "Draft" }, { id = "apps.Browser" }]
        "#;
        fs::write(&path, original).expect("write pins");
        let mut catalog = fixture(temp.path());
        assert_eq!(catalog.pins(), ["Editor", "Browser"]);
        catalog
            .reorder("Editor", "Browser", true)
            .expect("move pinned app");
        assert_eq!(fixture(temp.path()).pins(), ["Browser", "Editor"]);
        catalog.pin("Editor", false).expect("unpin editor");
        catalog.pin("Browser", false).expect("unpin browser");
        assert!(fixture(temp.path()).pins().is_empty());
        assert_eq!(
            fs::read_to_string(path).expect("read launcher pins"),
            original
        );
    }

    #[test]
    fn unreadable_store_is_preserved_and_changes_roll_back() {
        let temp = tempfile::tempdir().expect("temp directory");
        let path = temp.path().join("dock-pins.toml");
        fs::write(&path, "[").expect("write invalid pins");
        let mut catalog = fixture(temp.path());
        let before = catalog.pins();
        assert!(
            catalog
                .pin("Editor", !before.iter().any(|id| id == "Editor"))
                .is_err()
        );
        assert_eq!(catalog.pins(), before);
        assert_eq!(fs::read_to_string(path).expect("read invalid pins"), "[");
    }
}
