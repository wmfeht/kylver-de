// SPDX-License-Identifier: MIT

use kylver_kit::KylverLook;
use kylver_tokens::{MotionOverride, SurfaceEffectsOverride, TransparencyOverride};
use rune::{El, Tx};

use crate::controls::{
    DisclosureSpec, RowSpec, SliderFieldState, disclosure_row, focus_parent_if_collapsed,
    group_card, option_row, slider_field_el, switch_row,
};
use crate::pages::linked::{self, LinkNav, LinkTarget, SummaryBadge};
use crate::search::{SearchMeta, SearchQuery};
use crate::search_results::{HitSpec, ParentDependency, SearchResult, on_off};
use crate::state::{SettingRowLink, SettingsPage, SettingsState};

use super::{
    apply_backdrop_blur, apply_background_transparency, apply_glow_blur, apply_glow_spread,
    apply_raised_transparency, apply_shadow_blur, apply_shadow_offset_y, apply_shadow_spread,
    apply_unfocused_multiplier, apply_workspace_slide_gap,
};

const UNFOCUSED_SNAPS: &[f64] = &[1.0];
const ZERO_SNAP: &[f64] = &[0.0];

const TRANSPARENCY_ENABLED_META: SearchMeta = SearchMeta::new(
    "transparency-enabled",
    "Transparency effects",
    "Enable translucent surfaces and compositor backdrop blur across panels and dialogs.",
    "transparency effects opacity translucent glass",
);
const BG_TRANSPARENCY_META: SearchMeta = SearchMeta::new(
    "bg-transparency",
    "Background transparency",
    "Transparency percentage for primary window and panel surfaces (0% = fully opaque).",
    "transparency background opacity surface percent",
);
const RAISED_TRANSPARENCY_META: SearchMeta = SearchMeta::new(
    "raised-transparency",
    "Raised surface transparency",
    "Transparency percentage for navigation rails, grouped cards, and elevated chrome.",
    "transparency raised surface opacity percent",
);
const FROSTED_GLASS_META: SearchMeta = SearchMeta::new(
    "frosted-glass",
    "Frosted glass",
    "Apply compositor Kawase backdrop blur and subtle rim highlight behind translucent chrome.",
    "transparency frosted glass blur rim",
);
const BACKDROP_BLUR_META: SearchMeta = SearchMeta::new(
    "backdrop-blur",
    "Backdrop blur",
    "Frosted glass blur radius in logical pixels (0\u{2013}64 px).",
    "transparency backdrop blur radius pixels",
);
const UNFOCUSED_MULT_META: SearchMeta = SearchMeta::new(
    "unfocused-multiplier",
    "Unfocused window multiplier",
    "Scale surface transparency while a window is inactive (1.00\u{00D7} = unchanged).",
    "transparency unfocused window multiplier dim",
);
const GLOW_META: SearchMeta = SearchMeta::new(
    "element-glow",
    "Element glow",
    "Emit a subtle accent-tinted ambient glow behind floating panels and popovers.",
    "effects element glow accent aura",
);
const BAR_GLOW_META: SearchMeta = SearchMeta::new(
    "bar-glow",
    "Apply glow to bar",
    "Managed in Bar. Extend accent glow to the docked or floating status bar.",
    "effects glow apply bar",
);
const GLOW_BLUR_META: SearchMeta = SearchMeta::new(
    "glow-blur",
    "Glow blur",
    "Blur radius of the ambient accent glow (0\u{2013}48 px).",
    "effects glow blur radius pixels",
);
const GLOW_SPREAD_META: SearchMeta = SearchMeta::new(
    "glow-spread",
    "Glow spread",
    "Outward or inward glow expansion (-12 to 24 px).",
    "effects glow spread pixels",
);
const SHADOW_META: SearchMeta = SearchMeta::new(
    "drop-shadow",
    "Drop shadow",
    "Cast soft elevation shadows beneath floating menus, modals, and notification cards.",
    "effects drop shadow elevation",
);
const BAR_SHADOW_META: SearchMeta = SearchMeta::new(
    "bar-shadow",
    "Apply shadow to bar",
    "Managed in Bar. Cast a soft drop shadow beneath the status bar.",
    "effects drop shadow apply bar",
);
const SHADOW_BLUR_META: SearchMeta = SearchMeta::new(
    "shadow-blur",
    "Shadow blur",
    "Softness radius of drop shadows (0\u{2013}48 px).",
    "effects drop shadow blur pixels",
);
const SHADOW_SPREAD_META: SearchMeta = SearchMeta::new(
    "shadow-spread",
    "Shadow spread",
    "Shadow expansion or contraction (-12 to 24 px).",
    "effects drop shadow spread pixels",
);
const SHADOW_OFFSET_Y_META: SearchMeta = SearchMeta::new(
    "shadow-offset-y",
    "Shadow offset Y",
    "Vertical displacement of elevation shadows (-24 to 24 px).",
    "effects drop shadow offset y vertical pixels",
);
const ANIMATIONS_META: SearchMeta = SearchMeta::new(
    "animations",
    "Animations",
    "Enable spring-driven window poses, workspace slides, and UI control transitions.",
    "motion animations springs reduce motion transitions",
);
const SLIDE_GAP_META: SearchMeta = SearchMeta::new(
    "workspace-slide-gap",
    "Workspace slide gap",
    "Visual gap between adjacent workspaces during vertical slide transitions (0\u{2013}128 px).",
    "motion workspace slide gap pixels transition",
);

const EFFECT_METAS: &[SearchMeta] = &[
    TRANSPARENCY_ENABLED_META,
    BG_TRANSPARENCY_META,
    RAISED_TRANSPARENCY_META,
    FROSTED_GLASS_META,
    BACKDROP_BLUR_META,
    UNFOCUSED_MULT_META,
    GLOW_META,
    BAR_GLOW_META,
    GLOW_BLUR_META,
    GLOW_SPREAD_META,
    SHADOW_META,
    BAR_SHADOW_META,
    SHADOW_BLUR_META,
    SHADOW_SPREAD_META,
    SHADOW_OFFSET_Y_META,
    ANIMATIONS_META,
    SLIDE_GAP_META,
];

const TRANS_PARENT_METAS: &[SearchMeta] = &[
    TRANSPARENCY_ENABLED_META,
    BG_TRANSPARENCY_META,
    RAISED_TRANSPARENCY_META,
    FROSTED_GLASS_META,
    BACKDROP_BLUR_META,
    UNFOCUSED_MULT_META,
];
const GLOW_PARENT_METAS: &[SearchMeta] =
    &[GLOW_META, BAR_GLOW_META, GLOW_BLUR_META, GLOW_SPREAD_META];
const SHADOW_PARENT_METAS: &[SearchMeta] = &[
    SHADOW_META,
    BAR_SHADOW_META,
    SHADOW_BLUR_META,
    SHADOW_SPREAD_META,
    SHADOW_OFFSET_Y_META,
];

fn any_matches(query: &SearchQuery, metas: &[SearchMeta]) -> bool {
    metas.iter().any(|meta| meta.matches(query))
}

fn effect_hit(meta: SearchMeta, dest: &'static str, value: String, focus: &str) -> SearchResult {
    SearchResult::from_spec(HitSpec {
        id: meta.id.to_owned(),
        page: SettingsPage::Appearance,
        destination: dest.into(),
        title: meta.label.to_owned(),
        current_value: value,
        scroll_key: format!("settings-row-{}", meta.id),
        focus_key: focus.to_owned(),
    })
}

fn dep(label: &'static str, satisfied: bool, reason: &'static str, key: &str) -> ParentDependency {
    ParentDependency {
        label,
        satisfied,
        state_label: on_off(satisfied).into(),
        reason: reason.into(),
        scroll_key: format!("settings-row-{key}"),
        focus_key: format!("settings-switch-{key}"),
    }
}

struct DependentHitGroup<'a> {
    dest: &'static str,
    entries: &'a [(SearchMeta, String, &'static str)],
    parent: ParentDependency,
}

fn push_dependent_hits(
    query: &SearchQuery,
    hits: &mut Vec<SearchResult>,
    group: DependentHitGroup<'_>,
) {
    for (meta, val, focus) in group.entries {
        if meta.matches(query) {
            hits.push(
                effect_hit(*meta, group.dest, val.clone(), focus).with_parent(group.parent.clone()),
            );
        }
    }
}

pub(super) fn search_hits(state: &SettingsState, query: &SearchQuery) -> Vec<SearchResult> {
    let mut hits = Vec::new();
    push_transparency_hits(state, query, &mut hits);
    for kind in [EffectKind::Glow, EffectKind::Shadow] {
        push_effect_hits(state, query, &mut hits, kind);
    }
    push_motion_hits(state, query, &mut hits);
    hits
}

fn push_transparency_hits(
    state: &SettingsState,
    query: &SearchQuery,
    hits: &mut Vec<SearchResult>,
) {
    let t = &state.theme_snapshot.tokens.transparency;
    let trans_on = t.is_enabled();
    let dest = "Appearance \u{00B7} Transparency";
    if TRANSPARENCY_ENABLED_META.matches(query) {
        hits.push(effect_hit(
            TRANSPARENCY_ENABLED_META,
            dest,
            on_off(trans_on).to_owned(),
            "settings-switch-transparency-enabled",
        ));
    }
    let bg_pct = ((1.0 - t.surface_opacity) * 100.0).clamp(0.0, 100.0);
    let raised_pct = ((1.0 - t.raised_opacity) * 100.0).clamp(0.0, 100.0);
    let entries = [
        (
            BG_TRANSPARENCY_META,
            format!("{bg_pct:.0}%"),
            "appearance-bg-transparency",
        ),
        (
            RAISED_TRANSPARENCY_META,
            format!("{raised_pct:.0}%"),
            "appearance-raised-transparency",
        ),
        (
            FROSTED_GLASS_META,
            on_off(t.frosted_glass).to_owned(),
            "settings-switch-frosted-glass",
        ),
        (
            UNFOCUSED_MULT_META,
            format!("{:.2}\u{00D7}", t.unfocused_multiplier),
            "appearance-unfocused-mult",
        ),
    ];
    push_dependent_hits(
        query,
        hits,
        DependentHitGroup {
            dest,
            entries: &entries,
            parent: dep(
                "Transparency effects",
                trans_on,
                "Turn on Transparency effects to customize this setting.",
                "transparency-enabled",
            ),
        },
    );
    push_backdrop_blur_hit(state, query, trans_on, hits);
}

fn push_backdrop_blur_hit(
    state: &SettingsState,
    query: &SearchQuery,
    trans_on: bool,
    hits: &mut Vec<SearchResult>,
) {
    if !BACKDROP_BLUR_META.matches(query) {
        return;
    }
    let t = &state.theme_snapshot.tokens.transparency;
    let blur_dep = if !trans_on {
        dep(
            "Transparency effects",
            false,
            "Turn on Transparency effects and Frosted glass to adjust blur.",
            "transparency-enabled",
        )
    } else {
        dep(
            "Frosted glass",
            t.frosted_glass,
            "Turn on Frosted glass to adjust backdrop blur.",
            "frosted-glass",
        )
    };
    let px = if t.frosted_glass {
        t.backdrop_blur
    } else {
        0.0
    };
    hits.push(
        effect_hit(
            BACKDROP_BLUR_META,
            "Appearance \u{00B7} Transparency",
            format!("{px:.0} px"),
            "appearance-backdrop-blur",
        )
        .with_parent(blur_dep),
    );
}

const TRANS_TUNING_DISCLOSURE_ID: &str = "appearance-transparency-tuning";
const GLOW_TUNING_DISCLOSURE_ID: &str = "appearance-glow-tuning";
const SHADOW_TUNING_DISCLOSURE_ID: &str = "appearance-shadow-tuning";

const TRANS_CHILD_PREFIXES: &[&str] = &[
    "appearance-bg-transparency",
    "appearance-raised-transparency",
    "settings-switch-frosted-glass",
    "settings-disclosure-appearance-transparency-tuning",
    "appearance-backdrop-blur",
    "appearance-unfocused-mult",
];
const GLOW_CHILD_PREFIXES: &[&str] = &[
    "appearance-open-bar-glow",
    "settings-disclosure-appearance-glow-tuning",
    "appearance-glow-blur",
    "appearance-glow-spread",
];
const SHADOW_CHILD_PREFIXES: &[&str] = &[
    "appearance-open-bar-shadow",
    "settings-disclosure-appearance-shadow-tuning",
    "appearance-shadow-blur",
    "appearance-shadow-spread",
    "appearance-shadow-offset-y",
];

struct BarEffectHitSpec<'a> {
    meta: SearchMeta,
    parent_on: bool,
    parent_label: &'static str,
    parent_key: &'static str,
    bar_on: bool,
    button_key: &'static str,
    reason: &'static str,
    entries: &'a [(SearchMeta, String, &'static str)],
}

fn bar_effect_override_active(state: &SettingsState) -> bool {
    !linked::bar_is_transparent(state) && linked::bar_decoration_override_active(state)
}

fn push_bar_effect_hits(
    state: &SettingsState,
    query: &SearchQuery,
    hits: &mut Vec<SearchResult>,
    spec: BarEffectHitSpec<'_>,
) {
    if spec.meta.matches(query) {
        let (effective, _) =
            linked::bar_effect_effective(state, spec.parent_on, spec.parent_label, spec.bar_on);
        let mut hit = effect_hit(
            spec.meta,
            "Appearance \u{00B7} Effects",
            effective,
            spec.button_key,
        );
        if !spec.parent_on && !bar_effect_override_active(state) {
            hit = hit.with_parent(dep(spec.parent_label, false, spec.reason, spec.parent_key));
        }
        hits.push(hit);
    }
    let child_reason = match spec.parent_key {
        "element-glow" => "Turn on Element glow to customize this setting.",
        _ => "Turn on Drop shadow to customize this setting.",
    };
    push_dependent_hits(
        query,
        hits,
        DependentHitGroup {
            dest: "Appearance \u{00B7} Effects",
            entries: spec.entries,
            parent: dep(
                spec.parent_label,
                spec.parent_on,
                child_reason,
                spec.parent_key,
            ),
        },
    );
}

#[derive(Clone, Copy)]
enum EffectKind {
    Glow,
    Shadow,
}

fn push_effect_hits(
    state: &SettingsState,
    query: &SearchQuery,
    hits: &mut Vec<SearchResult>,
    kind: EffectKind,
) {
    let tokens = &state.theme_snapshot.tokens;
    let fx = &state.look.effects;
    let glow_entries = [
        (
            GLOW_BLUR_META,
            format!("{:.0} px", tokens.effects.glow_blur),
            "appearance-glow-blur",
        ),
        (
            GLOW_SPREAD_META,
            format!("{:.0} px", tokens.effects.glow_spread),
            "appearance-glow-spread",
        ),
    ];
    let shadow_entries = [
        (
            SHADOW_BLUR_META,
            format!("{:.0} px", tokens.effects.shadow_blur),
            "appearance-shadow-blur",
        ),
        (
            SHADOW_SPREAD_META,
            format!("{:.0} px", tokens.effects.shadow_spread),
            "appearance-shadow-spread",
        ),
        (
            SHADOW_OFFSET_Y_META,
            format!("{:.0} px", tokens.effects.shadow_offset_y),
            "appearance-shadow-offset-y",
        ),
    ];
    let spec = match kind {
        EffectKind::Glow => BarEffectHitSpec {
            meta: BAR_GLOW_META,
            parent_on: fx.glow_on,
            parent_label: "Element glow",
            parent_key: "element-glow",
            bar_on: fx.bar_glow,
            button_key: "appearance-open-bar-glow",
            reason: "Turn on Element glow to customize bar glow.",
            entries: &glow_entries,
        },
        EffectKind::Shadow => BarEffectHitSpec {
            meta: BAR_SHADOW_META,
            parent_on: fx.shadow_on,
            parent_label: "Drop shadow",
            parent_key: "drop-shadow",
            bar_on: fx.bar_shadow,
            button_key: "appearance-open-bar-shadow",
            reason: "Turn on Drop shadow to customize bar shadow.",
            entries: &shadow_entries,
        },
    };
    push_bar_effect_hits(state, query, hits, spec);
}

fn push_motion_hits(state: &SettingsState, query: &SearchQuery, hits: &mut Vec<SearchResult>) {
    if !SLIDE_GAP_META.matches(query) {
        return;
    }
    let motion = &state.theme_snapshot.tokens.motion;
    hits.push(
        effect_hit(
            SLIDE_GAP_META,
            "Appearance \u{00B7} Motion",
            format!("{:.0} px", motion.workspace_slide_gap),
            "appearance-workspace-slide-gap",
        )
        .with_parent(dep(
            "Animations",
            motion.animations_enabled,
            "Turn on Animations to adjust workspace slide gap.",
            "animations",
        )),
    );
}

pub(super) fn matches_query(query: &SearchQuery) -> bool {
    EFFECT_METAS.iter().any(|meta| meta.matches(query))
}

struct EffectSlider {
    key: &'static str,
    get: fn(&SettingsState) -> &SliderFieldState,
    get_mut: fn(&mut SettingsState) -> &mut SliderFieldState,
    snaps: &'static [f64],
    apply: fn(&mut SettingsState, f64, &mut Tx),
}

fn slider_row(state: &SettingsState, spec: RowSpec<'static>, field: EffectSlider) -> El {
    let slider = slider_field_el(
        state,
        &state.look,
        field.key,
        spec.title,
        field.get,
        field.get_mut,
        field.snaps,
        spec.disabled,
        field.apply,
    );
    option_row(&state.look, spec, slider)
}

pub(super) fn transparency_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let mut rows = Vec::new();
    let t = &state.theme_snapshot.tokens.transparency;
    let enabled = t.is_enabled();

    opacity_rows(state, query, &mut rows, enabled);
    glass_rows(state, query, &mut rows, enabled);
    group_card(look, rows)
}

fn opacity_rows(
    state: &SettingsState,
    query: &SearchQuery,
    rows: &mut Vec<Option<El>>,
    enabled: bool,
) {
    let look = &state.look;
    if any_matches(query, TRANS_PARENT_METAS) {
        rows.push(Some(switch_row(
            look,
            TRANSPARENCY_ENABLED_META.row_spec(),
            enabled,
            |s, on, tx| {
                s.set_transparency_enabled(on);
                if !on {
                    let _ = focus_parent_if_collapsed(
                        tx,
                        "settings-switch-transparency-enabled",
                        TRANS_CHILD_PREFIXES,
                    );
                }
            },
        )));
    }

    if !enabled {
        return;
    }

    if BG_TRANSPARENCY_META.matches(query) {
        rows.push(Some(slider_row(
            state,
            BG_TRANSPARENCY_META.row_spec().indented(),
            EffectSlider {
                key: "appearance-bg-transparency",
                get: |s| &s.bg_transparency,
                get_mut: |s| &mut s.bg_transparency,
                snaps: &[],
                apply: apply_background_transparency,
            },
        )));
    }

    if RAISED_TRANSPARENCY_META.matches(query) {
        rows.push(Some(slider_row(
            state,
            RAISED_TRANSPARENCY_META.row_spec().indented(),
            EffectSlider {
                key: "appearance-raised-transparency",
                get: |s| &s.raised_transparency,
                get_mut: |s| &mut s.raised_transparency,
                snaps: &[],
                apply: apply_raised_transparency,
            },
        )));
    }
}

fn glass_rows(
    state: &SettingsState,
    query: &SearchQuery,
    rows: &mut Vec<Option<El>>,
    enabled: bool,
) {
    if !enabled {
        return;
    }
    let t = &state.theme_snapshot.tokens.transparency;
    if FROSTED_GLASS_META.matches(query) || BACKDROP_BLUR_META.matches(query) {
        rows.push(Some(frosted_glass_switch(&state.look, t.frosted_glass)));
    }
    if let Some(tuning) = glass_tuning_disclosure(state, query, t.frosted_glass) {
        rows.push(Some(tuning));
    }
}

fn frosted_glass_switch(look: &KylverLook, checked: bool) -> El {
    switch_row(
        look,
        FROSTED_GLASS_META.row_spec().indented(),
        checked,
        |s, on, tx| {
            s.patch_transparency(TransparencyOverride {
                frosted_glass: Some(on),
                ..TransparencyOverride::default()
            });
            if !on {
                if !s.theme_snapshot.tokens.transparency.is_enabled() {
                    let _ = focus_parent_if_collapsed(
                        tx,
                        "settings-switch-transparency-enabled",
                        TRANS_CHILD_PREFIXES,
                    );
                } else {
                    let _ = focus_parent_if_collapsed(
                        tx,
                        "settings-switch-frosted-glass",
                        &["appearance-backdrop-blur"],
                    );
                }
            }
        },
    )
}

fn glass_tuning_disclosure(
    state: &SettingsState,
    query: &SearchQuery,
    frosted_glass: bool,
) -> Option<El> {
    let show_blur = frosted_glass && BACKDROP_BLUR_META.matches(query);
    let show_unfocused = UNFOCUSED_MULT_META.matches(query);
    if !show_blur && !show_unfocused {
        return None;
    }
    let look = &state.look;
    let expanded = state.is_disclosure_open(TRANS_TUNING_DISCLOSURE_ID, !query.is_empty());
    let summary = if frosted_glass {
        "Blur & unfocused"
    } else {
        "Unfocused"
    };
    let spec = DisclosureSpec::new(
        TRANS_TUNING_DISCLOSURE_ID,
        "Transparency tuning",
        "Adjust backdrop blur radius and unfocused window transparency scaling.",
        expanded,
    )
    .indented()
    .summary(summary);
    Some(disclosure_row(look, spec, || {
        let mut sliders = Vec::new();
        if show_blur {
            sliders.push((
                BACKDROP_BLUR_META,
                EffectSlider {
                    key: "appearance-backdrop-blur",
                    get: |s| &s.backdrop_blur,
                    get_mut: |s| &mut s.backdrop_blur,
                    snaps: &[],
                    apply: apply_backdrop_blur,
                },
            ));
        }
        if show_unfocused {
            sliders.push((
                UNFOCUSED_MULT_META,
                EffectSlider {
                    key: "appearance-unfocused-mult",
                    get: |s| &s.unfocused_multiplier,
                    get_mut: |s| &mut s.unfocused_multiplier,
                    snaps: UNFOCUSED_SNAPS,
                    apply: apply_unfocused_multiplier,
                },
            ));
        }
        let inner = sliders
            .into_iter()
            .map(|(meta, field)| Some(slider_row(state, meta.row_spec().indented(), field)))
            .collect();
        group_card(look, inner)
    }))
}

pub(super) fn effects_motion_section(
    state: &SettingsState,
    look: &KylverLook,
    query: &SearchQuery,
) -> Option<El> {
    let mut rows = Vec::new();
    for kind in [EffectKind::Glow, EffectKind::Shadow] {
        push_effect_group(state, query, kind, &mut rows);
    }
    motion_rows(state, query, &mut rows);
    group_card(look, rows)
}

struct EffectSwitchSpec<'a> {
    spec: RowSpec<'a>,
    checked: bool,
    child_prefixes: &'static [&'static str],
    patch: fn(bool) -> SurfaceEffectsOverride,
}

fn effect_switch(look: &KylverLook, cfg: EffectSwitchSpec<'_>) -> El {
    let parent_key = format!("settings-switch-{}", cfg.spec.key);
    let patch = cfg.patch;
    let child_prefixes = cfg.child_prefixes;
    switch_row(look, cfg.spec, cfg.checked, move |s, on, tx| {
        s.patch_effects(patch(on));
        if !on {
            let _ = focus_parent_if_collapsed(tx, &parent_key, child_prefixes);
        }
    })
}

enum EffectSwitch {
    Glow,
    Shadow,
}

impl EffectSwitch {
    fn row(self, look: &KylverLook) -> El {
        let fx = &look.effects;
        match self {
            Self::Glow => effect_switch(
                look,
                EffectSwitchSpec {
                    spec: GLOW_META.row_spec(),
                    checked: fx.glow_on,
                    child_prefixes: GLOW_CHILD_PREFIXES,
                    patch: |on| SurfaceEffectsOverride {
                        glow_enabled: Some(on),
                        ..SurfaceEffectsOverride::default()
                    },
                },
            ),
            Self::Shadow => effect_switch(
                look,
                EffectSwitchSpec {
                    spec: SHADOW_META.row_spec(),
                    checked: fx.shadow_on,
                    child_prefixes: SHADOW_CHILD_PREFIXES,
                    patch: |on| SurfaceEffectsOverride {
                        shadow_enabled: Some(on),
                        ..SurfaceEffectsOverride::default()
                    },
                },
            ),
        }
    }
}

struct BarEffectLink {
    meta: SearchMeta,
    parent_on: bool,
    parent_name: &'static str,
    bar_on: bool,
    scroll_key: &'static str,
    focus_key: &'static str,
    button_key: &'static str,
}

fn bar_effect_link_row(state: &SettingsState, spec: BarEffectLink) -> El {
    let (label, tone) =
        linked::bar_effect_effective(state, spec.parent_on, spec.parent_name, spec.bar_on);
    let (scroll_key, focus_key) = if linked::bar_is_transparent(state) {
        ("settings-row-bar-background", "settings-bar-background-0")
    } else {
        (spec.scroll_key, spec.focus_key)
    };
    let origin_scroll = match spec.meta.id {
        "bar-glow" => "settings-row-bar-glow",
        _ => "settings-row-bar-shadow",
    };
    linked::summary_row_with_return(
        &state.look,
        spec.meta.row_spec().indented(),
        SummaryBadge::new(label, tone),
        LinkNav {
            target: LinkTarget {
                row: SettingRowLink {
                    page: SettingsPage::Bar,
                    scroll_key,
                    focus_key,
                },
                button_key: spec.button_key,
                button_label: "Open in Bar",
            },
            return_to: SettingRowLink {
                page: SettingsPage::Appearance,
                scroll_key: origin_scroll,
                focus_key: spec.button_key,
            },
        },
    )
}

struct EffectGroupSpec<'a> {
    parent_metas: &'static [SearchMeta],
    switch: EffectSwitch,
    parent_on: bool,
    bar_link: BarEffectLink,
    disclosure_id: &'static str,
    disclosure_title: &'static str,
    disclosure_desc: &'static str,
    disclosure_summary: &'static str,
    sliders: &'a [(SearchMeta, EffectSlider)],
}

const GLOW_SLIDERS: &[(SearchMeta, EffectSlider)] = &[
    (
        GLOW_BLUR_META,
        EffectSlider {
            key: "appearance-glow-blur",
            get: |s| &s.glow_blur,
            get_mut: |s| &mut s.glow_blur,
            snaps: &[],
            apply: apply_glow_blur,
        },
    ),
    (
        GLOW_SPREAD_META,
        EffectSlider {
            key: "appearance-glow-spread",
            get: |s| &s.glow_spread,
            get_mut: |s| &mut s.glow_spread,
            snaps: ZERO_SNAP,
            apply: apply_glow_spread,
        },
    ),
];

const SHADOW_SLIDERS: &[(SearchMeta, EffectSlider)] = &[
    (
        SHADOW_BLUR_META,
        EffectSlider {
            key: "appearance-shadow-blur",
            get: |s| &s.shadow_blur,
            get_mut: |s| &mut s.shadow_blur,
            snaps: &[],
            apply: apply_shadow_blur,
        },
    ),
    (
        SHADOW_SPREAD_META,
        EffectSlider {
            key: "appearance-shadow-spread",
            get: |s| &s.shadow_spread,
            get_mut: |s| &mut s.shadow_spread,
            snaps: ZERO_SNAP,
            apply: apply_shadow_spread,
        },
    ),
    (
        SHADOW_OFFSET_Y_META,
        EffectSlider {
            key: "appearance-shadow-offset-y",
            get: |s| &s.shadow_offset_y,
            get_mut: |s| &mut s.shadow_offset_y,
            snaps: ZERO_SNAP,
            apply: apply_shadow_offset_y,
        },
    ),
];

fn effect_group_rows(
    state: &SettingsState,
    query: &SearchQuery,
    group: EffectGroupSpec<'_>,
    rows: &mut Vec<Option<El>>,
) {
    let look = &state.look;
    if any_matches(query, group.parent_metas) {
        rows.push(Some(group.switch.row(look)));
    }
    if !group.parent_on && !bar_effect_override_active(state) {
        return;
    }
    if group.bar_link.meta.matches(query) {
        rows.push(Some(bar_effect_link_row(state, group.bar_link)));
    }
    if !group.parent_on {
        return;
    }
    let matching: Vec<&(SearchMeta, EffectSlider)> = group
        .sliders
        .iter()
        .filter(|(meta, _)| meta.matches(query))
        .collect();
    if matching.is_empty() {
        return;
    }
    let expanded = state.is_disclosure_open(group.disclosure_id, !query.is_empty());
    let spec = DisclosureSpec::new(
        group.disclosure_id,
        group.disclosure_title,
        group.disclosure_desc,
        expanded,
    )
    .indented()
    .summary(group.disclosure_summary);
    rows.push(Some(disclosure_row(look, spec, || {
        let inner = matching
            .into_iter()
            .map(|(meta, field)| {
                Some(slider_row(
                    state,
                    meta.row_spec().indented(),
                    EffectSlider {
                        key: field.key,
                        get: field.get,
                        get_mut: field.get_mut,
                        snaps: field.snaps,
                        apply: field.apply,
                    },
                ))
            })
            .collect();
        group_card(look, inner)
    })));
}

fn push_effect_group(
    state: &SettingsState,
    query: &SearchQuery,
    kind: EffectKind,
    rows: &mut Vec<Option<El>>,
) {
    let fx = &state.look.effects;
    let spec = match kind {
        EffectKind::Glow => EffectGroupSpec {
            parent_metas: GLOW_PARENT_METAS,
            switch: EffectSwitch::Glow,
            parent_on: fx.glow_on,
            bar_link: BarEffectLink {
                meta: BAR_GLOW_META,
                parent_on: fx.glow_on,
                parent_name: "Element glow",
                bar_on: fx.bar_glow,
                scroll_key: "settings-row-bar-glow",
                focus_key: "settings-switch-bar-glow",
                button_key: "appearance-open-bar-glow",
            },
            disclosure_id: GLOW_TUNING_DISCLOSURE_ID,
            disclosure_title: "Glow tuning",
            disclosure_desc: "Fine-tune ambient glow blur radius and spread.",
            disclosure_summary: "Blur & spread",
            sliders: GLOW_SLIDERS,
        },
        EffectKind::Shadow => EffectGroupSpec {
            parent_metas: SHADOW_PARENT_METAS,
            switch: EffectSwitch::Shadow,
            parent_on: fx.shadow_on,
            bar_link: BarEffectLink {
                meta: BAR_SHADOW_META,
                parent_on: fx.shadow_on,
                parent_name: "Drop shadow",
                bar_on: fx.bar_shadow,
                scroll_key: "settings-row-bar-shadow",
                focus_key: "settings-switch-bar-shadow",
                button_key: "appearance-open-bar-shadow",
            },
            disclosure_id: SHADOW_TUNING_DISCLOSURE_ID,
            disclosure_title: "Shadow tuning",
            disclosure_desc: "Fine-tune drop shadow blur, spread, and vertical offset.",
            disclosure_summary: "Blur, spread & offset",
            sliders: SHADOW_SLIDERS,
        },
    };
    effect_group_rows(state, query, spec, rows);
}

fn motion_rows(state: &SettingsState, query: &SearchQuery, rows: &mut Vec<Option<El>>) {
    let look = &state.look;
    let motion = &state.theme_snapshot.tokens.motion;
    if ANIMATIONS_META.matches(query) || SLIDE_GAP_META.matches(query) {
        rows.push(Some(switch_row(
            look,
            ANIMATIONS_META.row_spec(),
            motion.animations_enabled,
            |s, on, tx| {
                s.patch_motion(MotionOverride {
                    animations_enabled: Some(on),
                    ..MotionOverride::default()
                });
                if !on {
                    let _ = focus_parent_if_collapsed(
                        tx,
                        "settings-switch-animations",
                        &["appearance-workspace-slide-gap"],
                    );
                }
            },
        )));
    }

    if motion.animations_enabled && SLIDE_GAP_META.matches(query) {
        rows.push(Some(slider_row(
            state,
            SLIDE_GAP_META.row_spec().indented(),
            EffectSlider {
                key: "appearance-workspace-slide-gap",
                get: |s| &s.workspace_slide_gap,
                get_mut: |s| &mut s.workspace_slide_gap,
                snaps: &[],
                apply: apply_workspace_slide_gap,
            },
        )));
    }
}
