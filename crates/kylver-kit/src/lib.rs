//! Self-contained Kylver look on Rune and `kylver-tokens`: dark-first color conversion, bar
//! metrics, and top-bar UI views shared by compositor chrome and shell UI.

pub mod start_menu;
pub mod top_bar;

use kylver_tokens::Rgba;
use rune::Color;

/// Converts an sRGB [`Rgba`] token into Rune's linear-light [`Color`].
#[must_use]
pub fn to_rune_color(c: Rgba) -> Color {
    Color {
        r: srgb_to_linear(c.r),
        g: srgb_to_linear(c.g),
        b: srgb_to_linear(c.b),
        a: c.a.clamp(0.0, 1.0),
    }
}

fn srgb_to_linear(channel: f32) -> f32 {
    let c = channel.clamp(0.0, 1.0);
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}
