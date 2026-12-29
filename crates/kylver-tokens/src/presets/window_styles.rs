// SPDX-License-Identifier: MIT

use crate::window_styles::{
    BorderEdges, BorderEffect, BorderPlacement, BorderStyleConfig, GlowLayerConfig, GlowPlacement,
    GlowStyleConfig, ShadowLayerConfig, ShadowStyleConfig, StyleColorRef, WindowStateStyleConfig,
    WindowStyleDefaults,
};

#[derive(Clone, Copy)]
enum ColorSpec {
    Tok(&'static str),
    Rgb(u8, u8, u8),
}

impl ColorSpec {
    fn into_ref(self) -> StyleColorRef {
        match self {
            Self::Tok(name) => StyleColorRef::token(name),
            Self::Rgb(r, g, b) => StyleColorRef::hex_rgb(r, g, b),
        }
    }
}

#[derive(Clone, Copy)]
struct BorderSpec {
    enabled: bool,
    color: ColorSpec,
    thickness: f32,
    edges: BorderEdges,
}

impl BorderSpec {
    const fn solid(color: ColorSpec, thickness: f32) -> Self {
        Self {
            enabled: true,
            color,
            thickness,
            edges: BorderEdges::All,
        }
    }

    const fn disabled(mut self) -> Self {
        self.enabled = false;
        self
    }

    const fn with_edges(mut self, edges: BorderEdges) -> Self {
        self.edges = edges;
        self
    }

    fn build(self) -> BorderStyleConfig {
        BorderStyleConfig {
            enabled: self.enabled,
            color: self.color.into_ref(),
            thickness: self.thickness,
            opacity: 1.0,
            placement: BorderPlacement::Outside,
            edges: self.edges,
            effect: BorderEffect::Solid,
        }
    }
}

#[derive(Clone, Copy)]
struct GlowSpec {
    color: ColorSpec,
    opacity: f32,
    blur: f32,
    spread: f32,
}

impl GlowSpec {
    fn build(self) -> GlowLayerConfig {
        GlowLayerConfig {
            color: self.color.into_ref(),
            placement: GlowPlacement::Outer,
            opacity: self.opacity,
            blur: self.blur,
            spread: self.spread,
        }
    }
}

#[derive(Clone, Copy)]
struct ShadowSpec {
    color: ColorSpec,
    opacity: f32,
    blur: f32,
    spread: f32,
    offset_y: f32,
}

impl ShadowSpec {
    fn build(self) -> ShadowLayerConfig {
        ShadowLayerConfig {
            color: self.color.into_ref(),
            opacity: self.opacity,
            blur: self.blur,
            spread: self.spread,
            offset_x: 0.0,
            offset_y: self.offset_y,
        }
    }
}

#[derive(Clone, Copy)]
struct StateSpec {
    border: BorderSpec,
    glows: &'static [GlowSpec],
    shadows: &'static [ShadowSpec],
}

impl StateSpec {
    fn build(self) -> WindowStateStyleConfig {
        let glows: Vec<GlowLayerConfig> = self.glows.iter().copied().map(GlowSpec::build).collect();
        let shadows: Vec<ShadowLayerConfig> = self
            .shadows
            .iter()
            .copied()
            .map(ShadowSpec::build)
            .collect();
        WindowStateStyleConfig {
            use_at_rest: false,
            border: self.border.build(),
            glow: GlowStyleConfig {
                enabled: !glows.is_empty(),
                layers: glows,
            },
            shadow: ShadowStyleConfig {
                enabled: !shadows.is_empty(),
                layers: shadows,
            },
        }
    }
}

struct ThemeStyleSpec {
    at_rest: StateSpec,
    focused: StateSpec,
    dragging: StateSpec,
    moving: StateSpec,
}

impl ThemeStyleSpec {
    fn build(&self) -> WindowStyleDefaults {
        WindowStyleDefaults {
            at_rest: self.at_rest.build(),
            focused: self.focused.build(),
            dragging: self.dragging.build(),
            moving: self.moving.build(),
        }
    }
}

const EVERFJORD_SH: ColorSpec = ColorSpec::Rgb(0x0f, 0x18, 0x21);
const EVERFJORD_FOCUS_SH: ColorSpec = ColorSpec::Rgb(0x10, 0x1c, 0x26);
const EVERFJORD_SPEC: ThemeStyleSpec = ThemeStyleSpec {
    at_rest: StateSpec {
        border: BorderSpec::solid(ColorSpec::Tok("border.base"), 1.0),
        glows: &[],
        shadows: &[
            ShadowSpec {
                color: EVERFJORD_SH,
                opacity: 0.24,
                blur: 5.0,
                spread: -1.0,
                offset_y: 2.0,
            },
            ShadowSpec {
                color: EVERFJORD_SH,
                opacity: 0.26,
                blur: 22.0,
                spread: -1.0,
                offset_y: 7.0,
            },
        ],
    },
    focused: StateSpec {
        border: BorderSpec::solid(ColorSpec::Tok("border.accent"), 3.0)
            .with_edges(BorderEdges::Top),
        glows: &[],
        shadows: &[
            ShadowSpec {
                color: EVERFJORD_FOCUS_SH,
                opacity: 0.65,
                blur: 5.0,
                spread: 1.0,
                offset_y: 2.0,
            },
            ShadowSpec {
                color: EVERFJORD_FOCUS_SH,
                opacity: 0.45,
                blur: 22.0,
                spread: 2.0,
                offset_y: 8.0,
            },
        ],
    },
    dragging: StateSpec {
        border: BorderSpec::solid(ColorSpec::Tok("text.warning"), 3.0).with_edges(BorderEdges::Top),
        glows: &[],
        shadows: &[
            ShadowSpec {
                color: EVERFJORD_SH,
                opacity: 0.30,
                blur: 9.0,
                spread: -1.0,
                offset_y: 4.0,
            },
            ShadowSpec {
                color: EVERFJORD_SH,
                opacity: 0.38,
                blur: 32.0,
                spread: -3.0,
                offset_y: 14.0,
            },
        ],
    },
    moving: StateSpec {
        border: BorderSpec::solid(ColorSpec::Tok("text.muted"), 1.0),
        glows: &[],
        shadows: &[
            ShadowSpec {
                color: EVERFJORD_SH,
                opacity: 0.18,
                blur: 4.0,
                spread: -1.0,
                offset_y: 1.0,
            },
            ShadowSpec {
                color: EVERFJORD_SH,
                opacity: 0.18,
                blur: 12.0,
                spread: -1.0,
                offset_y: 4.0,
            },
        ],
    },
};

const EVERFOREST_SH: ColorSpec = ColorSpec::Rgb(0x00, 0x00, 0x00);
const EVERFOREST_SPEC: ThemeStyleSpec = ThemeStyleSpec {
    at_rest: StateSpec {
        border: BorderSpec::solid(ColorSpec::Rgb(0x7a, 0x84, 0x78), 1.0).disabled(),
        glows: &[],
        shadows: &[
            ShadowSpec {
                color: EVERFOREST_SH,
                opacity: 0.18,
                blur: 4.0,
                spread: 0.0,
                offset_y: 1.0,
            },
            ShadowSpec {
                color: EVERFOREST_SH,
                opacity: 0.30,
                blur: 14.0,
                spread: -1.0,
                offset_y: 4.0,
            },
        ],
    },
    focused: StateSpec {
        border: BorderSpec::solid(ColorSpec::Tok("border.accent"), 2.0)
            .with_edges(BorderEdges::Bottom),
        glows: &[],
        shadows: &[
            ShadowSpec {
                color: EVERFOREST_SH,
                opacity: 0.65,
                blur: 2.0,
                spread: 1.0,
                offset_y: 1.0,
            },
            ShadowSpec {
                color: EVERFOREST_SH,
                opacity: 0.36,
                blur: 16.0,
                spread: -1.0,
                offset_y: 5.0,
            },
        ],
    },
    dragging: StateSpec {
        border: BorderSpec::solid(ColorSpec::Tok("border.accent"), 2.0),
        glows: &[],
        shadows: &[
            ShadowSpec {
                color: EVERFOREST_SH,
                opacity: 0.24,
                blur: 6.0,
                spread: 0.0,
                offset_y: 2.0,
            },
            ShadowSpec {
                color: EVERFOREST_SH,
                opacity: 0.40,
                blur: 20.0,
                spread: -1.0,
                offset_y: 7.0,
            },
        ],
    },
    moving: StateSpec {
        border: BorderSpec::solid(ColorSpec::Tok("text.muted"), 1.0),
        glows: &[],
        shadows: &[
            ShadowSpec {
                color: EVERFOREST_SH,
                opacity: 0.16,
                blur: 4.0,
                spread: 0.0,
                offset_y: 1.0,
            },
            ShadowSpec {
                color: EVERFOREST_SH,
                opacity: 0.22,
                blur: 12.0,
                spread: -1.0,
                offset_y: 3.0,
            },
        ],
    },
};

const TOKYO_SH: ColorSpec = ColorSpec::Rgb(0x0c, 0x0d, 0x14);
const TOKYO_NIGHT_SPEC: ThemeStyleSpec = ThemeStyleSpec {
    at_rest: StateSpec {
        border: BorderSpec::solid(ColorSpec::Rgb(0x55, 0x5f, 0x85), 1.0),
        glows: &[],
        shadows: &[ShadowSpec {
            color: TOKYO_SH,
            opacity: 0.42,
            blur: 22.0,
            spread: -1.0,
            offset_y: 7.0,
        }],
    },
    focused: StateSpec {
        border: BorderSpec::solid(ColorSpec::Rgb(0x7d, 0xcf, 0xff), 2.0),
        glows: &[GlowSpec {
            color: ColorSpec::Tok("border.accent"),
            opacity: 0.40,
            blur: 20.0,
            spread: 0.0,
        }],
        shadows: &[ShadowSpec {
            color: TOKYO_SH,
            opacity: 0.48,
            blur: 22.0,
            spread: -1.0,
            offset_y: 7.0,
        }],
    },
    dragging: StateSpec {
        border: BorderSpec::solid(ColorSpec::Rgb(0xc7, 0xa9, 0xff), 2.0),
        glows: &[GlowSpec {
            color: ColorSpec::Rgb(0xbb, 0x9a, 0xf7),
            opacity: 0.62,
            blur: 24.0,
            spread: 1.0,
        }],
        shadows: &[ShadowSpec {
            color: TOKYO_SH,
            opacity: 0.56,
            blur: 30.0,
            spread: 0.0,
            offset_y: 11.0,
        }],
    },
    moving: StateSpec {
        border: BorderSpec::solid(ColorSpec::Tok("border.accent"), 2.0),
        glows: &[GlowSpec {
            color: ColorSpec::Tok("border.accent"),
            opacity: 0.24,
            blur: 12.0,
            spread: 0.0,
        }],
        shadows: &[ShadowSpec {
            color: TOKYO_SH,
            opacity: 0.45,
            blur: 21.0,
            spread: -1.0,
            offset_y: 6.0,
        }],
    },
};

const KYLVER_DARK_SH: ColorSpec = ColorSpec::Rgb(0x08, 0x0a, 0x0e);
const KYLVER_DARK_SPEC: ThemeStyleSpec = ThemeStyleSpec {
    at_rest: StateSpec {
        border: BorderSpec::solid(ColorSpec::Rgb(0x5a, 0x65, 0x7d), 1.0),
        glows: &[],
        shadows: &[ShadowSpec {
            color: KYLVER_DARK_SH,
            opacity: 0.45,
            blur: 20.0,
            spread: 0.0,
            offset_y: 6.0,
        }],
    },
    focused: StateSpec {
        border: BorderSpec::solid(ColorSpec::Tok("border.accent"), 2.0)
            .with_edges(BorderEdges::Top),
        glows: &[GlowSpec {
            color: ColorSpec::Tok("border.accent"),
            opacity: 0.45,
            blur: 7.0,
            spread: 1.0,
        }],
        shadows: &[ShadowSpec {
            color: KYLVER_DARK_SH,
            opacity: 0.55,
            blur: 20.0,
            spread: 0.0,
            offset_y: 6.0,
        }],
    },
    dragging: StateSpec {
        border: BorderSpec::solid(ColorSpec::Rgb(0x7e, 0xb4, 0xff), 2.0)
            .with_edges(BorderEdges::Top),
        glows: &[GlowSpec {
            color: ColorSpec::Tok("border.accent"),
            opacity: 0.66,
            blur: 9.0,
            spread: 1.0,
        }],
        shadows: &[ShadowSpec {
            color: KYLVER_DARK_SH,
            opacity: 0.62,
            blur: 26.0,
            spread: 0.0,
            offset_y: 10.0,
        }],
    },
    moving: StateSpec {
        border: BorderSpec::solid(ColorSpec::Rgb(0x67, 0xd4, 0xf1), 2.0),
        glows: &[GlowSpec {
            color: ColorSpec::Rgb(0x67, 0xd4, 0xf1),
            opacity: 0.23,
            blur: 7.0,
            spread: 0.0,
        }],
        shadows: &[ShadowSpec {
            color: KYLVER_DARK_SH,
            opacity: 0.58,
            blur: 24.0,
            spread: 0.0,
            offset_y: 8.0,
        }],
    },
};

const CATPPUCCIN_SH: ColorSpec = ColorSpec::Rgb(0x11, 0x11, 0x1b);
const CATPPUCCIN_SPEC: ThemeStyleSpec = ThemeStyleSpec {
    at_rest: StateSpec {
        border: BorderSpec::solid(ColorSpec::Rgb(0x75, 0x72, 0x8f), 1.0),
        glows: &[],
        shadows: &[
            ShadowSpec {
                color: CATPPUCCIN_SH,
                opacity: 0.42,
                blur: 22.0,
                spread: -1.0,
                offset_y: 7.0,
            },
            ShadowSpec {
                color: CATPPUCCIN_SH,
                opacity: 0.24,
                blur: 6.0,
                spread: 0.0,
                offset_y: 2.0,
            },
        ],
    },
    focused: StateSpec {
        border: BorderSpec::solid(ColorSpec::Rgb(0xcb, 0xa6, 0xf7), 2.0),
        glows: &[GlowSpec {
            color: ColorSpec::Rgb(0xcb, 0xa6, 0xf7),
            opacity: 0.22,
            blur: 18.0,
            spread: 0.0,
        }],
        shadows: &[
            ShadowSpec {
                color: CATPPUCCIN_SH,
                opacity: 0.50,
                blur: 26.0,
                spread: -1.0,
                offset_y: 8.0,
            },
            ShadowSpec {
                color: CATPPUCCIN_SH,
                opacity: 0.28,
                blur: 8.0,
                spread: 0.0,
                offset_y: 3.0,
            },
        ],
    },
    dragging: StateSpec {
        border: BorderSpec::solid(ColorSpec::Rgb(0xf5, 0xc2, 0xe7), 2.0),
        glows: &[GlowSpec {
            color: ColorSpec::Rgb(0xf5, 0xc2, 0xe7),
            opacity: 0.26,
            blur: 22.0,
            spread: 1.0,
        }],
        shadows: &[
            ShadowSpec {
                color: CATPPUCCIN_SH,
                opacity: 0.58,
                blur: 34.0,
                spread: -1.0,
                offset_y: 12.0,
            },
            ShadowSpec {
                color: CATPPUCCIN_SH,
                opacity: 0.32,
                blur: 10.0,
                spread: 0.0,
                offset_y: 4.0,
            },
        ],
    },
    moving: StateSpec {
        border: BorderSpec::solid(ColorSpec::Tok("border.accent"), 2.0),
        glows: &[GlowSpec {
            color: ColorSpec::Tok("border.accent"),
            opacity: 0.13,
            blur: 14.0,
            spread: 0.0,
        }],
        shadows: &[
            ShadowSpec {
                color: CATPPUCCIN_SH,
                opacity: 0.42,
                blur: 22.0,
                spread: -1.0,
                offset_y: 7.0,
            },
            ShadowSpec {
                color: CATPPUCCIN_SH,
                opacity: 0.24,
                blur: 6.0,
                spread: 0.0,
                offset_y: 2.0,
            },
        ],
    },
};

const NORD_SH: ColorSpec = ColorSpec::Rgb(0x1d, 0x21, 0x29);
const NORD_SPEC: ThemeStyleSpec = ThemeStyleSpec {
    at_rest: StateSpec {
        border: BorderSpec::solid(ColorSpec::Tok("border.base"), 1.0),
        glows: &[],
        shadows: &[ShadowSpec {
            color: NORD_SH,
            opacity: 0.32,
            blur: 16.0,
            spread: -1.0,
            offset_y: 5.0,
        }],
    },
    focused: StateSpec {
        border: BorderSpec::solid(ColorSpec::Tok("border.accent"), 2.0),
        glows: &[],
        shadows: &[ShadowSpec {
            color: NORD_SH,
            opacity: 0.46,
            blur: 22.0,
            spread: -1.0,
            offset_y: 7.0,
        }],
    },
    dragging: StateSpec {
        border: BorderSpec::solid(ColorSpec::Rgb(0x8f, 0xbc, 0xbb), 2.0),
        glows: &[],
        shadows: &[ShadowSpec {
            color: NORD_SH,
            opacity: 0.52,
            blur: 28.0,
            spread: -1.0,
            offset_y: 10.0,
        }],
    },
    moving: StateSpec {
        border: BorderSpec::solid(ColorSpec::Rgb(0x91, 0xa5, 0xbf), 2.0),
        glows: &[],
        shadows: &[ShadowSpec {
            color: NORD_SH,
            opacity: 0.48,
            blur: 24.0,
            spread: -1.0,
            offset_y: 8.0,
        }],
    },
};

const GRUVBOX_SH: ColorSpec = ColorSpec::Rgb(0x14, 0x16, 0x17);
const GRUVBOX_SPEC: ThemeStyleSpec = ThemeStyleSpec {
    at_rest: StateSpec {
        border: BorderSpec::solid(ColorSpec::Rgb(0x92, 0x83, 0x74), 1.0),
        glows: &[],
        shadows: &[ShadowSpec {
            color: GRUVBOX_SH,
            opacity: 0.85,
            blur: 0.0,
            spread: 0.0,
            offset_y: 3.0,
        }],
    },
    focused: StateSpec {
        border: BorderSpec::solid(ColorSpec::Tok("border.accent"), 2.0),
        glows: &[],
        shadows: &[ShadowSpec {
            color: ColorSpec::Rgb(0x1d, 0x20, 0x21),
            opacity: 1.0,
            blur: 0.0,
            spread: 0.0,
            offset_y: 3.0,
        }],
    },
    dragging: StateSpec {
        border: BorderSpec::solid(ColorSpec::Tok("text.warning"), 2.0),
        glows: &[],
        shadows: &[
            ShadowSpec {
                color: ColorSpec::Tok("surface.accent"),
                opacity: 0.80,
                blur: 0.0,
                spread: 0.0,
                offset_y: 3.0,
            },
            ShadowSpec {
                color: GRUVBOX_SH,
                opacity: 0.90,
                blur: 0.0,
                spread: 0.0,
                offset_y: 8.0,
            },
        ],
    },
    moving: StateSpec {
        border: BorderSpec::solid(ColorSpec::Tok("surface.accent"), 2.0),
        glows: &[],
        shadows: &[
            ShadowSpec {
                color: ColorSpec::Tok("border.base"),
                opacity: 1.0,
                blur: 0.0,
                spread: 0.0,
                offset_y: 2.0,
            },
            ShadowSpec {
                color: GRUVBOX_SH,
                opacity: 0.90,
                blur: 0.0,
                spread: 0.0,
                offset_y: 6.0,
            },
        ],
    },
};

const KYLVER_LIGHT_SH: ColorSpec = ColorSpec::Rgb(0x0f, 0x17, 0x2a);
const KYLVER_LIGHT_SPEC: ThemeStyleSpec = ThemeStyleSpec {
    at_rest: StateSpec {
        border: BorderSpec::solid(ColorSpec::Tok("border.base"), 1.0),
        glows: &[],
        shadows: &[ShadowSpec {
            color: KYLVER_LIGHT_SH,
            opacity: 0.12,
            blur: 18.0,
            spread: -2.0,
            offset_y: 6.0,
        }],
    },
    focused: StateSpec {
        border: BorderSpec::solid(ColorSpec::Tok("border.accent"), 3.0)
            .with_edges(BorderEdges::Top),
        glows: &[GlowSpec {
            color: ColorSpec::Tok("surface.accent"),
            opacity: 1.0,
            blur: 0.0,
            spread: 1.0,
        }],
        shadows: &[
            ShadowSpec {
                color: KYLVER_LIGHT_SH,
                opacity: 0.54,
                blur: 6.0,
                spread: 1.0,
                offset_y: 3.0,
            },
            ShadowSpec {
                color: KYLVER_LIGHT_SH,
                opacity: 0.06,
                blur: 4.0,
                spread: 0.0,
                offset_y: 2.0,
            },
        ],
    },
    dragging: StateSpec {
        border: BorderSpec::solid(ColorSpec::Rgb(0x1d, 0x4e, 0xd8), 2.0),
        glows: &[],
        shadows: &[
            ShadowSpec {
                color: KYLVER_LIGHT_SH,
                opacity: 0.19,
                blur: 28.0,
                spread: -3.0,
                offset_y: 12.0,
            },
            ShadowSpec {
                color: KYLVER_LIGHT_SH,
                opacity: 0.08,
                blur: 6.0,
                spread: -1.0,
                offset_y: 3.0,
            },
        ],
    },
    moving: StateSpec {
        border: BorderSpec::solid(ColorSpec::Rgb(0x0e, 0x74, 0x90), 2.0),
        glows: &[],
        shadows: &[
            ShadowSpec {
                color: KYLVER_LIGHT_SH,
                opacity: 0.16,
                blur: 22.0,
                spread: -2.0,
                offset_y: 8.0,
            },
            ShadowSpec {
                color: KYLVER_LIGHT_SH,
                opacity: 0.07,
                blur: 5.0,
                spread: -1.0,
                offset_y: 2.0,
            },
        ],
    },
};

const OSAKA_SH: ColorSpec = ColorSpec::Rgb(0x09, 0x0f, 0x0d);
const OSAKA_JADE_SPEC: ThemeStyleSpec = ThemeStyleSpec {
    at_rest: StateSpec {
        border: BorderSpec::solid(ColorSpec::Rgb(0x70, 0x87, 0x79), 1.0),
        glows: &[],
        shadows: &[ShadowSpec {
            color: OSAKA_SH,
            opacity: 0.32,
            blur: 12.0,
            spread: 0.0,
            offset_y: 4.0,
        }],
    },
    focused: StateSpec {
        border: BorderSpec::solid(ColorSpec::Tok("border.accent"), 2.0)
            .with_edges(BorderEdges::Left),
        glows: &[GlowSpec {
            color: ColorSpec::Tok("border.accent"),
            opacity: 0.40,
            blur: 4.0,
            spread: 1.0,
        }],
        shadows: &[
            ShadowSpec {
                color: OSAKA_SH,
                opacity: 0.40,
                blur: 16.0,
                spread: 0.0,
                offset_y: 5.0,
            },
            ShadowSpec {
                color: OSAKA_SH,
                opacity: 0.24,
                blur: 4.0,
                spread: 0.0,
                offset_y: 1.0,
            },
        ],
    },
    dragging: StateSpec {
        border: BorderSpec::solid(ColorSpec::Rgb(0x8c, 0xd3, 0xcb), 1.0),
        glows: &[GlowSpec {
            color: ColorSpec::Tok("surface.accent"),
            opacity: 0.18,
            blur: 8.0,
            spread: 0.0,
        }],
        shadows: &[
            ShadowSpec {
                color: OSAKA_SH,
                opacity: 0.48,
                blur: 26.0,
                spread: 0.0,
                offset_y: 10.0,
            },
            ShadowSpec {
                color: OSAKA_SH,
                opacity: 0.28,
                blur: 6.0,
                spread: 0.0,
                offset_y: 2.0,
            },
        ],
    },
    moving: StateSpec {
        border: BorderSpec::solid(ColorSpec::Rgb(0x2d, 0xd5, 0xb7), 1.0),
        glows: &[GlowSpec {
            color: ColorSpec::Tok("surface.accent"),
            opacity: 0.22,
            blur: 10.0,
            spread: 0.0,
        }],
        shadows: &[
            ShadowSpec {
                color: OSAKA_SH,
                opacity: 0.44,
                blur: 20.0,
                spread: 0.0,
                offset_y: 7.0,
            },
            ShadowSpec {
                color: OSAKA_SH,
                opacity: 0.24,
                blur: 5.0,
                spread: 0.0,
                offset_y: 2.0,
            },
        ],
    },
};

pub(super) fn everfjord() -> WindowStyleDefaults {
    EVERFJORD_SPEC.build()
}

pub(super) fn everforest() -> WindowStyleDefaults {
    let mut styles = EVERFOREST_SPEC.build();
    styles.at_rest.shadow.enabled = false;
    styles.focused.shadow.layers[0].offset_x = 1.0;
    styles.dragging.use_at_rest = true;
    styles.moving.use_at_rest = true;
    styles
}

pub(super) fn tokyo_night() -> WindowStyleDefaults {
    let mut styles = TOKYO_NIGHT_SPEC.build();
    styles.focused.shadow.enabled = false;
    styles.dragging.shadow.enabled = false;
    styles.moving.shadow.enabled = false;
    styles
}

pub(super) fn kylver_dark() -> WindowStyleDefaults {
    let mut styles = KYLVER_DARK_SPEC.build();
    styles.moving.use_at_rest = true;
    styles
}

pub(super) fn catppuccin_mocha() -> WindowStyleDefaults {
    CATPPUCCIN_SPEC.build()
}

pub(super) fn nord() -> WindowStyleDefaults {
    NORD_SPEC.build()
}

pub(super) fn gruvbox_dark() -> WindowStyleDefaults {
    GRUVBOX_SPEC.build()
}

pub(super) fn kylver_light() -> WindowStyleDefaults {
    let mut styles = KYLVER_LIGHT_SPEC.build();
    styles.focused.shadow.layers[0].offset_x = 3.0;
    styles
}

pub(super) fn osaka_jade() -> WindowStyleDefaults {
    OSAKA_JADE_SPEC.build()
}
