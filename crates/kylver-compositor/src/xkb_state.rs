// SPDX-License-Identifier: MIT

//! Runtime XKB layout engine, deterministic short-code mapper, and VT-switch modifier hygiene.
//!
//! Owns live [`KeyboardConfig`] application onto Smithay's [`KeyboardHandle`], multi-layout
//! switching (`next`/`prev`/index/target), RuneShell-compatible short indicator badge mapping
//! (`short_code_for_xkb_layout`), and held-key tracking so VT switches (`Ctrl+Alt+F1..F12`)
//! never leak stuck modifiers across `PauseSession` / `ActivateSession` while preserving the
//! active XKB locked layout group.

use std::sync::PoisonError;

use kylver_protocol::ipc::{KeyboardLayoutSnapshot, KeyboardLockState, XkbLayoutEntry};
use kylver_tokens::KeyboardConfig;
use smithay::{
    backend::input::{KeyState, Keycode},
    input::keyboard::{
        FilterResult, KeyboardHandle, KeyboardTarget, Layout, ModifiersState, XkbConfig, xkb,
    },
    utils::{SERIAL_COUNTER, Serial},
};
use tracing::debug;

use crate::{focus::FocusTarget, state::KylverState};

/// Maximum number of simultaneously held hardware keycodes tracked for VT-switch hygiene.
///
/// Caps [`XkbRuntimeState::pressed_keycodes`] so stuck events or misbehaving hardware cannot
/// cause unbounded memory growth.
pub const MAX_TRACKED_PRESSED_KEYS: usize = 64;

/// Built-in 42-entry prefix-to-short-code table matching RuneShell's `BUILTIN_XKB_CODES`.
///
/// Matched case-insensitively against the prefix of XKB's human-readable layout description
/// (e.g. `"English (US)"` → `"EN"`, `"German"` → `"DE"`, `"Latin American"` → `"LA"`) when no
/// explicit configured XKB layout code is available.
pub const BUILTIN_XKB_CODES: &[(&str, &str)] = &[
    ("english", "EN"),
    ("german", "DE"),
    ("french", "FR"),
    ("spanish", "ES"),
    ("italian", "IT"),
    ("portuguese", "PT"),
    ("russian", "RU"),
    ("ukrainian", "UA"),
    ("polish", "PL"),
    ("dutch", "NL"),
    ("swedish", "SE"),
    ("norwegian", "NO"),
    ("danish", "DK"),
    ("finnish", "FI"),
    ("czech", "CZ"),
    ("slovak", "SK"),
    ("hungarian", "HU"),
    ("romanian", "RO"),
    ("turkish", "TR"),
    ("greek", "GR"),
    ("hebrew", "IL"),
    ("arabic", "AR"),
    ("japanese", "JP"),
    ("korean", "KR"),
    ("chinese", "CN"),
    ("vietnamese", "VN"),
    ("thai", "TH"),
    ("persian", "IR"),
    ("icelandic", "IS"),
    ("estonian", "EE"),
    ("latvian", "LV"),
    ("lithuanian", "LT"),
    ("croatian", "HR"),
    ("serbian", "RS"),
    ("slovenian", "SI"),
    ("bulgarian", "BG"),
    ("swiss", "CH"),
    ("belgian", "BE"),
    ("austrian", "AT"),
    ("canadian", "CA"),
    ("brazilian", "BR"),
    ("latin american", "LA"),
];

/// Parsed XKB layout and variant slot derived from [`KeyboardConfig`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XkbLayoutSlot {
    /// Configured base XKB layout token (e.g. `"us"`, `"de"`, `"jp"`).
    pub code: String,
    /// Configured XKB variant for this layout slot (empty when default).
    pub variant: String,
}

/// Deterministic short indicator badge mapper for an XKB layout description and optional
/// configured layout code.
///
/// Resolution priority:
/// 1. Explicit `configured_code` (stripping any optional parenthesized variant suffix such as
///    `"us(intl)"` → `"US"`, taking up to 3 uppercase ASCII letters when at least 2 ASCII letters
///    are present).
/// 2. Case-insensitive prefix lookup in the 42-entry [`BUILTIN_XKB_CODES`] table matching
///    RuneShell (`"english"` → `"EN"`, `"german"` → `"DE"`, `"latin american"` → `"LA"`, etc.).
/// 3. First 2–3 uppercase ASCII letters from `layout_name` (or `"??"` when `layout_name` is
///    empty or contains no ASCII letters).
#[must_use]
pub fn short_code_for_xkb_layout(layout_name: &str, configured_code: Option<&str>) -> String {
    if let Some(code) = configured_code.and_then(|raw| ascii_code(strip_inline_variant(raw).0, 2)) {
        return code;
    }
    let name = layout_name.trim();
    if name.is_empty() {
        return "??".to_owned();
    }
    let lower = name.to_ascii_lowercase();
    if let Some((_, code)) = BUILTIN_XKB_CODES
        .iter()
        .find(|(prefix, _)| lower.starts_with(prefix))
    {
        return (*code).to_owned();
    }
    ascii_code(name, 1).unwrap_or_else(|| "??".to_owned())
}

/// Splits an inline variant token such as `"us(intl)"` into `("us", Some("intl"))`.
fn strip_inline_variant(token: &str) -> (&str, Option<&str>) {
    let trimmed = token.trim();
    if let Some((base, rest)) = trimmed.split_once('(') {
        let variant = rest.trim_end_matches(')').trim();
        let variant_opt = (!variant.is_empty()).then_some(variant);
        (base.trim(), variant_opt)
    } else {
        (trimmed, None)
    }
}

fn ascii_code(input: &str, minimum: usize) -> Option<String> {
    let letters: String = input
        .chars()
        .filter(char::is_ascii_alphabetic)
        .take(3)
        .collect();
    (letters.len() >= minimum).then(|| letters.to_ascii_uppercase())
}

/// Normalizes a comma-separated list by trimming each entry and omitting empty entries.
fn normalize_csv_non_empty(raw: &str) -> String {
    raw.split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(",")
}

/// Normalizes paired comma-separated `layout` and positional `variant` strings together so
/// empty middle layout slots (e.g. `"us, , de"` paired with `", , nodeadkeys"`) drop both the
/// empty layout and its aligned variant slot, and excess trailing empty variants are trimmed.
fn normalize_layout_and_variant(layout: &str, variant: &str) -> (String, String) {
    let raw_layouts: Vec<&str> = layout.split(',').map(str::trim).collect();
    let raw_variants: Vec<&str> = variant.split(',').map(str::trim).collect();

    if raw_layouts.iter().all(|part| part.is_empty()) {
        return (String::new(), join_variants(raw_variants));
    }

    let mut kept_layouts = Vec::new();
    let mut kept_variants = Vec::new();
    for (idx, raw_layout) in raw_layouts.into_iter().enumerate() {
        if raw_layout.is_empty() {
            continue;
        }
        kept_layouts.push(raw_layout);
        kept_variants.push(raw_variants.get(idx).copied().unwrap_or(""));
    }

    (kept_layouts.join(","), join_variants(kept_variants))
}

fn join_variants(mut variants: Vec<&str>) -> String {
    while variants.last().is_some_and(|part| part.is_empty()) {
        variants.pop();
    }
    variants.join(",")
}

/// Normalizes a [`KeyboardConfig`] including aligned layout/variant normalization, option
/// trimming, and repeat delay/rate clamping.
fn normalize_keyboard_config(cfg: KeyboardConfig) -> KeyboardConfig {
    let mut normalized = cfg.normalized();
    let (layout, variant) = normalize_layout_and_variant(&normalized.layout, &normalized.variant);
    normalized.layout = layout;
    normalized.variant = variant;
    normalized.options = normalize_csv_non_empty(&normalized.options);
    normalized
}

/// Parses comma-separated `layout` and positional `variant` strings into [`XkbLayoutSlot`]s,
/// keeping variants aligned when empty layout entries are filtered out.
#[must_use]
pub fn parse_layout_slots(layout: &str, variant: &str) -> Vec<XkbLayoutSlot> {
    let raw_layouts: Vec<&str> = layout.split(',').map(str::trim).collect();
    let raw_variants: Vec<&str> = variant.split(',').map(str::trim).collect();

    raw_layouts
        .into_iter()
        .enumerate()
        .filter_map(|(idx, token)| {
            if token.is_empty() {
                return None;
            }
            let (base_code, inline_variant) = strip_inline_variant(token);
            let positional_variant = raw_variants.get(idx).copied().unwrap_or("");
            let resolved_variant = if !positional_variant.is_empty() {
                positional_variant
            } else {
                inline_variant.unwrap_or("")
            };
            Some(XkbLayoutSlot {
                code: base_code.to_owned(),
                variant: resolved_variant.to_owned(),
            })
        })
        .collect()
}

/// Compiles a read-only `xkb::Keymap` from `cfg` to extract real XKB layout names without
/// mutating a [`KeyboardHandle`].
fn compile_keymap_layout_names(cfg: &KeyboardConfig) -> Option<Vec<String>> {
    let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
    let options = (!cfg.options.is_empty()).then(|| cfg.options.clone());
    let keymap = xkb::Keymap::new_from_names(
        &context,
        &cfg.rules,
        &cfg.model,
        &cfg.layout,
        &cfg.variant,
        options,
        xkb::KEYMAP_COMPILE_NO_FLAGS,
    )?;
    let count = keymap.num_layouts();
    let names = (0..count)
        .map(|idx| keymap.layout_get_name(idx).to_owned())
        .collect();
    Some(names)
}

fn live_layout_entry(idx: usize, raw_name: &str, slot: Option<&XkbLayoutSlot>) -> XkbLayoutEntry {
    let code = slot.map(|s| s.code.clone()).unwrap_or_default();
    let variant = slot.map(|s| s.variant.clone()).unwrap_or_default();
    let trimmed_name = raw_name.trim();
    let name = if !trimmed_name.is_empty() {
        trimmed_name.to_owned()
    } else if !code.is_empty() {
        code.clone()
    } else {
        format!("Layout {idx}")
    };
    let configured_code = (!code.is_empty()).then_some(code.as_str());
    let short_code = short_code_for_xkb_layout(&name, configured_code);
    XkbLayoutEntry {
        index: u32::try_from(idx).unwrap_or(u32::MAX),
        code,
        variant,
        name,
        short_code,
    }
}

/// Builds a [`KeyboardLayoutSnapshot`] from live XKB layout names (if available), parsed slots,
/// active config, and requested active layout group index.
fn build_snapshot(
    cfg: &KeyboardConfig,
    slots: &[XkbLayoutSlot],
    keymap_names: &[String],
    requested_active: u32,
) -> KeyboardLayoutSnapshot {
    let entries: Vec<XkbLayoutEntry> = if !keymap_names.is_empty() {
        keymap_names
            .iter()
            .enumerate()
            .map(|(idx, name)| live_layout_entry(idx, name, slots.get(idx)))
            .collect()
    } else {
        slots
            .iter()
            .enumerate()
            .map(|(idx, slot)| {
                let configured_code = (!slot.code.is_empty()).then_some(slot.code.as_str());
                let short_code = short_code_for_xkb_layout(&slot.code, configured_code);
                XkbLayoutEntry {
                    index: u32::try_from(idx).unwrap_or(u32::MAX),
                    code: slot.code.clone(),
                    variant: slot.variant.clone(),
                    name: slot.code.clone(),
                    short_code,
                }
            })
            .collect()
    };

    let active_index = if usize::try_from(requested_active).is_ok_and(|idx| idx < entries.len()) {
        requested_active
    } else {
        0
    };
    let (active_name, active_short_code) = usize::try_from(active_index)
        .ok()
        .and_then(|idx| entries.get(idx))
        .map(|entry| (entry.name.clone(), entry.short_code.clone()))
        .unwrap_or_default();

    KeyboardLayoutSnapshot {
        active_index,
        active_name,
        active_short_code,
        layouts: entries,
        model: cfg.model.clone(),
        options: cfg.options.clone(),
        repeat_delay: cfg.repeat_delay,
        repeat_rate: cfg.repeat_rate,
    }
}

/// Runtime XKB layout engine, cached snapshot, and held-key tracker for VT modifier hygiene.
#[derive(Debug, Clone)]
pub struct XkbRuntimeState {
    config: KeyboardConfig,
    slots: Vec<XkbLayoutSlot>,
    snapshot: KeyboardLayoutSnapshot,
    pressed_keycodes: Vec<Keycode>,
}

impl Default for XkbRuntimeState {
    fn default() -> Self {
        Self::new(KeyboardConfig::default())
    }
}

impl XkbRuntimeState {
    /// Creates a new [`XkbRuntimeState`] from `cfg`, extracting real XKB layout descriptions from
    /// a compiled `xkb::Keymap` when available and falling back to parsed config slots otherwise.
    #[must_use]
    pub fn new(cfg: KeyboardConfig) -> Self {
        let config = normalize_keyboard_config(cfg);
        let slots = parse_layout_slots(&config.layout, &config.variant);
        let keymap_names = compile_keymap_layout_names(&config).unwrap_or_default();
        let snapshot = build_snapshot(&config, &slots, &keymap_names, 0);
        Self {
            config,
            slots,
            snapshot,
            pressed_keycodes: Vec::new(),
        }
    }

    /// Creates a new [`XkbRuntimeState`] synchronized with an existing Smithay [`KeyboardHandle`],
    /// preserving its active layout group, currently held keys, and real XKB layout names.
    #[must_use]
    pub fn from_keyboard_handle(
        keyboard: &KeyboardHandle<KylverState>,
        cfg: KeyboardConfig,
    ) -> Self {
        let config = normalize_keyboard_config(cfg);
        let slots = parse_layout_slots(&config.layout, &config.variant);
        let keymap_names = compile_keymap_layout_names(&config).unwrap_or_default();
        let active_group = keyboard.modifier_state().serialized.layout_effective;
        let snapshot = build_snapshot(&config, &slots, &keymap_names, active_group);

        let mut pressed_keycodes: Vec<Keycode> = keyboard.pressed_keys().into_iter().collect();
        pressed_keycodes.sort_by_key(|code| code.raw());
        pressed_keycodes.truncate(MAX_TRACKED_PRESSED_KEYS);

        Self {
            config,
            slots,
            snapshot,
            pressed_keycodes,
        }
    }

    /// Returns the currently active normalized [`KeyboardConfig`].
    #[must_use]
    pub const fn config(&self) -> &KeyboardConfig {
        &self.config
    }

    /// Returns the parsed `(code, variant)` layout slots from the active [`KeyboardConfig`].
    #[must_use]
    pub fn slots(&self) -> &[XkbLayoutSlot] {
        &self.slots
    }

    /// Returns the cached [`KeyboardLayoutSnapshot`] suitable for IPC and shell broadcasts.
    #[must_use]
    pub const fn snapshot(&self) -> &KeyboardLayoutSnapshot {
        &self.snapshot
    }

    /// Returns the currently tracked held hardware keycodes.
    #[must_use]
    pub fn pressed_keycodes(&self) -> &[Keycode] {
        &self.pressed_keycodes
    }

    /// Returns the number of available XKB layout groups in the cached snapshot.
    #[must_use]
    pub fn layout_count(&self) -> usize {
        self.snapshot.layouts.len()
    }

    /// Returns the currently active 0-based XKB layout group index.
    #[must_use]
    pub const fn active_layout_index(&self) -> u32 {
        self.snapshot.active_index
    }

    /// Re-reads layout names and the active layout index directly from Smithay's live XKB state
    /// and updates the cached [`KeyboardLayoutSnapshot`].
    pub fn sync_from_keyboard(
        &mut self,
        state: &mut KylverState,
        keyboard: &KeyboardHandle<KylverState>,
    ) -> KeyboardLayoutSnapshot {
        let (keymap_names, active_layout) = Self::read_live_xkb_layouts(state, keyboard);
        self.snapshot = build_snapshot(&self.config, &self.slots, &keymap_names, active_layout.0);
        self.snapshot.clone()
    }

    /// Live-reconfigures Smithay's [`KeyboardHandle`] with `cfg`, updating the XKB keymap and
    /// key repeat parameters (`wl_keyboard::keymap` and `wl_keyboard::repeat_info`), preserving
    /// the previous live active layout index when still in range (clamping to `0` otherwise).
    ///
    /// On XKB compilation failure, leaves the previous keymap, repeat parameters, and cached
    /// snapshot untouched.
    ///
    /// # Errors
    /// Returns an error if `xkbcommon` cannot compile a valid keymap from `cfg`.
    pub fn apply_keyboard_config(
        &mut self,
        state: &mut KylverState,
        keyboard: &KeyboardHandle<KylverState>,
        cfg: &KeyboardConfig,
    ) -> anyhow::Result<KeyboardLayoutSnapshot> {
        if state.core.is_locked() {
            state.sync_lock_keyboard_focus();
        }

        let normalized = normalize_keyboard_config(cfg.clone());
        let options = (!normalized.options.is_empty()).then(|| normalized.options.clone());
        let xkb_config = XkbConfig {
            rules: &normalized.rules,
            model: &normalized.model,
            layout: &normalized.layout,
            variant: &normalized.variant,
            options,
        };

        let (_, live_active) = Self::read_live_xkb_layouts(state, keyboard);
        let prev_active = live_active.0;
        keyboard.set_xkb_config(state, xkb_config).map_err(|err| {
            anyhow::anyhow!(
                "failed to compile XKB keymap (rules={:?}, model={:?}, layout={:?}, variant={:?}, options={:?}): {err}",
                normalized.rules,
                normalized.model,
                normalized.layout,
                normalized.variant,
                normalized.options,
            )
        })?;

        keyboard.change_repeat_info(normalized.repeat_rate, normalized.repeat_delay);

        let (keymap_names, target_index) = keyboard.with_xkb_state(state, |mut ctx| {
            let names = {
                let xkb = ctx.xkb().lock().unwrap_or_else(PoisonError::into_inner);
                xkb.layouts()
                    .map(|layout| xkb.layout_name(layout).to_owned())
                    .collect::<Vec<_>>()
            };
            let count = u32::try_from(names.len()).unwrap_or(0);
            let target = if prev_active < count { prev_active } else { 0 };
            ctx.set_layout(Layout(target));
            (names, target)
        });

        state.modifiers = keyboard.modifier_state();
        state.keyboard_locks = KeyboardLockState {
            caps_lock: state.modifiers.caps_lock,
            num_lock: state.modifiers.num_lock,
        };
        let _ = state.sync_led_state_from_keyboard();
        state
            .virtual_keyboards
            .on_physical_keymap_reconfigured(state.modifiers);

        let slots = parse_layout_slots(&normalized.layout, &normalized.variant);
        let snapshot = build_snapshot(&normalized, &slots, &keymap_names, target_index);
        self.config = normalized;
        self.slots = slots;
        self.snapshot = snapshot;

        debug!(
            active_index = self.snapshot.active_index,
            active_short_code = %self.snapshot.active_short_code,
            layouts = self.snapshot.layouts.len(),
            repeat_delay = self.snapshot.repeat_delay,
            repeat_rate = self.snapshot.repeat_rate,
            "applied runtime XKB keyboard configuration"
        );

        Ok(self.snapshot.clone())
    }

    /// Compiles and returns the canonical `XKB_KEYMAP_FORMAT_TEXT_V1` string and compiled
    /// [`xkb::Keymap`] for the active physical [`KeyboardConfig`], or `None` if `xkbcommon`
    /// cannot compile it.
    #[must_use]
    pub fn compile_physical_keymap(&self) -> Option<(String, xkb::Keymap)> {
        let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
        let options = (!self.config.options.is_empty()).then(|| self.config.options.clone());
        let keymap = xkb::Keymap::new_from_names(
            &context,
            &self.config.rules,
            &self.config.model,
            &self.config.layout,
            &self.config.variant,
            options,
            xkb::KEYMAP_COMPILE_NO_FLAGS,
        )?;
        let text = keymap.get_as_string(xkb::KEYMAP_FORMAT_TEXT_V1);
        Some((text, keymap))
    }

    /// Re-installs the configured physical XKB keymap onto `keyboard` and restores the active
    /// physical layout group (used when restoring from a custom `zwp_virtual_keyboard_v1` keymap).
    pub fn restore_physical_keymap(
        &self,
        state: &mut KylverState,
        keyboard: &KeyboardHandle<KylverState>,
    ) -> bool {
        let options = (!self.config.options.is_empty()).then(|| self.config.options.clone());
        let xkb_config = XkbConfig {
            rules: &self.config.rules,
            model: &self.config.model,
            layout: &self.config.layout,
            variant: &self.config.variant,
            options,
        };
        if keyboard.set_xkb_config(state, xkb_config).is_err() {
            return false;
        }
        let target_group = self.snapshot.active_index;
        keyboard.with_xkb_state(state, |mut ctx| {
            let count = {
                let xkb = ctx.xkb().lock().unwrap_or_else(PoisonError::into_inner);
                u32::try_from(xkb.layouts().count()).unwrap_or(0)
            };
            let clamped = if target_group < count {
                target_group
            } else {
                0
            };
            ctx.set_layout(Layout(clamped));
        });
        true
    }

    /// Cycles the active XKB layout group by `delta` (positive or negative, including extreme
    /// values such as `i32::MIN`), wrapping cleanly around the live layout count.
    ///
    /// When only 0 or 1 layouts are configured, stays safely at index `0`.
    pub fn cycle_layout(
        &mut self,
        state: &mut KylverState,
        keyboard: &KeyboardHandle<KylverState>,
        delta: i32,
    ) -> KeyboardLayoutSnapshot {
        if state.core.is_locked() {
            state.sync_lock_keyboard_focus();
        }
        let allow_focus_delivery = Self::allow_focus_delivery(state, keyboard);
        if state.virtual_keyboards.has_active_virtual_keymap() {
            state.virtual_keyboards.clear_active_virtual_keymap();
            if self.restore_physical_keymap(state, keyboard) {
                crate::virtual_keyboard::reconcile_modifiers_for_physical_layout(
                    state,
                    self.snapshot.active_index,
                    allow_focus_delivery,
                );
            }
        }

        let (keymap_names, next_index) = keyboard.with_xkb_state(state, |mut ctx| {
            let (names, current_index) = {
                let xkb = ctx.xkb().lock().unwrap_or_else(PoisonError::into_inner);
                let names = xkb
                    .layouts()
                    .map(|layout| xkb.layout_name(layout).to_owned())
                    .collect::<Vec<_>>();
                (names, xkb.active_layout().0)
            };
            let count = u32::try_from(names.len()).unwrap_or(0);
            let next = if count <= 1 {
                0
            } else {
                let count_i64 = i64::from(count);
                let wrapped = (i64::from(current_index) + i64::from(delta)).rem_euclid(count_i64);
                u32::try_from(wrapped).unwrap_or(0)
            };
            if count > 1 && next != current_index {
                ctx.set_layout(Layout(next));
            }
            (names, next)
        });

        state.modifiers = keyboard.modifier_state();
        state.keyboard_locks = KeyboardLockState {
            caps_lock: state.modifiers.caps_lock,
            num_lock: state.modifiers.num_lock,
        };
        let _ = state.sync_led_state_from_keyboard();
        if !state.virtual_keyboards.has_active_vk_modifiers() {
            state.virtual_keyboards.set_physical_mods(state.modifiers);
        } else {
            state
                .virtual_keyboards
                .set_physical_layout_group(next_index);
        }
        self.snapshot = build_snapshot(&self.config, &self.slots, &keymap_names, next_index);
        self.snapshot.clone()
    }

    /// Activates the 0-based XKB layout group `index`, validating that it is within the live
    /// keymap's layout count.
    ///
    /// # Errors
    /// Returns a human-readable error if `index` is out of range.
    pub fn set_layout_index(
        &mut self,
        state: &mut KylverState,
        keyboard: &KeyboardHandle<KylverState>,
        index: u32,
    ) -> Result<KeyboardLayoutSnapshot, String> {
        if state.core.is_locked() {
            state.sync_lock_keyboard_focus();
        }
        let allow_focus_delivery = Self::allow_focus_delivery(state, keyboard);
        if state.virtual_keyboards.has_active_virtual_keymap() {
            state.virtual_keyboards.clear_active_virtual_keymap();
            if self.restore_physical_keymap(state, keyboard) {
                crate::virtual_keyboard::reconcile_modifiers_for_physical_layout(
                    state,
                    self.snapshot.active_index,
                    allow_focus_delivery,
                );
            }
        }

        let result = keyboard.with_xkb_state(state, |mut ctx| {
            let names = {
                let xkb = ctx.xkb().lock().unwrap_or_else(PoisonError::into_inner);
                xkb.layouts()
                    .map(|layout| xkb.layout_name(layout).to_owned())
                    .collect::<Vec<_>>()
            };
            let count = u32::try_from(names.len()).unwrap_or(0);
            if index >= count {
                return Err(format!(
                    "keyboard layout index {index} out of range (available layouts: {count})"
                ));
            }
            ctx.set_layout(Layout(index));
            Ok(names)
        });

        let keymap_names = result?;
        state.modifiers = keyboard.modifier_state();
        state.keyboard_locks = KeyboardLockState {
            caps_lock: state.modifiers.caps_lock,
            num_lock: state.modifiers.num_lock,
        };
        let _ = state.sync_led_state_from_keyboard();
        if !state.virtual_keyboards.has_active_vk_modifiers() {
            state.virtual_keyboards.set_physical_mods(state.modifiers);
        } else {
            state.virtual_keyboards.set_physical_layout_group(index);
        }
        self.snapshot = build_snapshot(&self.config, &self.slots, &keymap_names, index);
        Ok(self.snapshot.clone())
    }

    /// Activates an XKB layout group matching `target`.
    ///
    /// Matching order on trimmed `target`:
    /// 1. Numeric 0-based index (e.g. `"0"`, `"1"`).
    /// 2. Case-insensitive configured layout code (e.g. `"de"`, `"us(intl)"`).
    /// 3. Case-insensitive indicator `short_code` (e.g. `"DE"`, `"EN"`).
    /// 4. Case-insensitive exact full layout `name`, or unambiguous prefix match against `name`.
    ///
    /// # Errors
    /// Returns a descriptive error if `target` is empty, out of range, ambiguous, or unmatched.
    pub fn set_layout_by_target(
        &mut self,
        state: &mut KylverState,
        keyboard: &KeyboardHandle<KylverState>,
        target: &str,
    ) -> Result<KeyboardLayoutSnapshot, String> {
        if self.snapshot.layouts.is_empty() {
            let _ = self.sync_from_keyboard(state, keyboard);
        }
        let resolved_index = self.resolve_layout_target(target)?;
        self.set_layout_index(state, keyboard, resolved_index)
    }

    /// Resolves a user-supplied `target` string to a 0-based layout index against the cached
    /// snapshot without mutating keyboard state.
    ///
    /// # Errors
    /// Returns a descriptive error if `target` is empty, out of range, ambiguous, or unmatched.
    pub fn resolve_layout_target(&self, target: &str) -> Result<u32, String> {
        let trimmed = target.trim();
        if trimmed.is_empty() {
            return Err("keyboard layout target must not be empty".to_owned());
        }

        let layouts = &self.snapshot.layouts;
        if layouts.is_empty() {
            return Err("no keyboard layouts are configured".to_owned());
        }

        if let Ok(index) = trimmed.parse::<u32>() {
            if usize::try_from(index).is_ok_and(|idx| idx < layouts.len()) {
                return Ok(index);
            }
            return Err(format!(
                "keyboard layout index {index} out of range (available layouts: {})",
                layouts.len()
            ));
        }

        let needle = trimmed.to_ascii_lowercase();

        if let Some(entry) = Self::exact_layout(layouts, &needle) {
            return Ok(entry.index);
        }
        Self::resolve_name_prefix(layouts, trimmed, &needle)
    }

    fn exact_layout<'a>(layouts: &'a [XkbLayoutEntry], needle: &str) -> Option<&'a XkbLayoutEntry> {
        // Configured codes (including variants) take precedence over indicators and full names.
        layouts
            .iter()
            .find(|entry| !entry.code.is_empty() && entry.code.eq_ignore_ascii_case(needle))
            .or_else(|| {
                let (code, variant) = strip_inline_variant(needle);
                let variant = variant?;
                layouts.iter().find(|entry| {
                    !entry.code.is_empty()
                        && entry.code.eq_ignore_ascii_case(code)
                        && entry.variant.eq_ignore_ascii_case(variant)
                })
            })
            .or_else(|| {
                layouts.iter().find(|entry| {
                    !entry.short_code.is_empty() && entry.short_code.eq_ignore_ascii_case(needle)
                })
            })
            .or_else(|| {
                layouts
                    .iter()
                    .find(|entry| entry.name.eq_ignore_ascii_case(needle))
            })
    }

    fn resolve_name_prefix(
        layouts: &[XkbLayoutEntry],
        trimmed: &str,
        needle: &str,
    ) -> Result<u32, String> {
        // Priority 4b: unambiguous case-insensitive prefix match against full layout name.
        let prefix_matches: Vec<&XkbLayoutEntry> = layouts
            .iter()
            .filter(|entry| entry.name.to_ascii_lowercase().starts_with(needle))
            .collect();
        match prefix_matches.as_slice() {
            [single] => return Ok(single.index),
            many if many.len() > 1 => {
                let matched_names = many
                    .iter()
                    .map(|entry| format!("{} ({})", entry.name, entry.index))
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(format!(
                    "ambiguous keyboard layout target `{trimmed}` matches: {matched_names}"
                ));
            }
            _ => {}
        }

        let available = layouts
            .iter()
            .map(|entry| {
                if entry.code.is_empty() {
                    format!("{}:{}", entry.index, entry.short_code)
                } else {
                    format!("{}:{} ({})", entry.index, entry.code, entry.short_code)
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        Err(format!(
            "unknown keyboard layout target `{trimmed}` (available: {available})"
        ))
    }

    /// Updates cached `active_index`, `active_name`, and `active_short_code` when XKB switches
    /// layout groups natively (for example via `grp:win_space_toggle`).
    ///
    /// Returns `true` if the cached active layout changed.
    pub fn sync_active_layout_from_xkb(&mut self, active_layout: Layout) -> bool {
        let Ok(idx) = usize::try_from(active_layout.0) else {
            return false;
        };
        let Some(entry) = self.snapshot.layouts.get(idx) else {
            return false;
        };
        let changed = self.snapshot.active_index != active_layout.0
            || self.snapshot.active_name != entry.name
            || self.snapshot.active_short_code != entry.short_code;
        if changed {
            self.snapshot.active_index = active_layout.0;
            self.snapshot.active_name = entry.name.clone();
            self.snapshot.active_short_code = entry.short_code.clone();
        }
        changed
    }

    /// Records a hardware key press or release transition in the bounded [`Self::pressed_keycodes`]
    /// list used for VT-switch modifier hygiene.
    pub fn record_key_transition(&mut self, code: Keycode, key_state: KeyState) {
        match key_state {
            KeyState::Pressed => {
                if !self.pressed_keycodes.contains(&code) {
                    if self.pressed_keycodes.len() >= MAX_TRACKED_PRESSED_KEYS {
                        self.pressed_keycodes.remove(0);
                    }
                    self.pressed_keycodes.push(code);
                }
            }
            KeyState::Released => {
                self.pressed_keycodes.retain(|&held| held != code);
            }
        }
    }

    /// Drains all held hardware keycodes before suspending input (`SessionEvent::PauseSession`),
    /// synthesizes `KeyState::Released` for every held key through `keyboard.input(...)`, clears
    /// any remaining depressed/latched modifier bits in Smithay's internal `xkb::State` (while
    /// preserving locked CapsLock/NumLock and the active XKB locked layout group), and syncs
    /// `state.modifiers` from the live keyboard state.
    ///
    /// While the session is locked, enforces exclusive lock-surface focus gating so pre-lock
    /// clients never receive synthetic key or modifier events.
    ///
    /// Returns the number of synthesized key-release events.
    pub fn reset_pressed_keys_for_pause(
        &mut self,
        state: &mut KylverState,
        keyboard: &KeyboardHandle<KylverState>,
        serial: Serial,
        time_ms: u32,
    ) -> usize {
        if state.core.is_locked() {
            state.sync_lock_keyboard_focus();
        }
        let allow_focus_delivery = Self::allow_focus_delivery(state, keyboard);

        let (keymap_names, live_layout) = Self::read_live_xkb_layouts(state, keyboard);
        let preserved_group = self.group_to_preserve(live_layout, keymap_names.len());
        let keys_to_release = self.take_held_keys(keyboard);

        let released_count = keys_to_release.len();
        for code in keys_to_release {
            let release_serial = SERIAL_COUNTER.next_serial();
            let _ = keyboard.input::<(), _>(
                state,
                code,
                KeyState::Released,
                release_serial,
                time_ms,
                |state, modifiers, _| {
                    Self::filter_release(state, modifiers, code, allow_focus_delivery)
                },
            );
        }
        state.clear_suppressed_keys();

        let forced_mod_clear = Self::clear_transient_modifiers(keyboard);
        Self::restore_layout_and_locks(state, keyboard, preserved_group);
        let needs_notification = forced_mod_clear && preserved_group == 0;
        if needs_notification && allow_focus_delivery {
            Self::send_modifiers(state, keyboard, serial);
        }

        if !keymap_names.is_empty() {
            self.snapshot =
                build_snapshot(&self.config, &self.slots, &keymap_names, preserved_group);
        } else {
            let _ = self.sync_active_layout_from_xkb(Layout(preserved_group));
        }

        released_count
    }

    /// Defensively verifies clean keyboard state on VT resume (`SessionEvent::ActivateSession`):
    /// clears any stray tracked keys, zeroes depressed/latched modifiers in Smithay's XKB state
    /// while preserving locked CapsLock/NumLock and the active XKB locked layout group, and
    /// broadcasts current modifiers to the focused surface when delivery is permitted.
    pub fn verify_clean_on_resume(
        &mut self,
        state: &mut KylverState,
        keyboard: &KeyboardHandle<KylverState>,
        serial: Serial,
        time_ms: u32,
    ) {
        if state.core.is_locked() {
            state.sync_lock_keyboard_focus();
        }
        let _ = self.reset_pressed_keys_for_pause(state, keyboard, serial, time_ms);

        if Self::allow_focus_delivery(state, keyboard) {
            Self::send_modifiers(state, keyboard, serial);
        }
    }

    fn filter_release(
        state: &mut KylverState,
        modifiers: &ModifiersState,
        code: Keycode,
        allow_focus_delivery: bool,
    ) -> FilterResult<()> {
        state.modifiers = *modifiers;
        let was_suppressed = state.take_suppressed_key(code);
        if allow_focus_delivery && !was_suppressed {
            FilterResult::Forward
        } else {
            FilterResult::Intercept(())
        }
    }

    fn group_to_preserve(&self, live: Layout, count: usize) -> u32 {
        let count = u32::try_from(count).unwrap_or(0);
        if live.0 < count {
            live.0
        } else if self.snapshot.active_index < count {
            self.snapshot.active_index
        } else {
            0
        }
    }

    fn take_held_keys(&mut self, keyboard: &KeyboardHandle<KylverState>) -> Vec<Keycode> {
        let mut keys_to_release = std::mem::take(&mut self.pressed_keycodes);
        let mut extra_keys: Vec<Keycode> = keyboard
            .pressed_keys()
            .into_iter()
            .filter(|code| !keys_to_release.contains(code))
            .collect();
        extra_keys.sort_by_key(|code| code.raw());
        keys_to_release.extend(extra_keys);
        keys_to_release
    }

    fn clear_transient_modifiers(keyboard: &KeyboardHandle<KylverState>) -> bool {
        let current_mods = keyboard.modifier_state();
        let forced_mod_clear = current_mods.serialized.depressed != 0
            || current_mods.serialized.latched != 0
            || Self::has_held_modifier(&current_mods);

        if forced_mod_clear {
            let _ = keyboard.set_modifier_state(ModifiersState {
                caps_lock: current_mods.caps_lock,
                num_lock: current_mods.num_lock,
                ..ModifiersState::default()
            });
        }
        forced_mod_clear
    }

    fn has_held_modifier(mods: &ModifiersState) -> bool {
        mods.ctrl
            || mods.alt
            || mods.shift
            || mods.logo
            || mods.iso_level3_shift
            || mods.iso_level5_shift
    }

    fn restore_layout_and_locks(
        state: &mut KylverState,
        keyboard: &KeyboardHandle<KylverState>,
        preserved_group: u32,
    ) {
        keyboard.with_xkb_state(state, |mut ctx| {
            ctx.set_layout(Layout(preserved_group));
        });

        state.modifiers = keyboard.modifier_state();
        state.virtual_keyboards.set_physical_mods(state.modifiers);
        state.keyboard_locks = KeyboardLockState {
            caps_lock: state.modifiers.caps_lock,
            num_lock: state.modifiers.num_lock,
        };
        let _ = state.sync_led_state_from_keyboard();
    }

    fn send_modifiers(
        state: &mut KylverState,
        keyboard: &KeyboardHandle<KylverState>,
        serial: Serial,
    ) {
        if let Some(focus) = keyboard.current_focus() {
            let seat = state.seat.clone();
            KeyboardTarget::modifiers(&focus, &seat, state, state.modifiers, serial);
        }
    }

    /// Returns `true` when synthetic key or modifier delivery to the currently focused surface is
    /// permitted (unlocked session, or focused exclusively on an active `ext-session-lock-v1`
    /// lock surface while locked).
    fn allow_focus_delivery(state: &KylverState, keyboard: &KeyboardHandle<KylverState>) -> bool {
        !state.core.is_locked()
            || matches!(keyboard.current_focus(), Some(FocusTarget::LockSurface(_)))
    }

    /// Reads live XKB layout names and the active layout index from Smithay's [`KeyboardHandle`].
    fn read_live_xkb_layouts(
        state: &mut KylverState,
        keyboard: &KeyboardHandle<KylverState>,
    ) -> (Vec<String>, Layout) {
        keyboard.with_xkb_state(state, |ctx| {
            let xkb = ctx.xkb().lock().unwrap_or_else(PoisonError::into_inner);
            let names = xkb
                .layouts()
                .map(|layout| xkb.layout_name(layout).to_owned())
                .collect::<Vec<_>>();
            let active = xkb.active_layout();
            (names, active)
        })
    }
}

#[cfg(test)]
mod tests {
    use kylver_core::{Action, Size};
    use kylver_tokens::{MAX_REPEAT_DELAY_MS, MAX_REPEAT_RATE, MIN_REPEAT_DELAY_MS};
    use smithay::{
        backend::input::{KeyState, Keycode},
        input::keyboard::{FilterResult, Layout, ModifiersState},
        reexports::wayland_server::Display,
        utils::{SERIAL_COUNTER, Serial},
    };
    use wayland_client::protocol::wl_keyboard;

    use super::*;

    mod focused_client;
    use focused_client::FocusedClient;

    /// Linux evdev keycode `KEY_Y` (21) + XKB offset (8).
    const XKB_KEY_Y: Keycode = Keycode::new(21 + 8);
    /// Linux evdev keycode `KEY_LEFTCTRL` (29) + XKB offset (8).
    const XKB_KEY_LEFTCTRL: Keycode = Keycode::new(29 + 8);
    /// Linux evdev keycode `KEY_LEFTALT` (56) + XKB offset (8).
    const XKB_KEY_LEFTALT: Keycode = Keycode::new(56 + 8);
    /// Linux evdev keycode `KEY_CAPSLOCK` (58) + XKB offset (8).
    const XKB_KEY_CAPSLOCK: Keycode = Keycode::new(58 + 8);
    /// Linux evdev keycode `KEY_F2` (60) + XKB offset (8).
    const XKB_KEY_F2: Keycode = Keycode::new(60 + 8);

    fn new_test_state() -> (Display<KylverState>, KylverState) {
        let display: Display<KylverState> = Display::new().expect("create Wayland display");
        let state = KylverState::new(
            display.handle(),
            "kylver-xkb-state-test".to_owned(),
            Size::new(1280, 720),
            false,
            None,
            None,
            None,
        )
        .expect("init KylverState");
        (display, state)
    }

    fn key_char_for_code(
        state: &mut KylverState,
        keyboard: &KeyboardHandle<KylverState>,
        code: Keycode,
    ) -> Option<char> {
        let mut produced = None;
        let _ = keyboard.input::<(), _>(
            state,
            code,
            KeyState::Pressed,
            SERIAL_COUNTER.next_serial(),
            1,
            |_, _, keysym_handle| {
                produced = keysym_handle.modified_sym().key_char();
                FilterResult::Intercept(())
            },
        );
        let _ = keyboard.input::<(), _>(
            state,
            code,
            KeyState::Released,
            SERIAL_COUNTER.next_serial(),
            2,
            |_, _, _| FilterResult::Intercept(()),
        );
        produced
    }

    #[test]
    fn short_code_prefers_explicit_configured_codes_and_strips_inline_variant() {
        for (name, configured, expected) in [
            ("English (US)", Some("us"), "US"),
            ("German", Some("de"), "DE"),
            ("Japanese", Some("jp"), "JP"),
            ("Portuguese (Brazil)", Some("br"), "BR"),
            (
                "English (US, intl., with dead keys)",
                Some("us(intl)"),
                "US",
            ),
            ("German (no dead keys)", Some(" de(nodeadkeys) "), "DE"),
            ("Arabic", Some("ara"), "ARA"),
        ] {
            assert_eq!(
                short_code_for_xkb_layout(name, configured),
                expected,
                "{name:?} ({configured:?})"
            );
        }
    }

    #[test]
    fn short_code_covers_all_42_builtin_prefixes_and_fallbacks() {
        assert_eq!(BUILTIN_XKB_CODES.len(), 42);
        for &(prefix, expected_code) in BUILTIN_XKB_CODES {
            let full_name = format!("{prefix} (Standard)");
            assert_eq!(
                short_code_for_xkb_layout(&full_name, None),
                expected_code,
                "prefix `{prefix}` should map to `{expected_code}`"
            );
        }

        for (name, configured, expected) in [
            ("English (US)", None, "EN"),
            ("German", None, "DE"),
            ("Latin American", None, "LA"),
            ("Japanese", None, "JP"),
            ("French (AZERTY)", None, "FR"),
            ("Swiss (German)", None, "CH"),
            ("Brazilian", None, "BR"),
            ("Esperanto", None, "ESP"),
            ("Ab", None, "AB"),
            ("Klingon", Some(""), "KLI"),
            ("Klingon", Some("(custom)"), "KLI"),
            ("", None, "??"),
            ("   ", Some("  "), "??"),
            ("日本語", None, "??"),
            ("12345", None, "??"),
        ] {
            assert_eq!(
                short_code_for_xkb_layout(name, configured),
                expected,
                "{name:?} ({configured:?})"
            );
        }
    }

    #[test]
    fn parse_layout_slots_handles_variants_and_inline_syntax() {
        let slots = parse_layout_slots("us, de, fr", ", nodeadkeys, ");
        assert_eq!(
            slots,
            vec![
                XkbLayoutSlot {
                    code: "us".to_owned(),
                    variant: String::new(),
                },
                XkbLayoutSlot {
                    code: "de".to_owned(),
                    variant: "nodeadkeys".to_owned(),
                },
                XkbLayoutSlot {
                    code: "fr".to_owned(),
                    variant: String::new(),
                },
            ]
        );

        let inline = parse_layout_slots("us(intl),de(nodeadkeys)", "");
        assert_eq!(
            inline,
            vec![
                XkbLayoutSlot {
                    code: "us".to_owned(),
                    variant: "intl".to_owned(),
                },
                XkbLayoutSlot {
                    code: "de".to_owned(),
                    variant: "nodeadkeys".to_owned(),
                },
            ]
        );
    }

    fn assert_active(snap: &KeyboardLayoutSnapshot, index: u32, short_code: &str) {
        assert_eq!(snap.active_index, index);
        assert_eq!(snap.active_short_code, short_code);
    }

    fn assert_y_translation(
        state: &mut KylverState,
        keyboard: &KeyboardHandle<KylverState>,
        expected: char,
    ) {
        assert_eq!(
            key_char_for_code(state, keyboard, XKB_KEY_Y),
            Some(expected)
        );
    }

    fn assert_initial_keymap(snap: &KeyboardLayoutSnapshot) {
        assert_active(snap, 0, "US");
        assert_eq!(snap.layouts.len(), 3);
        for (layout, code) in snap.layouts.iter().zip(["us", "de", "fr"]) {
            assert_eq!(layout.code, code);
        }
        assert_eq!(snap.repeat_delay, 300);
        assert_eq!(snap.repeat_rate, 45);
        assert_live_names(&snap.layouts);
    }

    fn assert_live_names(layouts: &[XkbLayoutEntry]) {
        assert!(
            layouts[0].name.to_ascii_lowercase().contains("english"),
            "expected real XKB layout name for us, got {:?}",
            layouts[0].name
        );
        assert!(
            layouts[1].name.to_ascii_lowercase().contains("german"),
            "expected real XKB layout name for de, got {:?}",
            layouts[1].name
        );
    }

    fn assert_runtime_layout(runtime: &XkbRuntimeState, index: u32, code: &str) {
        assert_eq!(runtime.active_layout_index(), index);
        assert_eq!(runtime.snapshot().active_short_code, code);
    }

    fn check_layout_targets(
        xkb_runtime: &mut XkbRuntimeState,
        state: &mut KylverState,
        keyboard: &KeyboardHandle<KylverState>,
    ) {
        // Set by numeric index, code, short code, full name, and unambiguous prefix.
        let snap = xkb_runtime
            .set_layout_by_target(state, keyboard, "2")
            .expect("set by numeric index");
        assert_eq!(snap.active_index, 2);

        let snap = xkb_runtime
            .set_layout_by_target(state, keyboard, " de ")
            .expect("set by layout code");
        assert_eq!(snap.active_index, 1);
        assert_y_translation(state, keyboard, 'z');

        let snap = xkb_runtime
            .set_layout_by_target(state, keyboard, "US")
            .expect("set by short code");
        assert_eq!(snap.active_index, 0);

        let french_name = snap.layouts[2].name.clone();
        let snap = xkb_runtime
            .set_layout_by_target(state, keyboard, &french_name.to_ascii_lowercase())
            .expect("set by full name");
        assert_eq!(snap.active_index, 2);

        let snap = xkb_runtime
            .set_layout_by_target(state, keyboard, "ger")
            .expect("set by unambiguous prefix");
        assert_eq!(snap.active_index, 1);

        // Error cases: out-of-range index, unknown target, empty target.
        assert!(xkb_runtime.set_layout_index(state, keyboard, 3).is_err());
        for target in ["99", "mars", "   "] {
            assert!(
                xkb_runtime
                    .set_layout_by_target(state, keyboard, target)
                    .is_err(),
                "{target:?}"
            );
        }
    }

    fn check_rejected_keymap(
        xkb_runtime: &mut XkbRuntimeState,
        state: &mut KylverState,
        keyboard: &KeyboardHandle<KylverState>,
    ) {
        // Invalid layout must error and leave the previous "us,de" keymap (at index 1) intact.
        let cfg_invalid = KeyboardConfig {
            layout: "definitely_nonexistent_kylver_layout_xyz".to_owned(),
            ..KeyboardConfig::default()
        };
        assert!(
            xkb_runtime
                .apply_keyboard_config(state, keyboard, &cfg_invalid)
                .is_err(),
            "invalid XKB layout must return Err"
        );
        assert_eq!(xkb_runtime.active_layout_index(), 1);
        assert_eq!(xkb_runtime.snapshot().layouts.len(), 2);
        assert_y_translation(state, keyboard, 'z');
    }

    fn german_runtime(
        state: &mut KylverState,
        keyboard: &KeyboardHandle<KylverState>,
    ) -> XkbRuntimeState {
        let mut xkb_runtime = XkbRuntimeState::new(KeyboardConfig::default());

        let cfg = KeyboardConfig {
            layout: "us,de".to_owned(),
            ..KeyboardConfig::default()
        };
        let _ = xkb_runtime
            .apply_keyboard_config(state, keyboard, &cfg)
            .expect("apply us,de");
        let _ = xkb_runtime
            .set_layout_index(state, keyboard, 1)
            .expect("activate de at group 1");
        xkb_runtime
    }

    fn assert_no_held_keys(xkb_runtime: &XkbRuntimeState, keyboard: &KeyboardHandle<KylverState>) {
        assert!(xkb_runtime.pressed_keycodes().is_empty());
        assert!(keyboard.pressed_keys().is_empty());
    }

    fn assert_ctrl_alt_released(mods: &ModifiersState) {
        assert!(!mods.ctrl);
        assert!(!mods.alt);
    }

    fn assert_no_latched_or_depressed(mods: &ModifiersState) {
        assert_eq!(mods.serialized.depressed, 0);
        assert_eq!(mods.serialized.latched, 0);
    }

    fn assert_pause_modifiers(mods: &ModifiersState) {
        assert_ctrl_alt_released(mods);
        assert!(!mods.shift);
        assert!(!mods.logo);
        assert_eq!((mods.caps_lock, mods.num_lock), (false, false));
        assert!(!mods.iso_level3_shift);
        assert_no_latched_or_depressed(mods);
        assert_eq!(mods.serialized.layout_effective, 1);
    }

    fn assert_caps_lock_preserved(
        mods: &ModifiersState,
        keyboard_mods: &ModifiersState,
        locked_mask: u32,
    ) {
        assert!(mods.caps_lock);
        assert!(keyboard_mods.caps_lock);
        assert_eq!(
            (mods.serialized.locked, keyboard_mods.serialized.locked),
            (locked_mask, locked_mask)
        );
        assert_eq!(mods.serialized.layout_effective, 1);
        assert_eq!(mods, keyboard_mods);
    }

    fn assert_shift_ctrl_released(mods: &ModifiersState) {
        assert!(!mods.shift);
        assert!(!mods.ctrl);
    }

    fn hold_vt_chord(
        xkb_runtime: &mut XkbRuntimeState,
        state: &mut KylverState,
        keyboard: &KeyboardHandle<KylverState>,
    ) {
        // Simulate holding Ctrl + Alt + F2 for VT switch.
        for (idx, keycode) in [XKB_KEY_LEFTCTRL, XKB_KEY_LEFTALT, XKB_KEY_F2]
            .into_iter()
            .enumerate()
        {
            let time = u32::try_from(idx + 1).expect("small time");
            xkb_runtime.record_key_transition(keycode, KeyState::Pressed);
            let _ = keyboard.input::<(), _>(
                state,
                keycode,
                KeyState::Pressed,
                SERIAL_COUNTER.next_serial(),
                time,
                |state, modifiers, _| {
                    state.modifiers = *modifiers;
                    FilterResult::Forward
                },
            );
        }
    }

    fn assert_vt_modifiers_held(mods: &ModifiersState) {
        assert!(mods.ctrl, "Ctrl must be depressed before pause");
        assert!(mods.alt, "Alt must be depressed before pause");
    }

    fn toggle_caps_lock(
        xkb_runtime: &mut XkbRuntimeState,
        state: &mut KylverState,
        keyboard: &KeyboardHandle<KylverState>,
    ) {
        // Toggle CapsLock ON via real key press + release.
        for (key_state, time) in [(KeyState::Pressed, 10), (KeyState::Released, 11)] {
            xkb_runtime.record_key_transition(XKB_KEY_CAPSLOCK, key_state);
            let _ = keyboard.input::<(), _>(
                state,
                XKB_KEY_CAPSLOCK,
                key_state,
                SERIAL_COUNTER.next_serial(),
                time,
                |state, modifiers, _| {
                    state.modifiers = *modifiers;
                    FilterResult::Forward
                },
            );
        }
    }

    #[test]
    fn multi_layout_cycling_target_resolution_and_real_xkb_keysym_translation() {
        let (_display, mut state) = new_test_state();
        let keyboard = state.keyboard.clone();
        let mut xkb_runtime =
            XkbRuntimeState::from_keyboard_handle(&keyboard, KeyboardConfig::default());

        let cfg = KeyboardConfig {
            layout: "us,de,fr".to_owned(),
            repeat_delay: 300,
            repeat_rate: 45,
            ..KeyboardConfig::default()
        };
        let snap = xkb_runtime
            .apply_keyboard_config(&mut state, &keyboard, &cfg)
            .expect("apply us,de,fr keymap");

        assert_initial_keymap(&snap);

        // Real xkbcommon keysym check: KEY_Y -> 'y' on US (index 0).
        assert_y_translation(&mut state, &keyboard, 'y');

        // Forward cycle (+1) -> DE (index 1), KEY_Y -> 'z' on QWERTZ!
        let snap = xkb_runtime.cycle_layout(&mut state, &keyboard, 1);
        assert_active(&snap, 1, "DE");
        assert_y_translation(&mut state, &keyboard, 'z');

        // Forward cycle (+1) -> FR (index 2), wrap (+1) -> US (index 0).
        let snap = xkb_runtime.cycle_layout(&mut state, &keyboard, 1);
        assert_active(&snap, 2, "FR");

        let snap = xkb_runtime.cycle_layout(&mut state, &keyboard, 1);
        assert_active(&snap, 0, "US");
        assert_y_translation(&mut state, &keyboard, 'y');

        // Negative wrap (-1) from 0 -> FR (index 2).
        let snap = xkb_runtime.cycle_layout(&mut state, &keyboard, -1);
        assert_active(&snap, 2, "FR");

        // Large positive & negative deltas including i32::MIN must not overflow.
        let snap = xkb_runtime.cycle_layout(&mut state, &keyboard, 100);
        assert_eq!(snap.active_index, 0); // (2 + 100) % 3 = 0

        let snap = xkb_runtime.cycle_layout(&mut state, &keyboard, -101);
        assert_eq!(snap.active_index, 1); // (0 - 101).rem_euclid(3) = 1

        let expected_after_min =
            u32::try_from((1_i64 + i64::from(i32::MIN)).rem_euclid(3)).expect("valid layout index");
        let snap = xkb_runtime.cycle_layout(&mut state, &keyboard, i32::MIN);
        assert_eq!(snap.active_index, expected_after_min);

        check_layout_targets(&mut xkb_runtime, &mut state, &keyboard);

        // Native XKB group sync helper (e.g. grp:win_space_toggle).
        assert!(xkb_runtime.sync_active_layout_from_xkb(Layout(2)));
        assert_runtime_layout(&xkb_runtime, 2, "FR");
        assert!(!xkb_runtime.sync_active_layout_from_xkb(Layout(2)));
        assert!(!xkb_runtime.sync_active_layout_from_xkb(Layout(99)));
    }

    #[test]
    fn apply_keyboard_config_preserves_or_clamps_index_and_handles_invalid_keymap() {
        let (_display, mut state) = new_test_state();
        let keyboard = state.keyboard.clone();
        let mut xkb_runtime = XkbRuntimeState::new(KeyboardConfig::default());

        // Start with 3 layouts and select index 1 ("de").
        let cfg_three = KeyboardConfig {
            layout: "us,de,fr".to_owned(),
            repeat_delay: 99_999,
            repeat_rate: 99_999,
            ..KeyboardConfig::default()
        };
        let snap = xkb_runtime
            .apply_keyboard_config(&mut state, &keyboard, &cfg_three)
            .expect("apply 3 layouts");
        assert_eq!(snap.repeat_delay, MAX_REPEAT_DELAY_MS);
        assert_eq!(snap.repeat_rate, MAX_REPEAT_RATE);

        let _ = xkb_runtime
            .set_layout_index(&mut state, &keyboard, 1)
            .expect("select index 1");
        assert_y_translation(&mut state, &keyboard, 'z');

        // Reconfigure to 2 layouts ("us,de"): index 1 is still in range and must be preserved!
        let cfg_two = KeyboardConfig {
            layout: "us,de".to_owned(),
            repeat_delay: 10,
            repeat_rate: 30,
            ..KeyboardConfig::default()
        };
        let snap = xkb_runtime
            .apply_keyboard_config(&mut state, &keyboard, &cfg_two)
            .expect("apply 2 layouts");
        assert_active(&snap, 1, "DE");
        assert_eq!(snap.repeat_delay, MIN_REPEAT_DELAY_MS);
        assert_y_translation(&mut state, &keyboard, 'z');

        check_rejected_keymap(&mut xkb_runtime, &mut state, &keyboard);

        // Shrink to 1 layout ("us"): previous index 1 is out of range and must clamp to 0.
        let cfg_one = KeyboardConfig {
            layout: "us".to_owned(),
            ..KeyboardConfig::default()
        };
        let snap = xkb_runtime
            .apply_keyboard_config(&mut state, &keyboard, &cfg_one)
            .expect("apply 1 layout");
        assert_active(&snap, 0, "US");
        assert_y_translation(&mut state, &keyboard, 'y');

        // Cycling on a single layout is a safe no-op at index 0.
        for delta in [1, -1] {
            assert_eq!(
                xkb_runtime
                    .cycle_layout(&mut state, &keyboard, delta)
                    .active_index,
                0
            );
        }
    }

    #[test]
    fn vt_switch_ctrl_alt_f2_pause_and_resume_clears_modifiers_and_preserves_layout_group() {
        let (_display, mut state) = new_test_state();
        let keyboard = state.keyboard.clone();
        let mut xkb_runtime = german_runtime(&mut state, &keyboard);

        hold_vt_chord(&mut xkb_runtime, &mut state, &keyboard);

        assert_vt_modifiers_held(&state.modifiers);
        assert_eq!(xkb_runtime.pressed_keycodes().len(), 3);
        assert_eq!(state.modifiers.serialized.layout_effective, 1);

        // PauseSession hygiene: synthesize releases, zero depressed/latched modifiers, keep DE.
        let released = xkb_runtime.reset_pressed_keys_for_pause(
            &mut state,
            &keyboard,
            SERIAL_COUNTER.next_serial(),
            100,
        );
        assert_eq!(released, 3);
        assert_no_held_keys(&xkb_runtime, &keyboard);
        assert_pause_modifiers(&state.modifiers);
        assert_runtime_layout(&xkb_runtime, 1, "DE");

        // Confirm XKB state itself preserved German layout (KEY_Y -> 'z').
        assert_y_translation(&mut state, &keyboard, 'z');

        // ActivateSession resume verification keeps state clean and preserves group 1.
        xkb_runtime.verify_clean_on_resume(
            &mut state,
            &keyboard,
            SERIAL_COUNTER.next_serial(),
            200,
        );
        assert!(xkb_runtime.pressed_keycodes().is_empty());
        assert_ctrl_alt_released(&state.modifiers);
        assert_eq!(state.modifiers.serialized.layout_effective, 1);
        assert_y_translation(&mut state, &keyboard, 'z');
    }

    #[test]
    fn pressed_keycodes_deduplicates_and_enforces_upper_bound() {
        let mut xkb_runtime = XkbRuntimeState::new(KeyboardConfig::default());

        // Duplicate presses must not grow the vec.
        xkb_runtime.record_key_transition(Keycode::new(30), KeyState::Pressed);
        xkb_runtime.record_key_transition(Keycode::new(30), KeyState::Pressed);
        assert_eq!(xkb_runtime.pressed_keycodes().len(), 1);

        // Release removes the keycode cleanly.
        xkb_runtime.record_key_transition(Keycode::new(30), KeyState::Released);
        assert!(xkb_runtime.pressed_keycodes().is_empty());

        // Pushing more than MAX_TRACKED_PRESSED_KEYS caps length safely while keeping newest keys.
        let total = u32::try_from(MAX_TRACKED_PRESSED_KEYS + 16).expect("small constant");
        for raw in 10..(10 + total) {
            xkb_runtime.record_key_transition(Keycode::new(raw), KeyState::Pressed);
        }
        assert_eq!(
            xkb_runtime.pressed_keycodes().len(),
            MAX_TRACKED_PRESSED_KEYS
        );
        assert_eq!(
            xkb_runtime.pressed_keycodes().last().copied(),
            Some(Keycode::new(10 + total - 1))
        );
    }

    #[test]
    fn verify_clean_on_resume_broadcasts_clean_modifiers_to_focused_wayland_client() {
        let (mut session, mut state) = FocusedClient::for_resume();
        let keyboard = state.keyboard.clone();
        assert!(
            keyboard.current_focus().is_some(),
            "new toplevel must receive keyboard focus"
        );

        let mut xkb_runtime =
            XkbRuntimeState::from_keyboard_handle(&keyboard, KeyboardConfig::default());
        let cfg = KeyboardConfig {
            layout: "us,de".to_owned(),
            ..KeyboardConfig::default()
        };
        let _ = xkb_runtime
            .apply_keyboard_config(&mut state, &keyboard, &cfg)
            .expect("apply us,de");
        let _ = xkb_runtime
            .set_layout_index(&mut state, &keyboard, 1)
            .expect("select de");
        session.pump(&mut state);

        let before_events = session.client.modifiers_events;
        xkb_runtime.verify_clean_on_resume(&mut state, &keyboard, Serial::from(42), 500);
        session.pump(&mut state);

        assert!(
            session.client.modifiers_events > before_events,
            "verify_clean_on_resume must sync wl_keyboard::modifiers to focused client"
        );
        assert_eq!(
            session.client.last_modifiers,
            Some((0, 0, 0, 1)),
            "focused client must receive zero depressed/latched mods and preserved group 1"
        );
    }

    #[test]
    fn ambiguous_prefix_target_errors_and_specific_targets_disambiguate() {
        let (_display, mut state) = new_test_state();
        let keyboard = state.keyboard.clone();
        let mut xkb_runtime = XkbRuntimeState::new(KeyboardConfig::default());

        let cfg = KeyboardConfig {
            layout: "us,gb".to_owned(),
            ..KeyboardConfig::default()
        };
        let snap = xkb_runtime
            .apply_keyboard_config(&mut state, &keyboard, &cfg)
            .expect("apply us,gb");
        assert_eq!(snap.layouts.len(), 2);

        // Both layouts begin with "English", so prefix "english" must report ambiguity.
        let err = xkb_runtime
            .set_layout_by_target(&mut state, &keyboard, "english")
            .expect_err("ambiguous prefix must error");
        assert!(
            err.contains("ambiguous"),
            "expected ambiguity error message, got: {err}"
        );

        // Exact code and exact full name disambiguate cleanly.
        let snap = xkb_runtime
            .set_layout_by_target(&mut state, &keyboard, "GB")
            .expect("select gb by short code");
        assert_eq!(snap.active_index, 1);

        let us_full_name = snap.layouts[0].name.clone();
        let snap = xkb_runtime
            .set_layout_by_target(&mut state, &keyboard, &us_full_name)
            .expect("select us by full name");
        assert_eq!(snap.active_index, 0);
    }

    #[test]
    fn from_keyboard_handle_preserves_active_group_and_supports_empty_layout_default() {
        let (_display, mut state) = new_test_state();
        let keyboard = state.keyboard.clone();

        // Configure us,de and activate group 1 with a held key on the live KeyboardHandle.
        let cfg = KeyboardConfig {
            layout: "us,de".to_owned(),
            ..KeyboardConfig::default()
        };
        let mut setup = XkbRuntimeState::new(KeyboardConfig::default());
        let _ = setup
            .apply_keyboard_config(&mut state, &keyboard, &cfg)
            .expect("apply us,de");
        let _ = setup
            .set_layout_index(&mut state, &keyboard, 1)
            .expect("activate group 1");
        let _ = keyboard.input::<(), _>(
            &mut state,
            XKB_KEY_LEFTCTRL,
            KeyState::Pressed,
            SERIAL_COUNTER.next_serial(),
            10,
            |_, _, _| FilterResult::Intercept(()),
        );

        let attached = XkbRuntimeState::from_keyboard_handle(&keyboard, cfg);
        assert_eq!(attached.active_layout_index(), 1);
        assert_eq!(attached.snapshot().active_short_code, "DE");
        assert_eq!(attached.pressed_keycodes(), &[XKB_KEY_LEFTCTRL]);

        // Empty layout string falls back to xkbcommon default layout with BUILTIN_XKB_CODES short code.
        let default_cfg = KeyboardConfig {
            layout: String::new(),
            ..KeyboardConfig::default()
        };
        let empty_runtime = XkbRuntimeState::new(default_cfg);
        assert!(!empty_runtime.snapshot().layouts.is_empty());
        assert_eq!(empty_runtime.active_layout_index(), 0);
        assert!(!empty_runtime.snapshot().active_short_code.is_empty());
    }

    #[test]
    fn pause_reset_clears_stuck_internal_xkb_modifiers_without_pressed_keys_and_preserves_group() {
        let (_display, mut state) = new_test_state();
        let keyboard = state.keyboard.clone();
        let mut xkb_runtime = german_runtime(&mut state, &keyboard);

        // Inject stuck Shift + Ctrl directly into Smithay's internal xkb::State with ZERO
        // tracked pressed keys, then restore group 1 so both Shift/Ctrl and group 1 are live.
        let _ = keyboard.set_modifier_state(ModifiersState {
            shift: true,
            ctrl: true,
            ..ModifiersState::default()
        });
        keyboard.with_xkb_state(&mut state, |mut ctx| ctx.set_layout(Layout(1)));
        state.modifiers = keyboard.modifier_state();

        assert_no_held_keys(&xkb_runtime, &keyboard);
        assert!(keyboard.modifier_state().shift);
        assert!(keyboard.modifier_state().ctrl);
        assert_eq!(keyboard.modifier_state().serialized.layout_effective, 1);
        // Before pause reset, stuck Shift turns German KEY_Y ('z') into uppercase 'Z'.
        assert_y_translation(&mut state, &keyboard, 'Z');

        let released = xkb_runtime.reset_pressed_keys_for_pause(
            &mut state,
            &keyboard,
            SERIAL_COUNTER.next_serial(),
            300,
        );
        assert_eq!(released, 0);

        let kbd_mods = keyboard.modifier_state();
        assert_shift_ctrl_released(&state.modifiers);
        assert_shift_ctrl_released(&kbd_mods);
        assert_no_latched_or_depressed(&state.modifiers);
        assert_no_latched_or_depressed(&kbd_mods);
        assert_eq!(state.modifiers.serialized.layout_effective, 1);
        assert_eq!(kbd_mods.serialized.layout_effective, 1);
        assert_eq!(state.modifiers, kbd_mods);

        // Subsequent key translation must no longer be shifted AND must stay on German ('z').
        assert_y_translation(&mut state, &keyboard, 'z');
    }

    #[test]
    fn pause_and_resume_preserve_caps_lock_consistency_across_state_and_smithay() {
        let (_display, mut state) = new_test_state();
        let keyboard = state.keyboard.clone();
        let mut xkb_runtime = german_runtime(&mut state, &keyboard);

        toggle_caps_lock(&mut xkb_runtime, &mut state, &keyboard);

        assert!(state.modifiers.caps_lock);
        assert_ne!(state.modifiers.serialized.locked, 0);
        let locked_mask_before = state.modifiers.serialized.locked;

        // Also hold Ctrl+Alt and inject a lingering Alt modifier to exercise both paths.
        for (idx, code) in [XKB_KEY_LEFTCTRL, XKB_KEY_LEFTALT].into_iter().enumerate() {
            xkb_runtime.record_key_transition(code, KeyState::Pressed);
            let _ = keyboard.input::<(), _>(
                &mut state,
                code,
                KeyState::Pressed,
                SERIAL_COUNTER.next_serial(),
                u32::try_from(20 + idx).expect("small time"),
                |state, modifiers, _| {
                    state.modifiers = *modifiers;
                    FilterResult::Forward
                },
            );
        }

        let released = xkb_runtime.reset_pressed_keys_for_pause(
            &mut state,
            &keyboard,
            SERIAL_COUNTER.next_serial(),
            100,
        );
        assert_eq!(released, 2);

        let kbd_mods = keyboard.modifier_state();
        assert_ctrl_alt_released(&state.modifiers);
        assert_caps_lock_preserved(&state.modifiers, &kbd_mods, locked_mask_before);

        // Also test CapsLock preservation when forced_mod_clear fires with empty pressed keys.
        let _ = keyboard.set_modifier_state(ModifiersState {
            ctrl: true,
            caps_lock: true,
            ..ModifiersState::default()
        });
        keyboard.with_xkb_state(&mut state, |mut ctx| ctx.set_layout(Layout(1)));

        xkb_runtime.verify_clean_on_resume(
            &mut state,
            &keyboard,
            SERIAL_COUNTER.next_serial(),
            200,
        );
        let kbd_mods_after = keyboard.modifier_state();
        assert!(!state.modifiers.ctrl);
        assert_caps_lock_preserved(&state.modifiers, &kbd_mods_after, locked_mask_before);
    }

    #[test]
    fn verify_clean_on_resume_leaks_zero_key_or_modifier_events_to_prelock_client_when_locked() {
        let (mut session, mut state) = FocusedClient::for_resume();
        let keyboard = state.keyboard.clone();
        assert!(keyboard.current_focus().is_some());

        let mut xkb_runtime =
            XkbRuntimeState::from_keyboard_handle(&keyboard, KeyboardConfig::default());
        let cfg = KeyboardConfig {
            layout: "us,de".to_owned(),
            ..KeyboardConfig::default()
        };
        let _ = xkb_runtime
            .apply_keyboard_config(&mut state, &keyboard, &cfg)
            .expect("apply us,de");

        // Hold a key and lock the session (with no lock surface yet).
        xkb_runtime.record_key_transition(XKB_KEY_LEFTCTRL, KeyState::Pressed);
        let _ = keyboard.input::<(), _>(
            &mut state,
            XKB_KEY_LEFTCTRL,
            KeyState::Pressed,
            SERIAL_COUNTER.next_serial(),
            10,
            |state, modifiers, _| {
                state.modifiers = *modifiers;
                FilterResult::Forward
            },
        );
        state.dispatch(Action::LockSession);
        assert!(state.core.is_locked());
        session.pump(&mut state);

        // Snapshot counts AFTER locking so any events from verify_clean_on_resume are isolated.
        let key_events_before = session.client.key_count;
        let mod_events_before = session.client.modifiers_events;

        // Also inject a stuck modifier on group 0 to test forced_mod_clear + resume broadcast path.
        let _ = keyboard.set_modifier_state(ModifiersState {
            alt: true,
            ..ModifiersState::default()
        });
        xkb_runtime.verify_clean_on_resume(&mut state, &keyboard, Serial::from(77), 600);
        session.pump(&mut state);

        assert_eq!(
            session.client.key_count, key_events_before,
            "locked verify_clean_on_resume must deliver ZERO wl_keyboard::key events to pre-lock client"
        );
        assert_eq!(
            session.client.modifiers_events, mod_events_before,
            "locked verify_clean_on_resume must deliver ZERO wl_keyboard::modifiers events to pre-lock client"
        );
        assert_ctrl_alt_released(&state.modifiers);
        assert!(xkb_runtime.pressed_keycodes().is_empty());
    }

    #[test]
    fn empty_middle_layout_slot_keeps_positional_variants_strictly_aligned() {
        let slots = parse_layout_slots("us, , de, ", ", , nodeadkeys, ");
        assert_eq!(
            slots,
            vec![
                XkbLayoutSlot {
                    code: "us".to_owned(),
                    variant: String::new(),
                },
                XkbLayoutSlot {
                    code: "de".to_owned(),
                    variant: "nodeadkeys".to_owned(),
                },
            ]
        );

        let cfg = normalize_keyboard_config(KeyboardConfig {
            layout: "us, , de, ".to_owned(),
            variant: ", , nodeadkeys, ".to_owned(),
            ..KeyboardConfig::default()
        });
        assert_eq!(cfg.layout, "us,de");
        assert_eq!(cfg.variant, ",nodeadkeys");

        let trimmed_trailing = normalize_keyboard_config(KeyboardConfig {
            layout: "us, de".to_owned(),
            variant: "intl, , ".to_owned(),
            ..KeyboardConfig::default()
        });
        assert_eq!(trimmed_trailing.layout, "us,de");
        assert_eq!(trimmed_trailing.variant, "intl");
    }

    #[test]
    fn apply_keyboard_config_preserves_live_native_xkb_group_even_when_snapshot_stale() {
        let (_display, mut state) = new_test_state();
        let keyboard = state.keyboard.clone();
        let mut xkb_runtime = XkbRuntimeState::new(KeyboardConfig::default());

        let cfg = KeyboardConfig {
            layout: "us,de".to_owned(),
            ..KeyboardConfig::default()
        };
        let _ = xkb_runtime
            .apply_keyboard_config(&mut state, &keyboard, &cfg)
            .expect("apply us,de");
        assert_eq!(xkb_runtime.active_layout_index(), 0);

        // Simulate a native XKB group toggle (e.g. grp:win_space_toggle) directly in Smithay
        // without updating xkb_runtime.snapshot first.
        keyboard.with_xkb_state(&mut state, |mut ctx| ctx.set_layout(Layout(1)));
        assert_eq!(xkb_runtime.active_layout_index(), 0);

        // Reloading config must read live XKB active group (1) instead of stale cached 0.
        let reloaded = KeyboardConfig {
            layout: "us,de,fr".to_owned(),
            repeat_rate: 40,
            ..KeyboardConfig::default()
        };
        let snap = xkb_runtime
            .apply_keyboard_config(&mut state, &keyboard, &reloaded)
            .expect("reload us,de,fr");
        assert_active(&snap, 1, "DE");
        assert_y_translation(&mut state, &keyboard, 'z');
    }

    #[test]
    fn pause_session_does_not_leak_suppressed_vt_switch_key_release_to_client() {
        const EV_LEFTCTRL: u32 = 29;
        const EV_LEFTALT: u32 = 56;
        const EV_F2: u32 = 60;

        let (mut session, mut state) = FocusedClient::for_pause();
        assert!(state.keyboard.current_focus().is_some());
        session.client.key_events.clear();

        // Trigger Ctrl+Alt+F2 VT switch: Ctrl and Alt are forwarded, F2 is intercepted.
        state.handle_key_event(Keycode::new(EV_LEFTCTRL + 8), KeyState::Pressed, 100);
        state.handle_key_event(Keycode::new(EV_LEFTALT + 8), KeyState::Pressed, 101);
        state.handle_key_event(Keycode::new(EV_F2 + 8), KeyState::Pressed, 102);
        assert_eq!(state.take_pending_vt_switch(), Some(2));

        // Session pause synthesizes releases for all held keys.
        state.reset_input_state_for_session_pause();
        session.pump(&mut state);

        assert!(
            session
                .client
                .key_events
                .contains(&(EV_LEFTCTRL, wl_keyboard::KeyState::Released)),
            "Ctrl synthetic release must be forwarded on session pause: {:?}",
            session.client.key_events
        );
        assert!(
            session
                .client
                .key_events
                .contains(&(EV_LEFTALT, wl_keyboard::KeyState::Released)),
            "Alt synthetic release must be forwarded on session pause: {:?}",
            session.client.key_events
        );
        assert!(
            session.client.key_events.iter().all(|&(k, _)| k != EV_F2),
            "suppressed VT-switch key F2 must NEVER leak press or release on session pause: {:?}",
            session.client.key_events
        );
    }

    #[test]
    fn grp_win_space_toggle_and_mod_space_launcher_both_fire_on_press_release() {
        const EV_LEFTMETA: u32 = 125;
        const EV_SPACE: u32 = 57;

        let (mut session, mut state) = FocusedClient::for_pause();
        session.client.key_events.clear();
        state
            .update_input_override(|cfg| {
                let kb = cfg.keyboard.get_or_insert_with(Default::default);
                kb.layout = Some("us,de".to_owned());
                kb.variant = Some(",".to_owned());
                kb.options = Some("grp:win_space_toggle".to_owned());
            })
            .expect("apply two-layout win_space config");
        assert_eq!(state.xkb_runtime.active_layout_index(), 0);

        state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Pressed, 10);
        state.handle_key_event(Keycode::new(EV_SPACE + 8), KeyState::Pressed, 11);
        state.handle_key_event(Keycode::new(EV_SPACE + 8), KeyState::Released, 12);
        state.handle_key_event(Keycode::new(EV_LEFTMETA + 8), KeyState::Released, 13);
        session.pump(&mut state);

        // XKB evaluates grp:win_space_toggle inside keyboard.input() alongside workflow keybind
        // interception, so Space is consumed from the client AND the XKB group switches.
        let space_sent_to_client = session
            .client
            .key_events
            .iter()
            .any(|&(k, _)| k == EV_SPACE);
        let layout_after = state.xkb_runtime.active_layout_index();
        let ctx = kylver_luau::WorkflowContext {
            terminal: "foot".to_owned(),
            focused_id: None,
            window_count: 0,
            master_ratio: 0.55,
            focused_floating: false,
            active_layout: "kylver.master".to_owned(),
            overview_active: false,
        };
        let launcher_bound = state
            .workflow_registry
            .dispatch_key(
                &kylver_core::KeyChord::parse("Mod+Space").expect("parse"),
                &ctx,
            )
            .is_some_and(|actions| actions.contains(&kylver_core::Action::ToggleLauncher));
        assert!(
            launcher_bound && !space_sent_to_client,
            "Mod+Space workflow binding should intercept Space from client (launcher_bound={launcher_bound}, space_sent_to_client={space_sent_to_client}, layout_after={layout_after})"
        );
        assert_eq!(
            layout_after, 1,
            "grp:win_space_toggle also switched XKB group on the same Super+Space chord"
        );
    }
}
