// SPDX-License-Identifier: MIT

//! Rune toolbar tracks, decoration and shadow padding.
use super::{
    BarBackgroundMode, BarChromePalette, BarEdge, FiveZoneBarOptions, FiveZoneSlots, KylverLook,
    bar_border_sides, finite_non_neg,
};
use rune::{El, col, row, spacer};

/// Composes a horizontal (`Top`/`Bottom`) or vertical (`Left`/`Right`) 5-zone bar element tree.
///
/// The edge controls claim their space first. The middle track centers the clock on the bar
/// when possible, or packs the cluster against the trailing edge on a notched display.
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
        slot: options.metrics.status_slot,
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
    slot: f32,
}

impl Tracks<'_> {
    fn track(&self, key: String) -> El {
        if self.horizontal {
            row().key(key).h_full()
        } else {
            col().key(key).w_full()
        }
    }

    fn flexible(&self, el: El) -> El {
        if self.horizontal {
            el.shrink().min_w(0.0)
        } else {
            el.shrink().min_h(0.0)
        }
    }

    fn bounded(&self, el: El) -> El {
        if self.horizontal {
            el.max_w_full()
        } else {
            el.max_h_full()
        }
    }

    fn zone(&self, name: &str, children: impl IntoIterator<Item = El>) -> El {
        self.track(format!("{}-zone-{name}", self.key))
            .gap(self.gap)
            .items_center()
            .clip_rounded(0.0)
            .children(children)
    }

    fn compact_zone(&self, name: &str, children: Vec<El>) -> El {
        // Resize the anchors as well as their track. Fixed-size descendants must obey
        // the same bounds for painting and picking, including a fully collapsed anchor.
        let items = children
            .into_iter()
            .map(|item| self.flexible(item).clip_rounded(0.0));
        self.zone(name, items)
    }

    fn layout(&self, zones: FiveZoneSlots, thickness: f32, beside_right: bool) -> El {
        let FiveZoneSlots {
            left,
            center_begin,
            center,
            center_end,
            right,
        } = zones;
        let cluster = [center_begin, center, center_end];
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
        container
            .child(self.flexible(self.compact_zone("left", left)))
            .child(self.middle(cluster, beside_right))
            .child(self.bounded(self.zone("right", right).justify_end()))
    }

    fn middle(&self, [begin, center, end]: [Vec<El>; 3], beside_right: bool) -> El {
        let begin = self.compact_zone("center-begin", begin);
        let center = self.bounded(self.compact_zone("center", center));
        let end = self.flexible(self.compact_zone("center-end", end));
        let track = self.track(format!("{}-middle", self.key));
        let track = self
            .flexible(track.grow(1.0))
            .items_center()
            .clip_rounded(0.0);
        if beside_right {
            let cluster = track.justify_end().gap(self.gap);
            let cluster = if self.horizontal {
                cluster.pr(self.margin)
            } else {
                cluster.pb(self.margin)
            };
            return cluster.child(self.flexible(begin)).child(center).child(end);
        }
        self.centered(track, [begin, center, end])
    }

    fn centered(&self, track: El, [begin, center, end]: [El; 3]) -> El {
        let spare = (self.span("middle") - self.span("zone-center")).max(0.0);
        // Both neighbours keep their intrinsic flex bases. Under extreme pressure
        // prefer one usable leading control to two slivers, still reserving the clock.
        let leading = self.span("zone-center-begin");
        let single_slot = spare > 0.0 && spare < 2.0 * self.slot;
        let (begin, end) = if single_slot && leading > 0.0 {
            // An intrinsic leading button can be slightly smaller than `spare`.
            // Do not publish the remaining sliver as a second popup anchor.
            (self.capped(begin, spare), self.capped(end, 0.0))
        } else {
            (self.flexible(begin), end)
        };
        // Only the spacer grows, so centering can never take space from a widget.
        // Stop when the clock reaches the output midpoint, accounting for unequal edges.
        let bias = self.span("zone-right") - self.span("zone-left");
        let padding = (spare + bias) * 0.5 - leading;
        track
            .child(self.capped(spacer(), padding.max(0.0)))
            .child(begin)
            .child(center)
            .child(end)
    }

    fn capped(&self, el: El, limit: f32) -> El {
        if self.horizontal {
            el.max_w(limit)
        } else {
            el.max_h(limit)
        }
    }

    fn span(&self, name: &str) -> f32 {
        let size = rune::memo::layout_size(&format!("{}-{name}", self.key)).unwrap_or_default();
        if self.horizontal { size[0] } else { size[1] }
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
