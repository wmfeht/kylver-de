//! Rune toolbar tracks, decoration and shadow padding.
use super::{
    BarBackgroundMode, BarChromePalette, BarEdge, FiveZoneBarOptions, FiveZoneSlots, KylverLook,
    bar_border_sides, finite_non_neg,
};
use rune::{El, col, row, spacer};

/// Composes a horizontal (`Top`/`Bottom`) or vertical (`Left`/`Right`) 5-zone bar element tree.
///
/// In standard mode, the `center` zone is dead-centered using two equal `grow(1.0)` flanking
/// half-tracks (`[left, spacer, center_begin]` and `[center_end, spacer, right]`). When
/// `center_beside_right` is active (on a notched display), the entire
/// `[center_begin, center, center_end]` cluster shifts immediately beside `right`.
#[must_use]
pub fn compose_five_zone_bar(
    options: FiveZoneBarOptions<'_>,
    zones: FiveZoneSlots,
    look: &KylverLook,
) -> El {
    let palette = BarChromePalette::from_look(look, options.background);
    let thickness = options.effective_thickness();
    let margin = options.metrics.edge_margin;
    let gap = finite_non_neg(options.item_gap);
    let radius = corner_radius(&options, look);
    let tracks = Tracks {
        key: options.key,
        horizontal: options.edge.is_horizontal(),
        gap,
        margin,
    };
    let bar = tracks.layout(zones, thickness, options.center_beside_right);
    // Land bar layout shifts (clock ticks, window title changes, workspace badges, output
    // resizes) in a single frame rather than launching multi-frame layout springs across all 5
    // zones; hover/press color springs still animate cleanly under `instant_changes()`.
    // Note: compositor-side frosted glass blur is conveyed via `PanelGlassSpec` (`bar_glass_spec`);
    // calling Rune `El::backdrop_blur` inside an isolated offscreen panel texture only wastes
    // multi-pass GPU blur passes over transparent pixels.
    let mut bar = bar.radius(radius).fill(palette.bg).instant_changes();
    if options.background != BarBackgroundMode::Transparent {
        if options.show_border {
            bar = apply_border(bar, &options, look, &palette);
        }
        bar = apply_effects(bar, &options, look);
    }
    wrap_bleed(bar, &options, thickness)
}

struct Tracks<'a> {
    key: &'a str,
    horizontal: bool,
    gap: f32,
    margin: f32,
}

struct Groups {
    left: El,
    center_begin: El,
    center: El,
    center_end: El,
    right: El,
}

impl Tracks<'_> {
    fn track(&self, key: String) -> El {
        if self.horizontal {
            row().key(key).h_full()
        } else {
            col().key(key).w_full()
        }
    }

    fn zone(&self, name: &str, children: Vec<El>, shrink: bool) -> El {
        let mut group = self.track(format!("{}-zone-{name}", self.key));
        if shrink {
            group = if self.horizontal {
                group.shrink().min_w(0.0)
            } else {
                group.shrink().min_h(0.0)
            };
        }
        group.gap(self.gap).items_center().children(children)
    }

    fn layout(&self, zones: FiveZoneSlots, thickness: f32, beside_right: bool) -> El {
        let groups = Groups {
            left: self.zone("left", zones.left, false),
            center_begin: self.zone("center-begin", zones.center_begin, true),
            center: self.zone("center", zones.center, false),
            center_end: self.zone("center-end", zones.center_end, true),
            right: self.zone("right", zones.right, false),
        };
        let container = if self.horizontal { row() } else { col() };
        let container = container
            .key(self.key)
            .role("toolbar")
            .label("Kylver Status Bar");
        let container = if self.horizontal {
            container.w_full().h(thickness).px(self.margin)
        } else {
            container.w(thickness).h_full().py(self.margin)
        }
        .items_center();
        if beside_right {
            self.notched(container, groups)
        } else {
            self.centered(container, groups)
        }
    }

    fn notched(&self, container: El, groups: Groups) -> El {
        let container = container.child(groups.left).child(spacer());
        let cluster = self
            .track(format!("{}-notched-center-cluster", self.key))
            .items_center()
            .gap(self.gap);
        let cluster = if self.horizontal {
            cluster.pr(self.margin)
        } else {
            cluster.pb(self.margin)
        };
        container
            .child(
                cluster
                    .child(groups.center_begin)
                    .child(groups.center)
                    .child(groups.center_end),
            )
            .child(groups.right)
    }

    fn centered(&self, container: El, groups: Groups) -> El {
        // Both halves grow equally. Only the leading half yields its min-content size,
        // so the trailing widgets remain visible on narrow outputs.
        let leading = if self.horizontal {
            row()
                .key(format!("{}-half-left", self.key))
                .grow(1.0)
                .min_w(0.0)
                .h_full()
        } else {
            col()
                .key(format!("{}-half-top", self.key))
                .grow(1.0)
                .min_h(0.0)
                .w_full()
        }
        .items_center()
        .child(groups.left)
        .child(spacer())
        .child(groups.center_begin);
        let trailing = if self.horizontal {
            row()
                .key(format!("{}-half-right", self.key))
                .grow(1.0)
                .h_full()
        } else {
            col()
                .key(format!("{}-half-bottom", self.key))
                .grow(1.0)
                .w_full()
        }
        .items_center()
        .child(groups.center_end)
        .child(spacer())
        .child(groups.right);
        container
            .child(leading)
            .child(groups.center)
            .child(trailing)
    }
}

fn corner_radius(options: &FiveZoneBarOptions<'_>, look: &KylverLook) -> f32 {
    if options.floating {
        if options.background != BarBackgroundMode::Transparent
            && let Some(dec) = look.active_bar_decoration_border(true)
        {
            dec.corner_radius.unwrap_or_else(|| look.round(10.0))
        } else {
            look.round(10.0)
        }
    } else {
        options.metrics.corner_radius
    }
}

fn apply_border(
    mut bar: El,
    options: &FiveZoneBarOptions<'_>,
    look: &KylverLook,
    palette: &BarChromePalette,
) -> El {
    if options.floating
        && let Some(dec) = look.active_bar_decoration_border(true)
    {
        if let Some(border) = dec.border {
            bar = border.apply_to(bar);
        }
        return bar;
    }
    apply_palette_border(bar, options, palette)
}

fn apply_palette_border(
    bar: El,
    options: &FiveZoneBarOptions<'_>,
    palette: &BarChromePalette,
) -> El {
    let bw = options.metrics.border_width;
    if palette.border.a > 0.0
        && let Some(sides) =
            bar_border_sides(options.edge, options.floating, bw, options.show_border)
    {
        return if options.floating {
            bar.border(bw, palette.border)
        } else {
            bar.border_sides(sides, palette.border)
        };
    }
    bar
}

fn apply_effects(mut bar: El, options: &FiveZoneBarOptions<'_>, look: &KylverLook) -> El {
    if let Some(dec) = look.active_bar_decoration_effects(options.floating) {
        bar = dec.apply_effects_to(bar);
    } else if let Some(fx) = options.effects {
        if fx.glow_on || fx.shadow_on {
            bar = fx.apply_to(bar);
        }
    } else if options.floating && look.effects.glow_on {
        bar = look.effects.apply_to(bar);
    }
    bar
}

struct Bleed {
    inward: f32,
    outer: f32,
    side: f32,
}

impl Bleed {
    fn from_options(options: &FiveZoneBarOptions<'_>) -> Self {
        let inward = finite_non_neg(options.shadow_bleed);
        let (outer, side) = if options.floating {
            (
                finite_non_neg(options.shadow_bleed_outer),
                finite_non_neg(options.shadow_bleed_side),
            )
        } else {
            (0.0, 0.0)
        };
        Self {
            inward,
            outer,
            side,
        }
    }

    fn has_padding(&self) -> bool {
        self.inward > 0.0 || self.outer > 0.0 || self.side > 0.0
    }
}

fn wrap_bleed(bar: El, options: &FiveZoneBarOptions<'_>, thickness: f32) -> El {
    let bleed = Bleed::from_options(options);
    if !bleed.has_padding() {
        return bar;
    }
    let bar = bar.hit();
    let total = thickness + bleed.outer + bleed.inward;
    let (start, end) = match options.edge {
        BarEdge::Top | BarEdge::Left => (bleed.outer, bleed.inward),
        BarEdge::Bottom | BarEdge::Right => (bleed.inward, bleed.outer),
    };
    if options.edge.is_horizontal() {
        col()
            .key(format!("{}-bleed-wrap", options.key))
            .w_full()
            .h(total)
            .px(bleed.side)
            .pt(start)
            .pb(end)
            .child(bar)
    } else {
        row()
            .key(format!("{}-bleed-wrap", options.key))
            .h_full()
            .w(total)
            .py(bleed.side)
            .pl(start)
            .pr(end)
            .child(bar)
    }
}
