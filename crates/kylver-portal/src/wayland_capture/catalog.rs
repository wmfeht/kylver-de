// SPDX-License-Identifier: MIT

use super::*;

#[derive(Debug, Clone)]
pub struct OutputCatalogEntry {
    pub global_id: u32,
    pub connector_name: String,
    pub description: String,
    pub logical_x: i32,
    pub logical_y: i32,
    pub logical_width: i32,
    pub logical_height: i32,
    pub mode_width: i32,
    pub mode_height: i32,
    pub refresh_mhz: i32,
    pub scale: i32,
    pub transform: wl_output::Transform,
    pub wl_output: Option<WlOutput>,
}

impl OutputCatalogEntry {
    #[must_use]
    pub fn refresh_hz(&self) -> u32 {
        if self.refresh_mhz <= 0 {
            60
        } else {
            u32::try_from(self.refresh_mhz.saturating_add(500) / 1000)
                .unwrap_or(60)
                .max(1)
        }
    }
}

#[derive(Debug, Clone)]
pub struct ToplevelCatalogEntry {
    pub identifier: String,
    pub app_id: String,
    pub title: String,
    pub handle: Option<ExtForeignToplevelHandleV1>,
}

#[derive(Debug, Default, Clone)]
pub struct CaptureCatalog {
    outputs: HashMap<u32, OutputCatalogEntry>,
    toplevels: HashMap<String, ToplevelCatalogEntry>,
}

impl CaptureCatalog {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn upsert_output(&mut self, entry: OutputCatalogEntry) {
        self.outputs.insert(entry.global_id, entry);
    }

    pub fn remove_output_by_global(&mut self, global_id: u32) -> Option<OutputCatalogEntry> {
        self.outputs.remove(&global_id)
    }

    #[must_use]
    pub fn outputs(&self) -> Vec<OutputCatalogEntry> {
        let mut list: Vec<OutputCatalogEntry> = self.outputs.values().cloned().collect();
        list.sort_by(|a, b| {
            a.connector_name
                .cmp(&b.connector_name)
                .then_with(|| a.global_id.cmp(&b.global_id))
        });
        list
    }

    #[must_use]
    pub fn output_by_name(&self, name: &str) -> Option<OutputCatalogEntry> {
        self.outputs
            .values()
            .find(|entry| entry.connector_name == name)
            .cloned()
    }

    pub fn upsert_toplevel(&mut self, entry: ToplevelCatalogEntry) {
        self.toplevels.insert(entry.identifier.clone(), entry);
    }

    pub fn remove_toplevel(&mut self, identifier: &str) -> Option<ToplevelCatalogEntry> {
        self.toplevels.remove(identifier)
    }

    #[must_use]
    pub fn toplevels(&self) -> Vec<ToplevelCatalogEntry> {
        let mut list: Vec<ToplevelCatalogEntry> = self.toplevels.values().cloned().collect();
        list.sort_by(|a, b| {
            a.app_id
                .cmp(&b.app_id)
                .then_with(|| a.title.cmp(&b.title))
                .then_with(|| a.identifier.cmp(&b.identifier))
        });
        list
    }

    #[must_use]
    pub fn toplevel_by_identifier(&self, identifier: &str) -> Option<ToplevelCatalogEntry> {
        self.toplevels.get(identifier).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn output_and_toplevel_catalog_updates_and_removals() {
        let mut catalog = CaptureCatalog::new();
        assert!(catalog.outputs().is_empty());
        assert!(catalog.toplevels().is_empty());

        let (dp1, hdmi1) = test_outputs();
        assert_eq!(dp1.refresh_hz(), 144);
        assert_eq!(hdmi1.refresh_hz(), 60);

        catalog.upsert_output(hdmi1);
        catalog.upsert_output(dp1);
        let outputs = catalog.outputs();
        assert_eq!(outputs.len(), 2);
        assert_eq!(outputs[0].connector_name, "DP-1");
        assert_eq!(outputs[1].connector_name, "HDMI-A-1");
        assert_eq!(
            catalog
                .output_by_name("DP-1")
                .expect("find DP-1")
                .mode_width,
            3840
        );

        catalog.remove_output_by_global(11);
        assert_eq!(catalog.outputs().len(), 1);
        assert!(catalog.output_by_name("HDMI-A-1").is_none());

        catalog.upsert_toplevel(ToplevelCatalogEntry {
            identifier: "win-2".to_owned(),
            app_id: "org.mozilla.firefox".to_owned(),
            title: "Kylver Docs".to_owned(),
            handle: None,
        });
        catalog.upsert_toplevel(ToplevelCatalogEntry {
            identifier: "win-1".to_owned(),
            app_id: "com.mitchellh.ghostty".to_owned(),
            title: "Terminal".to_owned(),
            handle: None,
        });
        let toplevels = catalog.toplevels();
        assert_eq!(toplevels.len(), 2);
        assert_eq!(toplevels[0].app_id, "com.mitchellh.ghostty");
        assert_eq!(toplevels[1].app_id, "org.mozilla.firefox");

        // Title update replaces entry in place.
        catalog.upsert_toplevel(ToplevelCatalogEntry {
            identifier: "win-2".to_owned(),
            app_id: "org.mozilla.firefox".to_owned(),
            title: "Updated Title".to_owned(),
            handle: None,
        });
        assert_eq!(
            catalog
                .toplevel_by_identifier("win-2")
                .expect("find win-2")
                .title,
            "Updated Title"
        );

        catalog.remove_toplevel("win-1");
        assert_eq!(catalog.toplevels().len(), 1);
    }

    fn test_outputs() -> (OutputCatalogEntry, OutputCatalogEntry) {
        let dp1 = OutputCatalogEntry {
            global_id: 10,
            connector_name: "DP-1".to_owned(),
            description: "Primary 4K Monitor".to_owned(),
            logical_x: 0,
            logical_y: 0,
            logical_width: 2560,
            logical_height: 1440,
            mode_width: 3840,
            mode_height: 2160,
            refresh_mhz: 143_998,
            scale: 2,
            transform: wl_output::Transform::Normal,
            wl_output: None,
        };
        let hdmi1 = OutputCatalogEntry {
            global_id: 11,
            connector_name: "HDMI-A-1".to_owned(),
            description: "Side Monitor".to_owned(),
            logical_x: 2560,
            logical_y: 0,
            logical_width: 1920,
            logical_height: 1080,
            mode_width: 1920,
            mode_height: 1080,
            refresh_mhz: 60_000,
            scale: 1,
            transform: wl_output::Transform::Normal,
            wl_output: None,
        };
        (dp1, hdmi1)
    }
}
