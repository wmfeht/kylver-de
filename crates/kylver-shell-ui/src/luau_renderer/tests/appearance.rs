// SPDX-License-Identifier: MIT

use super::*;

#[test]
fn theme_picker_bar_announces_its_tooltip_instead_of_the_palette_glyph() {
    struct BarTestState {
        ctx: kylver_shell_core::SurfaceContext,
        look: KylverLook,
    }
    fn render_theme_bar(s: &BarTestState, _cx: &mut rune::Cx<BarTestState>) -> El {
        crate::theme_picker::theme_picker_bar_widget(&s.ctx, &s.look, false, false)
    }

    let hub = kylver_services::ServiceHub::offline();
    let snap = Arc::new(hub.snapshot());
    let ctx = kylver_shell_core::SurfaceContext::new(
        "status-bar",
        snap.clone(),
        None,
        (240.0, 32.0),
        1.0,
        true,
    );
    let look = crate::look_from_snapshot(&snap);
    let mut runtime = rune::Runtime::new(
        BarTestState { ctx, look },
        render_theme_bar,
        (240.0, 32.0),
        rune::Env::default(),
    );
    runtime.frame(0.0);
    let names = runtime.a11y_json();
    assert!(names.contains("Theme Picker"), "{names}");
    assert!(!names.contains('󰏘'), "{names}");
}

#[test]
fn overflow_open_modal_action_opens_theme_picker() {
    assert_overflow_opens_modal(crate::theme_picker::THEME_PICKER_MODAL_ID, "Theme Picker");
}

#[test]
fn theme_picker_bar_widget_reflects_modal_open_state() {
    struct BarState {
        ctx: kylver_shell_core::SurfaceContext,
        look: KylverLook,
        open: bool,
    }
    fn render_bar(s: &BarState, _cx: &mut rune::Cx<BarState>) -> El {
        crate::theme_picker::theme_picker_bar_widget(&s.ctx, &s.look, false, s.open)
    }

    let hub = kylver_services::ServiceHub::offline();
    let snap = Arc::new(hub.snapshot());
    let ctx = kylver_shell_core::SurfaceContext::new(
        "status-bar",
        snap.clone(),
        None,
        (240.0, 32.0),
        1.0,
        true,
    );
    let look = crate::look_from_snapshot(&snap);
    let mut rt_closed = rune::Runtime::new(
        BarState {
            ctx: ctx.clone(),
            look: look.clone(),
            open: false,
        },
        render_bar,
        (240.0, 32.0),
        rune::Env::default(),
    );
    rt_closed.frame(0.0);
    let mut rt_open = rune::Runtime::new(
        BarState {
            ctx,
            look,
            open: true,
        },
        render_bar,
        (240.0, 32.0),
        rune::Env::default(),
    );
    rt_open.frame(0.0);
    assert_ne!(first_rect_fill(&rt_closed), first_rect_fill(&rt_open));
    hub.stop();
}

#[test]
fn clipboard_and_emoji_bar_widgets_reflect_open_state_and_overflow_action() {
    for (emoji, label, modal_id) in [
        (
            false,
            "Clipboard History",
            crate::clipboard_modal::CLIPBOARD_MODAL_ID,
        ),
        (
            true,
            "Emoji Picker",
            crate::emoji_picker::EMOJI_PICKER_MODAL_ID,
        ),
    ] {
        assert_icon_bar_widget_and_overflow(emoji, label, modal_id);
    }
}

fn first_rect_fill<S: 'static>(rt: &rune::Runtime<S>) -> Option<[f32; 4]> {
    rt.instances
        .iter()
        .find(|i| i.params[1] == rune::render::KIND_RECT)
        .map(|i| i.fill)
}

fn assert_icon_bar_widget_and_overflow(emoji: bool, label: &str, modal_id: &str) {
    struct BarState {
        ctx: kylver_shell_core::SurfaceContext,
        look: KylverLook,
        open: bool,
        emoji: bool,
    }
    fn render_bar(s: &BarState, _cx: &mut rune::Cx<BarState>) -> El {
        if s.emoji {
            crate::emoji_picker::emoji_bar_widget(&s.ctx, &s.look, false, s.open)
        } else {
            crate::clipboard_modal::clipboard_bar_widget(&s.ctx, &s.look, false, s.open)
        }
    }
    let hub = kylver_services::ServiceHub::offline();
    let snap = Arc::new(hub.snapshot());
    let ctx = kylver_shell_core::SurfaceContext::new(
        "status-bar",
        snap.clone(),
        None,
        (240.0, 32.0),
        1.0,
        true,
    );
    let look = crate::look_from_snapshot(&snap);
    let mut rt_closed = rune::Runtime::new(
        BarState {
            ctx: ctx.clone(),
            look: look.clone(),
            open: false,
            emoji,
        },
        render_bar,
        (240.0, 32.0),
        rune::Env::default(),
    );
    rt_closed.frame(0.0);
    assert!(rt_closed.a11y_json().contains(label));
    let mut rt_open = rune::Runtime::new(
        BarState {
            ctx,
            look,
            open: true,
            emoji,
        },
        render_bar,
        (240.0, 32.0),
        rune::Env::default(),
    );
    rt_open.frame(0.0);
    assert_eq!(first_rect_fill(&rt_closed), None);
    assert!(first_rect_fill(&rt_open).is_some());
    assert_overflow_opens_modal(modal_id, label);
    hub.stop();
}

fn assert_overflow_opens_modal(modal_id: &str, label: &str) {
    let (tx, rx) = std::sync::mpsc::channel();
    let dispatcher = ShellDispatcher::from_mpsc(tx);
    let bridge = Arc::new(kylver_luau::NoopHostBridge);
    let exts = Arc::new(Mutex::new(kylver_luau::ExtensionManager::with_dirs(
        bridge, None, None,
    )));
    let item = crate::bar::overflow::OverflowItem {
        id: modal_id.to_owned(),
        label: label.to_owned(),
        detail: None,
        action: crate::bar::overflow::OverflowActionKind::OpenModal,
    };
    crate::bar::overflow::activate_overflow_menu_item(
        &item,
        crate::bar::overflow::OverflowActivateCtx {
            monitor_name: "DP-1".to_owned(),
            monitor_gid: None,
            output_size: (1280.0, 720.0),
            bar_edge: BarEdge::Top,
            bar_thickness: 30.0,
            extensions: exts,
            popups: Arc::new(Mutex::new(kylver_shell_core::PopupCoordinator::new())),
            anchors: Arc::new(kylver_shell_core::BarAnchorRegistry::new()),
            dispatcher,
        },
    );
    let actions: Vec<ShellAction> = rx.try_iter().collect();
    assert!(actions.contains(&ShellAction::DismissPopout));
    assert!(actions.contains(&ShellAction::open_modal_with_args(
        modal_id,
        serde_json::json!({}),
    )));
}

#[test]
fn top_bar_media_marquee_matches_full_paint_on_runes_loop_only_path() {
    // Rune caches this switch process-wide. Isolate it so the reference frame
    // cannot reuse the same quiet-loop optimization as the predicted frame.
    if std::env::var("RUNE_LOOP_CHECK").as_deref() != Ok("1") {
        let status = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .env("RUNE_LOOP_CHECK", "1")
            .arg("top_bar_media_marquee_matches_full_paint_on_runes_loop_only_path")
            .status()
            .expect("run Rune paint comparison");
        assert!(status.success());
        return;
    }

    let mut panel = media_marquee_panel();
    let rt = panel.runtime_mut();
    assert!(rt.frame(0.0));
    let clip = first_glyph(rt).clip;
    assert_eq!(clip[2] - clip[0], 160.0);
    let mut fast_frames = 0;
    let mut translated = false;
    for _ in 0..60 {
        let x = first_glyph(rt).rect[0];
        // A glyph entering or leaving the clip legitimately needs ordinary paint.
        if let Ok((differences, _)) = rt.loop_step_checked_headless(1.0 / 60.0) {
            assert_eq!(differences, 0);
            fast_frames += 1;
            translated |= first_glyph(rt).rect[0] < x;
        }
        assert_eq!(first_glyph(rt).clip, clip);
    }
    assert!(fast_frames >= 30, "only {fast_frames} loop-only frames");
    assert!(translated, "loop-only frames never moved the title");
}

fn first_glyph(rt: &rune::Runtime<TestRuntimeState>) -> &rune::render::Instance {
    rt.instances
        .iter()
        .find(|i| i.params[1] == rune::render::KIND_GLYPH)
        .expect("visible title")
}

fn media_marquee_panel() -> CpuPanelRuntime<TestRuntimeState> {
    CpuPanelRuntime::new(
        "media",
        TestRuntimeState::default(),
        |_, _| {
            let look = KylverLook::default();
            let ctx = RenderViewCtx::bar(
                &look,
                BarEdge::Top,
                BarMetrics::from_look(&look),
                "kylver.media",
                Arc::new(NoopActionSink),
            );
            let marquee = ViewNode::Marquee {
                props: NodeProps::default(),
                text: "An artist - A track title wider than the bar widget".into(),
                max_width: Some(160.0),
                speed_px_per_sec: Some(28.0),
                paused: false,
                gap: Some(28.0),
            };
            rune::row()
                .px(24.0)
                .child(render_view_node_for::<TestRuntimeState>(&marquee, &ctx))
        },
        (320.0, 30.0),
        1.0,
    )
    .expect("media runtime")
}

#[test]
fn resolves_hex_and_semantic_colors_and_named_icons() {
    let look = KylverLook::default();

    for hex in ["#ff0088", "#f08", "#ff0088cc"] {
        assert!(parse_hex_color(hex).is_some());
    }

    assert!(parse_hex_color("not-hex").is_none());
    // Multi-byte UTF-8 inputs of byte lengths 3, 4, 6, and 8 must return None without panicking.
    for non_ascii in ["#€", "#éa", "#😀", "#ééé", "#😀😀", "#€€"] {
        assert!(
            parse_hex_color(non_ascii).is_none(),
            "non-ASCII hex input {non_ascii:?} must be rejected safely"
        );
    }

    assert_eq!(
        parse_hex_color("#283641"),
        Some(kylver_kit::to_rune_color(kylver_tokens::Rgba::from_rgb8(
            0x28, 0x36, 0x41
        ))),
        "parse_hex_color must decode sRGB hex into linear rune::Color"
    );
    assert_eq!(resolve_color("accent", &look), look.accent);
    assert_eq!(resolve_color("bar.bg", &look), look.bg_bar);
    assert_eq!(resolve_color("text.muted", &look), look.text_muted);

    check_named_icons();
}

fn check_named_icons() {
    assert_eq!(resolve_named_icon("volume-2"), Some(IconName::Volume));
    assert_eq!(resolve_named_icon("wifi"), Some(IconName::Wifi));
    assert_eq!(resolve_named_icon("bell-off"), Some(IconName::BellOff));
}

#[test]
fn resolve_font_family_inherits_look_sans_mono_explicit_and_keeps_nerd_icons() {
    let mut tokens = kylver_tokens::SemanticTokens::dark_default();
    tokens.typography.sans = "IBM Plex Sans".to_owned();
    tokens.typography.mono = "Fira Code".to_owned();
    let look = KylverLook::from_tokens(&tokens);

    // Default and sans hints inherit `look.families.sans`.
    for hint in [None, Some(""), Some("sans"), Some("UI")] {
        assert_eq!(resolve_font_family(hint, &look), "IBM Plex Sans");
    }

    // Mono hints inherit `look.families.mono`.
    assert_eq!(resolve_font_family(Some("mono"), &look), "Fira Code");
    assert_eq!(resolve_font_family(Some("Monospace"), &look), "Fira Code");

    // Icon / nerd hints stay pinned to the active Nerd Font family.
    let nerd = active_nerd_font_family();

    for hint in ["nerd", "icon", "icons"] {
        assert_eq!(resolve_font_family(Some(hint), &look), nerd);
    }

    // Explicit custom family names resolve directly; control chars fall back cleanly.
    assert_eq!(
        resolve_font_family(Some("Source Sans 3"), &look),
        "Source Sans 3"
    );
    assert_eq!(
        resolve_font_family(Some("bad\nfont"), &look),
        "IBM Plex Sans"
    );

    check_rune_families(&look, nerd);
}

fn check_rune_families(look: &KylverLook, nerd: &'static str) {
    // Semantic Rune families map sans/mono to runtime stacks while keeping nerd icons pinned.
    assert_eq!(resolve_rune_family(None, look), Family::Sans);
    assert_eq!(resolve_rune_family(Some("sans"), look), Family::Sans);
    assert_eq!(resolve_rune_family(Some("mono"), look), Family::Mono);

    let named = Family::Named(nerd);

    assert_eq!(resolve_rune_family(Some("nerd"), look), named);
    assert_eq!(
        resolve_rune_family(Some("Source Sans 3"), look),
        Family::Named("Source Sans 3")
    );
}

struct FontScaleState {
    look: KylverLook,
    node: ViewNode,
}

impl LuauHostTarget for FontScaleState {
    fn emit_shell_action(&mut self, _action: ShellAction) {}
}

fn render_font_scale_state(s: &FontScaleState, _cx: &mut rune::Cx<FontScaleState>) -> El {
    let ctx = RenderViewCtx::panel(&s.look, "test.font-scale", Arc::new(NoopActionSink));
    render_view_node_for::<FontScaleState>(&s.node, &ctx)
}

fn render_to_height(look: &KylverLook) -> f32 {
    let text_node = ViewNode::Text {
        props: NodeProps::default(),
        text: "Sample".to_owned(),
        align: TextAlign::Left,
    };

    let mut rt = rune::Runtime::new(
        FontScaleState {
            look: look.clone(),
            node: text_node,
        },
        render_font_scale_state,
        (200.0, 100.0),
        rune::Env::new(true, 1.0),
    );
    rt.set_font_smoothing(rune::FontSmoothing::Off);
    let _ = rt.frame(0.0);
    rt.instances
        .iter()
        .filter(|i| i.params[1] == rune::render::KIND_GLYPH)
        .map(|i| i.rect[3])
        .fold(0.0_f32, f32::max)
}

fn check_translucency(glass_look: &KylverLook) {
    assert!(
        resolve_color("popup.bg", glass_look).a < 0.50,
        "popup.bg must inherit overlay_opacity, got {}",
        resolve_color("popup.bg", glass_look).a
    );
    assert!(
        (resolve_color("surface.base", glass_look).a - 0.45).abs() < 0.02,
        "surface.base must track surface_opacity, got {}",
        resolve_color("surface.base", glass_look).a
    );
    assert!(
        (resolve_color("surface.raised", glass_look).a - 0.60).abs() < 0.02,
        "surface.raised must track raised_opacity, got {}",
        resolve_color("surface.raised", glass_look).a
    );

    check_elevated_surface(glass_look);
}

fn check_elevated_surface(glass_look: &KylverLook) {
    assert!(
        (resolve_color("surface.elevated", glass_look).a - 0.60).abs() < 0.02,
        "surface.elevated must track raised_opacity, got {}",
        resolve_color("surface.elevated", glass_look).a
    );
    assert!(
        (resolve_color("surface.opaque", glass_look).a - 1.0).abs() < 1e-4,
        "surface.opaque must remain fully opaque"
    );
}

#[test]
fn resolve_color_inherits_transparency_and_default_text_scales_once() {
    // 1. Disabled transparency -> opaque surface fills (`a == 1.0`).
    let mut opaque_tokens = kylver_tokens::SemanticTokens::dark_default();
    opaque_tokens.transparency.surface_opacity = 1.0;
    opaque_tokens.transparency.raised_opacity = 1.0;
    opaque_tokens.transparency.frosted_glass = false;
    let opaque_look = KylverLook::from_tokens(&opaque_tokens);

    for token in [
        "popup.bg",
        "surface.overlay",
        "surface.base",
        "surface.raised",
        "surface.opaque",
    ] {
        assert!((resolve_color(token, &opaque_look).a - 1.0).abs() < 1e-4);
    }

    assert_eq!(
        resolve_color("popup.fg", &opaque_look),
        opaque_look.text_strong
    );

    // 2. Translucent theme -> overlay, base, raised, and elevated tokens reflect opacity,
    //    while `surface.opaque` remains strictly opaque (`1.0`).
    let mut glass_tokens = kylver_tokens::SemanticTokens::dark_default();
    glass_tokens.transparency.surface_opacity = 0.45;
    glass_tokens.transparency.raised_opacity = 0.60;
    glass_tokens.transparency.frosted_glass = true;
    glass_tokens.typography.base_size = 18.0; // font_scale = 1.5
    let glass_look = KylverLook::from_tokens(&glass_tokens);

    check_translucency(&glass_look);

    // 3. Default text without explicit `font_size` scales once with `font_scale` (18pt, not 27pt).
    let h_12 = render_to_height(&opaque_look);
    let h_18 = render_to_height(&glass_look);
    assert!(
        h_18 > h_12 * 1.25 && h_18 < h_12 * 1.85,
        "18pt base_size must scale ~1.5x (not double-scaled 2.25x): h_12={h_12}, h_18={h_18}"
    );
}
