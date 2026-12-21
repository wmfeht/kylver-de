// SPDX-License-Identifier: MIT

//! Persist sparse patches without replacing unrelated user settings.
use super::*;

impl ThemeStore {
    /// Persists `preset = "<preset_name>"` into the configured user `theme.toml` (when present)
    /// and clears any stale top-level `decoration` or `wallpaper` override so the chosen theme's
    /// own decoration pack and remembered per-theme wallpaper apply cleanly.
    ///
    /// Returns `Ok(())` as a no-op when [`Self::user_path`] is `None`.
    ///
    /// # Errors
    /// Returns [`TokenError::InvalidToml`] or [`TokenError::Io`] if the existing file cannot be
    /// parsed or written atomically.
    pub fn persist_user_preset(&self, preset_name: &str) -> Result<(), TokenError> {
        let slug = normalize_theme_slug(preset_name);
        self.update_user_toml_table(|table| {
            table.insert("preset".to_owned(), toml::Value::String(slug));
            table.remove("decoration");
            table.remove("wallpaper");
            table.remove("wallpaper_fit");
        })
    }

    /// Persists a per-theme wallpaper selection into `wallpapers.toml` (and clears any stale
    /// global `wallpaper` override in `theme.toml` if present). Passing `path = None` clears the
    /// remembered wallpaper for `theme_slug`.
    ///
    /// Returns `Ok(())` as a no-op when [`Self::wallpaper_state_path`] is `None`.
    ///
    /// # Errors
    /// Returns [`TokenError::InvalidToml`] or [`TokenError::Io`] on write failure.
    #[must_use]
    pub fn wallpaper_state(&self) -> WallpaperState {
        self.wallpaper_state_path
            .as_deref()
            .map(WallpaperState::load_from_file)
            .unwrap_or_default()
    }

    pub fn persist_user_wallpaper_entry(
        &self,
        theme_slug: &str,
        mutate: impl FnOnce(&mut ThemeWallpaperSelection),
    ) -> Result<(), TokenError> {
        let Some(state_path) = self.wallpaper_state_path.as_deref() else {
            return Ok(());
        };
        let slug = normalize_theme_slug(theme_slug);
        if slug.is_empty() {
            return Ok(());
        }
        let mut state = WallpaperState::load_from_file(state_path);
        let entry = state.themes.entry(slug.clone()).or_default();
        mutate(entry);
        if entry.is_empty() {
            state.themes.remove(&slug);
        }
        state.save_to_file(state_path)
    }

    pub fn persist_user_wallpaper_mode(
        &self,
        theme_slug: &str,
        mode: WallpaperMode,
    ) -> Result<(), TokenError> {
        self.persist_user_wallpaper_entry(theme_slug, |entry| {
            entry.mode = mode;
        })
    }

    pub fn persist_user_span_wallpaper(
        &self,
        theme_slug: &str,
        path: Option<&str>,
        fit: Option<WallpaperFit>,
    ) -> Result<(), TokenError> {
        self.persist_user_wallpaper_entry(theme_slug, |entry| {
            match path.map(str::trim).filter(|p| !p.is_empty()) {
                Some(p) => {
                    let effective_fit = fit
                        .or_else(|| entry.span.as_ref().map(|s| s.fit))
                        .unwrap_or(entry.fit);
                    entry.span = Some(crate::wallpaper::WallpaperImage {
                        path: p.to_owned(),
                        fit: effective_fit,
                    });
                }
                None => {
                    entry.span = None;
                }
            }
        })
    }

    pub fn persist_user_output_wallpaper(
        &self,
        theme_slug: &str,
        selector: MonitorSelector,
        path: Option<&str>,
        fit: Option<WallpaperFit>,
    ) -> Result<(), TokenError> {
        let selector = selector.normalized();
        if selector.is_empty() {
            return Ok(());
        }
        self.persist_user_wallpaper_entry(theme_slug, |entry| {
            match path.map(str::trim).filter(|p| !p.is_empty()) {
                Some(p) => {
                    let effective_fit = fit
                        .or_else(|| {
                            entry
                                .outputs
                                .iter()
                                .find(|e| e.monitor == selector)
                                .map(|e| e.fit)
                        })
                        .unwrap_or(entry.fit);
                    entry.set_output(selector, p.to_owned(), effective_fit);
                }
                None => {
                    entry.remove_output(|existing| existing == &selector);
                }
            }
        })
    }

    pub fn persist_user_wallpaper(
        &self,
        theme_slug: &str,
        path: Option<&str>,
        fit: Option<WallpaperFit>,
    ) -> Result<(), TokenError> {
        if let Some(state_path) = self.wallpaper_state_path.as_deref() {
            let mut state = WallpaperState::load_from_file(state_path);
            match path.map(str::trim).filter(|p| !p.is_empty()) {
                Some(p) => {
                    let effective_fit = fit.unwrap_or_else(|| {
                        state
                            .get(theme_slug)
                            .map_or(WallpaperFit::Cover, |existing| existing.fit)
                    });
                    state.set(theme_slug, p.to_owned(), effective_fit);
                }
                None => {
                    state.clear(theme_slug);
                }
            }
            state.save_to_file(state_path)?;
        }
        if let Some(user_path) = self.user_path.as_deref()
            && user_path.exists()
        {
            let _ = self.update_user_toml_table(|table| {
                table.remove("wallpaper");
                table.remove("wallpaper_fit");
            });
        }
        Ok(())
    }

    /// Persists `decoration = "<decoration_id>"` into the configured user `theme.toml`.
    ///
    /// Returns `Ok(())` as a no-op when [`Self::user_path`] is `None`.
    ///
    /// # Errors
    /// Returns [`TokenError::InvalidToml`] or [`TokenError::Io`] on parse or filesystem failure.
    pub fn persist_user_decoration(&self, decoration_id: &str) -> Result<(), TokenError> {
        let trimmed = decoration_id.trim().to_owned();
        self.update_user_toml_table(|table| {
            table.insert("decoration".to_owned(), toml::Value::String(trimmed));
        })
    }

    /// Persists `roundness = <0.0..=2.0>` into the configured user `theme.toml`.
    ///
    /// Writes a TOML floating-point multiplier clamped to `[0.0, 2.0]` so every value —
    /// including `0.01` (1%) and `0.02` (2%), which would collide with legacy integer
    /// multiplier shorthand `1` / `2` if serialized as integer percentages — round-trips
    /// accurately on reload.
    ///
    /// Returns `Ok(())` as a no-op when [`Self::user_path`] is `None` and `roundness` is finite.
    ///
    /// # Errors
    /// Returns [`TokenError::InvalidValue`] if `roundness` is non-finite (`NaN` or `±Inf`), or
    /// [`TokenError::InvalidToml`] / [`TokenError::Io`] on parse or filesystem failure.
    pub fn persist_user_roundness(&self, roundness: f32) -> Result<(), TokenError> {
        if !roundness.is_finite() {
            return Err(TokenError::InvalidValue(
                "roundness must be a finite number".to_owned(),
            ));
        }
        let clamped = f32_to_toml_f64(clamp_roundness(roundness));
        self.update_user_toml_table(|table| {
            table.insert("roundness".to_owned(), toml::Value::Float(clamped));
        })
    }

    /// Persists `[typography] base_size = <px>` into the configured user `theme.toml`.
    ///
    /// Clamps `px` to `[8.0, 28.0]`. Returns `Ok(())` as a no-op when [`Self::user_path`] is
    /// `None` and `px` is finite.
    ///
    /// # Errors
    /// Returns [`TokenError::InvalidValue`] if `px` is non-finite (`NaN` or `±Inf`), or
    /// [`TokenError::InvalidToml`] / [`TokenError::Io`] on parse or filesystem failure.
    pub fn persist_user_base_size(&self, px: f32) -> Result<(), TokenError> {
        if !px.is_finite() {
            return Err(TokenError::InvalidValue(
                "typography.base_size must be a finite number".to_owned(),
            ));
        }
        let clamped = f32_to_toml_f64(px.clamp(8.0, 28.0));
        self.update_user_toml_table(|table| {
            let entry = table
                .entry("typography".to_owned())
                .or_insert_with(|| toml::Value::Table(toml::Table::new()));
            if !entry.is_table() {
                *entry = toml::Value::Table(toml::Table::new());
            }
            if let Some(typo) = entry.as_table_mut() {
                typo.insert("base_size".to_owned(), toml::Value::Float(clamped));
            }
        })
    }

    /// Atomically merges all `Some(...)` fields from `patch` into the configured user `theme.toml`
    /// while preserving all untouched keys and sub-tables.
    ///
    /// - `roundness: Some(v)` is clamped via [`clamp_roundness`] before writing.
    /// - `wallpaper: Some("")` (or whitespace-only) removes the `wallpaper` key cleanly.
    /// - Returns `Ok(())` as a no-op when [`Self::user_path`] is `None`.
    ///
    /// # Errors
    /// Returns [`TokenError::InvalidToml`] or [`TokenError::Io`] on parse or filesystem failure.
    pub fn persist_user_override(&self, patch: &ThemeOverride) -> Result<(), TokenError> {
        self.update_user_toml_table(|table| {
            merge_override_into_toml_table(table, patch);
        })
    }

    /// Clears all sparse override keys and sub-tables in the configured user `theme.toml` while
    /// preserving `preset = "<active_preset>"` (or the currently active preset slug from
    /// [`Self::snapshot`]), writing atomically.
    ///
    /// Returns `Ok(())` as a no-op when [`Self::user_path`] is `None`.
    ///
    /// # Errors
    /// Returns [`TokenError::InvalidToml`] or [`TokenError::Io`] on parse or filesystem failure.
    pub fn reset_user_overrides(&self) -> Result<(), TokenError> {
        let fallback_preset = normalize_theme_slug(&self.snapshot().active_preset);
        self.update_user_toml_table(|table| {
            let preset = table
                .get("preset")
                .and_then(toml::Value::as_str)
                .map(normalize_theme_slug)
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| {
                    if fallback_preset.is_empty() {
                        DEFAULT_PRESET_NAME.to_owned()
                    } else {
                        fallback_preset
                    }
                });
            table.clear();
            table.insert("preset".to_owned(), toml::Value::String(preset));
        })
    }

    fn update_user_toml_table(
        &self,
        mutate: impl FnOnce(&mut toml::Table),
    ) -> Result<(), TokenError> {
        let Some(path) = self.user_path.as_deref() else {
            return Ok(());
        };
        let mut table = if path.exists() {
            let raw = fs::read_to_string(path).map_err(|err| TokenError::Io {
                path: path.display().to_string(),
                message: err.to_string(),
            })?;
            toml::from_str::<toml::Table>(&raw)
                .map_err(|err| TokenError::InvalidToml(err.to_string()))?
        } else {
            toml::Table::new()
        };

        mutate(&mut table);

        let serialized = toml::to_string_pretty(&table)
            .map_err(|err| TokenError::InvalidToml(err.to_string()))?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|err| TokenError::Io {
                path: parent.display().to_string(),
                message: err.to_string(),
            })?;
        }
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("theme.toml");
        let tmp_path = path.with_file_name(format!(".{file_name}.tmp.{}", std::process::id()));
        fs::write(&tmp_path, serialized).map_err(|err| TokenError::Io {
            path: tmp_path.display().to_string(),
            message: err.to_string(),
        })?;
        fs::rename(&tmp_path, path).map_err(|err| TokenError::Io {
            path: path.display().to_string(),
            message: err.to_string(),
        })?;
        Ok(())
    }
}

fn insert_opt_rgba(table: &mut toml::Table, key: &str, value: Option<Rgba>) {
    if let Some(color) = value {
        table.insert(key.to_owned(), toml::Value::String(color.to_string()));
    }
}

fn f32_to_toml_f64(value: f32) -> f64 {
    let normalized = if value == 0.0 { 0.0 } else { value };
    normalized
        .to_string()
        .parse::<f64>()
        .unwrap_or_else(|_| f64::from(normalized))
}

fn insert_opt_f32(table: &mut toml::Table, key: &str, value: Option<f32>) {
    if let Some(v) = value
        && v.is_finite()
    {
        table.insert(key.to_owned(), toml::Value::Float(f32_to_toml_f64(v)));
    }
}

fn insert_opt_bool(table: &mut toml::Table, key: &str, value: Option<bool>) {
    if let Some(v) = value {
        table.insert(key.to_owned(), toml::Value::Boolean(v));
    }
}

fn insert_opt_trimmed_or_remove(table: &mut toml::Table, key: &str, value: Option<&str>) {
    if let Some(raw) = value {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            table.remove(key);
        } else {
            table.insert(key.to_owned(), toml::Value::String(trimmed.to_owned()));
        }
    }
}

fn merge_subtable(root: &mut toml::Table, key: &str, merge: impl FnOnce(&mut toml::Table)) {
    if let Some(existing) = root.get_mut(key).and_then(toml::Value::as_table_mut) {
        merge(existing);
        if existing.is_empty() {
            root.remove(key);
        }
        return;
    }
    let mut sub = toml::Table::new();
    merge(&mut sub);
    if !sub.is_empty() {
        root.insert(key.to_owned(), toml::Value::Table(sub));
    }
}

fn merge_override_into_toml_table(table: &mut toml::Table, patch: &ThemeOverride) {
    merge_root(table, patch);
    merge_colors(table, patch);
    merge_layout(table, patch);
    merge_effects(table, patch);
    merge_ansi(table, patch);
    merge_external(table, patch);
}

fn merge_root(table: &mut toml::Table, patch: &ThemeOverride) {
    if let Some(raw) = patch.preset.as_deref() {
        let slug = normalize_theme_slug(raw);
        if !slug.is_empty() {
            table.insert("preset".to_owned(), toml::Value::String(slug));
        }
    }
    insert_opt_trimmed_or_remove(table, "name", patch.name.as_deref());
    insert_opt_bool(table, "is_light", patch.is_light);
    insert_opt_f32(table, "base_radius", patch.base_radius);
    if let Some(v) = patch.roundness {
        table.insert(
            "roundness".to_owned(),
            toml::Value::Float(f32_to_toml_f64(clamp_roundness(v))),
        );
    }
    insert_opt_trimmed_or_remove(table, "decoration", patch.decoration.as_deref());
    insert_opt_trimmed_or_remove(table, "wallpaper", patch.wallpaper.as_deref());
    if let Some(fit) = patch.wallpaper_fit {
        table.insert(
            "wallpaper_fit".to_owned(),
            toml::Value::String(fit.as_str().to_owned()),
        );
    }
}

fn merge_colors(table: &mut toml::Table, patch: &ThemeOverride) {
    if let Some(surface) = &patch.surface {
        merge_subtable(table, "surface", |sub| {
            insert_opt_rgba(sub, "base", surface.base);
            insert_opt_rgba(sub, "raised", surface.raised);
            insert_opt_rgba(sub, "bar", surface.bar);
            insert_opt_rgba(sub, "elevated", surface.elevated);
            insert_opt_rgba(sub, "overlay", surface.overlay);
            insert_opt_rgba(sub, "accent", surface.accent);
            insert_opt_rgba(sub, "scrim", surface.scrim);
        });
    }

    if let Some(border) = &patch.border {
        merge_subtable(table, "border", |sub| {
            insert_opt_rgba(sub, "subtle", border.subtle);
            insert_opt_rgba(sub, "base", border.base);
            insert_opt_rgba(sub, "accent", border.accent);
            insert_opt_rgba(sub, "danger", border.danger);
        });
    }

    if let Some(text) = &patch.text {
        merge_subtable(table, "text", |sub| {
            insert_opt_rgba(sub, "strong", text.strong);
            insert_opt_rgba(sub, "base", text.base);
            insert_opt_rgba(sub, "muted", text.muted);
            insert_opt_rgba(sub, "accent", text.accent);
            insert_opt_rgba(sub, "danger", text.danger);
            insert_opt_rgba(sub, "warning", text.warning);
            insert_opt_rgba(sub, "success", text.success);
        });
    }
}

fn merge_layout(table: &mut toml::Table, patch: &ThemeOverride) {
    if let Some(space) = &patch.space {
        merge_subtable(table, "space", |sub| {
            insert_opt_f32(sub, "xs", space.xs);
            insert_opt_f32(sub, "sm", space.sm);
            insert_opt_f32(sub, "md", space.md);
            insert_opt_f32(sub, "lg", space.lg);
            insert_opt_f32(sub, "xl", space.xl);
            insert_opt_f32(sub, "bar_height", space.bar_height);
            insert_opt_f32(
                sub,
                "inner_gap",
                space
                    .inner_gap
                    .filter(|v| v.is_finite())
                    .map(|v| v.clamp(0.0, MAX_WINDOW_GAP).round()),
            );
            insert_opt_f32(
                sub,
                "outer_gap",
                space
                    .outer_gap
                    .filter(|v| v.is_finite())
                    .map(|v| v.clamp(0.0, MAX_WINDOW_GAP).round()),
            );
        });
    }

    if let Some(typography) = &patch.typography {
        merge_subtable(table, "typography", |sub| {
            insert_opt_trimmed_or_remove(sub, "sans", typography.sans.as_deref());
            insert_opt_trimmed_or_remove(sub, "mono", typography.mono.as_deref());
            insert_opt_f32(sub, "base_size", typography.base_size);
        });
    }

    if let Some(motion) = &patch.motion {
        merge_subtable(table, "motion", |sub| {
            insert_opt_f32(sub, "spring_stiffness", motion.spring_stiffness);
            insert_opt_f32(sub, "spring_damping", motion.spring_damping);
            insert_opt_bool(sub, "animations_enabled", motion.animations_enabled);
            insert_opt_f32(sub, "workspace_slide_gap", motion.workspace_slide_gap);
        });
    }
}

fn merge_effects(table: &mut toml::Table, patch: &ThemeOverride) {
    if let Some(transparency) = &patch.transparency {
        merge_subtable(table, "transparency", |sub| {
            insert_opt_f32(sub, "surface_opacity", transparency.surface_opacity);
            insert_opt_f32(sub, "raised_opacity", transparency.raised_opacity);
            insert_opt_bool(sub, "frosted_glass", transparency.frosted_glass);
            insert_opt_f32(sub, "backdrop_blur", transparency.backdrop_blur);
            insert_opt_f32(
                sub,
                "unfocused_multiplier",
                transparency.unfocused_multiplier,
            );
        });
    }

    if let Some(effects) = &patch.effects {
        merge_subtable(table, "effects", |sub| {
            insert_opt_f32(sub, "shadow_blur", effects.shadow_blur);
            insert_opt_f32(sub, "shadow_spread", effects.shadow_spread);
            insert_opt_f32(sub, "shadow_offset_y", effects.shadow_offset_y);
            insert_opt_f32(sub, "glow_blur", effects.glow_blur);
            insert_opt_f32(sub, "glow_spread", effects.glow_spread);
            insert_opt_bool(sub, "glow_enabled", effects.glow_enabled);
            insert_opt_bool(sub, "bar_glow", effects.bar_glow);
            insert_opt_bool(sub, "shadow_enabled", effects.shadow_enabled);
            insert_opt_bool(sub, "bar_shadow", effects.bar_shadow);
            insert_opt_bool(sub, "panel_border", effects.panel_border);
            insert_opt_bool(sub, "bar_border", effects.bar_border);
            insert_opt_bool(
                sub,
                "bar_decoration_effects",
                effects.bar_decoration_effects,
            );
            insert_opt_bool(
                sub,
                "shell_inherit_decorations",
                effects.shell_inherit_decorations,
            );
        });
    }
}

fn merge_ansi(table: &mut toml::Table, patch: &ThemeOverride) {
    if let Some(ansi) = &patch.ansi {
        merge_subtable(table, "ansi", |sub| {
            insert_opt_rgba(sub, "black", ansi.black);
            insert_opt_rgba(sub, "red", ansi.red);
            insert_opt_rgba(sub, "green", ansi.green);
            insert_opt_rgba(sub, "yellow", ansi.yellow);
            insert_opt_rgba(sub, "blue", ansi.blue);
            insert_opt_rgba(sub, "magenta", ansi.magenta);
            insert_opt_rgba(sub, "cyan", ansi.cyan);
            insert_opt_rgba(sub, "white", ansi.white);
            insert_opt_rgba(sub, "bright_black", ansi.bright_black);
            insert_opt_rgba(sub, "bright_red", ansi.bright_red);
            insert_opt_rgba(sub, "bright_green", ansi.bright_green);
            insert_opt_rgba(sub, "bright_yellow", ansi.bright_yellow);
            insert_opt_rgba(sub, "bright_blue", ansi.bright_blue);
            insert_opt_rgba(sub, "bright_magenta", ansi.bright_magenta);
            insert_opt_rgba(sub, "bright_cyan", ansi.bright_cyan);
            insert_opt_rgba(sub, "bright_white", ansi.bright_white);
        });
    }
}

fn merge_external(table: &mut toml::Table, patch: &ThemeOverride) {
    if !patch.external.is_empty() {
        merge_subtable(table, "external", |ext_table| {
            for (target, hints) in &patch.external {
                let target_key = target.trim();
                if target_key.is_empty() {
                    continue;
                }
                merge_subtable(ext_table, target_key, |target_table| {
                    merge_target_hints(target_table, hints);
                });
            }
        });
    }
}

fn merge_target_hints(target_table: &mut toml::Table, hints: &BTreeMap<String, String>) {
    for (k, v) in hints {
        let key = k.trim();
        if key.is_empty() {
            continue;
        }
        // Persist empty strings verbatim (`""`) so explicitly suppressing an
        // inherited preset hint survives reload rather than resurrecting it.
        target_table.insert(key.to_owned(), toml::Value::String(v.trim().to_owned()));
    }
}
