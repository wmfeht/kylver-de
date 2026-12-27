// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use kylver_luau::{
    ExtensionCapability, ExtensionKind, ExtensionManager, ExtensionManifest, HostBridge, HostError,
    HostResult, ModalChrome, ModalCtx, ModalKeyPolicy, ModalSpec, MonitorCtx, SettingFieldKind,
    UiCommand, ViewNode, XdgPaths,
};
use serde_json::{Value, json};

const CANONICAL_CATEGORIES: [&str; 8] = [
    "Smileys & Emotion",
    "People & Body",
    "Animals & Nature",
    "Food & Drink",
    "Travel & Places",
    "Activities",
    "Objects",
    "Symbols & Flags",
];

#[derive(Debug)]
struct EmojiMockState {
    files: BTreeMap<String, String>,
    allow_real_disk_reads: bool,
    ui_commands: Vec<UiCommand>,
    xdg_state_home: String,
    write_calls: Vec<(String, String)>,
}

impl Default for EmojiMockState {
    fn default() -> Self {
        Self {
            files: BTreeMap::new(),
            allow_real_disk_reads: false,
            ui_commands: Vec::new(),
            xdg_state_home: "/mock/state".to_owned(),
            write_calls: Vec::new(),
        }
    }
}

struct EmojiMockBridge {
    state: Mutex<EmojiMockState>,
}

impl EmojiMockBridge {
    fn new(allow_real_disk_reads: bool) -> Self {
        Self {
            state: Mutex::new(EmojiMockState {
                allow_real_disk_reads,
                ..EmojiMockState::default()
            }),
        }
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, EmojiMockState> {
        match self.state.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn insert_file(&self, path: &str, content: &str) {
        self.lock_state()
            .files
            .insert(path.to_owned(), content.to_owned());
    }

    fn file_text(&self, path: &str) -> Option<String> {
        self.lock_state().files.get(path).cloned()
    }

    fn ui_commands(&self) -> Vec<UiCommand> {
        self.lock_state().ui_commands.clone()
    }

    fn clear_commands(&self) {
        self.lock_state().ui_commands.clear();
    }
}

fn validate_no_parent_dir(path: &str) -> HostResult<()> {
    if Path::new(path)
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        return Err(HostError::InvalidArgument(format!(
            "parent directory traversal '..' is forbidden in fs path: {path}"
        )));
    }
    Ok(())
}

impl HostBridge for EmojiMockBridge {
    fn ui_command(&self, _ext_id: &str, command: UiCommand) -> HostResult<Value> {
        self.lock_state().ui_commands.push(command);
        Ok(json!({ "ok": true }))
    }

    fn fs_exists(&self, _ext_id: &str, path: &str) -> HostResult<bool> {
        validate_no_parent_dir(path)?;
        let s = self.lock_state();
        if s.files.contains_key(path) {
            return Ok(true);
        }
        if s.allow_real_disk_reads {
            return Ok(Path::new(path).exists());
        }
        Ok(false)
    }

    fn fs_read(&self, _ext_id: &str, path: &str) -> HostResult<String> {
        validate_no_parent_dir(path)?;
        let allow_disk = {
            let s = self.lock_state();
            if let Some(content) = s.files.get(path) {
                return Ok(content.clone());
            }
            s.allow_real_disk_reads
        };
        if allow_disk {
            std::fs::read_to_string(path).map_err(|e| HostError::OperationFailed(e.to_string()))
        } else {
            Err(HostError::NotFound(path.to_owned()))
        }
    }

    fn fs_write_atomic(&self, _ext_id: &str, path: &str, data: &[u8]) -> HostResult<()> {
        validate_no_parent_dir(path)?;
        let text = String::from_utf8_lossy(data).into_owned();
        let mut s = self.lock_state();
        s.files.insert(path.to_owned(), text.clone());
        s.write_calls.push((path.to_owned(), text));
        Ok(())
    }

    fn xdg_paths(&self) -> HostResult<XdgPaths> {
        let state_home = self.lock_state().xdg_state_home.clone();
        Ok(XdgPaths {
            home: "/mock/home".to_owned(),
            config_home: "/mock/config".to_owned(),
            state_home,
            cache_home: "/mock/cache".to_owned(),
            data_home: "/mock/data".to_owned(),
            runtime_dir: Some("/mock/run".to_owned()),
        })
    }
}

fn bundled_extensions_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../extensions")
}

fn bundled_dataset_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../data/emojis/emojis.json")
}

fn load_manager(bridge: Arc<EmojiMockBridge>) -> ExtensionManager {
    let mut mgr = ExtensionManager::with_dirs(
        bridge as Arc<dyn HostBridge>,
        Some(bundled_extensions_dir()),
        None,
    );
    let errs = mgr.discover_and_load();
    assert!(
        errs.is_empty(),
        "bundled extensions must load cleanly: {errs:?}"
    );
    mgr
}

fn default_modal_ctx() -> ModalCtx {
    ModalCtx {
        monitor_name: "DP-1".to_owned(),
        monitor_width: 1920,
        monitor_height: 1080,
        scale: 1.0,
        font_scale: 1.0,
        corner_radius: 10.0,
        reduce_motion: false,
        is_light: false,
        args: json!({}),
        open_generation: 1,
        ..ModalCtx::default()
    }
}

fn ipc_state(mgr: &mut ExtensionManager) -> Value {
    match mgr.on_ipc("emojis", "state", Vec::new()) {
        Ok(val) => val,
        Err(err) => panic!("ipc state failed: {err}"),
    }
}

#[track_caller]
fn press(mgr: &mut ExtensionManager, event: Value) {
    assert!(mgr.on_modal_key("kylver.emojis", event));
}

fn find_node_by_key<'a>(node: &'a ViewNode, target_key: &str) -> Option<&'a ViewNode> {
    let key = match node {
        ViewNode::Row { props, .. }
        | ViewNode::Col { props, .. }
        | ViewNode::Stack { props, .. }
        | ViewNode::Scroll { props, .. }
        | ViewNode::Grid { props, .. }
        | ViewNode::Box { props, .. }
        | ViewNode::Text { props, .. }
        | ViewNode::Button { props, .. }
        | ViewNode::BarIconButton { props, .. } => props.events.key.as_deref(),
        _ => None,
    };
    if key == Some(target_key) {
        return Some(node);
    }
    match node {
        ViewNode::Row { children, .. }
        | ViewNode::Col { children, .. }
        | ViewNode::Stack { children, .. }
        | ViewNode::Scroll { children, .. }
        | ViewNode::Grid { children, .. }
        | ViewNode::Box { children, .. } => {
            for c in children {
                if let Some(found) = find_node_by_key(c, target_key) {
                    return Some(found);
                }
            }
            None
        }
        _ => None,
    }
}

fn text_at_key<'a>(node: &'a ViewNode, key: &str) -> Option<&'a str> {
    match find_node_by_key(node, key) {
        Some(ViewNode::Text { text, .. }) => Some(text.as_str()),
        _ => None,
    }
}

#[test]
fn bundled_emojis_dataset_json_is_valid_complete_and_clean() {
    let path = bundled_dataset_path();
    let raw = match std::fs::read_to_string(&path) {
        Ok(content) => content,
        Err(err) => panic!("failed to read {}: {err}", path.display()),
    };

    assert!(
        raw.len() >= 100_000 && raw.len() <= 350_000,
        "dataset byte size should stay compact (~150-300 KB), got {} bytes",
        raw.len()
    );

    let parsed: Value = match serde_json::from_str(&raw) {
        Ok(val) => val,
        Err(err) => panic!("invalid JSON in {}: {err}", path.display()),
    };
    let Some(items) = parsed.as_array() else {
        panic!("emojis.json root must be a JSON array");
    };
    assert!(
        items.len() >= 800 && items.len() <= 1600,
        "expected ~800-1500 standard emojis, got {}",
        items.len()
    );

    let mut seen_glyphs = BTreeSet::new();
    let mut category_counts: BTreeMap<&str, usize> = BTreeMap::new();

    for (idx, item) in items.iter().enumerate() {
        let category = check_entry(idx, item, &mut seen_glyphs);
        *category_counts.entry(category).or_default() += 1;
    }

    for cat in CANONICAL_CATEGORIES {
        let count = category_counts.get(cat).copied().unwrap_or(0);
        assert!(
            count >= 40,
            "canonical category '{cat}' must be richly populated, got {count}"
        );
    }
}

fn check_entry<'a>(idx: usize, item: &'a Value, seen_glyphs: &mut BTreeSet<&'a str>) -> &'a str {
    let Some(obj) = item.as_object() else {
        panic!("entry {idx} must be a JSON object");
    };
    let glyph = obj.get("glyph").and_then(Value::as_str).unwrap_or("");
    let name = obj.get("name").and_then(Value::as_str).unwrap_or("");
    let category = obj.get("category").and_then(Value::as_str).unwrap_or("");
    let Some(keywords) = obj.get("keywords").and_then(Value::as_array) else {
        panic!("entry {idx} ({name}) missing keywords array");
    };

    check_glyph(idx, glyph, name, seen_glyphs);
    assert!(!name.is_empty(), "entry {idx} ({glyph}) has empty name");
    assert!(
        CANONICAL_CATEGORIES.contains(&category),
        "entry {idx} ({name}) has non-canonical category '{category}'"
    );
    assert!(
        !keywords.is_empty(),
        "entry {idx} ({name}) has empty keywords array"
    );
    for kw in keywords {
        let kw_s = kw.as_str().unwrap_or("");
        assert!(!kw_s.is_empty(), "entry {idx} ({name}) has empty keyword");
    }
    category
}

fn check_glyph<'a>(idx: usize, glyph: &'a str, name: &str, seen_glyphs: &mut BTreeSet<&'a str>) {
    assert!(!glyph.is_empty(), "entry {idx} has empty glyph");
    assert!(
        !glyph.contains('\u{FFFD}'),
        "entry {idx} ({name}) contains replacement char"
    );
    assert!(
        seen_glyphs.insert(glyph),
        "duplicate glyph found at entry {idx}: {glyph} ({name})"
    );
}

#[test]
fn manifest_metadata_capabilities_aliases_and_bar_button() {
    let bridge = Arc::new(EmojiMockBridge::new(false));
    let mut mgr = load_manager(Arc::clone(&bridge));

    let Some(manifest) = mgr.extension_manifest("kylver.emojis") else {
        panic!("kylver.emojis manifest must be loaded");
    };
    assert!(manifest.has_kind(ExtensionKind::Bar));
    assert!(manifest.has_kind(ExtensionKind::Modal));
    assert_picker_capabilities(manifest);

    let Some(modal) = &manifest.modal else {
        panic!("kylver.emojis must define [modal] spec");
    };
    assert_card_modal(modal);

    for alias in ["emojis", "emoji-picker", "picker.emoji"] {
        assert_eq!(
            mgr.resolve_modal_id(alias).as_deref(),
            Some("kylver.emojis"),
            "command alias '{alias}' must resolve to kylver.emojis"
        );
    }

    assert_grid_settings(manifest);
    assert_bar_toggle(&mut mgr, &bridge);
}

fn assert_picker_capabilities(manifest: &ExtensionManifest) {
    for capability in [
        ExtensionCapability::Fs,
        ExtensionCapability::Clipboard,
        ExtensionCapability::Ui,
        ExtensionCapability::Ipc,
    ] {
        assert!(
            manifest.has_capability(capability),
            "missing {capability:?}"
        );
    }
    assert!(
        !manifest.has_capability(ExtensionCapability::Process),
        "kylver.emojis must declare ZERO process capability"
    );
}

fn assert_card_modal(modal: &ModalSpec) {
    assert_eq!(modal.width, Some(480.0));
    assert_eq!(modal.keys, ModalKeyPolicy::Exclusive);
    assert_backdrop_and_dismissal(modal);
    assert_eq!(modal.chrome, ModalChrome::Card);
    assert!(!modal.preload_on_start);
}

fn assert_backdrop_and_dismissal(modal: &ModalSpec) {
    assert!(modal.backdrop_dim);
    assert!(modal.dismiss_on_outside_click);
    assert!(!modal.dismiss_on_escape);
}

fn assert_grid_settings(manifest: &ExtensionManifest) {
    let cols_schema = manifest.settings_schema.iter().find(|f| f.key == "columns");
    assert!(
        matches!(
            cols_schema.map(|f| &f.kind),
            Some(SettingFieldKind::Int {
                min: Some(4),
                max: Some(12),
                step: Some(1),
                ..
            })
        ),
        "columns setting schema must be int 4..=12 step 1: {cols_schema:?}"
    );
    let recents_schema = manifest
        .settings_schema
        .iter()
        .find(|f| f.key == "max_recents");
    assert!(
        matches!(
            recents_schema.map(|f| &f.kind),
            Some(SettingFieldKind::Int {
                min: Some(8),
                max: Some(64),
                step: Some(4),
                ..
            })
        ),
        "max_recents setting schema must be int 8..=64 step 4: {recents_schema:?}"
    );
}

fn assert_bar_toggle(mgr: &mut ExtensionManager, bridge: &EmojiMockBridge) {
    let bar_node = match mgr.render_bar("kylver.emojis", &MonitorCtx::default()) {
        Some(node) => node,
        None => panic!("kylver.emojis must render bar ViewNode"),
    };
    assert!(
        matches!(bar_node, ViewNode::BarIconButton { .. }),
        "expected BarIconButton for kylver.emojis bar widget, got {bar_node:?}"
    );
    if let Err(err) = mgr.dispatch_action("kylver.emojis", "toggle_modal", Value::Null) {
        panic!("toggle_modal action failed: {err}");
    }
    assert!(bridge.ui_commands().iter().any(|cmd| {
        matches!(cmd, UiCommand::ToggleModal { modal_id, .. } if modal_id == "kylver.emojis")
    }));
}

fn open_emojis_modal(mgr: &mut ExtensionManager, args: Value, ctx: &ModalCtx) {
    let Some(outcome) = mgr.on_modal_open("kylver.emojis", args, ctx) else {
        let diag = mgr
            .list_extensions()
            .into_iter()
            .find(|s| s.id == "kylver.emojis");
        panic!("on_modal_open returned None for kylver.emojis; summary={diag:?}");
    };
    assert!(
        !outcome.cancel,
        "kylver.emojis must not cancel modal open: {outcome:?}"
    );
}

#[test]
fn loads_real_workspace_dataset_fallback_offline_and_surrogate_json() {
    let ctx = default_modal_ctx();

    // 1. Real dev workspace dataset (<ctx.dir>/../../data/emojis/emojis.json)
    let disk_bridge = Arc::new(EmojiMockBridge::new(true));
    let mut disk_mgr = load_manager(Arc::clone(&disk_bridge));
    open_emojis_modal(&mut disk_mgr, json!({}), &ctx);

    let st_disk = ipc_state(&mut disk_mgr);
    assert_workspace_catalog(&st_disk);
    assert_windowed_grid(&mut disk_mgr, &ctx);

    // 2. Offline fallback when no dataset file exists anywhere
    let offline_bridge = Arc::new(EmojiMockBridge::new(false));
    let mut offline_mgr = load_manager(Arc::clone(&offline_bridge));
    open_emojis_modal(&mut offline_mgr, json!({}), &ctx);
    assert_fallback_catalog(&ipc_state(&mut offline_mgr));

    // 3. Installed distro data paths (/usr/local/share and /usr/share precedence)
    offline_bridge.insert_file(
        "/usr/local/share/kylver/emojis/emojis.json",
        r#"[{"glyph":"🦊","name":"fox","keywords":["animal","clever"],"category":"Animals & Nature"}]"#,
    );
    open_emojis_modal(&mut offline_mgr, json!({}), &ctx);
    assert_eq!(
        ipc_state(&mut offline_mgr)["loaded_path"].as_str(),
        Some("/usr/local/share/kylver/emojis/emojis.json")
    );
    assert_eq!(
        ipc_state(&mut offline_mgr)["selected_glyph"].as_str(),
        Some("🦊")
    );

    offline_bridge.insert_file(
        "/usr/share/kylver/emojis/emojis.json",
        r#"[{"glyph":"🦉","name":"owl","keywords":["bird","night"],"category":"Animals & Nature"}]"#,
    );
    open_emojis_modal(&mut offline_mgr, json!({}), &ctx);
    assert_eq!(
        ipc_state(&mut offline_mgr)["loaded_path"].as_str(),
        Some("/usr/share/kylver/emojis/emojis.json")
    );
    assert_eq!(
        ipc_state(&mut offline_mgr)["selected_glyph"].as_str(),
        Some("🦉")
    );

    // 4. Explicit emojis_path with RFC 8259 UTF-16 surrogate pair escapes (\uD83D\uDE80 = 🚀)
    offline_bridge.insert_file(
        "/custom/emojis.json",
        r#"[{"glyph":"\uD83D\uDE80","name":"rocket ship","keywords":["space","launch"],"category":"Travel & Places"}]"#,
    );
    open_emojis_modal(
        &mut offline_mgr,
        json!({ "emojis_path": "/custom/emojis.json" }),
        &ctx,
    );
    let st_custom = ipc_state(&mut offline_mgr);
    assert_single_entry_catalog(&st_custom, "/custom/emojis.json");
    assert_eq!(st_custom["selected_glyph"].as_str(), Some("🚀"));
    assert_eq!(st_custom["selected_name"].as_str(), Some("rocket ship"));
}

fn assert_workspace_catalog(st_disk: &Value) {
    let count_disk = st_disk["count"].as_u64().unwrap_or(0);
    assert!(
        count_disk >= 800,
        "expected full workspace dataset (>= 800 emojis), got {st_disk}"
    );
    let loaded_path = st_disk["loaded_path"].as_str().unwrap_or("");
    assert!(
        loaded_path.ends_with("data/emojis/emojis.json"),
        "expected dev workspace dataset path, got '{loaded_path}'"
    );
    assert!(
        !loaded_path.contains(".."),
        "resolved dataset path must be lexically normalized with zero '..' segments: '{loaded_path}'"
    );
}

fn assert_windowed_grid(disk_mgr: &mut ExtensionManager, ctx: &ModalCtx) {
    // Windowed grid must stay O(1) <= columns * 5 (50 cells) even with 1,500+ emojis.
    let tree = match disk_mgr.render_modal("kylver.emojis", ctx) {
        Some(node) => node,
        None => panic!("render_modal returned None"),
    };
    let Some(ViewNode::Grid { children, .. }) = find_node_by_key(&tree, "emoji-grid") else {
        panic!("expected emoji-grid node in rendered modal");
    };
    assert_eq!(
        children.len(),
        50,
        "windowed 10x5 grid should render exactly 50 cells for large catalogs"
    );

    // Footer shows focused emoji's glyph, sentence-cased CLDR name, and cleanly formatted keywords.
    assert_eq!(text_at_key(&tree, "emoji-footer-glyph"), Some("😀"));
    assert_eq!(
        text_at_key(&tree, "emoji-footer-name"),
        Some("Grinning face")
    );
    let footer_kw = text_at_key(&tree, "emoji-footer-keywords").unwrap_or("");
    assert!(
        !footer_kw.is_empty(),
        "footer must display keywords for focused emoji"
    );
    assert!(
        !footer_kw.contains('"'),
        "footer keywords must be cleanly formatted without JSON quotes: {footer_kw}"
    );
}

fn assert_fallback_catalog(st_fallback: &Value) {
    assert_eq!(st_fallback["loaded_path"].as_str(), Some("<fallback>"));
    let fallback_count = st_fallback["count"].as_u64().unwrap_or(0);
    assert!(
        fallback_count >= 32,
        "built-in fallback must include at least 32 emojis, got {fallback_count}"
    );
    let cats: Vec<&str> = st_fallback["categories"]
        .as_array()
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    assert_eq!(cats.first().copied(), Some("Recent"));
    assert_eq!(cats.get(1).copied(), Some("All"));
    for canon in CANONICAL_CATEGORIES {
        assert!(
            cats.contains(&canon),
            "fallback catalog must cover canonical category '{canon}', got {cats:?}"
        );
    }
}

fn assert_single_entry_catalog(state: &Value, path: &str) {
    assert_eq!(state["loaded_path"].as_str(), Some(path));
    assert_eq!(state["count"].as_u64(), Some(1));
}

#[test]
fn cross_category_search_utf8_backspace_and_escape_state_machine() {
    let bridge = Arc::new(EmojiMockBridge::new(true));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();

    open_emojis_modal(&mut mgr, json!({ "category": "Animals & Nature" }), &ctx);
    assert_eq!(
        ipc_state(&mut mgr)["category"].as_str(),
        Some("Animals & Nature")
    );

    // Typing "rocket" while on Animals & Nature filters immediately across ALL categories.
    for ch in ["r", "o", "c", "k", "e", "t"] {
        press(&mut mgr, json!({ "key": ch, "text": ch }));
    }
    let st_search = ipc_state(&mut mgr);
    assert_eq!(st_search["query"].as_str(), Some("rocket"));
    assert_eq!(st_search["selected_glyph"].as_str(), Some("🚀"));

    // UTF-8 Backspace pops multi-byte characters cleanly without corrupting strings.
    press(&mut mgr, json!({ "key": "e", "text": "é" }));
    press(&mut mgr, json!({ "key": "f", "text": "🔥" }));
    assert_eq!(ipc_state(&mut mgr)["query"].as_str(), Some("rocketé🔥"));

    press(&mut mgr, json!({ "key": "Backspace" }));
    assert_eq!(ipc_state(&mut mgr)["query"].as_str(), Some("rocketé"));

    press(&mut mgr, json!({ "key": "Backspace" }));
    assert_eq!(ipc_state(&mut mgr)["query"].as_str(), Some("rocket"));
    assert_eq!(ipc_state(&mut mgr)["selected_glyph"].as_str(), Some("🚀"));

    // First Escape clears the query and keeps modal open.
    bridge.clear_commands();
    press(&mut mgr, json!({ "key": "Escape" }));
    let st_cleared = ipc_state(&mut mgr);
    assert_eq!(st_cleared["query"].as_str(), Some(""));
    assert_eq!(st_cleared["opened"].as_bool(), Some(true));
    assert!(
        bridge.ui_commands().is_empty(),
        "first Escape must clear query without closing modal"
    );

    // Second Escape closes the modal with reason "escape".
    press(&mut mgr, json!({ "key": "Escape" }));
    let st_closed = ipc_state(&mut mgr);
    assert_eq!(st_closed["opened"].as_bool(), Some(false));
    assert!(bridge.ui_commands().iter().any(|cmd| {
        matches!(
            cmd,
            UiCommand::CloseModal {
                modal_id: Some(id),
                reason: Some(reason)
            } if id == "kylver.emojis" && reason == "escape"
        )
    }));
}

#[test]
fn grid_2d_navigation_clamping_and_category_tab_switching() {
    let bridge = Arc::new(EmojiMockBridge::new(false));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();

    // Open offline fallback (36 emojis, default 10 columns => 4 rows: 10, 10, 10, 6).
    open_emojis_modal(&mut mgr, json!({}), &ctx);
    let st0 = ipc_state(&mut mgr);
    let total = st0["filtered"].as_u64().unwrap_or(0);
    assert_eq!(total, 36);
    assert_eq!(st0["selected"].as_u64(), Some(1));

    // Clamp at the left and top edges, then move by row and column.
    step_to(&mut mgr, json!({ "key": "Left" }), 1);
    press(&mut mgr, json!({ "key": "Right" }));
    step_to(&mut mgr, json!({ "key": "Right" }), 3);
    step_to(&mut mgr, json!({ "key": "Up" }), 3);
    step_to(&mut mgr, json!({ "key": "Down" }), 13);
    step_to(&mut mgr, json!({ "key": "j", "ctrl": true }), 23);
    step_to(&mut mgr, json!({ "key": "k", "ctrl": true }), 13);
    step_to(&mut mgr, json!({ "key": "l", "ctrl": true }), 14);
    step_to(&mut mgr, json!({ "key": "h", "ctrl": true }), 13);

    // End jumps to 36; Right at 36 clamps at 36; Down on last row clamps without sliding.
    step_to(&mut mgr, json!({ "key": "End" }), 36);
    step_to(&mut mgr, json!({ "key": "Right" }), 36);
    step_to(&mut mgr, json!({ "key": "Down" }), 36);

    // Down from ragged second-to-last row col 8 (index 29) clamps to last item (36).
    press(&mut mgr, json!({ "key": "Home" }));
    for _ in 0..2 {
        press(&mut mgr, json!({ "key": "Down" }));
    }
    for _ in 0..8 {
        press(&mut mgr, json!({ "key": "Right" }));
    }
    assert_eq!(ipc_state(&mut mgr)["selected"].as_u64(), Some(29));
    step_to(&mut mgr, json!({ "key": "Down" }), 36);

    // Tab / Shift+Tab switch categories cleanly.
    assert_eq!(ipc_state(&mut mgr)["category"].as_str(), Some("All"));
    for category in ["Smileys & Emotion", "People & Body"] {
        press(&mut mgr, json!({ "key": "Tab" }));
        assert_eq!(ipc_state(&mut mgr)["category"].as_str(), Some(category));
    }
    for category in ["Smileys & Emotion", "All", "Recent"] {
        press(&mut mgr, json!({ "key": "Tab", "shift": true }));
        assert_eq!(ipc_state(&mut mgr)["category"].as_str(), Some(category));
    }
}

#[track_caller]
fn step_to(mgr: &mut ExtensionManager, event: Value, index: u64) {
    press(mgr, event);
    assert_eq!(ipc_state(mgr)["selected"].as_u64(), Some(index));
}

#[test]
fn enter_copies_clipboard_persists_recents_atomically_and_reloads() {
    let bridge = Arc::new(EmojiMockBridge::new(true));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();
    let recents_path = "/mock/state/kylver/emojis/recents.json";

    // 1. Open, search "crab", press Enter -> copies 🦀, saves recents, closes with "apply".
    open_emojis_modal(&mut mgr, json!({}), &ctx);
    for ch in ["c", "r", "a", "b"] {
        press(&mut mgr, json!({ "key": ch, "text": ch }));
    }
    assert_eq!(ipc_state(&mut mgr)["selected_glyph"].as_str(), Some("🦀"));

    bridge.clear_commands();
    press(&mut mgr, json!({ "key": "Enter" }));

    let cmds = bridge.ui_commands();
    assert!(
        cmds.iter()
            .any(|cmd| matches!(cmd, UiCommand::ClipboardCopy { text } if text == "🦀")),
        "Enter must copy selected glyph via shell.clipboard.copy: {cmds:?}"
    );
    assert!(
        cmds.iter().any(|cmd| {
            matches!(
                cmd,
                UiCommand::CloseModal {
                    modal_id: Some(id),
                    reason: Some(reason)
                } if id == "kylver.emojis" && reason == "apply"
            )
        }),
        "Enter must close modal with reason 'apply': {cmds:?}"
    );
    assert_eq!(
        bridge.file_text(recents_path).as_deref(),
        Some("[\"🦀\"]"),
        "recents must be atomically persisted to <state_home>/kylver/emojis/recents.json"
    );

    // 2. Select 🚀 via click action, then re-select 🦀 -> MRU deduplicated order ["🦀", "🚀"].
    open_emojis_modal(&mut mgr, json!({ "query": "rocket" }), &ctx);
    bridge.clear_commands();
    if let Err(err) = mgr.dispatch_action("kylver.emojis", "select_emoji", json!({ "index": 1 })) {
        panic!("select_emoji action failed: {err}");
    }
    assert!(
        bridge
            .ui_commands()
            .iter()
            .any(|cmd| matches!(cmd, UiCommand::ClipboardCopy { text } if text == "🚀"))
    );
    assert_eq!(
        bridge.file_text(recents_path).as_deref(),
        Some("[\"🚀\",\"🦀\"]")
    );

    open_emojis_modal(&mut mgr, json!({ "query": "crab" }), &ctx);
    press(&mut mgr, json!({ "key": "Enter" }));
    assert_eq!(
        bridge.file_text(recents_path).as_deref(),
        Some("[\"🦀\",\"🚀\"]")
    );

    // 3. Reload into a brand-new ExtensionManager sharing the same mock FS -> recents persist!
    let mut fresh_mgr = load_manager(Arc::clone(&bridge));
    open_emojis_modal(&mut fresh_mgr, json!({ "category": "Recent" }), &ctx);
    let st_reloaded = ipc_state(&mut fresh_mgr);
    assert_recent_tab(&st_reloaded, 2);
    assert_eq!(st_reloaded["selected_glyph"].as_str(), Some("🦀"));
    assert_eq!(st_reloaded["recents"], json!(["🦀", "🚀"]));
}

fn assert_recent_tab(state: &Value, count: u64) {
    assert_eq!(state["category"].as_str(), Some("Recent"));
    assert_eq!(state["filtered"].as_u64(), Some(count));
}

#[test]
fn malformed_and_truncated_recents_json_open_cleanly_as_empty() {
    let ctx = default_modal_ctx();
    let recents_path = "/mock/state/kylver/emojis/recents.json";

    for corrupt in ["{corrupt", "[\"😀\"", "[123, null]"] {
        let bridge = Arc::new(EmojiMockBridge::new(false));
        bridge.insert_file(recents_path, corrupt);
        let mut mgr = load_manager(Arc::clone(&bridge));
        open_emojis_modal(&mut mgr, json!({ "category": "Recent" }), &ctx);

        let st = ipc_state(&mut mgr);
        let recents_len = match &st["recents"] {
            Value::Array(arr) => arr.len(),
            Value::Object(map) => map.len(),
            other => panic!("unexpected recents JSON value for '{corrupt}': {other:?}"),
        };
        assert_eq!(
            recents_len, 0,
            "corrupt recents '{corrupt}' must degrade cleanly to empty recents"
        );
        assert_eq!(st["filtered"].as_u64(), Some(0));
        assert!(
            mgr.render_modal("kylver.emojis", &ctx).is_some(),
            "modal must render cleanly even with corrupt recents '{corrupt}'"
        );
    }
}

#[test]
fn json_codec_handles_lone_surrogates_escapes_and_rejects_trailing_garbage() {
    let bridge = Arc::new(EmojiMockBridge::new(false));
    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();

    // 1. Lone high surrogate (\uD83D), lone low surrogate (\uDC00), high surrogate + BMP (\uD83D\u0041),
    //    plus escaped quote, backslash, newline, and tab.
    bridge.insert_file(
        "/custom/edge.json",
        concat!(
            "[",
            r#"{"glyph":"\uD83D","name":"lone high","keywords":["bad"],"category":"Objects"},"#,
            r#"{"glyph":"\uDC00","name":"lone low","keywords":["bad"],"category":"Objects"},"#,
            r#"{"glyph":"\uD83D\u0041","name":"high plus A","keywords":["bad"],"category":"Objects"},"#,
            r#"{"glyph":"✨","name":"quote \" and slash \\","keywords":["line\nbreak","tab\tkey"],"category":"Activities"}"#,
            "]"
        ),
    );
    open_emojis_modal(
        &mut mgr,
        json!({ "emojis_path": "/custom/edge.json" }),
        &ctx,
    );
    let st_edge = ipc_state(&mut mgr);
    assert_eq!(st_edge["loaded_path"].as_str(), Some("/custom/edge.json"));
    // First two lone surrogates both decode to U+FFFD (deduplicated to 1 entry), third is "\u{FFFD}A", fourth is "✨".
    assert_eq!(st_edge["count"].as_u64(), Some(3));
    assert_eq!(st_edge["selected_glyph"].as_str(), Some("\u{FFFD}"));

    // Move to index 2 -> "\u{FFFD}A"
    press(&mut mgr, json!({ "key": "Right" }));
    assert_eq!(
        ipc_state(&mut mgr)["selected_glyph"].as_str(),
        Some("\u{FFFD}A")
    );

    // Move to index 3 -> "✨" with unescaped quote & backslash in name, newline & tab in keywords
    press(&mut mgr, json!({ "key": "Right" }));
    let st_esc = ipc_state(&mut mgr);
    assert_eq!(st_esc["selected_glyph"].as_str(), Some("✨"));
    assert_eq!(
        st_esc["selected_name"].as_str(),
        Some("quote \" and slash \\")
    );
    let tree = match mgr.render_modal("kylver.emojis", &ctx) {
        Some(node) => node,
        None => panic!("render_modal failed on escaped JSON entry"),
    };
    assert_eq!(
        text_at_key(&tree, "emoji-footer-keywords"),
        Some("line\nbreak · tab\tkey")
    );

    // 2. Compact catalog with trailing garbage after ']' must be rejected by fast-path AND json_decode,
    //    falling back safely to built-in catalog.
    bridge.insert_file(
        "/custom/trailing.json",
        r#"[{"glyph":"🦊","name":"fox","keywords":["animal"],"category":"Animals & Nature"}] trailing_garbage"#,
    );
    open_emojis_modal(
        &mut mgr,
        json!({ "emojis_path": "/custom/trailing.json" }),
        &ctx,
    );
    assert_eq!(
        ipc_state(&mut mgr)["loaded_path"].as_str(),
        Some("<fallback>"),
        "trailing garbage after ']' must fail validation and fall back safely"
    );
}

#[test]
fn on_config_changed_updates_path_columns_trims_recents_and_search_ignores_json_punctuation() {
    let bridge = Arc::new(EmojiMockBridge::new(true));
    let recents_path = "/mock/state/kylver/emojis/recents.json";
    let seed_recents: Vec<&str> = vec![
        "😀", "😂", "😊", "😍", "🤔", "❤️", "👍", "👋", "🙏", "👏", "💪", "🚀",
    ];
    bridge.insert_file(recents_path, &json!(seed_recents).to_string());

    let mut mgr = load_manager(Arc::clone(&bridge));
    let ctx = default_modal_ctx();

    // Open full bundled workspace dataset; verify searching '"' and ',' yields 0 matches (no JSON pollution).
    open_emojis_modal(&mut mgr, json!({}), &ctx);
    press(&mut mgr, json!({ "key": "\"", "text": "\"" }));
    assert_eq!(
        ipc_state(&mut mgr)["filtered"].as_u64(),
        Some(0),
        "searching '\"' must not match JSON keyword delimiters"
    );
    press(&mut mgr, json!({ "key": "Backspace" }));
    press(&mut mgr, json!({ "key": ",", "text": "," }));
    assert_eq!(
        ipc_state(&mut mgr)["filtered"].as_u64(),
        Some(0),
        "searching ',' must not match JSON keyword separators"
    );

    // Switch to Recent tab (12 seeded recents), then shrink max_recents to 8 and columns to 6 via on_config_changed.
    open_emojis_modal(&mut mgr, json!({ "category": "Recent" }), &ctx);
    assert_eq!(ipc_state(&mut mgr)["filtered"].as_u64(), Some(12));

    if let Err(err) =
        mgr.on_config_changed("kylver.emojis", json!({ "columns": 6, "max_recents": 8 }))
    {
        panic!("on_config_changed failed: {err}");
    }
    let st_trimmed = ipc_state(&mut mgr);
    assert_eq!(st_trimmed["columns"].as_u64(), Some(6));
    assert_eq!(st_trimmed["max_recents"].as_u64(), Some(8));
    assert_eq!(
        st_trimmed["filtered"].as_u64(),
        Some(8),
        "live on_config_changed must trim Recent tab filtered entries to new max_recents"
    );

    // Changing emojis_path via on_config_changed switches dataset live.
    bridge.insert_file(
        "/custom/reconfigured.json",
        r#"[{"glyph":"🦄","name":"unicorn","keywords":["magic","horse"],"category":"Animals & Nature"}]"#,
    );
    if let Err(err) = mgr.on_config_changed(
        "kylver.emojis",
        json!({ "emojis_path": "/custom/reconfigured.json", "columns": 6, "max_recents": 8 }),
    ) {
        panic!("on_config_changed emojis_path failed: {err}");
    }
    assert_single_entry_catalog(&ipc_state(&mut mgr), "/custom/reconfigured.json");
}

#[test]
fn installed_prefix_and_xdg_data_home_load_full_emoji_dataset() {
    let ctx = default_modal_ctx();
    let full_dataset_raw =
        std::fs::read_to_string(bundled_dataset_path()).expect("read bundled emojis.json");

    // 1. Installed custom/local prefix layout:
    //    <prefix>/share/kylver/extensions/kylver.emojis/{manifest.toml,init.luau}
    //    <prefix>/share/kylver/emojis/emojis.json
    let tmp = tempfile::TempDir::new().expect("tempdir");
    let installed_ext_dir = tmp.path().join("share/kylver/extensions/kylver.emojis");
    let installed_emojis_dir = tmp.path().join("share/kylver/emojis");
    std::fs::create_dir_all(&installed_ext_dir).expect("mkdir installed ext dir");
    std::fs::create_dir_all(&installed_emojis_dir).expect("mkdir installed emojis dir");

    let src_ext_dir = bundled_extensions_dir().join("kylver.emojis");
    for entry in std::fs::read_dir(&src_ext_dir).expect("read kylver.emojis dir") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.is_file() {
            std::fs::copy(&path, installed_ext_dir.join(entry.file_name()))
                .expect("copy kylver.emojis file");
        }
    }
    let installed_dataset_path = installed_emojis_dir.join("emojis.json");
    std::fs::write(&installed_dataset_path, &full_dataset_raw)
        .expect("write installed emojis.json");

    let prefix_bridge = Arc::new(EmojiMockBridge::new(true));
    let mut prefix_mgr = ExtensionManager::with_dirs(
        Arc::clone(&prefix_bridge) as Arc<dyn HostBridge>,
        Some(tmp.path().join("share/kylver/extensions")),
        None,
    );
    let errs = prefix_mgr.discover_and_load();
    assert!(errs.is_empty(), "installed extension load errors: {errs:?}");

    open_emojis_modal(&mut prefix_mgr, json!({}), &ctx);
    let st_prefix = ipc_state(&mut prefix_mgr);
    let expected_prefix_path = installed_dataset_path.to_string_lossy().into_owned();
    assert_eq!(
        st_prefix["loaded_path"].as_str(),
        Some(expected_prefix_path.as_str()),
        "installed layout must load sibling <prefix>/share/kylver/emojis/emojis.json"
    );
    let prefix_count = st_prefix["count"].as_u64().unwrap_or(0);
    assert!(
        prefix_count >= 1500,
        "installed prefix must load full dataset (>=1500), got {prefix_count}"
    );

    // 2. XDG data_home layout: <xdg.data_home>/kylver/emojis/emojis.json
    let xdg_bridge = Arc::new(EmojiMockBridge::new(false));
    xdg_bridge.insert_file("/mock/data/kylver/emojis/emojis.json", &full_dataset_raw);
    let mut xdg_mgr = load_manager(Arc::clone(&xdg_bridge));
    open_emojis_modal(&mut xdg_mgr, json!({}), &ctx);
    let st_xdg = ipc_state(&mut xdg_mgr);
    assert_eq!(
        st_xdg["loaded_path"].as_str(),
        Some("/mock/data/kylver/emojis/emojis.json"),
        "XDG data_home must resolve <xdg.data_home>/kylver/emojis/emojis.json"
    );
    let xdg_count = st_xdg["count"].as_u64().unwrap_or(0);
    assert!(
        xdg_count >= 1500,
        "XDG data_home must load full dataset (>=1500), got {xdg_count}"
    );
}

#[test]
fn missing_emoji_font_renders_readable_fallback_labels_and_hides_footer_glyph() {
    let bridge = Arc::new(EmojiMockBridge::new(false));
    let mut mgr = load_manager(bridge);
    let ctx = ModalCtx {
        emoji_font: false,
        ..default_modal_ctx()
    };
    open_emojis_modal(
        &mut mgr,
        json!({
            "emojis": [
                { "glyph": "😀", "name": "grinning face" },
                { "glyph": "🚀", "name": "rocket" },
                { "glyph": "😂", "name": "face with tears of joy" },
                { "glyph": "🥐", "name": "éclair" },
                { "glyph": "🇦🇽", "name": "Åland Islands" }
            ]
        }),
        &ctx,
    );
    let tree = mgr
        .render_modal("kylver.emojis", &ctx)
        .expect("render fallback modal");
    assert!(find_node_by_key(&tree, "emoji-footer-glyph").is_none());
    assert_eq!(text_at_key(&tree, "emoji-glyph:1"), Some("grinning"));
    assert_eq!(text_at_key(&tree, "emoji-glyph:2"), Some("rocket"));
    assert_eq!(text_at_key(&tree, "emoji-glyph:3:l1"), Some("tears"));
    assert_eq!(text_at_key(&tree, "emoji-glyph:3:l2"), Some("joy"));
    assert_eq!(text_at_key(&tree, "emoji-glyph:4"), Some("éclair"));

    let narrow_ctx = ModalCtx {
        monitor_width: 320,
        monitor_height: 320,
        font_scale: 2.0,
        emoji_font: false,
        ..default_modal_ctx()
    };
    let narrow_tree = mgr
        .render_modal("kylver.emojis", &narrow_ctx)
        .expect("render narrow fallback modal");
    assert!(find_node_by_key(&narrow_tree, "emoji-footer-glyph").is_none());
    assert_eq!(text_at_key(&narrow_tree, "emoji-glyph:1"), Some("GR"));
    assert_eq!(text_at_key(&narrow_tree, "emoji-glyph:3"), Some("TJ"));
    assert_eq!(text_at_key(&narrow_tree, "emoji-glyph:4"), Some("éC"));
    assert_eq!(text_at_key(&narrow_tree, "emoji-glyph:5"), Some("ÅI"));
}

#[track_caller]
fn assert_state_fields(state: &Value, expected: &[(&str, Value)]) {
    for (field, want) in expected {
        assert_eq!(&state[*field], want, "unexpected state field `{field}`");
    }
}

#[track_caller]
fn assert_texts(tree: &ViewNode, expected: &[(&str, &str)]) {
    for (key, want) in expected {
        assert_eq!(
            text_at_key(tree, key),
            Some(*want),
            "unexpected text at `{key}`"
        );
    }
}

#[test]
fn search_cat_context_underline_ratio_tab_and_zero_results() {
    let bridge = Arc::new(EmojiMockBridge::new(true));
    let mut mgr = load_manager(bridge);
    let ctx = default_modal_ctx();

    open_emojis_modal(&mut mgr, json!({ "category": "Animals & Nature" }), &ctx);
    for ch in ["c", "a", "t"] {
        press(&mut mgr, json!({ "key": ch, "text": ch }));
    }
    assert_state_fields(
        &ipc_state(&mut mgr),
        &[
            ("query", json!("cat")),
            ("filtered", json!(49)),
            ("count", json!(1502)),
            ("category", json!("Animals & Nature")),
        ],
    );

    let tree = mgr
        .render_modal("kylver.emojis", &ctx)
        .expect("render cat search");
    assert_texts(&tree, &[("emoji-match-count", "49 of 1,502")]);
    let Some(ViewNode::Box { props, .. }) = find_node_by_key(&tree, "emoji-tab-underline:2") else {
        panic!("expected underline bar on All tab");
    };
    assert_eq!(props.style.bg.as_deref(), Some("accent"));

    press(&mut mgr, json!({ "key": "Right" }));
    assert_state_fields(&ipc_state(&mut mgr), &[("selected", json!(2))]);
    let right_tree = mgr
        .render_modal("kylver.emojis", &ctx)
        .expect("render cat search right");
    assert_texts(
        &right_tree,
        &[
            ("emoji-footer-name", "Grinning cat"),
            (
                "emoji-footer-keywords",
                "animal · cat · face · grinning · mouth · open",
            ),
        ],
    );

    press(&mut mgr, json!({ "key": "Tab" }));
    assert_state_fields(
        &ipc_state(&mut mgr),
        &[
            ("query", json!("")),
            ("category", json!("Smileys & Emotion")),
        ],
    );

    for ch in ["z", "z", "z", "x"] {
        press(&mut mgr, json!({ "key": ch, "text": ch }));
    }
    let empty_tree = mgr
        .render_modal("kylver.emojis", &ctx)
        .expect("render zero results");
    assert_texts(
        &empty_tree,
        &[
            ("emoji-match-count", "0 of 1,502"),
            ("emoji-empty-label", "No matches for \"zzzx\""),
        ],
    );
    assert!(find_node_by_key(&empty_tree, "emoji-footer-copy").is_none());
    assert!(find_node_by_key(&empty_tree, "emoji-footer-glyph").is_none());
}
