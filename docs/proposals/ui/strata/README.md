# Kylver design standards from Strata

**Proposed standard for Kylver contributors.** Use this with the [component proposals](../README.md) and the [Strata capture index](./captures.md). The measurements below describe Strata at `f1e0c73792835b311f3468b7ff7bf390735b0822`. “Kylver” and “check” paragraphs are recommendations for review. They do not change the shipped theme or select a winning typeface.

**Start with the task.** Keep navigation stable, put the current value beside its label, reserve accent for the active choice or next action, and keep recovery in the same place as the error. Change the width, theme or corner setting and the user should still know where to look and which key will work.

- [Shape and spacing](#shape-and-spacing) · [Information density](#information-density) · [Alignment](#horizontal-and-vertical-alignment) · [Type and icons](#type-and-icons) · [Color and contrast](#color-and-contrast)
- [Settings](#settings) · [Collections and search](#collections-and-search) · [Menus and dialogs](#menus-and-dialogs)
- [Feedback and motion](#feedback-and-motion) · [Kylver surfaces](#kylver-surfaces) · [Review checklist](#review-checklist)

## Shape and spacing

| General · 60% | General · 0% |
| --- | --- |
| ![General · 60%](./images/general-tokyo-night-60.webp) | ![General · 0%](./images/general-tokyo-night-0.webp) |

**Observed.** The two views use the same content, scale, density and JetBrains Mono. The navigation selection, search well and window perimeter change curvature. The controls keep their size and text position. The effect is subtle at thumbnail size; open either capture at 100%. In the [Kylver studies](../README.md) type and shape change together: Inter with rounded corners, FiraCode Nerd Font with square corners. Use these Strata pairs to isolate shape.

### One multiplier for the whole surface

Strata and [KylverLook](../../../../crates/kylver-kit/src/look.rs) share the same base radius ladder. In logical pixels, scale once by the normalized roundness and round to hundredths. Fit the resulting radius to half the shorter edge when painting. The last step is a Kylver guard for small controls.

| Role | Base / 100% | 60% | 0% | Intended use in Kylver |
| --- | ---: | ---: | ---: | --- |
| xs | 3 | 1.8 | 0 | Keycap, small interior mark |
| sm | 5 | 3 | 0 | Small action, close control |
| md | 6 | 3.6 | 0 | Toolbar button, ordinary control |
| lg | 9 | 5.4 | 0 | Menu shell, confirmation, anchored panel |
| xl | 14 | 8.4 | 0 | Settings shell, large floating surface |

Strata permits 0–200%, in 10-point UI increments. Its usual default is 60%, with 0% on Omarchy. Kylver's [default theme](../../../../data/themes/default.toml) starts at `roundness = 1.0` (100%); use `0.6` or integer `60` to match this rounded study and `0` for square. Preserve the user's current setting. The theme's `base_radius = 4.0` is distinct from the kit ladder.

**Kylver.** Use the resolved kit radius directly. For a custom 8 px search well use `look.round(8.0)` (4.8 at 60%). For a truly inset contour use `concentric_round(outer_base, inset)`; subtract the inset after scaling and clamp to zero. Pass the resolved fallback through `panel_corner_radius` where a decoration pack owns the outer contour. Keep clip, fill, border, focus and shadow on that contour. Avoid multiplying a resolved radius again. Padding and hit bounds are independent of curvature.

**Check square mode explicitly.** Rune still reports 5 px radii on Columns badges and 2 px on scrollbar parts at 0%; some of those parts have zero extent while hidden. Inspect visible instances before filing a defect. In Kylver keep a circle only when it communicates shape, such as a radio dot, status light or hue handle. A label, keycap, selected row or scrollbar is subject to the user's corner setting. Compare a focused control over both light and dark backdrops for stray curved pixels.

### Match distances by value

The two kits assign different names to equal gaps. With the default [Kylver mapping](../../../../crates/kylver-kit/src/look/palette.rs):

| Distance | Strata `space` | Kylver `space` | Use |
| ---: | --- | --- | --- |
| 2 | xxs | xxs | Adjacent line or navigation-row gap |
| 4 | xs | xs | Glyph-to-text gap, tight interior padding |
| 6 | sm | xs + xxs | Compact toolbar inset |
| 8 | md | sm | Related controls or label and value |
| 12 | lg | md | Rail padding, related rows within a group |
| 16 | xl | lg | Group interior, dialog action cluster |
| 24 | xxl | xl | Section separation, outer margin |

Kylver `xxl` resolves to 36 by default. Copying the Strata token name would add 12 px at each outer edge. Use the Kylver tokens so spacing overrides still propagate. A 1 px rule belongs to the boundary; include it when aligning adjacent controls. Prefer a single division between navigation and content and group related rows on one quiet surface.

**Density.** Strata distinguishes frame inset (Compact 0, Airy 4) from content padding (4, 8). Keep these axes separate from text size, roundness and display scale. At 1200 × 760 the compact frame has a 36 px header, a 24 × 24 Settings button at y=6, a 202 px sidebar, and a 32 px footer. In the [860 × 580 List probe](./images/rune-tokyo-night-60-list-large.webp), 18 px text plus Airy settings produced 49 px header, 33 px button and 44 px rows, up from 28. This combined probe cannot attribute the difference to density alone. The sidebar stayed at 202 and the footer at 32. The list extends beyond the narrow viewport: preserve horizontal access to trailing fields.

## Information density

**Start with the decision the user needs to make.** Count how many choices they can compare before scrolling, and which facts they can read about each choice. In Strata, Columns shows 23 complete rows but only one file size. List shows 22 names **and 22 sizes**. For choosing the largest file, List gives much more information in almost the same number of rows.

### How much fits before scrolling

![Equal 308 px crops of Strata Columns. Compact fits eleven 28 px rows and Airy fits seven 44 px rows. The selected file alone shows its size.](./density/example-rows.webp)

These are crops of the same 64-file folder. The table counts the **full window** at 1200 × 760, with 13 px JetBrains Mono and Compact frame spacing. Only browser content density changes between the two columns. The counts held across four themes at both corner settings. [Inspect the captures and method](./density.md).

| View | Compact | Airy | What the user can compare |
| --- | --- | --- | --- |
| [Columns](./density/columns-compact-tokyo-night-60.webp) | 23 rows × 28 px | 14 rows × 44 px | Names and file icons; size appears on the selected row. Adjacent space stays available for hierarchy or preview. |
| [List](./density/list-compact-tokyo-night-60.webp) | 22 rows × 28 px | 14 rows × 44 px | Name, permissions, size, type and modified date in stable columns. The heading costs 32 px of row space relative to Columns. |
| [Icons](./density/icons-compact-tokyo-night-60.webp) | 8 × 4 full tiles, 138 px high | 8 × 4 full tiles, 148 px high | Larger visual identities, filenames and sizes. The final partial row differs substantially. |

**Count complete choices and readable fields separately.** In List, the first row starts at y=108 and the footer at y=728. That leaves 620 px: 22 Compact rows or 14 Airy rows, with 4 px left over in either case. Yet 12 of the 22 Compact rows shorten the type label. Name and size remain readable. A review that reports only “22 rows fit” misses that loss.

![Four representative List rows. All filenames fit; Markdown and plain-text type labels are shortened while CSV and JSON fit.](./density/example-fields.webp)

### Where density changes abruptly

![The fifth Compact grid row at two heights. At 760 px the sizes are cut off. At 800 px all eight additional tiles fit.](./density/example-grid.webp)

In Compact Icons, six more filename boxes fit above the footer at 760 px, but **none of their sizes** do. Raising the window by 40 px makes the whole fifth row usable: 32 → 40 complete tiles. Airy stays at 32. Check a grid just above and below the point where another row fits. A clipped thumbnail can suggest more content; it should never be the only way to identify the current selection.

![Bottom of the Strata search palette. At 13 px both lines of the seventh result fit, but its row is clipped. At 18 px the sixth path crosses the footer boundary.](./density/example-palette.webp)

Search needs enough context to distinguish similar names. In the 360 px results area, 13 px type gives six complete 53 px rows and 42 px of a seventh. Its name and path are readable, but the target is incomplete. At 18 px, five complete 62 px rows fit and the sixth path’s line box extends 1 px past the results area. The text still looks readable in this capture. **Scroll the entire active row into view**, including its path, focus outline and action area.

Settings makes a different trade. At 760 px window height, General shows seven complete settings at widths of 1440, 1200 and 860 px. At [620 px wide](./density/settings-13-620.webp), descriptions wrap and the video stepper moves below its label, leaving five complete settings. Preserve the explanation and let the page scroll. A smaller font would defeat the user's size preference.

### Applying this to Kylver

| Task | Keep visible for every choice | Show on selection or request |
| --- | --- | --- |
| Pick a network, output or device | Identity, active state and the fact that distinguishes similar entries, such as port or address suffix | Detailed properties, troubleshooting and infrequent actions |
| Launch an app or open a result | Name, icon and the path or source needed to distinguish duplicates | Long descriptions, secondary commands and uncommon shortcuts |
| Change a setting | Label, effective value and any prerequisite or consequence needed to decide | Extended examples and advanced options |
| Scan the bar | Current state and urgent conditions in stable slots | Descriptive text in the panel or tooltip; keep essential status available without hover |

**Example review: audio outputs.** Suppose eight output rows fit in a panel, including two devices called “USB Audio”. If the port appears only after opening a details view, six of the eight choices can be identified immediately. Keep the port beside each duplicate name. Even if the labels wrap and only seven rows fit, the user can now identify seven choices without opening another view. Check that the active output stays visible when its label wraps.

**Review gate.** For a fixed viewport, subtract the header, footer, pinned controls and insets. Count full rows within the remaining area. For variable heights, measure each row after wrapping. Record the number of readable names, distinguishing values, clipped rows and extra actions needed to compare two choices. If a shorter layout hides a necessary fact, remove repeated decoration or secondary copy first. Preserve the user's font, hit targets, alignment and keyboard focus.

## Horizontal and vertical alignment

**Every visual must align with its peers on both axes.** Give each group shared edges, centerlines or text baselines. Define them once in the parent layout. Use the same guides for the resting, focused, selected and disabled states, with square or rounded corners.

![Measured General rows: all labels and descriptions start at x 305, all switches end at x 1145, and each switch shares its row’s vertical center with its text block.](./alignment.webp)

*Annotated crop of [General, Tokyo Night at 60%](./images/general-tokyo-night-60.webp). The green lines mark shared column edges. Each dashed line passes through the center of a text block and its switch. All three rows matched these guides in all eight theme and corner combinations.*

### Horizontal placement: align columns

- **Labels and descriptions:** Start each title, supporting line and inline error on the same leading edge. Reserve the same icon slot in every peer row, even when a row has no icon. Indent only to express a parent–child relationship. Mirror leading and trailing edges for right-to-left layouts.
- **Values and actions:** Align comparable numbers by the trailing digit and reserve a consistent unit column. Align trailing switches and buttons to one end edge. Center small icons in equal-width slots. Keep the space for an optional checkmark, shortcut or submenu arrow so nearby labels stay put.
- **Grids and panels:** Line up the heading, content and footer with the same inner gutters. Give each grid column a shared width and thumbnail frame; center the artwork inside it without changing its aspect ratio. Start captions at the same height across each grid row. If a long label collides with a control, stack it at the label edge or reflow the group.

### Vertical placement: align what people see

| Peers | Alignment rule |
| --- | --- |
| Text on one line | Share the typographic baseline, including mixed sizes, weights, values and units. Use the font's baseline metrics. |
| Icon and label in a button, bar or menu | Center the icon slot and the label's line box on the same horizontal axis. Center the combined icon–gap–label group within a centered button. |
| Icon or switch beside a title and description | Center the visual on the whole text block, including its line gap. When the title wraps, grow the row and recalculate the midpoint. If a control belongs only to the title, use the title line as its anchor consistently throughout that group. |
| Toolbar and dialog actions | Give peer controls equal heights and a shared centerline. Keep glyphs centered inside their hit areas. Place badges in a consistent corner without shifting the base icon. |
| Vertical bar or icon rail | Center every icon on the same x coordinate. Use equal slot heights and regular gaps. Keep active indicators, focus rings and dividers outside the content measurement. |

**Worked check.** In the first row above, the 37 px text block starts at y=410 and the 24 px switch starts at y=416.5. Both centers are **428.5**. The next two rows repeat at a 58 px interval. In the [delete dialog](./images/delete-tokyo-night-60.webp), Cancel and the wider destructive action both center at y=472.5. These coordinates describe the reference fixture; derive the guides from the available space in Kylver.

### Different controls on one vertical edge

![Four controls of different widths align on the same right edge: a language picker, segmented choice, switch and stepper.](./alignment-controls.webp)

In [wide General](./images/wide-tokyo-night-60.webp), follow the green line down the right side. The language picker (160 px), units selector (348 px), switch (46 px) and numeric stepper (104 px) all **end at x=1278**. Their labels start at x=412. Both guides continue across the section break. The crop removes vertical space only.

The units selector shows why the choice of edge matters. Its frame starts at x=930 and ends at 1278. The last segment ends at 1275 because it sits 3 px inside that frame. Aligning the segment itself to the switch would push the frame 3 px too far right.

**Kylver rule:** Give the parent one trailing guide. Place each control at `guide − outer width`, keeping its own internal padding. Anchor a stepper by its frame, a switch by its track and a picker by its field. When the value changes or a switch moves, the column stays still. In the [stacked layout](./images/general-tokyo-night-60.webp), a full-width field inherits both text and control edges.

### A shared centerline across the top bar

![The breadcrumb text, separators, toolbar glyphs and window controls share y 18. The seven buttons on the right have centers 24 pixels apart.](./alignment-toolbar.webp)

In the [Columns top bar](./images/rune-tokyo-night-60-columns.webp), the dotted line runs through the middle of the 36 px bar at **y=18**. The 24 px button targets start at y=6. Their 16 px icons and the breadcrumb line boxes start at y=10. The regular path, bold current folder and larger slash all use the same 16 px line box. These measurements establish box alignment; check the shaped text baseline separately.

Look at the transition from Settings to Minimize. The seven action and window-control centers run from x=1038 to 1182 in 24 px steps. The gear, short minus stroke and close glyph occupy very different amounts of their icons, yet the spacing stays regular across that boundary. The crop omits the empty middle of the bar.

**Kylver rule:** Use one row center and one slot width for peer actions. In a 30 px bar, a 16 px icon starts at y=7 and a 20 px clock line at y=5. Both center at y=15. Let the title or breadcrumb yield space first. Switching a widget from text to an icon must preserve the row center, adjacent gaps and full-height hit area.

### Sidebar alignment across components

![Browser toggle and place icons share x 17. Settings search and navigation icons share x 57. The label columns and horizontal row centers are marked separately.](./alignment-sidebars.webp)

The two crops use coordinates from their respective original windows. Green marks icon centers, purple marks label starts and amber marks row centers.

- **[Browser sidebar](./images/rune-tokyo-night-60-columns.webp):** The toolbar toggle is 16 px wide at x=9. The four place icons are 17 px wide at x=8.5. They share **x=17** even though the toolbar and sidebar are separate components. Home, Trash, Network and Desktop all start their labels at x=37. In Home, the icon starts at y=46.5 and the 16 px text line at y=47. Both center at y=55. Keep the half-pixel coordinates until output scaling.
- **[Settings sidebar](./images/general-tokyo-night-60.webp):** The search field and navigation rows span x=37–261. A 16 px search icon at x=49 and the 18 px destination icons at x=48 share **x=57**. Each title and subtitle starts at x=76. The search text starts at x=72, a 4 px difference inside the field. The search icon and navigation icons stay in one column. The General icon centers at y=144, halfway through the combined title and subtitle.

**Kylver rule:** Share the icon center across the header, search and navigation where those regions meet. Give peer labels a common start and reserve a trailing slot for badges or counts. Highlight the whole row without moving its contents. In icon-only mode, recenter the common icon column once for the narrower rail. Check the top toggle and the first and last destinations together.

The guides above held across all four themes at both corner settings. The absolute coordinates belong to the captures; the relationships are what Kylver should preserve.

### Checking alignment

**Review gate.** Compare leading/trailing edges, text baselines and centers (`start + size / 2`) in logical coordinates before rounding. Exclude shadows, focus halos and separator strokes. At 1×, fractional scale and 2×, overlay guides on the rendered result. Expect equal layout positions and allow **at most one physical pixel** of rasterization difference. Inspect the visible ink too: if a glyph looks off-center in an aligned slot, correct its artwork or shared icon metrics once. Keep the hit area and neighboring items fixed. Repeat with both proposal fonts, a wrapped label, a missing icon and each corner style.

## Type and icons

**Observed at 13 px.** Read the rendered type hierarchy from the element tree. Strata's bundled family is JetBrains Mono; font weight starts at 400. The UI accepts 8–48 px. A weight preference moves the interface ramp together, preserving the step between body and emphasis within the weight limits.

| Example | Size / line, logical px | Weight | Kylver role |
| --- | --- | ---: | --- |
| General page title | 15 / 22 | 700 | One page heading |
| Rail label, setting name | 13 / 18 | 600 | Navigable destination or row title |
| Current value | 13 / 18 | 400 | Scannable value |
| Search field, dialog action | 13 / 20 | 400 | Editing or command |
| Row explanation | 12 / 17 | 400 | One consequence or prerequisite |
| Section label | 11 / 16 | 700 | Short uppercase group name |
| Rail subtitle | 11 / 16 | 400 | Disambiguation only |

**Kylver.** Keep Kylver's configured base (12 px in the default theme) and express the hierarchy relative to it. Match visual prominence across Inter and the mono study by measuring the actual shaped string. Reserve a full line plus padding for a control; grow the row before clipping descenders. Let long instructions wrap. Keep the discriminating part of a device, file or app ID visible, with a way to inspect or copy the full value. Use tabular or mono figures for time, levels and diagnostics. Keep icons independent from font fallback.

Strata's kit uses 12, 16 and 20 px icon sizes. Start at 16 for actions, 12 for an inline state and 20 for a destination or primary object. Center the glyph within a separate hit box. Use the whole row when there is one action; give trailing actions separate, non-overlapping targets. Aim for at least 24 × 24 logical px for desktop actions, 32 × 32 for a close button or an action in a transient surface. Preserve keyboard equivalents and accessible names at icon-only widths.

## Color and contrast

### Source colors and Kylver equivalents

These are raw catalog values. The four IDs are `tokyo-night`, `catppuccin-latte`, `github-dark-high-contrast`, and `gruvbox-light-hard`. The last is displayed as Gruvbox Light. Strata ships 95 catalog entries. The sample covers cool dark, cool light, high-contrast dark and warm light. Kylver should retain its own presets and resolve semantic roles at runtime.

| Strata key | Tokyo | Latte | GitHub HC | Gruvbox | Kylver use |
| --- | --- | --- | --- | --- | --- |
| `background` | `#16161e` | `#eff1f5` | `#0a0c10` | `#f9f5d7` | Canvas → `surface.base` |
| `surface` | `#1f2335` | `#e6e9ef` | `#272b33` | `#ebdbb2` | Chrome, floating sheets → `surface.raised` or `elevated` |
| `text` | `#c0caf5` | `#4c4f69` | `#f0f3f6` | `#504945` | Labels → `text.base` / `strong` |
| `dim_text` | `#737aa2` | `#acb0be` | `#bdc4cc` | `#665c54` | Secondary ink → `text.muted`; check each fill |
| `accent` | `#7aa2f7` | `#1e66f5` | `#dbb7ff` | `#076678` | Focus, selection, links → separate accent tokens |
| `danger` | `#e5484d` | `#d20f39` | `#ffb757` | `#9d0006` | Irreversible action, error → danger tokens |
| `muted` | `#292e42` | `#ccd0da` | `#7a828e` | `#d5c4a1` | Neutral control well → derived muted fill |
| `highlight` | `#33406a` | `#ccd0da` | `#7a828e` | `#d5c4a1` | Persistent selection → derived highlight |
| `border` | `#3b4261` | `#bcc0cc` | `#9ea7b3` | `#bdae93` | Boundaries → `border.base` / `subtle` |

### Resolved contrast

Each pair is **on background / on surface**, in that order. Ratios use linearized sRGB relative luminance, `(lighter + 0.05) / (darker + 0.05)`, rounded to two decimals. Strata's bundled loader walks dim text toward primary text in 1/255 blend steps, first targeting 4.5:1 on the background and then 3:1 on the surface. Its weak control border has a separate 3:1 correction. These are opaque token comparisons; a translucent selection, blurred desktop or colored button needs its own calculation.

| Theme | Resolved dim | Text | Dim | Accent | Danger |
| --- | --- | ---: | ---: | ---: | ---: |
| Tokyo Night | #767da6 | 11.14/9.63 | 4.50/3.89 | 7.14/6.18 | 4.60/3.97 |
| Catppuccin Latte | #696d83 | 7.06/6.57 | 4.51/4.20 | 4.34/4.04 | 4.80/4.46 |
| GitHub Dark High Contrast | #bdc4cc | 17.57/12.74 | 11.12/8.06 | 11.40/8.27 | 11.34/8.22 |
| Gruvbox Light | #665c54 | 8.01/6.43 | 5.92/4.75 | 6.00/4.81 | 7.83/6.28 |

**Kylver review gate.** Require 4.5:1 for ordinary text including help, links and destructive labels, 3:1 for large text and essential control edges, icons and focus indicators. Compare against the actual composited fill in every state. Tokyo Night's dim ink on the raised surface measures 3.89:1; Latte's accent on its background measures 4.34:1. For those roles, move the foreground toward primary text or use neutral text with an accent outline and a checkmark. Keep distinct success, warning and danger tokens in Kylver. Give errors a specific message and recovery action. Never rely solely on hue.

### Where a stronger foreground is needed

A [token sweep of all 95 Strata palettes](./contrast.md) found 40 where the loader adjusted dim text. On the background, all 95 resolved dim colors reached 4.5:1. On the raised surface, 45 fell below 4.5:1, though all reached 3:1. Eight primary text colors, 48 accent colors and 65 danger colors also fell below 4.5:1 on that surface. These counts flag combinations to test; they do not establish which combinations appear as body text in the application.

**Kylver example: Arctic Dusk.** Applying the same calculation to the opaque values in `data/themes/default.toml` shows why a single global muted color is risky.

| Text role | Base `#283641` | Raised `#303f4b` | Elevated `#394854` |
| --- | ---: | ---: | ---: |
| Strong `#d2dee4` | 9.04 | 7.90 | 6.87 |
| Base `#bbc9d2` | 7.32 | 6.40 | 5.56 |
| Muted `#90a3af` | 4.75 | 4.15 | 3.61 |
| Accent `#7ac0e2` | 6.18 | 5.40 | 4.70 |
| Danger `#e47f84` | 4.53 | 3.96 | 3.44 |

For a device explanation on the elevated fill, ordinary `text.base` gives 5.56:1. If a quieter label is essential, blending muted ink toward strong text gives `#a5b6c0` at 4.51:1 on that exact fill. For a destructive command, keep the danger icon and use a readable label such as “Remove device”. Recompute the foreground after a theme change; the example hex is specific to this background.

### State recipe

| State | Strata evidence | Kylver rule |
| --- | --- | --- |
| Rest | Neutral well uses `muted`; base border uses 60% of `border` | Use surface level and whitespace first. Keep required input boundaries visible. |
| Hover | Accent at 15%; hover border at 68% | Highlight only the actionable target. Preserve the selected marker. |
| Pressed | Accent at 22% | Change fill immediately; keep bounds fixed. |
| Selected | General rail uses accent at 10%; active theme segment uses 22% | Pair tint with a check, leading marker or selected semantic state and visible weight change. |
| Keyboard focus | Focus border uses accent | Draw a continuous high-contrast outline, including when selected. Scroll it above the footer. |
| Disabled | Kit uses 30% muted fill, 38% border | Suppress activation and hover. Put a readable prerequisite beside the control. |
| Destructive | Danger ink and icon, 14% tint, 32% border in the kit | Name the consequence and target count. Keep Cancel visually distinct. |

These percentages describe source blends, not additional opacity to apply to a finished token. Test the final color after all layers. In particular, do not stack a second selected tint on the whole group.

### Transparency and separation

Strata's transparency starts off. Its parameter defaults are 15% background transparency, 10% raised transparency, 1.25× when unfocused and blur sigma 22 when frosted. The overlay uses at least 72% opacity when frosted or 82% without blur. For example, 10% raised transparency at 1.25× yields 87.5% opacity. The delete confirmation places a surface over a background-colored scrim at about 55% alpha.

**Kylver.** The default theme expresses **opacity** (0.94 base, 0.96 raised); the kit's two overlay floor constants are zero. Never copy a Strata transparency percentage into an opacity field. Treat Strata's floors as reference test cases. Check a white window, black window, detailed wallpaper, inactive window and blur-disabled compositor. Increase local opacity or supply an opaque fallback until labels, borders and focus pass. Keep authorization, lock and recording status legible independently of the backdrop. Apply blur once at the outer shell and clip to its perimeter.

## Settings

### Layout at four widths

| Viewport | Measured dialog | Rail | Behavior |
| --- | --- | ---: | --- |
| [1440 × 940](./images/wide-tokyo-night-60.webp) | 1250 × 800 | 250 | Capped and centered; short controls fit beside their descriptions. |
| [1200 × 760](./images/general-tokyo-night-60.webp) | 1152 × 711 | 250 | Labeled rail; language picker stacks under its label. |
| [860 × 640](./images/compact-tokyo-night-60.webp) | 812 × 591 | 61 | Destinations reduce to icons; title remains in the page. |
| [620 × 560](./images/narrow-tokyo-night-60.webp) | 572 × 511 | 61 | Narrow controls; fields spread across available width. |

**Source rule.** Clamp viewport width minus two 24 px margins to 1–1250, then divide that width by the text scale relative to 13 px. On this effective width, `<1250` selects compact content, `<900` collapses navigation, and `<620` selects narrow controls. The full rail is `round(75 + 175 × textScale)`; compact is 61. Content insets (horizontal / top / bottom) change from 48 / 24 / 40 to 20 / 18 / 32. Row padding changes from 18 to 10. Indent dependent settings by 20. These are nested decisions, so a labeled rail and stacked fields can coexist.

**Measured anatomy at 1200.** The dialog starts at (24,24). The rail ends at x=274; its search field is 224 × 32 at (37,73). Navigation starts 16 px below the search field, with 224 × 46 entries at 48 px intervals. The page scroll region starts at y=82 beneath a 58 px header. The close target is 32 × 32. Language uses an 840 × 32 field; the peeking switch is 46 × 24. In the rounded pass the switch track has a 12 px radius; square mode removes it. The thumb position carries the state in either shape.

**Kylver.** Apply the effective-width calculation to the available Settings area, accounting for Kylver's own base font. Keep navigation search, page title and close action accessible when the body scrolls. Wrap a label, then stack its control, then collapse the rail if the navigation itself needs room. Preserve focus, search, scroll position and unsaved edits during relayout. In the compact rail provide a name on hover and keyboard focus and expose the selected destination to assistive technology. Do not hard-code the dialog margins onto an edge-to-edge window.

### Eight reference pages

| Strata view | Structure to carry over | Kylver application |
| --- | --- | --- |
| [General](./images/general-catppuccin-latte-60.webp) | Sections of labeled rows, a short explanation, then a value, switch, stepper or segmented choice. | Use a switch for an immediate binary state, a short segment for visible exclusive choices and a searchable picker for a long list. Keep value and units together. |
| [Appearance](./images/appearance-gruvbox-light-hard-0.webp) | Current theme, search, filter segments and a scrollable swatch catalog. Text, [shape](./images/shape-tokyo-night-60.webp) and [effects](./images/transparency-tokyo-night-60.webp) occupy separate groups. | State the effective value and inherited source once. Show a live sample with text, selection, focus and danger. Provide a route back to the inherited value. |
| [Actions](./images/actions-tokyo-night-60.webp) | A short explanation, creation/import controls and an explicit empty list. The [editor](./images/action-editor-tokyo-night-60.webp) opens as a dedicated form. | Choose one creation path per object type. Put secondary import beside it. Preserve drafts after invalid input; use a specific commit verb. |
| [Keyboard](./images/keyboard-github-dark-high-contrast-0.webp) | Mode choice, find field, grouped commands and inline shortcut chips. [Capture](./images/key-capture-github-dark-high-contrast-0.webp) takes over the edited row. | Name the command while listening. Keep Esc available to cancel, announce conflicts beside the binding and separate reset-one from reset-all. |
| [Integrations](./images/integrations-catppuccin-latte-60.webp) | Refresh and open-folder actions above a grid of integrations with status and requirements. | Put the target and install state before actions. Explain a missing dependency where the blocked action appears. Collapse cards to one column before clipping actions. |
| [Updates](./images/updates-gruvbox-light-hard-60.webp) | Version status and Check now precede automation, channel and release details. | Separate current state from policy. Keep a timestamp and a retry path on failure. Give long release notes their own scroll region. |
| [Diagnostics](./images/diagnostics-tokyo-night-0.webp) | Explicit Run and Copy report actions with a sparse initial state. | Keep startup cheap. Show progress and scope. Disable copying until there is a report. Distinguish a partial result from a clean run. |
| [About](./images/about-catppuccin-latte-0.webp) | Identity, version/build rows, one copy command and grouped links. | Use selectable values and a single concise copy action. Put links after the facts people need for bug reports. |

**Form behavior.** In Strata's [theme editor](./images/theme-editor-tokyo-night-60.webp), the field is 826 × 32 and the bottom buttons start at y=718 and end at y=750. The dialog ends at y=735, clipping 15 px of their nominal bounds at this scroll position. In Kylver reserve a fixed action area outside the scrolling form. With the last field focused, verify that the entire focus outline, error message and both action targets fit. Let the body scroll independently. Use inline validation with a specific remedy; keep Cancel available.

## Collections and search

| Jump · 60% | Jump · 0% |
| --- | --- |
| ![Jump · 60%](./images/jump-gruvbox-light-hard-60.webp) | ![Jump · 0%](./images/jump-gruvbox-light-hard-0.webp) |

**Three browser views.** Strata keeps the toolbar, location and footer stable while the collection changes. Columns places a 300 px pane next to the sidebar with 28 px rows. List uses 28 px rows spanning the remaining 998 px, with a separate column header. Icons uses cells about 124.75 × 138 in this fixture. A 32 px footer carries shortcuts on the left and counts on the right. The [2× Icons probe](./images/rune-tokyo-night-0-icons-2x.webp) is an 800 × 600 logical viewport rendered to 1600 × 1200 physical pixels. Use logical coordinates for comparison.

**Kylver.** Use a list for comparable metadata, a grid for visual choice and adjacent panes when selecting a parent reveals its children. Tie selection to stable item identity across filter, sort, resize or refresh. Maintain a separate keyboard cursor for multiselect. Distinguish the active pane, focused item and selected set. In a grid, recompute the number of columns from available width and minimum useful tile width, then scroll the active tile into view. Do not squeeze names to make one more column.

| Search intent | Strata evidence | Kylver contract |
| --- | --- | --- |
| Refine the current collection | [Ctrl+F](./images/filter-tokyo-night-60.webp) edits inside the pane. [No matches](./images/no-files-tokyo-night-60.webp) keeps the field. | Preserve scope and the original collection. Clear restores the previous selection if it is still present. |
| Go to a destination | [Ctrl+Shift+K](./images/jump-tokyo-night-60.webp) presents a focused query above folder names and paths. | First result is actionable. Up/Down moves the highlight, Enter acts on it, Esc restores the caller. Keep the path or device identifier on the second line. |
| Search across scopes | [Ctrl+K](./images/search-gruvbox-light-hard-0.webp) uses a centered palette and a status region. | State the searched scope. Keep the query when broadening scope; provide an explicit clear or change-scope action. |
| Find a setting | [Settings search](./images/settings-search-catppuccin-latte-60.webp) narrows navigation. [Zero results](./images/no-settings-catppuccin-latte-60.webp) preserves the query. | Put exact controls above page destinations. Reveal the matched row, focus it and show its page breadcrumb. Never send Enter to an invisible match. |
| Learn a command | [F1](./images/shortcuts-tokyo-night-60.webp) lists shortcuts, and [typing](./images/shortcut-filter-tokyo-night-60.webp) filters the reference. | Keep rare chords here. Limit inline hints to the actions valid for the current selection and input mode. |

The Jump palette measures **760 × 454**: 58 px input band, 1 px rule, 360 px result viewport, 1 px rule and 34 px footer. Rows measure 53 px: the larger of a 32 px thumbnail and a 30 px text stack (16 px name, 2 px gap, 12 px path), plus 10 px top and bottom and a 1 px rule. Use one consistent left edge for labels and a fixed leading slot for icons. In Kylver, let results consume leftover height. Remove low-priority hints as whole units before truncating a command. On a short screen, preserve query, active result and primary action.

## Menus and dialogs

| Permanent delete · 60% | Permanent delete · 0% |
| --- | --- |
| ![Permanent delete · 60%](./images/delete-catppuccin-latte-60.webp) | ![Permanent delete · 0%](./images/delete-catppuccin-latte-0.webp) |

| Pattern | Measured example | Kylver behavior |
| --- | --- | --- |
| Toolbar popover | [Appearance](./images/appearance-menu-tokyo-night-60.webp): about 291 × 525, 8 px from the right edge, 28 px choices, 2 px gaps | Align to the anchor, clamp to the usable output, flip when necessary and scroll the body. Reposition if scale or output changes. |
| Context menu | [File](./images/entry-menu-gruvbox-light-hard-60.webp): 312 × 677, 26 px commands, 9 px from outer edge to row | Group by task, align icon, label and key columns. Separate irreversible actions. Use an ellipsis when another choice is required. |
| Inline change | [Rename](./images/rename-tokyo-night-0.webp) replaces the name in place | Keep the original position, select the editable part, make Enter commit and Esc restore. Keep a failed value editable. |
| Selection dialog | [Open With](./images/open-with-catppuccin-latte-60.webp) puts the filter above the choices | Focus search immediately. Keep a persistent choice such as “Always use” separate from confirming one operation. |
| Editor | [New action](./images/action-editor-gruvbox-light-hard-60.webp): 762 × 651 at 1200 × 760 | Place object identity and title first. Group related fields and put secondary settings behind a clear tab or disclosure. |
| Confirmation | [Permanent delete](./images/delete-tokyo-night-60.webp): 560 × 244, 36 px close target, 32 px actions separated by 8 px | Identify the object and consequence, list affected subjects and offer one explicit destructive action. Choose safe initial focus for destructive or privileged work. |

**Interaction sequence.** Open from a named trigger, move focus to the first relevant field or choice, and contain it in a modal while the background is inert. Keep pointer hover independent of keyboard focus until the pointer moves. A nested menu dismisses first. Esc should cancel key capture or inline editing before closing a parent. Returning from a dialog restores the trigger or the nearest surviving row. Outside-click dismissal is appropriate for a lightweight popover. It must never confirm a destructive action or silently discard a draft. Give accessible roles to dialogs, menus, switches, radio choices and status messages. Include the target in repeated accessible action names.

## Feedback and motion

| Copy or move · 60% | Copy or move · 0% |
| --- | --- |
| ![Copy or move · 60%](./images/drop-github-dark-high-contrast-60.webp) | ![Copy or move · 0%](./images/drop-github-dark-high-contrast-0.webp) |

**Preserve context in every state.** Strata's preview pane holds the same side of the window for [code](./images/code-tokyo-night-60.webp), [documents](./images/document-tokyo-night-60.webp), [images](./images/image-tokyo-night-60.webp), [routes](./images/route-tokyo-night-60.webp) and [video](./images/video-tokyo-night-60.webp). The subject and metadata anchor the changing content. A [malformed route](./images/broken-tokyo-night-60.webp) or [unavailable preview](./images/locked-tokyo-night-60.webp) replaces the viewer without losing the file list. A [folder chooser](./images/copy-to-catppuccin-latte-0.webp) uses a 960 × 592 window with Cancel and Copy here at the lower right. The [portal](./images/portal-catppuccin-latte-0.webp) adds a selection field and its own action area.

**Kylver state contract:**

| Condition | What the user should see and be able to do |
| --- | --- |
| First use | Name the missing object and provide one way to add it. Example: “No wallpaper folders” → Add folder. |
| Filtered to zero | Keep scope and query visible. Offer Clear filter or Search all. Preserve the source list. |
| Loading | Keep the header, selected object and final geometry stable. If the subject changes, stop showing the old subject's data. |
| Partial or stale | Identify the affected value and last successful refresh. Leave unrelated controls usable. |
| Unavailable service | State the missing dependency or permission. Offer Retry or Open settings. Avoid showing an empty success state. |
| Conflict | Show both identities and consequences. Prefer Cancel, Keep both and Replace to a generic Yes/No prompt. |
| Long operation | Name the operation and scope. Show measurable progress when available. Keep cancel and retry in a stable location. |
| Success | Reflect the new value immediately. Offer Undo for reversible work; avoid an extra modal acknowledgment. |

**Timing from source.** Strata delays preview focus by 75 ms and the loading spinner by 120 ms. Its file-operation effects include 360 ms travel, 240 ms restore, 220 ms release and 560 ms dissolve. The flight stagger is 12 ms, capped at 36 ms. These are specialized effects. The captures use reduced motion; they establish resting geometry only.

**Kylver.** Respond visually on input. A short delay before showing a spinner prevents flicker for fast work. Drive transitions through the theme motion settings. Reserve travel for an object moving between clearly related destinations. Respect reduced motion by resolving to the final state directly. Selection, focus, completion, dismissal and permission decisions must work with all animation disabled.

## Kylver surfaces

These are proposed translations of Strata patterns to a desktop shell. Strata does not supply a lock screen, desktop bar or compositor.

| Surface | Apply the standard | Example under review |
| --- | --- | --- |
| Settings | Group by outcome. Show the effective value, the source of an inherited value and the one available override. Preserve navigation when jumping to a dependent row. | [Appearance](../614-appearance.md), [bar effects](../617-bar-effects.md), [HDR validation](../623-hdr-profiles.md) |
| Status bar | Keep the configured 30 px default height. Use a 16 px glyph centered in a full-height target, with at least 24 px usable width per independent action. Reserve space for the clock and active layout before low-priority text. | [Bar](../631-status-bar.md), [media](../640-media-widget.md), [clock](../641-clock-widget.md) |
| Anchored panels | Position against the trigger's output. Use 8 px minimum edge clearance where possible, 12–16 px interior padding, 32 px actions, one visible selection and a scrolling body. Place long device names above actions when they compete for width. | [Audio](../632-audio-panel.md), [network](../633-network-panel.md), [Bluetooth](../639-bluetooth-panel.md) |
| Launcher and pickers | Start with the palette's input/results/footer split. Keep an emphasized row in view, show why it matches and retain the query across scope changes. Let a grid use the same keyboard and empty-state rules. | [Launcher](../609-launcher-footer.md), [selection](../643-launcher-selection.md), [wallpaper](../647-wallpaper-picker.md) |
| Notifications, HUD and OSD | Keep transient surfaces anchored as content changes. Pair a value with explicit state, such as “Muted · 60% saved”. Use visible close targets on interactive surfaces; a passive OSD leaves keyboard focus alone. | [Toasts](../649-notification-toasts.md), [volume](../650-volume-osd.md), [recording](../651-recording-hud.md) |
| Windows and overview | Keep decoration geometry and content clipping in sync. Separate drag, close and tab targets. Preserve the active marker over real thumbnails and at zero radius. Dismiss children before parents. | [Overview](../653-overview.md), [decorations](../654-window-decorations.md), [HDR](../655-hdr-popover.md) |
| Lock, authorization and sharing | Use a trusted opaque surface. Put requester identity and requested scope on separate lines. Keep password, Caps Lock and layout cues visible. Name the selected source; require an explicit choice before sharing. | [Lock](../656-lock-screen.md), [authorization](../657-authorization.md), [sharing](../658-screen-sharing.md) |

For implementation, resolve common tokens in [kylver-kit](../../../../crates/kylver-kit/src/look.rs), use the shared [panel primitives](../../../../crates/kylver-kit/src/panel_ui.rs), and test Settings destinations through [search results](../../../../crates/kylver-settings/src/search_results.rs). Keep these decisions in the shared component when two surfaces need the same behavior.

## Review checklist

1. **Freeze one fixture.** Record viewport, output scale, font family and size, density, theme, focus and selection. Include a long translated name, several similar devices, empty and populated lists, a disabled dependent row and a recoverable error.
2. **Isolate shape.** At fixed font and density capture 0% and 60%, then check Kylver's current default and 200% for clipping. Shared control rectangles, text baselines and hit regions should match between the paired captures. Explain changed content before attributing a difference to styling.
3. **Check color in context.** Test a light theme, dark theme, high-contrast theme and a warm or custom palette. Capture rest, hover, pressed, selected, keyboard focus and disabled states. Measure ordinary text ≥4.5:1 and essential non-text indicators ≥3:1 on the composite.
4. **Stress layout.** Exercise the four Settings sizes above, a short panel, 1× and 2× output, fractional scaling, larger text and both Kylver proposal fonts. Verify that every required action and the final row can be reached without clipping or overlap.
5. **Drive the keyboard.** Enter by shortcut, tab into and out of controls, navigate by arrow, filter, activate, cancel a child, cancel the parent and verify focus return. Check roles, names, pressed/selected values and disabled states in the accessibility tree.
6. **Exercise interruptions.** Disconnect the selected device, remove the active item, fail a permission, move the output, and disable transparency and animation. Stale selection must never authorize or apply an action to a different object.
7. **Verify [alignment](#horizontal-and-vertical-alignment).** Overlay column edges, baselines and row centers. Check for drift when content wraps, icons disappear or focus moves. Allow at most one physical pixel of rasterization difference.
8. **Measure [information density](#information-density).** Report complete choices and how many show the values needed for comparison. Test long names, a partial final row and larger text.
9. **Attach evidence.** Pair screenshots with the same payload. Record the build, expected bounds, observed deltas and unresolved exceptions. Keep the original UI, proposed designs and reference application in separate directories. Use the [capture index](./captures.md) for Strata comparisons and [proposal index](../README.md) for issue-specific checks.