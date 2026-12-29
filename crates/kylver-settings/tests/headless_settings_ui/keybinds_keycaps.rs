// SPDX-License-Identifier: MIT

use super::*;
use rune::ElementInfo;
use rune::render::KIND_GLYPH;
use rune::text::ATLAS_SIZE;

fn is_descendant_of(elements: &[ElementInfo], mut parent: Option<usize>, target: usize) -> bool {
    while let Some(idx) = parent {
        if idx == target {
            return true;
        }
        parent = elements[idx].parent;
    }
    false
}

fn open_keybinds_with_fonts(
    sans: &str,
    mono: &str,
    scale: f32,
    configure: impl FnOnce(&mut SettingsState),
) -> Panel {
    let host = Arc::new(InMemorySettingsHost::new());
    let mut state = SettingsState::new(host, SettingsPage::Keybinds);
    state.theme_snapshot.tokens.typography.sans = sans.to_owned();
    state.theme_snapshot.tokens.typography.mono = mono.to_owned();
    state.rebuild_look();
    configure(&mut state);
    let families = state.look.families.clone();
    let mut rt = CpuPanelRuntime::new(
        kylver_settings::APP_ID,
        state,
        view,
        (SETTINGS_WIDTH, SETTINGS_HEIGHT),
        scale,
    )
    .expect("create keybinds panel");
    let _ = kylver_kit::register_shell_fonts_on_runtime(rt.runtime_mut(), Some(&families));
    let commit = rt
        .step_frame(0.016, PanelGlassSpec::default())
        .expect("step_frame")
        .expect("frame commit");
    rt.on_frame_done(commit.slot_idx, commit.frame_seq);
    rt
}

fn rects_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] + a[2] > b[0] && a[0] < b[0] + b[2] && a[1] + a[3] > b[1] && a[1] < b[1] + b[3]
}

fn glyph_ink_span(
    atlas_data: &[u8],
    atlas_w: usize,
    atlas_h: usize,
    inst: &rune::render::Instance,
) -> Option<(f32, f32)> {
    let [_gx, gy, gw, gh] = inst.rect;
    let x0 = (inst.uv[0].round().max(0.0) as usize).min(atlas_w);
    let y0 = (inst.uv[1].round().max(0.0) as usize).min(atlas_h);
    let iw = (gw.round().max(0.0) as usize).min(atlas_w.saturating_sub(x0));
    let ih = (gh.round().max(0.0) as usize).min(atlas_h.saturating_sub(y0));
    let mut active_rows = (0..ih).filter(|&dy| {
        let row_start = (y0 + dy) * atlas_w + x0;
        atlas_data[row_start..row_start + iw]
            .iter()
            .any(|&a| a > 32)
    });
    let first = active_rows.next()?;
    let last = active_rows.next_back().unwrap_or(first);
    Some((gy + first as f32, gy + (last + 1) as f32))
}

fn ink_y_bounds(rt: &Panel, rect_pt: [f32; 4], scale: f32) -> (f32, f32) {
    let atlas = &rt.runtime().text.atlas;
    let atlas_w = ATLAS_SIZE as usize;
    let atlas_h = atlas.data.len() / atlas_w;
    let container = rect_pt.map(|v| v * scale);
    let (min_y, max_y) = rt
        .instances()
        .iter()
        .filter(|inst| (inst.params[1] - KIND_GLYPH).abs() <= 0.1)
        .filter(|inst| rects_overlap(inst.rect, container))
        .filter_map(|inst| glyph_ink_span(&atlas.data, atlas_w, atlas_h, inst))
        .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), (a, b)| {
            (lo.min(a), hi.max(b))
        });
    assert!(
        min_y.is_finite() && max_y.is_finite(),
        "expected rasterized glyph ink inside {rect_pt:?} at scale {scale}"
    );
    (min_y, max_y)
}

fn find_keyed_with_text<'a>(
    elements: &'a [ElementInfo],
    key: &str,
    ctx: &str,
) -> (&'a ElementInfo, &'a ElementInfo) {
    let idx = elements
        .iter()
        .position(|el| !el.exiting && el.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("{ctx}: missing element `{key}`"));
    let text_el = elements
        .iter()
        .find(|el| !el.exiting && el.text.is_some() && is_descendant_of(elements, el.parent, idx))
        .unwrap_or_else(|| panic!("{ctx}: missing text child under `{key}`"));
    (&elements[idx], text_el)
}

fn assert_trimmed_and_centered(box_el: &ElementInfo, text_el: &ElementInfo, ctx: &str) {
    let style = text_el
        .text_style
        .as_ref()
        .unwrap_or_else(|| panic!("{ctx}: missing text_style"));
    assert!(
        text_el.rect[3] < style.line_height - 1.0,
        "{ctx}: expected cap/alphabetic trimmed text height < line_height ({} vs {})",
        text_el.rect[3],
        style.line_height
    );
    let box_center = box_el.rect[1] + box_el.rect[3] * 0.5;
    let text_center = text_el.rect[1] + text_el.rect[3] * 0.5;
    assert!(
        (text_center - box_center).abs() <= 0.1,
        "{ctx}: trimmed text center {text_center:.2} != box center {box_center:.2}"
    );
}

#[test]
fn keybind_keycaps_center_cap_height_across_fonts_and_scales() {
    for (sans, mono) in [
        ("FiraCode Nerd Font", "JetBrainsMono Nerd Font"),
        ("FiraCode Nerd Font", "FiraCode Nerd Font"),
        ("Inter", "JetBrainsMono Nerd Font"),
        ("Inter", "FiraCode Nerd Font"),
    ] {
        for scale in [1.0, 2.0] {
            let ctx = format!("sans={sans} mono={mono} scale={scale}");
            let rt = open_keybinds_with_fonts(sans, mono, scale, |s| {
                s.set_keybind_search_chord(Some("Mod+Return".to_owned()));
            });
            let els = rt.runtime().elements();
            let (cap_el, cap_txt) =
                find_keyed_with_text(&els, "keybind-capture-terminal_open", &ctx);
            assert_trimmed_and_centered(cap_el, cap_txt, &format!("{ctx} capture"));
            let (ink_top, ink_bot) = ink_y_bounds(&rt, cap_el.rect, scale);
            let box_center_px = (cap_el.rect[1] + cap_el.rect[3] * 0.5) * scale;
            let ink_center_px = (ink_top + ink_bot) * 0.5;
            assert!(
                (ink_center_px - box_center_px).abs() <= 1.0,
                "{ctx}: Mod+Return ink center {ink_center_px:.2}px != box center {box_center_px:.2}px (ink=[{ink_top:.1}..{ink_bot:.1}])"
            );

            let (tb_el, tb_txt) = find_keyed_with_text(&els, "keybinds-search-capture", &ctx);
            assert_trimmed_and_centered(tb_el, tb_txt, &format!("{ctx} toolbar chord"));
            let (tb_top, tb_bot) = ink_y_bounds(&rt, tb_el.rect, scale);
            let tb_center_px = (tb_el.rect[1] + tb_el.rect[3] * 0.5) * scale;
            assert!(
                ((tb_top + tb_bot) * 0.5 - tb_center_px).abs() <= 1.0,
                "{ctx}: toolbar chord ink center off ({tb_top:.1}..{tb_bot:.1} vs {tb_center_px:.1})"
            );

            let rt_rec = open_keybinds_with_fonts(sans, mono, scale, |s| {
                s.start_recording_keybind("terminal_open");
            });
            let rec_els = rt_rec.runtime().elements();
            let (rec_el, rec_txt) =
                find_keyed_with_text(&rec_els, "keybind-capture-terminal_open", &ctx);
            assert_trimmed_and_centered(rec_el, rec_txt, &format!("{ctx} recording"));
            let (rec_top, rec_bot) = ink_y_bounds(&rt_rec, rec_el.rect, scale);
            let rec_box_top = rec_el.rect[1] * scale;
            let rec_box_bot = (rec_el.rect[1] + rec_el.rect[3]) * scale;
            assert!(
                rec_top > rec_box_top + 2.0 && rec_bot < rec_box_bot - 2.0,
                "{ctx}: recording ink [{rec_top:.1}..{rec_bot:.1}] too close to keycap edge [{rec_box_top:.1}..{rec_box_bot:.1}]"
            );
        }
    }
}

#[test]
fn keybind_keycap_pills_and_row_titles_preserve_metrics() {
    for mono in ["JetBrainsMono Nerd Font", "FiraCode Nerd Font"] {
        let ctx = format!("mono={mono}");
        let rt = open_keybinds_with_fonts("FiraCode Nerd Font", mono, 2.0, |s| {
            s.keybind_query_mut().text = "numbered".to_owned();
        });
        let els = rt.runtime().elements();
        let pill_txt = els
            .iter()
            .find(|el| !el.exiting && el.text.as_deref() == Some("Mod + 1..9, 0"))
            .unwrap_or_else(|| panic!("{ctx}: missing Mod + 1..9, 0 pill"));
        let pill_el = &els[pill_txt.parent.expect("pill parent")];
        assert_trimmed_and_centered(pill_el, pill_txt, &format!("{ctx} keycap_pill"));
        assert!(
            pill_el.rect[3] >= 17.0,
            "{ctx}: keycap_pill height {} shrank unexpectedly",
            pill_el.rect[3]
        );
        let (ink_top, ink_bot) = ink_y_bounds(&rt, pill_el.rect, 2.0);
        assert!(
            ink_top > pill_el.rect[1] * 2.0 + 2.0
                && ink_bot < (pill_el.rect[1] + pill_el.rect[3]) * 2.0 - 2.0,
            "{ctx}: keycap_pill ink [{ink_top:.1}..{ink_bot:.1}] lacks clearance inside {:?}",
            pill_el.rect
        );
    }

    let rt = open_keybinds_with_fonts("FiraCode Nerd Font", "JetBrainsMono Nerd Font", 2.0, |_| {});
    let els = rt.runtime().elements();
    let title = els
        .iter()
        .find(|el| !el.exiting && el.text.as_deref() == Some("Open Terminal"))
        .expect("missing Open Terminal row title");
    let title_style = title.text_style.as_ref().expect("title text_style");
    assert!(
        (title.rect[3] - title_style.line_height).abs() <= 0.1,
        "row title must remain untrimmed: rect_h={} line_height={}",
        title.rect[3],
        title_style.line_height
    );
}
